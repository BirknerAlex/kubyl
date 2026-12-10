//! The palette view (mockup 03 · Palette): a query row with mode and scope tokens, mode tabs,
//! grouped results with match highlights, a preview pane for the selection, and a footer with
//! the keys.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable, FontWeight,
    HighlightStyle, IntoElement, KeyContext, Render, ScrollHandle, SharedString, StyledText,
    Subscription, Task, Window, div, prelude::*,
};
use gpui_component::WindowExt as _;
use gpui_component::input::{Input, InputEvent, InputState};
use kubyl_core::actions::OpenView;
use kubyl_core::{
    ActionRegistry, ActiveContext, ClusterId, Gvk, Gvr, Notification, NotificationCenter,
    ResourceRef, Tone, ViewRegistry, ViewRequest,
};
use kubyl_explorer::favorites::{self, Favorites};
use kubyl_kube::ConnectionManager;
use kubyl_resources::{ResourceSelection, ResourceStore, ResourceStores, StoreHandle, StoreKey};
use kubyl_ui::{
    ActiveColors, Button, Icon, IconName, Kbd, KvList, UnderlineTab, fonts, h_flex, kv_mono,
    kv_text, sizes, u, underline_tabs, v_flex,
};

use crate::command::{Mode, Scope};
use crate::items::{
    self, ActionEntry, ContextEntry, ContextStatus, FavoriteEntry, Item, KindEntry, ObjectEntry,
    Options, ResolvedRef, Snapshot, Target, Trailing,
};
use crate::matcher::byte_ranges;
use crate::recent::Recent;
use crate::references::{RefTarget, references};
use crate::{
    ClearMode, Confirm, ConfirmInSplit, Dismiss, SelectNext, SelectPrevious, ToggleAllNamespaces,
    keys_for,
};

pub(crate) const CONTEXT: &str = "CommandPalette";
/// Added to the key context while the query is empty in a prefixed mode: backspace leaves it.
pub(crate) const EMPTY_CONTEXT: &str = "CommandPaletteEmpty";
/// Kinds whose live count is shown (the first results).
const COUNTED: usize = 8;
const COUNT_DEBOUNCE: Duration = Duration::from_millis(150);

/// Where the palette was opened: the focus to return to and its key contexts (which decide the
/// actions that apply and the keys shown for them).
pub(crate) struct Origin {
    pub focus: Option<FocusHandle>,
    pub contexts: Vec<KeyContext>,
}

impl Origin {
    /// `Pods` when a resource list had focus.
    fn list_label(&self) -> Option<String> {
        let list = self.contexts.iter().find(|c| c.contains("ResourceList"))?;
        Some(match list.get("kind") {
            Some(kind) => format!("{kind}s"),
            None => "list".into(),
        })
    }
}

/// A store a count is read from: held (a metadata watch started for the palette) or borrowed
/// (a list already watches the same thing).
enum Counted {
    Held(StoreHandle),
    Borrowed(Entity<ResourceStore>),
}

impl Counted {
    fn entity(&self) -> &Entity<ResourceStore> {
        match self {
            Counted::Held(handle) => handle.entity(),
            Counted::Borrowed(entity) => entity,
        }
    }
}

pub struct CommandPalette {
    query: Entity<InputState>,
    mode: Mode,
    options: Options,
    items: Vec<Item>,
    selected: usize,
    origin: Origin,
    /// Loaded objects, gathered once (Objects and the mixed mode).
    objects: Option<std::sync::Arc<Vec<ObjectEntry>>>,
    counts: HashMap<StoreKey, (Counted, Subscription)>,
    count_task: Option<Task<()>>,
    scroll: ScrollHandle,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl CommandPalette {
    pub(crate) fn new(
        mode: Mode,
        query: &str,
        origin: Origin,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (mode, text) = match Mode::split(query) {
            Some((prefixed, rest)) if mode == Mode::All => (prefixed, rest.to_string()),
            _ => (mode, query.to_string()),
        };
        let input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder(mode.placeholder());
            input.set_value(text, window, cx);
            input
        });
        let mut subscriptions =
            vec![
                cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
                    match event {
                        InputEvent::Change => this.query_changed(window, cx),
                        InputEvent::PressEnter { secondary, .. } => {
                            this.confirm(*secondary, window, cx)
                        }
                        _ => {}
                    }
                }),
            ];
        if let Some(manager) = ConnectionManager::try_global(cx) {
            subscriptions.push(cx.observe_in(&manager, window, |this, _, window, cx| {
                this.refresh(window, cx)
            }));
        }
        subscriptions.push(
            cx.observe_in(&Favorites::global(cx), window, |this, _, window, cx| {
                this.refresh(window, cx)
            }),
        );
        let mut this = Self {
            query: input,
            mode,
            options: Options::default(),
            items: Vec::new(),
            selected: 0,
            origin,
            objects: None,
            counts: HashMap::new(),
            count_task: None,
            scroll: ScrollHandle::new(),
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        };
        this.refresh(window, cx);
        this
    }

    pub(crate) fn query_focus(&self, cx: &App) -> FocusHandle {
        self.query.read(cx).focus_handle(cx)
    }

    fn text(&self, cx: &App) -> String {
        self.query.read(cx).value().to_string()
    }

    fn query_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.text(cx);
        // Typing a prefix switches the mode (`/` mode keeps it: `/regex/` filters).
        if let Some((mode, rest)) = Mode::split(&text)
            && (self.mode == Mode::All || (rest.is_empty() && self.mode != Mode::Filter))
        {
            let rest = rest.to_string();
            self.set_mode(mode, Some(rest), window, cx);
            return;
        }
        self.selected = 0;
        self.refresh(window, cx);
    }

    /// Switches the mode; `text` replaces the query (`None` keeps it).
    fn set_mode(
        &mut self,
        mode: Mode,
        text: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mode = mode;
        self.query.update(cx, |input, cx| {
            if let Some(text) = text {
                input.set_value(text, window, cx);
            }
            input.set_placeholder(mode.placeholder(), window, cx);
        });
        self.selected = 0;
        self.refresh(window, cx);
    }

    pub(crate) fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.mode, Mode::All | Mode::Objects) && self.objects.is_none() {
            self.objects = Some(std::sync::Arc::new(gather_objects(cx)));
        }
        let snapshot = self.snapshot(cx);
        self.items = items::build(self.mode, &self.text(cx), &snapshot, self.options);
        self.selected = self.selected.min(self.items.len().saturating_sub(1));
        self.schedule_counts(window, cx);
        cx.notify();
    }

    fn snapshot(&self, cx: &App) -> Snapshot {
        let mut recent = Recent::load(cx);
        // Recent contexts saved before they were grouped count for their group.
        for key in recent.keys.iter_mut() {
            if let Some(id) = key.strip_prefix("ctx:") {
                let current = kubyl_core::ClusterIds::resolve(cx, &ClusterId::new(id));
                *key = format!("ctx:{current}");
            }
        }
        let mut snapshot = Snapshot {
            recent,
            list: self.origin.list_label(),
            objects: self.objects.clone().unwrap_or_default(),
            actions: self.actions(cx),
            favorites: gather_favorites(cx),
            ..Default::default()
        };
        let active = ActiveContext::global(cx);
        snapshot.namespace = active.namespace.as_ref().map(|n| n.to_string());
        let Some(manager) = ConnectionManager::try_global(cx) else {
            return snapshot;
        };
        let manager = manager.read(cx);
        snapshot.contexts = manager
            .contexts()
            .map(|c| {
                let state = manager.state(&c.id);
                ContextEntry {
                    id: c.id.clone(),
                    name: manager.display_name(&c.id).to_string(),
                    context: c.context.clone(),
                    server: c.server.clone(),
                    state: state.label(),
                    color: manager.color(&c.id, cx),
                    connected: state.is_connected(),
                    connecting: state == kubyl_kube::ConnectionState::Connecting,
                    production: manager.caps(&c.id).production,
                    members: if c.is_group() {
                        c.members
                            .iter()
                            .map(|m| (m.context.clone(), m.namespace.clone()))
                            .collect()
                    } else {
                        Vec::new()
                    },
                }
            })
            .collect();
        if let Some(cluster) = active.cluster.as_ref() {
            snapshot.cluster = Some((cluster.id.clone(), cluster.name.to_string()));
            let namespaces = manager.namespaces(&cluster.id);
            snapshot.namespaces = namespaces.names;
            snapshot.namespaces_listed = namespaces.listed;
            snapshot.views = crate::views_for(&cluster.id, cx);
            if let Some(discovery) = manager.discovery(&cluster.id) {
                snapshot.kinds = discovery
                    .preferred()
                    .filter(|r| r.is_listable())
                    .map(|r| KindEntry {
                        gvr: r.gvr.clone(),
                        kind: r.gvk.kind.clone(),
                        singular: r.singular.clone(),
                        short_names: kubyl_explorer::catalog::short_names(
                            &r.gvr.group,
                            &r.gvr.resource,
                            &r.short_names,
                        ),
                        categories: r.categories.clone(),
                        namespaced: r.namespaced,
                        icon: kubyl_explorer::catalog::icon_for(&r.gvr.group, &r.gvr.resource),
                    })
                    .collect();
            }
        }
        if self.mode == Mode::References {
            snapshot.references = selection_references(cx);
        }
        snapshot
    }

    /// Registered actions that apply where the palette was opened, with the keys that run them
    /// there.
    fn actions(&self, cx: &App) -> Vec<ActionEntry> {
        let selection = ResourceSelection::global(cx);
        let target = selection.primary().map(|s| s.target.clone());
        let manager = ConnectionManager::try_global(cx);
        let os = cx.platform_info().os;
        let keymap = cx.key_bindings();
        let keymap = keymap.borrow();
        ActionRegistry::global(cx)
            .all()
            .iter()
            .enumerate()
            .filter(|(_, spec)| {
                let Some(context) = spec.context.as_deref() else {
                    return true;
                };
                gpui::KeyBindingContextPredicate::parse(context)
                    .is_ok_and(|p| p.eval(&self.origin.contexts))
            })
            .filter(|(_, spec)| {
                if spec.available.is_none() {
                    return true;
                }
                let Some(target) = &target else {
                    return false;
                };
                if !spec.is_available(target, &selection.caps) {
                    return false;
                }
                // RBAC: hide what the user may not do (unknown = shown, like the hint bar).
                match (
                    kubyl_explorer::actions::access_for(&spec.name, target),
                    &manager,
                ) {
                    (Some(query), Some(manager)) => manager
                        .read(cx)
                        .cached_can_i(&target.cluster, &query)
                        .unwrap_or(true),
                    _ => true,
                }
            })
            .map(|(index, spec)| ActionEntry {
                index,
                depth: spec
                    .context
                    .as_deref()
                    .and_then(|c| gpui::KeyBindingContextPredicate::parse(c).ok())
                    .and_then(|p| p.depth_of(&self.origin.contexts))
                    .unwrap_or(0) as u32,
                name: spec.name.to_string(),
                keys: keys_for(&keymap, &*spec.action(), &self.origin.contexts, os)
                    .or_else(|| spec.keystrokes.as_ref().map(|k| k.to_string())),
            })
            .collect()
    }

    // ----- Live counts -----

    fn schedule_counts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.count_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(COUNT_DEBOUNCE).await;
            this.update(cx, |this, cx| this.sync_counts(cx)).ok();
        }));
    }

    /// Counts the first kinds: borrows a list's store when one exists, else starts a metadata
    /// watch (released when the palette closes).
    fn sync_counts(&mut self, cx: &mut Context<Self>) {
        let wanted: Vec<StoreKey> = self
            .items
            .iter()
            .filter_map(|i| match &i.trailing {
                Trailing::Count(key) => Some(key.clone()),
                _ => None,
            })
            .take(COUNTED)
            .collect();
        let wanted_set: HashSet<&StoreKey> = wanted.iter().collect();
        self.counts.retain(|key, _| wanted_set.contains(key));
        let manager = ConnectionManager::try_global(cx);
        for key in wanted {
            if self.counts.contains_key(&key) {
                continue;
            }
            let connected = manager
                .as_ref()
                .is_some_and(|m| m.read(cx).state(&key.cluster).is_connected());
            if !connected {
                continue;
            }
            let full = StoreKey {
                mode: kubyl_resources::StoreMode::Full,
                ..key.clone()
            };
            let counted =
                match ResourceStores::peek(cx, &full).or_else(|| ResourceStores::peek(cx, &key)) {
                    Some(entity) => Counted::Borrowed(entity),
                    None => Counted::Held(ResourceStores::acquire(cx, key.clone())),
                };
            let subscription = cx.observe(counted.entity(), |_, _, cx| cx.notify());
            self.counts.insert(key, (counted, subscription));
        }
        cx.notify();
    }

    fn count(&self, key: &StoreKey, cx: &App) -> Option<usize> {
        let (counted, _) = self.counts.get(key)?;
        let store = counted.entity().read(cx);
        store.status().is_ready().then(|| store.len())
    }

    // ----- Keys -----

    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.items.is_empty() {
            return;
        }
        let len = self.items.len() as isize;
        self.selected = (self.selected as isize + delta).rem_euclid(len) as usize;
        self.scroll_to_selected();
        cx.notify();
    }

    fn scroll_to_selected(&self) {
        // Rows include one header per group.
        let mut row = 0;
        let mut group = None;
        for (ix, item) in self.items.iter().enumerate() {
            if group != Some(item.group) {
                group = Some(item.group);
                row += 1;
            }
            if ix == self.selected {
                break;
            }
            row += 1;
        }
        self.scroll.scroll_to_item(row);
    }

    fn toggle_all_namespaces(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.options.all_namespaces = !self.options.all_namespaces;
        self.refresh(window, cx);
    }

    fn clear_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_mode(Mode::All, None, window, cx);
    }

    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.close_dialog(cx);
    }

    // ----- Confirm -----

    fn confirm(&mut self, split: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.items.get(self.selected).cloned() else {
            return;
        };
        tracing::debug!(title = %item.title, target = ?item.target, split, "palette confirm");
        if let Target::Mode(mode) = item.target {
            self.set_mode(mode, Some(String::new()), window, cx);
            return;
        }
        if let Some(key) = &item.key {
            Recent::touch(cx, key);
        }
        // Closing the dialog returns focus to where the palette was opened, so actions dispatch
        // there.
        window.close_dialog(cx);
        if let Some(focus) = &self.origin.focus {
            window.focus(focus, cx);
        }
        run(item.target, split, window, cx);
    }
}

/// Runs a confirmed result.
fn run(target: Target, split: bool, window: &mut Window, cx: &mut App) {
    let opens_view = matches!(
        target,
        Target::Kind { .. }
            | Target::View { .. }
            | Target::Xray { .. }
            | Target::Object(_)
            | Target::FavoritesWorkspace(_)
            | Target::Filtered { .. }
            | Target::Favorite(_)
    );
    if split && opens_view {
        match cx.build_action("pane::SplitRight", None) {
            Ok(action) => {
                window.dispatch_action(action, cx);
                // The pane asks the workspace to split through an event, which is handled after
                // actions already queued: open the view one turn later, in the new pane.
                window.defer(cx, move |window, cx| run(target, false, window, cx));
                return;
            }
            Err(err) => tracing::warn!("split: {err}"),
        }
    }
    let open = |window: &mut Window, cx: &mut App, request: ViewRequest| {
        window.dispatch_action(Box::new(OpenView(request)), cx)
    };
    match target {
        Target::Kind {
            cluster,
            gvr,
            namespaced,
            scope,
        } => {
            let namespace = match (&scope, namespaced) {
                (Scope::Named(ns), true) => Some(ns.clone()),
                _ => None,
            };
            // `-A` / `⇥` and `:pods payments` open the list in that namespace, like k9s; other
            // tabs keep theirs.
            let active = ActiveContext::global(cx).clone();
            if namespaced
                && active.cluster.as_ref().map(|c| &c.id) == Some(&cluster)
                && scope != Scope::Active
            {
                ActiveContext::set_from_tab(
                    cx,
                    ActiveContext {
                        namespace: namespace.clone().map(SharedString::from),
                        ..active
                    },
                );
            }
            // A kind's own view when a crate registered one (`:apps` → Argo CD Applications).
            let kind = ViewRegistry::list_view(cx, &gvr);
            open(
                window,
                cx,
                ViewRequest::for_resource(kind, ResourceRef::list(cluster, gvr, namespace)),
            );
        }
        Target::View { cluster, kind } => {
            let namespace = ActiveContext::global(cx)
                .namespace
                .as_ref()
                .map(|n| n.to_string());
            open(
                window,
                cx,
                ViewRequest::for_resource(
                    kind,
                    ResourceRef::list(cluster, Gvr::new("", "", ""), namespace),
                ),
            );
        }
        Target::Xray {
            cluster,
            root,
            namespace,
        } => {
            let (group, resource) = root.api();
            open(
                window,
                cx,
                ViewRequest::for_resource(
                    kubyl_core::ViewKind::Custom("xray".into()),
                    ResourceRef::list(cluster, Gvr::new(group, "", resource), namespace),
                ),
            );
        }
        // `@cluster`, `@cluster/namespace` and `#namespace` scope the active tab.
        Target::Context(id) => scope_active_tab(id, None, window, cx),
        Target::ContextIn { cluster, namespace } => {
            scope_active_tab(cluster, Some(namespace.into_iter().collect()), window, cx)
        }
        Target::Namespace(namespace) => {
            if let Some(cluster) = ActiveContext::global(cx)
                .cluster
                .as_ref()
                .map(|c| c.id.clone())
            {
                scope_active_tab(cluster, Some(namespace.into_iter().collect()), window, cx);
            }
        }
        Target::Action(index) => {
            let action = ActionRegistry::global(cx)
                .all()
                .get(index)
                .map(|spec| spec.action());
            if let Some(action) = action {
                window.dispatch_action(action, cx);
            }
        }
        Target::Favorite(index) => {
            let favorite = Favorites::global(cx).read(cx).items().get(index).cloned();
            if let Some(favorite) = favorite {
                kubyl_explorer::sidebar::open_favorite(&favorite, window, cx);
            }
        }
        Target::AddFavorite { cluster, namespace } => {
            kubyl_explorer::actions::add_favorite(&cluster, &namespace, cx)
        }
        Target::FavoritesWorkspace(gvr) => open(
            window,
            cx,
            ViewRequest::for_resource(
                kubyl_explorer::favorites_view_kind(),
                ResourceRef::list(ClusterId::new(""), gvr, None),
            ),
        ),
        Target::Object(target) => {
            let kind = ViewRegistry::object_view(cx, &target.gvr);
            open(window, cx, ViewRequest::for_resource(kind, target))
        }
        Target::Filtered {
            cluster,
            gvr,
            namespace,
            filter,
        } => kubyl_explorer::list::open_filtered(cluster, gvr, namespace, filter, window, cx),
        Target::Filter(query) => {
            window.dispatch_action(Box::new(kubyl_explorer::list::SetFilter { query }), cx)
        }
        Target::Quit => match cx.build_action("kubyl_app::Quit", None) {
            Ok(action) => window.dispatch_action(action, cx),
            Err(_) => cx.quit(),
        },
        Target::Notice(message) => NotificationCenter::push(cx, Notification::info(message)),
        Target::Mode(_) => {}
    }
}

fn gather_favorites(cx: &App) -> Vec<FavoriteEntry> {
    let manager = ConnectionManager::try_global(cx);
    Favorites::global(cx)
        .read(cx)
        .items()
        .iter()
        .enumerate()
        .map(|(index, fav)| {
            let cluster = favorites::cluster_of(fav, cx);
            let cluster_name = match (&cluster, &manager) {
                (Some(id), Some(m)) => m.read(cx).display_name(id).to_string(),
                _ => fav.context.clone(),
            };
            FavoriteEntry {
                index,
                cluster_id: cluster.clone(),
                namespace: fav.namespace.clone(),
                label: fav.label().to_string(),
                cluster: cluster_name,
                kind: match &fav.view {
                    Some(view) => match view.target.as_ref().map(|t| &t.gvr) {
                        Some(gvr)
                            if view.kind == kubyl_core::ViewKind::Table
                                && !gvr.resource.is_empty() =>
                        {
                            gvr.resource.clone()
                        }
                        _ => view.kind.as_str().to_string(),
                    },
                    None => fav.kind.clone().unwrap_or_else(|| "pods".into()),
                },
                selector: fav.selector.clone(),
                is_view: fav.view.is_some(),
                resolved: cluster.is_some(),
            }
        })
        .collect()
}

/// Every object in the loaded caches of connected clusters, once per object.
fn gather_objects(cx: &App) -> Vec<ObjectEntry> {
    let Some(manager) = ConnectionManager::try_global(cx) else {
        return Vec::new();
    };
    let manager = manager.read(cx);
    let mut seen = HashSet::new();
    let mut objects = Vec::new();
    for store in ResourceStores::all(cx) {
        let store = store.read(cx);
        let key = store.key();
        if !manager.state(&key.cluster).is_connected() {
            continue;
        }
        let cluster_name = manager.display_name(&key.cluster).to_string();
        let kind_name = manager
            .discovery(&key.cluster)
            .and_then(|d| d.by_gvr(&key.gvr).map(|r| r.gvk.kind.clone()));
        let icon = kubyl_explorer::catalog::icon_for(&key.gvr.group, &key.gvr.resource);
        for object in store.objects().values() {
            let Some(name) = object.pointer("/metadata/name").and_then(|n| n.as_str()) else {
                continue;
            };
            let namespace = object
                .pointer("/metadata/namespace")
                .and_then(|n| n.as_str())
                .map(String::from);
            // Metadata-only stores say `PartialObjectMetadata`; discovery knows the kind.
            let kind = kind_name
                .clone()
                .or_else(|| {
                    object
                        .pointer("/kind")
                        .and_then(|k| k.as_str())
                        .map(String::from)
                })
                .unwrap_or_else(|| key.gvr.resource.clone());
            // Events are served twice (`v1` and `events.k8s.io`): one row per event.
            let group = if kind == "Event" {
                String::new()
            } else {
                key.gvr.group.clone()
            };
            let identity = (
                key.cluster.clone(),
                group,
                kind.clone(),
                namespace.clone(),
                name.to_string(),
            );
            if !seen.insert(identity) {
                continue;
            }
            objects.push(ObjectEntry {
                target: ResourceRef::object(
                    key.cluster.clone(),
                    key.gvr.clone(),
                    namespace,
                    name.to_string(),
                ),
                kind,
                cluster_name: cluster_name.clone(),
                icon,
            });
        }
    }
    objects.sort_by(|a, b| a.target.name.cmp(&b.target.name));
    objects
}

/// References of the selected object, resolved against its cluster's discovery.
fn selection_references(cx: &App) -> Vec<(crate::references::Reference, Option<ResolvedRef>)> {
    let selection = ResourceSelection::global(cx);
    let Some(selected) = selection.primary() else {
        return Vec::new();
    };
    // Prefer the live object from its store (the selection may hold an older copy).
    let object = selected
        .store
        .as_ref()
        .and_then(|store| {
            let key = kubyl_resources::object_key(
                selected.target.namespace.as_deref(),
                selected.target.name.as_deref().unwrap_or_default(),
            );
            store.read(cx).get(&key).cloned()
        })
        .or_else(|| selected.object.clone());
    let Some(object) = object else {
        return Vec::new();
    };
    let cluster = selected.target.cluster.clone();
    let discovery = ConnectionManager::try_global(cx).and_then(|m| m.read(cx).discovery(&cluster));
    let mut all = references(&selected.kind, &object);
    // Service → the Routes that point at it, where the cluster serves Routes.
    if selected.kind == "Service"
        && selected.target.gvr.group.is_empty()
        && let Some(routes) = discovery.as_ref().and_then(|d| {
            kubyl_explorer::catalog::find(
                d,
                kubyl_resources::route::GROUP,
                kubyl_resources::route::RESOURCE,
            )
            .cloned()
        })
    {
        let namespace = selected.target.namespace.clone();
        // Alternate backends only count from a Routes list that's already loaded.
        let known: Vec<std::sync::Arc<serde_json::Value>> = [namespace.clone(), None]
            .into_iter()
            .filter_map(|ns| {
                ResourceStores::peek(cx, &StoreKey::new(cluster.clone(), routes.gvr.clone(), ns))
            })
            .flat_map(|store| {
                store
                    .read(cx)
                    .objects()
                    .values()
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .collect();
        all.extend(crate::references::service_routes(
            selected.target.name.as_deref().unwrap_or_default(),
            namespace.as_deref(),
            &routes.gvk,
            known.iter().map(|o| o.as_ref()),
        ));
    }
    all.into_iter()
        .map(|reference| {
            let gvk: &Gvk = match &reference.target {
                RefTarget::Object { gvk, .. } | RefTarget::Filtered { gvk, .. } => gvk,
            };
            let resolved = discovery.as_ref().and_then(|d| {
                let info = d.by_gvk(gvk).or_else(|| {
                    d.preferred()
                        .find(|r| r.gvk.kind == gvk.kind && r.gvk.group == gvk.group)
                })?;
                Some(ResolvedRef {
                    cluster: cluster.clone(),
                    gvr: info.gvr.clone(),
                    namespaced: info.namespaced,
                    icon: kubyl_explorer::catalog::icon_for(&info.gvr.group, &info.gvr.resource),
                })
            });
            (reference, resolved)
        })
        .collect()
}

impl Focusable for CommandPalette {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl CommandPalette {
    fn key_context(&self, cx: &App) -> KeyContext {
        let mut context = KeyContext::new_with_defaults(cx.platform_info().os);
        context.add(CONTEXT);
        if self.mode != Mode::All && self.query.read(cx).value().is_empty() {
            context.add(EMPTY_CONTEXT);
        }
        context
    }

    /// The selected object of the list the palette was opened from (`Deployment`,
    /// `payment-gateway`): the scope token and "Actions for …".
    fn scope(&self, cx: &App) -> Option<(String, String)> {
        self.origin.list_label()?;
        let primary = ResourceSelection::global(cx).primary()?;
        Some((primary.kind.clone(), primary.target.name.clone()?))
    }

    /// The verb of the selected result and whether it can open in a split.
    fn verb(&self) -> (&'static str, bool) {
        match self.items.get(self.selected).map(|i| &i.target) {
            Some(Target::Context(_) | Target::ContextIn { .. } | Target::Namespace(_)) => {
                ("switch", false)
            }
            Some(Target::Action(_)) => ("run", false),
            Some(Target::Filter(_)) => ("filter", false),
            Some(Target::Mode(_)) => ("list", false),
            _ => ("open", true),
        }
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let active = ActiveContext::global(cx);
        let mut scope = match &active.cluster {
            Some(cluster) => cluster.name.to_string(),
            None => "no cluster".into(),
        };
        if matches!(self.mode, Mode::All | Mode::Resources) {
            if self.options.all_namespaces {
                scope.push_str(" · all namespaces");
            } else if let Some(ns) = &active.namespace {
                scope.push_str(&format!(" · {ns}"));
            }
        }
        let token = |icon: Option<IconName>, prefix: Option<char>, label: String| {
            h_flex()
                .flex_none()
                .h(u(26.0))
                .px(u(9.0))
                .gap(u(6.0))
                .rounded(u(sizes::RADIUS))
                .bg(colors.accent_soft)
                .text_color(colors.accent)
                .text_size(u(12.5))
                .whitespace_nowrap()
                .max_w(u(320.0))
                .overflow_hidden()
                .when_some(icon, |this, icon| {
                    this.child(Icon::new(icon).size(13.0).color(colors.accent))
                })
                .when_some(prefix, |this, prefix| {
                    this.child(
                        div()
                            .font_family(fonts::MONO)
                            .font_weight(FontWeight::BOLD)
                            .child(prefix.to_string()),
                    )
                })
                .child(div().min_w_0().truncate().child(label))
        };
        let mut tokens = Vec::new();
        match self.mode {
            Mode::All => {}
            Mode::Objects => tokens.push(token(Some(IconName::Box), None, "Objects".into())),
            Mode::References => tokens.push(token(Some(IconName::Link), None, "References".into())),
            mode => tokens.push(token(None, mode.prefix(), title_case(mode.label()))),
        }
        if matches!(self.mode, Mode::All | Mode::Actions | Mode::References)
            && let Some((kind, name)) = self.scope(cx)
        {
            tokens.push(token(Some(IconName::Box), None, format!("{kind} {name}")));
        }
        h_flex()
            .h(u(54.0))
            .flex_none()
            .px(u(16.0))
            .gap(u(8.0))
            .border_b_1()
            .border_color(colors.border_variant)
            .when(tokens.is_empty(), |this| {
                this.child(
                    Icon::new(IconName::Search)
                        .size(15.0)
                        .color(colors.text_faint),
                )
            })
            .children(tokens)
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.query)
                        .appearance(false)
                        .font_family(fonts::UI)
                        .text_size(u(17.0)),
                ),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(u(12.0))
                    .text_color(colors.text_faint)
                    .child(scope),
            )
    }

    fn render_chips(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let has_list = self.origin.list_label().is_some();
        let tab = |mode: Mode, cx: &mut Context<Self>| {
            let label = if mode == Mode::All {
                "All".to_string()
            } else {
                title_case(mode.label())
            };
            let tab =
                UnderlineTab::new(SharedString::from(format!("mode-{}", mode.label())), label)
                    .selected(self.mode == mode)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let mode = if this.mode == mode { Mode::All } else { mode };
                        this.set_mode(mode, None, window, cx);
                        let focus = this.query_focus(cx);
                        window.focus(&focus, cx);
                    }));
            // The prefix that switches to the mode, as a quiet hint after the label.
            match mode.prefix() {
                Some(prefix) => tab.count(prefix, Tone::Neutral),
                None => tab,
            }
        };
        let mut row = underline_tabs(&colors).child(tab(Mode::All, cx));
        for mode in Mode::PREFIXED
            .into_iter()
            .filter(|m| *m != Mode::Filter || has_list)
        {
            row = row.child(tab(mode, cx));
        }
        row
    }

    fn render_results(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let scope = self.scope(cx);
        let mut rows = Vec::new();
        let mut group = None;
        for (ix, item) in self.items.iter().enumerate() {
            if group != Some(item.group) {
                group = Some(item.group);
                let label = match (&scope, item.group) {
                    (Some((_, name)), items::Group::Actions) => format!("Actions for {name}"),
                    _ => item.group.label().to_string(),
                };
                rows.push(
                    div()
                        .pt(u(10.0))
                        .pb(u(4.0))
                        .px(u(10.0))
                        .text_size(u(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(colors.text_faint)
                        .child(label)
                        .into_any_element(),
                );
            }
            rows.push(self.render_item(ix, item, cx).into_any_element());
        }
        if self.items.is_empty() {
            rows.push(
                div()
                    .px(u(10.0))
                    .py(u(10.0))
                    .text_color(colors.text_faint)
                    .child(self.empty_message(cx))
                    .into_any_element(),
            );
        }
        div()
            .id("palette-results")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .border_r_1()
            .border_color(colors.border_variant)
            .child(v_flex().py(u(4.0)).px(u(8.0)).children(rows))
    }

    fn empty_message(&self, cx: &App) -> String {
        let text = self.text(cx);
        match self.mode {
            Mode::Objects if text.trim().is_empty() => {
                "Type a name. Searches what open lists and the sidebar have loaded.".into()
            }
            Mode::Resources | Mode::Namespaces if ActiveContext::global(cx).cluster.is_none() => {
                "Pick a cluster first (@ switches contexts).".into()
            }
            Mode::References => "The selection refers to nothing Kubyl knows about.".into(),
            _ => "No matches.".into(),
        }
    }

    fn render_item(&self, ix: usize, item: &Item, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let selected = ix == self.selected;
        let hover = colors.hover;
        let on_accent = colors.on_accent;
        let highlight = HighlightStyle {
            color: Some(if selected { on_accent } else { colors.accent }),
            font_weight: Some(FontWeight::SEMIBOLD),
            ..Default::default()
        };
        let title = StyledText::new(item.title.clone()).with_highlights(
            byte_ranges(&item.title, &item.positions)
                .into_iter()
                .map(|range| (range, highlight)),
        );
        let (title_color, meta_color, icon_color) = if selected {
            (on_accent, on_accent.opacity(0.75), on_accent)
        } else if item.current {
            (colors.accent, colors.text_faint, colors.accent)
        } else {
            (colors.text, colors.text_faint, colors.text_faint)
        };
        let trailing = match &item.trailing {
            Trailing::None => None,
            Trailing::Count(key) => Some(
                div()
                    .w(u(34.0))
                    .flex_none()
                    .text_right()
                    .font_family(fonts::MONO)
                    .text_size(u(11.5))
                    .text_color(meta_color)
                    .children(self.count(key, cx).map(|n| n.to_string()))
                    .into_any_element(),
            ),
            Trailing::Keys(keys) => Some(if selected {
                keys_on_accent(keys, &colors).into_any_element()
            } else {
                Kbd::keystroke(keys).into_any_element()
            }),
            Trailing::Text(text) => {
                let prod = text.starts_with("PROD");
                Some(
                    div()
                        .flex_none()
                        .text_size(u(11.5))
                        .text_color(if prod && !selected {
                            colors.prod
                        } else {
                            meta_color
                        })
                        .when(prod, |this| this.font_weight(FontWeight::SEMIBOLD))
                        .child(text.clone())
                        .into_any_element(),
                )
            }
        };
        h_flex()
            .id(("palette-item", ix))
            .h(u(34.0))
            .px(u(10.0))
            .gap(u(10.0))
            .rounded(u(8.0))
            .cursor_pointer()
            .when(selected, |this| this.bg(colors.accent_strong))
            .when(!selected, |this| this.hover(move |s| s.bg(hover)))
            .on_click(
                cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                    this.selected = ix;
                    this.confirm(event.modifiers().secondary(cx), window, cx);
                }),
            )
            .child(Icon::new(item.icon).size(14.0).color(icon_color))
            .when_some(item.color, |this, color| {
                this.child(kubyl_ui::StatusDot::new(color))
            })
            .child(
                div()
                    .flex_none()
                    .max_w(u(320.0))
                    .truncate()
                    .text_color(title_color)
                    .when(selected, |this| this.font_weight(FontWeight::MEDIUM))
                    .child(title),
            )
            .children(item.detail.clone().map(|detail| {
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(u(12.0))
                    .text_color(meta_color)
                    .child(detail)
            }))
            .child(div().flex_1())
            .children(item.aliases.clone().map(|aliases| {
                div()
                    .flex_none()
                    .font_family(fonts::MONO)
                    .text_size(u(11.0))
                    .text_color(meta_color)
                    .child(aliases)
            }))
            .children(trailing)
            .when(
                matches!(item.target, Target::Context(_) | Target::ContextIn { .. }),
                |this| {
                    let dot = match item.status {
                        Some(ContextStatus::Connected) => {
                            Some(kubyl_ui::StatusDot::new(colors.green).into_any_element())
                        }
                        Some(ContextStatus::Connecting) => Some(
                            kubyl_ui::StatusDot::new(colors.text_dim)
                                .pulsing(("palette-connecting", ix))
                                .into_any_element(),
                        ),
                        None => None,
                    };
                    this.child(
                        h_flex()
                            .flex_none()
                            .w(u(12.0))
                            .justify_center()
                            .children(dot),
                    )
                },
            )
    }

    /// The right pane: what the selected result is and does, with its buttons.
    fn render_preview(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let pane = v_flex()
            .w(u(PREVIEW_WIDTH))
            .flex_none()
            .h_full()
            .p(u(16.0))
            .gap(u(12.0))
            .bg(colors.panel);
        let Some(item) = self.items.get(self.selected) else {
            return pane.child(
                div()
                    .text_size(u(12.5))
                    .text_color(colors.text_faint)
                    .child("Nothing selected."),
            );
        };
        let scope = self.scope(cx);
        let subtitle = match (&item.target, &item.detail) {
            (Target::Action(_), _) => scope
                .as_ref()
                .map(|(kind, name)| format!("{} {name}", kind.to_lowercase())),
            (_, Some(detail)) => Some(detail.clone()),
            _ => None,
        }
        .unwrap_or_else(|| item.group.label().to_string());
        // An object says what it is (status, age) instead of what Enter does.
        let facts = match &item.target {
            Target::Object(target) => Some(object_facts(target, item.kind.as_deref(), cx)),
            _ => None,
        };
        let description = facts
            .is_none()
            .then(|| describe(&item.target, scope.is_some()));

        let mut rows: Vec<(&'static str, AnyElement)> = Vec::new();
        let value = |id: &'static str, text: String| kv_text(id, text);
        let mono = |id: &'static str, text: String| kv_mono(id, text);
        let type_label = item
            .kind
            .clone()
            .unwrap_or_else(|| item.group.label().to_string());
        rows.push(("Type", value("pv-type", type_label)));
        if let Target::Kind {
            namespaced, scope, ..
        } = &item.target
        {
            let shown = match (namespaced, scope) {
                (false, _) => "cluster-wide".to_string(),
                (true, Scope::All) => "all namespaces".to_string(),
                (true, Scope::Named(ns)) => ns.clone(),
                (true, Scope::Active) => {
                    if self.options.all_namespaces {
                        "all namespaces".to_string()
                    } else {
                        ActiveContext::global(cx)
                            .namespace
                            .as_ref()
                            .map(|ns| ns.to_string())
                            .unwrap_or_else(|| "all namespaces".into())
                    }
                }
            };
            rows.push(("Scope", value("pv-scope", shown)));
        }
        if let Some(aliases) = &item.aliases {
            rows.push(("Short names", mono("pv-aliases", aliases.clone())));
        }
        match &item.trailing {
            Trailing::Count(key) => {
                if let Some(n) = self.count(key, cx) {
                    rows.push(("Objects", mono("pv-objects", n.to_string())));
                }
            }
            Trailing::Keys(keys) => {
                rows.push(("Shortcut", Kbd::keystroke(keys).into_any_element()));
            }
            Trailing::Text(text) => rows.push(("State", value("pv-state", text.clone()))),
            Trailing::None => {}
        }
        if let Target::Object(target) = &item.target
            && let Some(ns) = &target.namespace
        {
            rows.push(("Namespace", mono("pv-namespace", ns.clone())));
        }
        if let Some(Some((status, age))) = facts {
            if let Some(status) = status {
                rows.push(("Status", value("pv-status", status)));
            }
            rows.push(("Age", value("pv-age", age)));
        }
        let card = rows
            .into_iter()
            .fold(KvList::new().label_width(88.0), |list, (key, value)| {
                list.row(key, value)
            });

        let (verb, split) = self.verb();
        let buttons = h_flex()
            .mt_auto()
            .gap(u(8.0))
            .justify_end()
            .when(split, |this| {
                this.child(
                    Button::new("preview-split")
                        .label("Open in split")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.confirm(true, window, cx)),
                        ),
                )
            })
            .child(
                Button::new("preview-run")
                    .primary()
                    .label(title_case(verb))
                    .kbd("enter")
                    .on_click(cx.listener(|this, _, window, cx| this.confirm(false, window, cx))),
            );

        pane.child(
            h_flex()
                .gap(u(10.0))
                .child(
                    h_flex()
                        .flex_none()
                        .size(u(34.0))
                        .justify_center()
                        .rounded(u(sizes::RADIUS_CARD))
                        .bg(colors.accent_soft)
                        .child(Icon::new(item.icon).size(17.0).color(colors.accent)),
                )
                .child(
                    v_flex()
                        .min_w_0()
                        .child(
                            div()
                                .truncate()
                                .text_size(u(15.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(item.title.clone()),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(u(12.0))
                                .text_color(colors.text_faint)
                                .child(subtitle),
                        ),
                ),
        )
        .when_some(description, |this, description| {
            this.child(
                div()
                    .text_size(u(12.5))
                    .text_color(colors.text_muted)
                    .child(description),
            )
        })
        .child(card)
        .child(buttons)
    }

    fn render_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let hint = |keys: &str, label: &'static str| {
            h_flex()
                .gap(u(5.0))
                .child(Kbd::keystroke(keys))
                .when(!label.is_empty(), |this| this.child(label))
        };
        let (open, split) = self.verb();
        let empty_prefixed = self.mode != Mode::All && self.text(cx).is_empty();
        h_flex()
            .h(u(36.0))
            .flex_none()
            .gap(u(16.0))
            .px(u(14.0))
            .border_t_1()
            .border_color(colors.border_variant)
            .text_size(u(11.5))
            .text_color(colors.text_faint)
            .child(hint("enter", open))
            .when(split, |this| {
                this.child(hint("secondary-enter", "open in split"))
            })
            .when(matches!(self.mode, Mode::All | Mode::Resources), |this| {
                this.child(hint(
                    "tab",
                    if self.options.all_namespaces {
                        "active namespace"
                    } else {
                        "all namespaces"
                    },
                ))
            })
            .when(empty_prefixed, |this| {
                this.child(hint("backspace", "remove mode"))
            })
            .child(div().flex_1())
            .child(hint("escape", ""))
    }
}

/// Width of the preview pane (`.pbody` grid column).
const PREVIEW_WIDTH: f32 = 330.0;
/// Height of the results and preview (`.pbody`).
const BODY_HEIGHT: f32 = 470.0;

/// `resources` → `Resources`.
fn title_case(label: &str) -> String {
    let mut chars = label.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// A key badge on the accent fill of the selected row and the primary button.
fn keys_on_accent(keys: &str, colors: &kubyl_ui::Colors) -> impl IntoElement {
    div()
        .flex_none()
        .px(u(5.0))
        .rounded(u(4.0))
        .bg(colors.on_accent.opacity(0.18))
        .font_family(fonts::MONO)
        .text_size(u(11.0))
        .line_height(u(15.0))
        .text_color(colors.on_accent)
        .child(kubyl_ui::format_keystroke(keys))
}

/// A loaded object's status (`Running`, `Ready`, `2/3 ready`, `Bound`) and age, from its
/// store: status only from a whole-object store, age also from a metadata one (the palette's
/// own counts); `None` when no loaded store holds it.
fn object_facts(
    target: &ResourceRef,
    kind: Option<&str>,
    cx: &App,
) -> Option<(Option<String>, String)> {
    let key = kubyl_resources::object_key(
        target.namespace.as_deref(),
        target.name.as_deref().unwrap_or_default(),
    );
    let mut metadata = None;
    let mut whole = None;
    for store in ResourceStores::all(cx) {
        let store = store.read(cx);
        let store_key = store.key();
        if store_key.cluster != target.cluster || store_key.gvr != target.gvr {
            continue;
        }
        let Some(object) = store.get(&key) else {
            continue;
        };
        if store_key.mode == kubyl_resources::StoreMode::Full {
            whole = Some(object.clone());
            break;
        }
        metadata.get_or_insert_with(|| object.clone());
    }
    let now = jiff::Timestamp::now();
    if let Some(object) = whole {
        let status = kubyl_palette_core::facts::object_status(
            target.gvr.group.as_str(),
            kind.unwrap_or_default(),
            &object,
        );
        return Some((status, kubyl_resources::format::object_age(&object, now)));
    }
    // Metadata only: no spec or status to read a state from (never a made-up `0/0`).
    let object = metadata?;
    Some((None, kubyl_resources::format::object_age(&object, now)))
}

/// One sentence on what confirming `target` does (the preview pane).
fn describe(target: &Target, has_selection: bool) -> String {
    match target {
        Target::View { .. } => "Opens this view of the cluster.".into(),
        Target::Kind {
            namespaced, scope, ..
        } => match (namespaced, scope) {
            (false, _) => "Opens the list. The kind is cluster-scoped.".into(),
            (true, Scope::All) => "Opens the list across all namespaces.".into(),
            (true, Scope::Named(ns)) => format!("Opens the list in namespace {ns}."),
            (true, Scope::Active) => {
                "Opens the list in the active namespace. Tab switches to all namespaces.".into()
            }
        },
        Target::Context(_) => "Switches to this cluster and connects to it.".into(),
        Target::ContextIn {
            namespace: Some(ns),
            ..
        } => format!("Switches to this cluster and opens namespace {ns}."),
        Target::ContextIn { .. } => "Switches to this cluster and connects to it.".into(),
        Target::Namespace(Some(ns)) => format!("Makes {ns} the active namespace."),
        Target::Namespace(None) => "Shows every namespace.".into(),
        Target::Action(_) if has_selection => "Runs this action on the selection.".into(),
        Target::Action(_) => "Runs this action where the palette was opened.".into(),
        Target::Favorite(_) => "Opens this favorite.".into(),
        Target::AddFavorite { namespace, .. } => {
            format!("Pins namespace {namespace} to the favorites.")
        }
        Target::FavoritesWorkspace(_) => "Opens every favorite of this kind in one table.".into(),
        Target::Object(_) => "Opens the details of this object.".into(),
        Target::Filtered { filter, .. } => format!("Opens the list filtered by {filter}."),
        Target::Filter(_) => "Filters the focused list.".into(),
        Target::Mode(mode) => format!("Lists {}.", mode.label()),
        Target::Quit => "Quits Kubyl.".into(),
        Target::Xray { .. } => "Opens the XRay tree: the object and what it owns.".into(),
        Target::Notice(message) => message.clone(),
    }
}

impl Render for CommandPalette {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        v_flex()
            .key_context(self.key_context(cx))
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.move_selection(1, cx)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.move_selection(-1, cx)))
            .on_action(cx.listener(|this, _: &ToggleAllNamespaces, window, cx| {
                this.toggle_all_namespaces(window, cx)
            }))
            .on_action(cx.listener(|this, _: &ClearMode, window, cx| this.clear_mode(window, cx)))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.dismiss(window, cx)))
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.confirm(false, window, cx)))
            .on_action(
                cx.listener(|this, _: &ConfirmInSplit, window, cx| this.confirm(true, window, cx)),
            )
            .text_color(colors.text)
            .text_size(u(13.0))
            .child(self.render_header(cx))
            .child(self.render_chips(cx))
            .child(
                h_flex()
                    .h(u(BODY_HEIGHT))
                    .flex_shrink(1.0)
                    .min_h_0()
                    .items_start()
                    .child(self.render_results(cx))
                    .child(self.render_preview(cx)),
            )
            .child(self.render_footer(cx))
    }
}

/// Scopes the active tab (the workspace handles [`ScopeActiveTab`]).
fn scope_active_tab(
    cluster: kubyl_core::ClusterId,
    namespaces: Option<Vec<String>>,
    window: &mut Window,
    cx: &mut App,
) {
    window.dispatch_action(
        Box::new(kubyl_core::actions::ScopeActiveTab {
            cluster,
            namespaces,
        }),
        cx,
    );
}
