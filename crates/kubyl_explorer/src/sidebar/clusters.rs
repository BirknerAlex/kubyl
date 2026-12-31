//! The Clusters section: the active cluster's navigation, with the kinds it serves grouped like
//! the mockup (Insights, Workloads, Network…, Custom Resources by API group). The cluster is
//! picked in the scope card above the sidebar or the cluster picker (`SwitchCluster`).
//!
//! Clusters active in an earlier session connect on start. Kinds the user may not `list` are
//! hidden, and so are empty groups. Counts come from metadata-only watches of the kinds in
//! expanded groups.

use std::collections::{HashMap, HashSet};

use gpui::{
    AnyWindowHandle, App, AppContext as _, Context, Entity, FocusHandle, Focusable, IntoElement,
    KeyBinding, Render, SharedString, Subscription, Task, WeakEntity, Window, actions, div,
    prelude::*,
};
use gpui_component::input::{Input, InputEvent, InputState};
use kubyl_core::actions::OpenView;
use kubyl_core::{ActiveContext, ClusterId, Gvr, ResourceRef, ViewKind, ViewRegistry, ViewRequest};
use kubyl_kube::access::AccessQuery;
use kubyl_kube::{ConnectionEvent, ConnectionManager, ConnectionState};
use kubyl_resources::{ResourceStores, StoreHandle, StoreKey};
use kubyl_settings::{Settings, State};
use kubyl_ui::{ActiveColors, Colors, Icon, IconName, TreeRow, problem_badge, u, v_flex};

use crate::catalog::{self, CUSTOM, RowBadge, TreeKind, ViewEntry, ViewRow};
use crate::rbac::{RBAC_RETRY, RbacRequests};
use crate::settings::{ExplorerSettings, TreeState};

actions!(
    explorer_tree,
    [
        SelectNext,
        SelectPrevious,
        Expand,
        Collapse,
        Activate,
        ClearFilter
    ]
);

const CONTEXT: &str = "ExplorerTree";

pub(crate) fn bind_keys(cx: &mut App) {
    let tree = Some(CONTEXT);
    cx.bind_keys([
        KeyBinding::new("down", SelectNext, tree),
        KeyBinding::new("j", SelectNext, tree),
        KeyBinding::new("up", SelectPrevious, tree),
        KeyBinding::new("k", SelectPrevious, tree),
        KeyBinding::new("right", Expand, tree),
        KeyBinding::new("l", Expand, tree),
        KeyBinding::new("left", Collapse, tree),
        KeyBinding::new("h", Collapse, tree),
        KeyBinding::new("enter", Activate, tree),
        KeyBinding::new("space", Activate, tree),
        KeyBinding::new("escape", ClearFilter, Some("ExplorerFilter")),
        KeyBinding::new("down", SelectNext, Some("ExplorerFilter")),
    ]);
}

/// A row of the cluster tree.
#[derive(Clone, Debug)]
enum Item {
    /// A plain section title in the navigation (`Cluster`).
    Heading(SharedString),
    Status {
        cluster: ClusterId,
        text: SharedString,
        sign_in: bool,
        depth: usize,
    },
    Group {
        cluster: ClusterId,
        /// `workloads`, `custom`, `custom:cert-manager.io`, `administration/argocd`.
        id: String,
        label: SharedString,
        depth: usize,
        expanded: bool,
        /// Extra text on the row (a contributed group's version…).
        badge: Option<SharedString>,
    },
    Kind {
        cluster: ClusterId,
        kind: TreeKind,
        depth: usize,
    },
    View {
        cluster: ClusterId,
        entry: ViewEntry,
        depth: usize,
        /// A view row of a contributed group (Flux's Sources): not scoped to the namespace.
        contributed: bool,
    },
    /// A row another crate added (`catalog::register_view_row`).
    Row {
        cluster: ClusterId,
        row: ViewRow,
        depth: usize,
    },
}

impl Item {
    fn id(&self) -> String {
        match self {
            Item::Heading(label) => format!("heading|{label}"),
            Item::Status { cluster, .. } => format!("status|{cluster}"),
            Item::Group { cluster, id, .. } => format!("group|{cluster}|{id}"),
            Item::Kind { cluster, kind, .. } => match kind.via {
                // The same kind is listed under Custom Resources too.
                Some(via) => format!("kind|{cluster}|{via}|{}", kind.gvr),
                None => format!("kind|{cluster}|{}", kind.gvr),
            },
            Item::View { cluster, entry, .. } => format!("view|{cluster}|{}", entry.id),
            Item::Row { cluster, row, .. } => format!("row|{cluster}|{}", row.id),
        }
    }
}

/// Open sections per window, so the Explorer header's search button reaches them.
#[derive(Default)]
pub(crate) struct Sections(pub Vec<(AnyWindowHandle, WeakEntity<ClustersSection>)>);

impl gpui::Global for Sections {}

/// Per whole-object store and namespace: the store generation and whether objects fail.
type ProblemCache = HashMap<(StoreKey, Option<String>), (u64, usize)>;

pub struct ClustersSection {
    state: TreeState,
    selected: Option<String>,
    filter: Option<Entity<InputState>>,
    counts: HashMap<StoreKey, StoreHandle>,
    /// How many of a kind's loaded objects are failing, per whole-object store and
    /// namespace, cached by the store's generation.
    problems: std::cell::RefCell<ProblemCache>,
    rbac_requested: RbacRequests,
    /// Expanded roots already connected at startup (a later manual disconnect sticks).
    started: HashSet<ClusterId>,
    focus: FocusHandle,
    /// The cluster and namespace the counts use: the title bar's, except that a tab of one
    /// object (its YAML, its logs) doesn't move it to the object's namespace.
    scope: Option<(ClusterId, Option<String>)>,
    /// The badges of the kind rows by count store, read outside of render (see
    /// [`Self::refresh_badges`]).
    badges: HashMap<StoreKey, Badge>,
    /// The kind rows of the last render, whose badges [`Self::refresh_badges`] keeps current.
    badge_rows: Vec<(ClusterId, TreeKind)>,
    _count_observers: Vec<Subscription>,
    _badge_poll: Task<()>,
    _subscriptions: Vec<Subscription>,
}

/// A kind row's badges: the number of objects (once loaded) and how many of them fail.
#[derive(Clone, Debug, PartialEq)]
struct Badge {
    count: Option<String>,
    failing: usize,
}

/// Whether the active tab shows one object (its YAML, its logs, its details): such a tab
/// doesn't re-scope the sidebar's counts to the object's namespace.
fn shows_one_object(request: Option<&ViewRequest>) -> bool {
    request
        .and_then(|r| r.target.as_ref())
        .is_some_and(|t| t.name.is_some())
}

impl ClustersSection {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut subscriptions = vec![
            cx.observe_global::<ActiveContext>(|this, cx| {
                // The counts follow the active tab's scope, unless that tab shows one object
                // (its namespace isn't the one the user works in).
                if !ActiveContext::follows_tab(cx)
                    || !shows_one_object(kubyl_core::ActiveView::get(cx))
                {
                    this.adopt_scope(cx);
                }
                this.sync_active_cluster(cx);
                this.schedule_count_sync(cx);
                cx.notify();
            }),
            // The tree's settings, and those of the crates that add rows (Netflow,
            // Prometheus): the sidebar is a cached view, nothing else repaints it.
            cx.observe_global::<Settings>(|this, cx| {
                this.schedule_count_sync(cx);
                cx.notify();
            }),
            cx.observe_global::<kubyl_core::ActiveView>(|this, cx| {
                this.follow_active_view(cx);
                if !shows_one_object(kubyl_core::ActiveView::get(cx)) && this.adopt_scope(cx) {
                    this.schedule_count_sync(cx);
                }
                cx.notify();
            }),
            // Groups other crates contribute (their badges change).
            cx.observe_global::<catalog::TreeGroups>(|this, cx| {
                this.schedule_count_sync(cx);
                cx.notify();
            }),
            // Rows other crates add.
            cx.observe_global::<catalog::ViewRows>(|_, cx| cx.notify()),
        ];
        if let Some(manager) = ConnectionManager::try_global(cx) {
            subscriptions.push(
                cx.subscribe(&manager, |this, _, event: &ConnectionEvent, cx| {
                    // A reconnect starts with an empty access cache: ask again.
                    if let ConnectionEvent::StateChanged(id) = event {
                        this.rbac_requested.reset(id);
                    }
                    if matches!(
                        event,
                        ConnectionEvent::ContextsChanged | ConnectionEvent::Rekeyed { .. }
                    ) {
                        this.migrate_ids(cx);
                        this.connect_expanded(cx);
                    }
                    if matches!(
                        event,
                        ConnectionEvent::DiscoveryChanged(_)
                            | ConnectionEvent::StateChanged(_)
                            | ConnectionEvent::ContextsChanged
                            | ConnectionEvent::NamespacesChanged(_)
                    ) {
                        this.schedule_count_sync(cx);
                        cx.notify();
                    }
                }),
            );
        }
        let state = State::get::<TreeState>(cx);
        let handle = window.window_handle();
        let weak = cx.weak_entity();
        cx.default_global::<Sections>().0.push((handle, weak));
        let mut this = Self {
            state,
            selected: None,
            filter: None,
            counts: HashMap::new(),
            problems: Default::default(),
            rbac_requested: RbacRequests::default(),
            started: HashSet::new(),
            focus: cx.focus_handle(),
            scope: Self::shown_scope(cx),
            badges: HashMap::new(),
            badge_rows: Vec::new(),
            _count_observers: Vec::new(),
            // The failing counts come from the views' stores, which the sidebar doesn't observe.
            _badge_poll: cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(1))
                        .await;
                    let alive = this.update(cx, Self::refresh_badges);
                    if alive.is_err() {
                        break;
                    }
                }
            }),
            _subscriptions: subscriptions,
        };
        // Expanded roots connect on start (now, or once the kubeconfigs are loaded).
        this.migrate_ids(cx);
        this.connect_expanded(cx);
        this.schedule_count_sync(cx);
        this
    }

    /// Keeps expanded roots and groups under the current cluster ids (contexts were grouped,
    /// an entry was re-keyed).
    fn migrate_ids(&mut self, cx: &mut Context<Self>) {
        let Some(manager) = ConnectionManager::try_global(cx) else {
            return;
        };
        let manager = manager.read(cx);
        if manager.is_loading() {
            return;
        }
        let resolve = |id: &str| manager.resolve(&ClusterId::new(id)).to_string();
        let roots: std::collections::BTreeSet<String> =
            self.state.roots.iter().map(|r| resolve(r)).collect();
        let groups: std::collections::BTreeSet<String> = self
            .state
            .groups
            .iter()
            .map(|key| match key.rsplit_once('|') {
                Some((cluster, group)) => format!("{}|{group}", resolve(cluster)),
                None => key.clone(),
            })
            .collect();
        if roots != self.state.roots || groups != self.state.groups {
            self.state.roots = roots;
            self.state.groups = groups;
            self.save(cx);
        }
    }

    /// Connects expanded roots that weren't connected yet this session.
    fn connect_expanded(&mut self, cx: &mut Context<Self>) {
        let Some(manager) = ConnectionManager::try_global(cx) else {
            return;
        };
        let ids: Vec<ClusterId> = manager
            .read(cx)
            .contexts()
            .filter(|c| self.state.roots.contains(c.id.as_str()) && !self.started.contains(&c.id))
            .map(|c| c.id.clone())
            .collect();
        if ids.is_empty() {
            return;
        }
        self.started.extend(ids.iter().cloned());
        manager.update(cx, |m, cx| {
            for id in &ids {
                // The active cluster connects on its own. If that already failed (or its sign-in
                // was cancelled), trying again right away would only ask a second time.
                if matches!(m.state(id), kubyl_kube::ConnectionState::Disconnected) {
                    m.ensure_connected(id, cx);
                }
            }
        });
    }

    fn save(&self, cx: &mut App) {
        State::set(cx, &self.state);
    }

    fn is_expanded_root(&self, id: &ClusterId) -> bool {
        self.state.roots.contains(id.as_str())
    }

    fn group_key(cluster: &ClusterId, id: &str) -> String {
        format!("{cluster}|{id}")
    }

    fn is_expanded_group(&self, cluster: &ClusterId, id: &str) -> bool {
        self.state.groups.contains(&Self::group_key(cluster, id))
    }

    fn filter_query(&self, cx: &App) -> Option<String> {
        let text = self.filter.as_ref()?.read(cx).value().trim().to_lowercase();
        (!text.is_empty()).then_some(text)
    }

    /// The namespace kinds of `cluster` are counted and checked in.
    fn scope_namespace(&self, cluster: &ClusterId, cx: &App) -> Option<String> {
        if let Some((scoped, namespace)) = &self.scope
            && scoped == cluster
        {
            return namespace.clone();
        }
        let active = ActiveContext::global(cx);
        if active.cluster.as_ref().map(|c| &c.id) == Some(cluster) {
            return active.namespace.as_ref().map(|n| n.to_string());
        }
        None
    }

    /// The title bar's cluster and namespace.
    fn shown_scope(cx: &App) -> Option<(ClusterId, Option<String>)> {
        let active = ActiveContext::global(cx);
        let cluster = active.cluster.as_ref()?.id.clone();
        Some((cluster, active.namespace.as_ref().map(|n| n.to_string())))
    }

    /// Takes the title bar's scope for the counts; whether it changed.
    fn adopt_scope(&mut self, cx: &App) -> bool {
        let scope = Self::shown_scope(cx);
        if self.scope == scope {
            return false;
        }
        self.scope = scope;
        true
    }

    /// The namespace `kind` is counted and checked in. Kinds of a contributed group (Argo CD
    /// Applications) live with their controller, not in the namespace the user works in, so
    /// they are counted across all namespaces, like their list view.
    fn kind_namespace(&self, cluster: &ClusterId, kind: &TreeKind, cx: &App) -> Option<String> {
        scoped_namespace(kind, self.scope_namespace(cluster, cx))
    }

    /// Whether the user may list `kind` (unknown counts as yes; asks the server once).
    fn allowed(&mut self, cluster: &ClusterId, kind: &TreeKind, cx: &mut Context<Self>) -> bool {
        let namespace = self.kind_namespace(cluster, kind, cx);
        let query = AccessQuery::new("list", &kind.gvr, namespace.as_deref());
        let Some(manager) = ConnectionManager::try_global(cx) else {
            return true;
        };
        match manager.read(cx).cached_can_i(cluster, &query) {
            Some(allowed) => allowed,
            None => {
                if self.rbac_requested.first(cluster, &query) {
                    let task = manager.update(cx, |m, cx| m.can_i(cluster, query.clone(), cx));
                    let cluster = cluster.clone();
                    cx.spawn(async move |this, cx| {
                        let answered = task.await.is_some();
                        if !answered {
                            // The check failed or the cluster was down: retry after a pause.
                            cx.background_executor().timer(RBAC_RETRY).await;
                        }
                        this.update(cx, |this, cx| {
                            if answered {
                                cx.notify();
                            } else {
                                // The next render asks again.
                                this.rbac_requested.forget(&cluster, &query);
                                cx.notify();
                            }
                        })
                        .ok();
                    })
                    .detach();
                }
                true
            }
        }
    }

    /// The cluster the navigation shows: the active one.
    fn nav_cluster(cx: &App) -> Option<ClusterId> {
        ActiveContext::global(cx)
            .cluster
            .as_ref()
            .map(|badge| badge.id.clone())
            .or_else(|| {
                ConnectionManager::try_global(cx)?
                    .read(cx)
                    .active()
                    .cloned()
            })
    }

    /// The flattened, visible tree (what keyboard navigation walks): the active cluster's
    /// resource tree, flat at the top level: Insights (Overview, Events…), then the groups as
    /// section titles (mockup 01).
    fn items(&mut self, cx: &mut Context<Self>) -> Vec<Item> {
        if ConnectionManager::try_global(cx).is_none() {
            return Vec::new();
        }
        let Some(cluster) = Self::nav_cluster(cx) else {
            return Vec::new();
        };
        // The first time a cluster shows, Workloads is open.
        let prefix = format!("{cluster}|");
        if !self.state.groups.iter().any(|g| g.starts_with(&prefix)) {
            self.state
                .groups
                .insert(Self::group_key(&cluster, "workloads"));
        }
        let settings = Settings::get::<ExplorerSettings>(cx).clone();
        let query = self.filter_query(cx);
        let mut items = Vec::new();
        self.push_tree(&mut items, &cluster, &settings, &query, cx);
        if items
            .first()
            .is_some_and(|item| !matches!(item, Item::Group { .. } | Item::Status { .. }))
        {
            items.insert(0, Item::Heading("Insights".into()));
        }
        items
    }

    /// Appends `cluster`'s resource tree to `items`; its top-level rows have depth 0.
    fn push_tree(
        &mut self,
        items: &mut Vec<Item>,
        cluster: &ClusterId,
        settings: &ExplorerSettings,
        query: &Option<String>,
        cx: &mut Context<Self>,
    ) {
        let d = |n: usize| n - 1;
        let Some(manager) = ConnectionManager::try_global(cx) else {
            return;
        };
        let (state, discovery, caps) = {
            let m = manager.read(cx);
            (m.state(cluster), m.discovery(cluster), m.caps(cluster))
        };
        let discovery = match (&state, discovery) {
            (ConnectionState::Connected { .. }, Some(discovery)) => discovery,
            (ConnectionState::Connected { .. }, None) => {
                items.push(Item::Status {
                    cluster: cluster.clone(),
                    text: "Discovering API…".into(),
                    sign_in: false,
                    depth: d(1),
                });
                return;
            }
            (state, _) => {
                let sign_in = matches!(state, ConnectionState::AuthRequired { sign_in: true, .. });
                let text = match state {
                    ConnectionState::Disconnected => "Not connected · click to connect".to_string(),
                    ConnectionState::Connecting => "Connecting…".to_string(),
                    ConnectionState::AuthRequired {
                        sign_in: true,
                        rejected: false,
                        ..
                    } => "Sign-in required · click to sign in".into(),
                    // The server rejected the token Kubyl has: say so, a sign-in may not help.
                    ConnectionState::AuthRequired {
                        sign_in: true,
                        message,
                        ..
                    } => format!("{message} · click to sign in"),
                    other => format!("{} · {}", other.label(), other.error().unwrap_or_default()),
                };
                items.push(Item::Status {
                    cluster: cluster.clone(),
                    text: text.into(),
                    sign_in,
                    depth: d(1),
                });
                return;
            }
        };
        let view_rows = catalog::view_rows(cx);
        let row_order: Vec<(&'static str, &'static str)> =
            view_rows.iter().map(|r| (r.id, r.after)).collect();
        let matches = |label: &str| {
            query
                .as_ref()
                .is_none_or(|q| label.to_lowercase().contains(q))
        };
        for group_id in
            catalog::ordered_groups_with(&settings.group_order, &settings.hidden_groups, &row_order)
        {
            if let Some(row) = view_rows.iter().find(|r| r.id == group_id) {
                let visible = row.visible.as_ref().is_none_or(|v| v(cluster, cx));
                if visible && matches(row.label) {
                    items.push(Item::Row {
                        cluster: cluster.clone(),
                        row: row.clone(),
                        depth: d(1),
                    });
                }
                continue;
            }
            if group_id == CUSTOM {
                let groups = catalog::custom_groups(&discovery);
                let mut children = Vec::new();
                for (api_group, kinds) in groups {
                    let id = format!("custom:{api_group}");
                    let visible: Vec<TreeKind> = kinds
                        .into_iter()
                        .filter(|k| matches(&k.label) || matches(&api_group))
                        .filter(|k| self.allowed(cluster, k, cx))
                        .collect();
                    if visible.is_empty() {
                        continue;
                    }
                    let expanded = self.is_expanded_group(cluster, &id) || query.is_some();
                    children.push(Item::Group {
                        cluster: cluster.clone(),
                        id: id.clone(),
                        label: api_group.into(),
                        depth: d(2),
                        expanded,
                        badge: None,
                    });
                    if expanded {
                        children.extend(visible.into_iter().map(|kind| Item::Kind {
                            cluster: cluster.clone(),
                            kind,
                            depth: d(3),
                        }));
                    }
                }
                if !children.is_empty() {
                    let expanded = self.is_expanded_group(cluster, CUSTOM) || query.is_some();
                    items.push(Item::Group {
                        cluster: cluster.clone(),
                        id: CUSTOM.into(),
                        label: "Custom Resources".into(),
                        depth: d(1),
                        expanded,
                        badge: None,
                    });
                    if expanded {
                        items.extend(children);
                    }
                }
                continue;
            }
            let Some(def) = catalog::group(group_id) else {
                continue;
            };
            let kinds: Vec<TreeKind> = catalog::group_kinds(def, &discovery)
                .into_iter()
                .filter(|k| matches(&k.label))
                .filter(|k| self.allowed(cluster, k, cx))
                .collect();
            let views: Vec<ViewEntry> = (def.views)()
                .into_iter()
                .filter(|v| !v.needs_olm || caps.olm)
                .filter(|v| matches(v.label))
                .collect();
            // Groups other crates add here (Argo CD under Administration), shown while the
            // cluster serves their kinds.
            let mut contributed = Vec::new();
            for group in catalog::contributed_groups(def.id, cx) {
                let visible: Vec<TreeKind> = catalog::contributed_kinds(&group, &discovery)
                    .into_iter()
                    .filter(|k| matches(&k.label) || matches(group.label))
                    .filter(|k| self.allowed(cluster, k, cx))
                    .collect();
                // View rows of the group (Flux's Overview, Sources…).
                let (views_before, views_after) = {
                    let (before, after) = catalog::group_views(group.id, cluster, cx);
                    let keep = |views: Vec<ViewEntry>| -> Vec<ViewEntry> {
                        views
                            .into_iter()
                            .filter(|v| matches(v.label) || matches(group.label))
                            .collect()
                    };
                    (keep(before), keep(after))
                };
                if visible.is_empty() && views_before.is_empty() && views_after.is_empty() {
                    continue;
                }
                let id = format!("{}/{}", def.id, group.id);
                let expanded = self.is_expanded_group(cluster, &id) || query.is_some();
                let badge = group.badge.as_ref().and_then(|badge| badge(cluster, cx));
                contributed.push(Item::Group {
                    cluster: cluster.clone(),
                    id,
                    label: group.label.into(),
                    depth: d(2),
                    expanded,
                    badge,
                });
                if expanded {
                    let view_item = |entry: ViewEntry| Item::View {
                        cluster: cluster.clone(),
                        entry,
                        depth: d(3),
                        contributed: true,
                    };
                    contributed.extend(views_before.into_iter().map(&view_item));
                    contributed.extend(visible.into_iter().map(|kind| Item::Kind {
                        cluster: cluster.clone(),
                        kind,
                        depth: d(3),
                    }));
                    contributed.extend(views_after.into_iter().map(&view_item));
                }
            }
            if kinds.is_empty() && views.is_empty() && contributed.is_empty() {
                continue;
            }
            if !def.collapsible {
                items.extend(views.into_iter().map(|entry| Item::View {
                    cluster: cluster.clone(),
                    entry,
                    depth: d(1),
                    contributed: false,
                }));
                items.extend(kinds.into_iter().map(|kind| Item::Kind {
                    cluster: cluster.clone(),
                    kind,
                    depth: d(1),
                }));
                continue;
            }
            let expanded = self.is_expanded_group(cluster, def.id) || query.is_some();
            items.push(Item::Group {
                cluster: cluster.clone(),
                id: def.id.into(),
                label: def.label.into(),
                depth: d(1),
                expanded,
                badge: None,
            });
            if expanded {
                items.extend(views.into_iter().map(|entry| Item::View {
                    cluster: cluster.clone(),
                    entry,
                    depth: d(2),
                    contributed: false,
                }));
                items.extend(kinds.into_iter().map(|kind| Item::Kind {
                    cluster: cluster.clone(),
                    kind,
                    depth: d(2),
                }));
                items.extend(contributed);
            }
        }
    }

    fn schedule_count_sync(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            this.update(cx, |this, cx| this.sync_counts(cx)).ok();
        })
        .detach();
    }

    fn count_key(&self, cluster: &ClusterId, kind: &TreeKind, cx: &App) -> StoreKey {
        let namespace = self.kind_namespace(cluster, kind, cx);
        StoreKey::new(cluster.clone(), kind.gvr.clone(), namespace).metadata()
    }

    /// Keeps one metadata watch per visible kind (for counts).
    fn sync_counts(&mut self, cx: &mut Context<Self>) {
        if !Settings::get::<ExplorerSettings>(cx).show_counts {
            self.counts.clear();
            self._count_observers.clear();
            return;
        }
        let items = self.items(cx);
        let wanted: HashSet<StoreKey> = items
            .iter()
            .filter_map(|item| match item {
                Item::Kind { cluster, kind, .. } => Some(self.count_key(cluster, kind, cx)),
                _ => None,
            })
            .collect();
        let current: HashSet<StoreKey> = self.counts.keys().cloned().collect();
        if wanted == current {
            return;
        }
        self.counts.retain(|key, _| wanted.contains(key));
        for key in wanted {
            if let std::collections::hash_map::Entry::Vacant(entry) = self.counts.entry(key) {
                let handle = ResourceStores::acquire(cx, entry.key().clone());
                entry.insert(handle);
            }
        }
        self._count_observers = self
            .counts
            .values()
            // Every change of a watched object notifies; the sidebar repaints (and with it, the
            // window) only when a count it shows is different.
            .map(|handle| cx.observe(handle.entity(), |this, _, cx| this.refresh_badges(cx)))
            .collect();
    }

    fn count(&self, cluster: &ClusterId, kind: &TreeKind, cx: &App) -> Option<String> {
        let store = self
            .counts
            .get(&self.count_key(cluster, kind, cx))?
            .read(cx);
        store
            .status()
            .is_settled()
            .then(|| store.len().to_string())
            .filter(|_| store.status().is_ready())
    }

    /// Reads the badges of the shown kind rows and repaints when one reads differently. Never
    /// from render: GPUI redraws the window whenever an entity read during a draw notifies, and
    /// the count stores (and the views' stores the failing counts come from) notify for every
    /// change of a watched object.
    fn refresh_badges(&mut self, cx: &mut Context<Self>) {
        let fresh: HashMap<StoreKey, Badge> = self
            .badge_rows
            .iter()
            .map(|(cluster, kind)| {
                let count = self.count(cluster, kind, cx);
                let failing = match count {
                    Some(_) => self.failing_count(cluster, kind, cx),
                    None => 0,
                };
                (self.count_key(cluster, kind, cx), Badge { count, failing })
            })
            .collect();
        if fresh != self.badges {
            self.badges = fresh;
            cx.notify();
        }
    }

    /// How many objects of `kind` (in the counted namespace) are failing (pods failing,
    /// Deployments short of ready…), from a whole-object store some view already watches; the
    /// sidebar starts no watch of its own for it. Events don't count (their row is yellow).
    fn failing_count(&self, cluster: &ClusterId, kind: &TreeKind, cx: &App) -> usize {
        if kind.kind == "Event" {
            return 0;
        }
        let namespace = self.kind_namespace(cluster, kind, cx);
        let exact = StoreKey::new(cluster.clone(), kind.gvr.clone(), namespace.clone());
        let all = StoreKey::new(cluster.clone(), kind.gvr.clone(), None);
        let Some((key, store)) = ResourceStores::peek(cx, &exact)
            .map(|store| (exact, store))
            .or_else(|| ResourceStores::peek(cx, &all).map(|store| (all, store)))
        else {
            return 0;
        };
        let store = store.read(cx);
        if !store.status().is_ready() {
            return 0;
        }
        let cache_key = (key, namespace.clone());
        let generation = store.generation();
        if let Some((cached, failing)) = self.problems.borrow().get(&cache_key)
            && *cached == generation
        {
            return *failing;
        }
        let group = kind.gvr.group.as_str();
        let failing = store
            .objects()
            .values()
            .filter(|object| {
                namespace.as_deref().is_none_or(|ns| {
                    object
                        .pointer("/metadata/namespace")
                        .and_then(|v| v.as_str())
                        == Some(ns)
                }) && kubyl_resources::columns::is_failing(group, &kind.kind, object)
            })
            .count();
        self.problems
            .borrow_mut()
            .insert(cache_key, (generation, failing));
        failing
    }

    // ----- Interaction -----

    fn toggle_group(&mut self, cluster: &ClusterId, id: &str, cx: &mut Context<Self>) {
        let key = Self::group_key(cluster, id);
        if !self.state.groups.remove(&key) {
            self.state.groups.insert(key);
        }
        self.save(cx);
        self.schedule_count_sync(cx);
        cx.notify();
    }

    /// Remembers the cluster that just became active (scope card, cluster picker, command
    /// palette…) so it connects again on the next start, and drops a highlight left from the
    /// previous cluster, unless the sidebar's own click already put it there.
    fn sync_active_cluster(&mut self, cx: &mut Context<Self>) {
        let Some(cluster) = ActiveContext::global(cx)
            .cluster
            .as_ref()
            .map(|b| b.id.clone())
        else {
            return;
        };
        if self.selected.as_deref().and_then(|s| s.split('|').nth(1)) == Some(cluster.as_str()) {
            return;
        }
        if !self.is_expanded_root(&cluster) {
            self.state.roots.insert(cluster.to_string());
            self.save(cx);
        }
        self.connect_expanded(cx);
        self.selected = None;
    }

    /// Makes `cluster` the title-bar cluster unless it already is.
    fn activate_cluster(cluster: &ClusterId, cx: &mut App) {
        let Some(manager) = ConnectionManager::try_global(cx) else {
            return;
        };
        let active = manager.read(cx).active().cloned();
        if active.as_ref() != Some(cluster) {
            manager.update(cx, |m, cx| m.activate(cluster, cx));
        }
    }

    /// Highlights the row of the active tab's view: a kind's list or a view like Overview.
    fn follow_active_view(&mut self, cx: &mut Context<Self>) {
        let Some(request) = kubyl_core::ActiveView::get(cx).cloned() else {
            return;
        };
        let target = request.target.as_ref();
        let matches = |item: &Item| match item {
            Item::Kind { cluster, kind, .. } => {
                kind.via.is_none()
                    && request.kind == ViewKind::Table
                    && target.is_some_and(|t| {
                        &t.cluster == cluster && t.gvr == kind.gvr && t.name.is_none()
                    })
            }
            Item::View { cluster, entry, .. } => {
                entry.kind == request.kind && target.is_none_or(|t| &t.cluster == cluster)
            }
            _ => false,
        };
        let selected = self.items(cx).into_iter().find(matches).map(|i| i.id());
        // Views without a sidebar row (YAML, logs) keep the last highlight.
        if selected.is_some() {
            self.selected = selected;
        }
    }

    fn activate_item(&mut self, item: &Item, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = Some(item.id());
        match item {
            Item::Heading(_) => {}
            Item::Group { cluster, id, .. } => self.toggle_group(cluster, id, cx),
            Item::Status { cluster, .. } => {
                if let Some(manager) = ConnectionManager::try_global(cx) {
                    manager.update(cx, |m, cx| m.activate(cluster, cx));
                }
            }
            Item::Kind { cluster, kind, .. } => {
                Self::activate_cluster(cluster, cx);
                // Events get their own view (live stream, Warning/Normal filters) when a crate
                // provides one; the generic table otherwise.
                let events = kind.gvr.group.is_empty()
                    && kind.gvr.resource == "events"
                    && ViewRegistry::is_registered(cx, &ViewKind::Events);
                // Rows of a contributed group open the kind's own view (Argo CD Applications);
                // the same kind under Custom Resources opens the generic table.
                let view = if events {
                    ViewKind::Events
                } else if kind.via.is_some() {
                    ViewRegistry::list_view(cx, &kind.gvr)
                } else {
                    ViewKind::Table
                };
                window.dispatch_action(
                    Box::new(OpenView(ViewRequest::for_resource(
                        view,
                        ResourceRef::list(cluster.clone(), kind.gvr.clone(), None),
                    ))),
                    cx,
                );
            }
            Item::Row { cluster, row, .. } => {
                Self::activate_cluster(cluster, cx);
                window.dispatch_action(
                    Box::new(OpenView(ViewRequest::for_resource(
                        row.kind.clone(),
                        ResourceRef::list(cluster.clone(), Gvr::new("", "", ""), None),
                    ))),
                    cx,
                );
            }
            Item::View {
                cluster,
                entry,
                contributed,
                ..
            } => {
                Self::activate_cluster(cluster, cx);
                // The cluster's Overview is cluster-wide; a namespace makes it the namespace
                // variant (opened from a favorite).
                let namespace = self
                    .scope_namespace(cluster, cx)
                    .filter(|_| entry.kind != ViewKind::Overview && !*contributed);
                window.dispatch_action(
                    Box::new(OpenView(ViewRequest::for_resource(
                        entry.kind.clone(),
                        ResourceRef::list(cluster.clone(), Gvr::new("", "", ""), namespace),
                    ))),
                    cx,
                );
            }
        }
        cx.notify();
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let items = self.items(cx);
        if items.is_empty() {
            return;
        }
        let current = self
            .selected
            .as_ref()
            .and_then(|s| items.iter().position(|i| &i.id() == s));
        let next = match current {
            Some(ix) => (ix as isize + delta).clamp(0, items.len() as isize - 1) as usize,
            None => 0,
        };
        self.selected = Some(items[next].id());
        cx.notify();
    }

    fn selected_item(&mut self, cx: &mut Context<Self>) -> Option<Item> {
        let selected = self.selected.clone()?;
        self.items(cx).into_iter().find(|i| i.id() == selected)
    }

    fn expand_selected(&mut self, expand: bool, cx: &mut Context<Self>) {
        let Some(item) = self.selected_item(cx) else {
            return;
        };
        match &item {
            Item::Group {
                cluster,
                id,
                expanded,
                ..
            } if *expanded != expand => self.toggle_group(cluster, id, cx),
            _ => {}
        }
    }

    /// Shows the filter input (the Explorer header's search button).
    pub fn start_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = match &self.filter {
            Some(input) => input.clone(),
            None => {
                let input = cx.new(|cx| InputState::new(window, cx).placeholder("Filter kinds…"));
                let subscription = cx.subscribe(&input, |this, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.schedule_count_sync(cx);
                        cx.notify();
                    }
                });
                self._subscriptions.push(subscription);
                self.filter = Some(input.clone());
                input
            }
        };
        let focus = input.read(cx).focus_handle(cx);
        focus.focus(window, cx);
        cx.notify();
    }

    fn clear_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter = None;
        self.focus.focus(window, cx);
        self.schedule_count_sync(cx);
        cx.notify();
    }

    fn render_item(&mut self, item: &Item, cx: &mut Context<Self>) -> gpui::AnyElement {
        let colors = cx.colors().clone();
        let selected = self.selected.as_deref() == Some(item.id().as_str());
        let id = SharedString::from(item.id());
        let row = match item {
            Item::Heading(label) => TreeRow::new(id, label.clone()).heading(true),
            Item::Status {
                text,
                sign_in,
                depth,
                ..
            } => TreeRow::new(id, text.clone())
                .depth(depth.saturating_sub(1))
                .muted_label(true)
                .icon(if *sign_in {
                    IconName::Key
                } else {
                    IconName::Info
                })
                .icon_color(if *sign_in {
                    colors.yellow
                } else {
                    colors.text_dim
                })
                .selected(selected),
            Item::Group {
                label,
                depth,
                expanded,
                badge,
                ..
            } => {
                // Top-level groups are the navigation's section titles.
                let row = TreeRow::new(id, label.clone())
                    .heading(*depth == 0)
                    .depth(depth.saturating_sub(1))
                    .expanded(Some(*expanded))
                    .selected(selected);
                match badge {
                    Some(badge) => row.end_child(
                        div()
                            .text_size(u(11.0))
                            .text_color(colors.text_dim)
                            .child(badge.clone()),
                    ),
                    None => row,
                }
            }
            Item::Kind {
                cluster,
                kind,
                depth,
            } => {
                let mut row = TreeRow::new(id, kind.label.clone())
                    .depth(depth.saturating_sub(1))
                    .icon(kind.icon)
                    .selected(selected);
                if kind.gvr.resource == "events" && kind.gvr.group.is_empty() && !selected {
                    row = row.icon_color(colors.yellow);
                }
                self.badge_rows.push((cluster.clone(), kind.clone()));
                if let Some(Badge {
                    count: Some(count),
                    failing,
                }) = self.badges.get(&self.count_key(cluster, kind, cx)).cloned()
                {
                    // The total stays quiet; failing objects get a red badge before it.
                    if failing > 0 {
                        row = row.end_child(problem_badge(failing, &colors));
                    }
                    row = row.count(count);
                }
                row
            }
            Item::View {
                cluster,
                entry,
                depth,
                ..
            } => {
                let row = TreeRow::new(id, entry.label)
                    .depth(depth.saturating_sub(1))
                    .icon(entry.icon)
                    .selected(selected);
                match catalog::view_count(entry.id, cluster, cx) {
                    Some(count) => row.count(count.to_string()),
                    None => row,
                }
            }
            Item::Row {
                cluster,
                row,
                depth,
            } => {
                let tree_row = TreeRow::new(id, row.label)
                    .depth(depth.saturating_sub(1))
                    .icon(row.icon)
                    .selected(selected);
                match row.badge.as_ref().and_then(|badge| badge(cluster, cx)) {
                    // `.badge`: a soft tint with the tone as text, readable in both themes.
                    Some(RowBadge::Count { text, tone }) => tree_row.end_child(
                        div()
                            .min_w(u(18.0))
                            .h(u(17.0))
                            .px(u(5.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .bg(soft_tone(tone, &colors))
                            .text_size(u(10.5))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(kubyl_ui::tone_color(tone, &colors))
                            .child(text),
                    ),
                    Some(RowBadge::Check) => tree_row
                        .end_child(Icon::new(IconName::Check).size(12.0).color(colors.green)),
                    None => tree_row,
                }
            }
        };
        let item_for_click = item.clone();
        row.on_click(cx.listener(move |this, _, window, cx| {
            this.focus.focus(window, cx);
            this.activate_item(&item_for_click, window, cx);
        }))
        .into_any_element()
    }
}

/// The soft tint behind a badge of `tone`.
fn soft_tone(tone: kubyl_core::Tone, colors: &Colors) -> gpui::Hsla {
    use kubyl_core::Tone;
    match tone {
        Tone::Good => colors.green_soft,
        Tone::Warning => colors.yellow_soft,
        Tone::Bad => colors.red_soft,
        _ => colors.grey_soft,
    }
}

/// One line about a cluster's connection, for tooltips: `Connected · 38 ms · v1.33.1`, the
/// error with the next retry, `Sign-in required`…
pub(crate) fn state_line(state: &ConnectionState) -> String {
    match state {
        ConnectionState::Connected { latency, version } => {
            format!("Connected · {} ms · {version}", latency.as_millis().max(1))
        }
        ConnectionState::Connecting => "Connecting…".into(),
        ConnectionState::Disconnected => "Not connected · expand to connect".into(),
        ConnectionState::AuthRequired {
            sign_in: true,
            rejected: false,
            ..
        } => "Sign-in required · click the status row to sign in".into(),
        ConnectionState::AuthRequired {
            sign_in: true,
            message,
            ..
        } => format!("Authentication failed: {message} · click the status row to sign in"),
        ConnectionState::AuthRequired {
            rejected: false, ..
        } => state.label(),
        ConnectionState::AuthRequired { message, .. } => {
            format!("Authentication failed: {message}")
        }
        ConnectionState::Unreachable { message, retry_in } => match retry_in {
            Some(delay) => format!(
                "Unreachable: {message} · retrying within {}s",
                delay.as_secs().max(1)
            ),
            None => format!("Unreachable: {message}"),
        },
        ConnectionState::Forbidden(message) => format!("Forbidden: {message}"),
    }
}

impl Focusable for ClustersSection {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ClustersSection {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let nav = self.items(cx);
        self.badge_rows.clear();
        let loaded = ConnectionManager::try_global(cx).is_some_and(|m| !m.read(cx).is_loading());
        let no_contexts = loaded
            && nav.is_empty()
            && ConnectionManager::try_global(cx)
                .is_some_and(|m| m.read(cx).contexts().count() == 0);
        let no_active = loaded && nav.is_empty() && !no_contexts;
        let nav_rows: Vec<gpui::AnyElement> =
            nav.iter().map(|item| self.render_item(item, cx)).collect();
        // Badges of rows new to this render (or counted in a new scope) follow right after it.
        cx.spawn(async move |this, cx| this.update(cx, Self::refresh_badges).ok())
            .detach();
        v_flex()
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .flex_1()
            .min_h_0()
            .w_full()
            .on_action(cx.listener(|this, _: &SelectNext, window, cx| {
                if this
                    .filter
                    .as_ref()
                    .is_some_and(|f| f.read(cx).focus_handle(cx).is_focused(window))
                {
                    this.focus.focus(window, cx);
                }
                this.move_selection(1, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.move_selection(-1, cx)))
            .on_action(cx.listener(|this, _: &Expand, _, cx| this.expand_selected(true, cx)))
            .on_action(cx.listener(|this, _: &Collapse, _, cx| this.expand_selected(false, cx)))
            .on_action(cx.listener(|this, _: &Activate, window, cx| {
                if let Some(item) = this.selected_item(cx) {
                    this.activate_item(&item, window, cx);
                }
            }))
            .on_action(
                cx.listener(|this, _: &ClearFilter, window, cx| this.clear_filter(window, cx)),
            )
            .when_some(self.filter.clone(), |this, input| {
                this.child(
                    div()
                        .key_context("ExplorerFilter")
                        .mx(u(8.0))
                        .mt(u(4.0))
                        .h(u(26.0))
                        .px(u(8.0))
                        .flex()
                        .items_center()
                        .rounded(u(kubyl_ui::sizes::RADIUS))
                        .bg(colors.surface)
                        .border_1()
                        .border_color(colors.accent)
                        .text_size(u(12.0))
                        .child(
                            Input::new(&input)
                                .appearance(false)
                                .prefix(Icon::new(IconName::Search).size(12.0)),
                        ),
                )
            })
            // The active cluster's navigation fills the section.
            .child(
                div()
                    .id("cluster-nav")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .pb(u(16.0))
                    .children(nav_rows)
                    .when(no_active || no_contexts, |this| {
                        this.child(
                            div()
                                .px(u(16.0))
                                .pt(u(10.0))
                                .text_size(u(12.0))
                                .text_color(colors.text_faint)
                                .child(if no_contexts {
                                    "No kubeconfig contexts. Add one with + above."
                                } else {
                                    "Pick a cluster in the card above."
                                }),
                        )
                    }),
            )
    }
}

/// `active` (the namespace the user works in) when `kind`'s count follows it: namespaced
/// kinds that don't belong to a contributed group.
fn scoped_namespace(kind: &TreeKind, active: Option<String>) -> Option<String> {
    if kind.namespaced && kind.via.is_none() {
        active
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn state_lines_explain_the_dot() {
        let connected = ConnectionState::Connected {
            latency: Duration::from_millis(38),
            version: "v1.33.1".into(),
        };
        assert_eq!(state_line(&connected), "Connected · 38 ms · v1.33.1");
        let unreachable = ConnectionState::Unreachable {
            message: "connection refused".into(),
            retry_in: Some(Duration::from_secs(20)),
        };
        assert_eq!(
            state_line(&unreachable),
            "Unreachable: connection refused · retrying within 20s"
        );
        assert!(state_line(&ConnectionState::Forbidden("no".into())).starts_with("Forbidden"));
        assert!(state_line(&ConnectionState::Disconnected).starts_with("Not connected"));
    }

    fn kind(resource: &str, namespaced: bool, via: Option<&'static str>) -> TreeKind {
        TreeKind {
            gvr: Gvr::new("argoproj.io", "v1alpha1", resource),
            kind: resource.into(),
            label: resource.into(),
            icon: kubyl_ui::IconName::Layers,
            namespaced,
            via,
        }
    }

    #[test]
    fn counts_follow_the_namespace_except_for_contributed_groups() {
        let active = || Some("default".to_string());
        // Pods in the namespace the user works in.
        assert_eq!(
            scoped_namespace(&kind("pods", true, None), active()),
            active()
        );
        // Cluster-scoped kinds have no namespace.
        assert_eq!(
            scoped_namespace(&kind("nodes", false, None), active()),
            None
        );
        // Argo CD Applications live in Argo's namespace: counted across all, like their view.
        assert_eq!(
            scoped_namespace(&kind("applications", true, Some("argocd")), active()),
            None
        );
    }
}
