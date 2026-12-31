//! The main window (mockup 01): the floating sidebar, then the toolbar above the center panes,
//! the right and bottom docks and the status bar.

mod dock;
pub mod layout;
mod pane;
mod pane_group;
mod sidebar;
mod unsaved;

use gpui::{
    AnyElement, AnyView, App, Context, Entity, EntityId, ExternalPaths, FocusHandle, Focusable,
    IntoElement, MouseButton, NavigationDirection, Pixels, Render, SharedString, StyleRefinement,
    Subscription, WeakEntity, Window, actions, div, prelude::*, px,
};
use gpui_component::resizable::{ResizableState, h_resizable, resizable_panel, v_resizable};
use kubyl_core::actions::{
    ActivateDockPanel, OpenSettings, OpenView, ScopeActiveTab, ShowNotifications,
};
use kubyl_core::{
    ActiveContext, ChromeRegistry, DockPosition, NotificationCenter, StatusBarPosition, TabHandle,
    ViewRegistry, ViewRequest,
};
use kubyl_kube::ConnectionManager;
use kubyl_settings::{Settings, State};
use kubyl_ui::{
    ActiveColors, AppearanceSettings, Button, IconButton, IconName, Modal, StatusBar,
    StatusBarText, StatusDot, ThemeChoice, WindowToolbar, u, v_flex,
};

pub use dock::Dock;
use layout::{DockLayout, SplitAxis, WorkspaceLayout};
pub use pane::{
    ActivateNextTab, ActivatePreviousTab, CloseActiveTab, GoBack, GoForward, NewTab, Pane,
    PaneEvent, SplitDown, SplitRight, ToggleFavoriteView, ToggleZoom,
};
use pane_group::PaneGroup;
use sidebar::Sidebar;
pub use unsaved::before_quitting;

use crate::views::PlaceholderView;

actions!(
    workspace,
    [
        ToggleLeftDock,
        ToggleRightDock,
        ToggleBottomDock,
        CloseWindow,
        ZoomIn,
        ZoomOut,
        ResetZoom,
        ToggleTheme,
        About,
    ]
);

/// Builds the view for `request`, or a placeholder when no crate provides that kind yet.
/// Shows `namespaces` in the title bar as the namespace new tabs start in, without re-scoping
/// other tabs. Several namespaces have no single name: the shown one stays.
fn set_shown_namespace(namespaces: Vec<String>, cx: &mut App) {
    if namespaces.len() > 1 {
        return;
    }
    let active = ActiveContext::global(cx).clone();
    let namespace = namespaces.into_iter().next().map(SharedString::from);
    if active.namespace != namespace {
        ActiveContext::set_from_tab(
            cx,
            ActiveContext {
                namespace,
                ..active
            },
        );
    }
}

/// Makes `cluster` the title bar's (connecting it) with `namespaces`, like activating a tab of
/// it: other tabs keep their scope. Several namespaces keep the shown one.
fn show_scope(cluster: &kubyl_core::ClusterId, namespaces: &[String], cx: &mut App) {
    match namespaces {
        [] => kubyl_kube::ui::show_scope(cluster, None, cx),
        [one] => kubyl_kube::ui::show_scope(cluster, Some(one.clone()), cx),
        _ => {
            let context = kubyl_core::TabContext {
                cluster: cluster.clone(),
                namespace: kubyl_core::TabNamespace::Keep,
            };
            if let Some(manager) = ConnectionManager::try_global(cx) {
                manager.update(cx, |m, cx| m.follow_tab(&context, cx));
            }
        }
    }
}

pub fn build_view(request: &ViewRequest, window: &mut Window, cx: &mut App) -> Box<dyn TabHandle> {
    ViewRegistry::build(request, window, cx)
        .unwrap_or_else(|| Box::new(cx.new(|cx| PlaceholderView::for_request(request.clone(), cx))))
}

fn focus_pane(pane: &Entity<Pane>, window: &mut Window, cx: &mut App) {
    let focus = pane.read(cx).active_focus_handle(cx);
    focus.focus(window, cx);
}

enum Overlay {
    About,
    Notifications,
}

pub struct Workspace {
    center: PaneGroup,
    active_pane: Entity<Pane>,
    zoomed: Option<WeakEntity<Pane>>,
    sidebar: Entity<Sidebar>,
    right_dock: Entity<Dock>,
    bottom_dock: Entity<Dock>,
    docks: DockSizes,
    /// Sidebar | everything else.
    body_state: Entity<ResizableState>,
    /// Center | right dock.
    main_state: Entity<ResizableState>,
    /// Panes / bottom dock.
    center_state: Entity<ResizableState>,
    status_left: Vec<AnyView>,
    status_right: Vec<AnyView>,
    toasts_shown: u64,
    history_seen: u64,
    overlay: Option<Overlay>,
    /// The tab whose cluster and namespace the title bar last followed.
    followed_tab: Option<EntityId>,
    focus: FocusHandle,
    /// The title bar's application menus; macOS has the system menu bar instead.
    _subscriptions: Vec<Subscription>,
    /// The last selection that switched the right dock to Details.
    last_selection: Option<String>,
    /// The tab whose view published the current selection.
    selection_tab: Option<gpui::EntityId>,
    /// The active tab as of the last render.
    active_tab: Option<gpui::EntityId>,
}

struct DockSizes {
    sidebar: DockLayout,
    right: DockLayout,
    bottom: DockLayout,
}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Workspace {
    pub fn new(layout: WorkspaceLayout, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut panes = Vec::new();
        let center = PaneGroup::from_layout(&layout.center, &mut |tabs, active| {
            let pane = Self::new_pane(window, cx);
            pane.update(cx, |pane, cx| {
                for request in tabs {
                    let item = build_view(request, window, cx);
                    pane.add_item(item, false, window, cx);
                }
                pane.activate(active, false, window, cx);
            });
            panes.push(pane.clone());
            pane
        });
        let active_pane = panes.first().cloned().expect("layout has a pane");

        let sidebar = cx.new(|cx| Sidebar::new(window, cx));
        let right_dock =
            cx.new(|cx| Dock::new(DockPosition::Right, Box::new(ToggleRightDock), window, cx));
        let bottom_dock =
            cx.new(|cx| Dock::new(DockPosition::Bottom, Box::new(ToggleBottomDock), window, cx));

        let registry: Vec<_> = ChromeRegistry::global(cx)
            .status_items(StatusBarPosition::Left)
            .cloned()
            .collect();
        let status_left = registry.iter().map(|item| item.build(window, cx)).collect();
        let registry: Vec<_> = ChromeRegistry::global(cx)
            .status_items(StatusBarPosition::Right)
            .cloned()
            .collect();
        let status_right = registry.iter().map(|item| item.build(window, cx)).collect();

        let latest = NotificationCenter::global(cx).latest_id();
        let subscriptions = vec![
            cx.observe_global_in::<NotificationCenter>(window, Self::show_new_notifications),
            cx.observe_global_in::<ActiveContext>(window, Self::active_context_changed),
            // A new selection (an object, a release, a context) shows the Details panel.
            cx.observe_global::<kubyl_resources::selection::ResourceSelection>(|this, cx| {
                let key = kubyl_resources::selection::ResourceSelection::global(cx)
                    .primary()
                    .map(|s| format!("{:?}", s.target));
                // Only the focused view publishes: the selection belongs to the active tab.
                this.selection_tab = key.as_ref().and_then(|_| this.active_tab_id(cx));
                this.selection_changed(key, cx);
            }),
            cx.observe_global::<kubyl_core::Inspector>(|this, cx| {
                let key = kubyl_core::Inspector::current(cx).map(|d| d.title.to_string());
                this.selection_changed(key, cx);
            }),
            // Tabs follow when their cluster's id changes (grouped contexts).
            cx.observe_global_in::<kubyl_core::ClusterIds>(window, |this, window, cx| {
                for pane in this.center.panes() {
                    pane.update(cx, |pane, cx| pane.refresh_clusters(window, cx));
                }
            }),
            cx.observe_window_bounds(window, |this, window, cx| this.save_layout(window, cx)),
            cx.observe_window_appearance(window, |_, _, cx| kubyl_ui::apply_theme(cx)),
        ];

        // The restored tabs don't switch the restored cluster.
        let followed_tab = active_pane
            .read(cx)
            .active_item()
            .map(|item| item.entity_id());
        let this = Self {
            center,
            active_pane,
            zoomed: None,
            sidebar,
            right_dock,
            bottom_dock,
            docks: DockSizes {
                sidebar: layout.sidebar,
                right: layout.right_dock,
                bottom: layout.bottom_dock,
            },
            body_state: cx.new(|_| ResizableState::default()),
            main_state: cx.new(|_| ResizableState::default()),
            center_state: cx.new(|_| ResizableState::default()),
            status_left,
            status_right,
            toasts_shown: latest,
            history_seen: latest,
            overlay: None,
            followed_tab,
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
            last_selection: None,
            selection_tab: None,
            active_tab: None,
        };
        focus_pane(&this.active_pane, window, cx);
        // The window's own close button.
        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            let Some(workspace) = weak.upgrade() else {
                return true;
            };
            workspace.update(cx, |this, cx| this.may_close(window, cx))
        });
        this
    }

    /// The titles of the tabs with unsaved edits.
    pub(crate) fn unsaved_tabs(&self, cx: &App) -> Vec<SharedString> {
        self.center
            .panes()
            .iter()
            .flat_map(|pane| pane.read(cx).items())
            .filter(|item| item.is_dirty(cx))
            .map(|item| item.title(cx))
            .collect()
    }

    /// Whether the window may close now. With unsaved edits it asks, and closes it on yes.
    fn may_close(&self, window: &mut Window, cx: &mut App) -> bool {
        let titles = self.unsaved_tabs(cx);
        if titles.is_empty() {
            return true;
        }
        unsaved::ask(
            titles,
            "Discard and close",
            |window, _| window.remove_window(),
            window,
            cx,
        );
        false
    }

    fn new_pane(window: &mut Window, cx: &mut Context<Self>) -> Entity<Pane> {
        let pane = cx.new(|cx| Pane::new(window, cx));
        cx.subscribe_in(&pane, window, Self::handle_pane_event)
            .detach();
        pane
    }

    fn handle_pane_event(
        &mut self,
        pane: &Entity<Pane>,
        event: &PaneEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            PaneEvent::Focused => {
                if &self.active_pane != pane {
                    self.active_pane = pane.clone();
                    cx.notify();
                }
            }
            PaneEvent::Split(axis) => self.split(pane, *axis, window, cx),
            PaneEvent::Emptied => {
                if self.center.remove(pane) {
                    if self.zoomed.as_ref().and_then(|z| z.upgrade()).as_ref() == Some(pane) {
                        self.zoomed = None;
                    }
                    self.active_pane = self.center.panes()[0].clone();
                    focus_pane(&self.active_pane, window, cx);
                    self.save_layout(window, cx);
                    cx.notify();
                }
            }
            PaneEvent::ToggleZoom => self.toggle_zoom(pane, cx),
            PaneEvent::Changed => self.save_layout(window, cx),
        }
        self.follow_active_tab(cx);
    }

    /// Shows the cluster and namespace of the active tab in the title bar once another tab
    /// becomes active (e.g. logs of pods in different clusters).
    fn follow_active_tab(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.active_pane.read(cx).active_item() else {
            return;
        };
        let id = item.entity_id();
        if self.followed_tab == Some(id) {
            return;
        }
        self.followed_tab = Some(id);
        let Some(context) = item.tab_context(cx) else {
            return;
        };
        if let Some(manager) = ConnectionManager::try_global(cx) {
            manager.update(cx, |manager, cx| manager.follow_tab(&context, cx));
        }
    }

    fn split(
        &mut self,
        pane: &Entity<Pane>,
        axis: SplitAxis,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let new_pane = Self::new_pane(window, cx);
        // The new pane starts with a copy of the active tab's request, like Zed.
        let request = pane
            .read(cx)
            .active_item()
            .and_then(|item| item.view_request(cx));
        if let Some(request) = request {
            let item = build_view(&request, window, cx);
            new_pane.update(cx, |p, cx| p.add_item(item, false, window, cx));
        }
        if self.center.split(pane, new_pane.clone(), axis) {
            self.zoomed = None;
            self.active_pane = new_pane.clone();
            focus_pane(&new_pane, window, cx);
            self.save_layout(window, cx);
            cx.notify();
        }
    }

    fn toggle_zoom(&mut self, pane: &Entity<Pane>, cx: &mut Context<Self>) {
        let zoomed = self.zoomed.as_ref().and_then(|z| z.upgrade());
        if let Some(zoomed) = &zoomed {
            zoomed.update(cx, |p, cx| p.set_zoomed(false, cx));
        }
        if zoomed.as_ref() == Some(pane) {
            self.zoomed = None;
        } else {
            pane.update(cx, |p, cx| p.set_zoomed(true, cx));
            self.zoomed = Some(pane.downgrade());
        }
        cx.notify();
    }

    /// Opens `request` in the active pane (or activates the tab that already shows it, in the
    /// requested scope).
    pub fn open(&mut self, request: &ViewRequest, window: &mut Window, cx: &mut Context<Self>) {
        if self.move_single_instance(request, window, cx) {
            return;
        }
        let item = build_view(request, window, cx);
        self.active_pane
            .update(cx, |pane, cx| pane.add_item(item, true, window, cx));
        // The tab may have been active already and re-scoped: the title bar shows its scope.
        self.followed_tab = None;
        self.follow_active_tab(cx);
    }

    /// A view that exists once (see [`kubyl_core::ViewRegistry::register_single_instance`]) is
    /// moved to what `request` asks for, in the tab it already has, wherever that is. Returns
    /// whether there was such a tab.
    fn move_single_instance(
        &mut self,
        request: &ViewRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !kubyl_core::ViewRegistry::is_single_instance(cx, &request.kind) {
            return false;
        }
        let found = self.center.panes().into_iter().find_map(|pane| {
            let index = pane.read(cx).items().iter().position(|item| {
                item.view_request(cx)
                    .is_some_and(|r| r.kind == request.kind)
            })?;
            Some((pane, index))
        });
        let Some((pane, index)) = found else {
            return false;
        };
        let new = build_view(request, window, cx);
        let same = pane.read(cx).items()[index].view_request(cx) == new.view_request(cx);
        pane.update(cx, |pane, cx| {
            pane.activate(index, true, window, cx);
            if same {
                // The same view: only brings it forward, and re-scopes a list's namespaces.
                // `new` is never added, so no second tab can open.
                if let Some(wanted) = new.scope_namespaces(cx) {
                    let tab = &pane.items()[index];
                    if tab
                        .scope_namespaces(cx)
                        .is_some_and(|current| current != wanted)
                    {
                        tab.set_scope_namespaces(wanted, window, cx);
                    }
                }
            } else {
                pane.replace_active(new, window, cx);
            }
        });
        // A zoomed pane elsewhere would keep the tab out of sight.
        if let Some(zoomed) = self.zoomed.as_ref().and_then(|z| z.upgrade())
            && zoomed != pane
        {
            zoomed.update(cx, |p, cx| p.set_zoomed(false, cx));
            self.zoomed = None;
        }
        self.active_pane = pane;
        self.followed_tab = None;
        self.follow_active_tab(cx);
        cx.notify();
        true
    }

    /// The scope card, the pickers and recent scopes change the active tab's scope only: a list
    /// re-scopes its namespaces or moves to the other cluster in place; a tab of one object opens
    /// the cluster's Overview next to it; a tab without a scope (Welcome, Settings) just makes
    /// the cluster the one new tabs open in.
    fn scope_active_tab(
        &mut self,
        action: &ScopeActiveTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(manager) = ConnectionManager::try_global(cx) else {
            return;
        };
        let cluster = action.cluster.clone();
        let pane = self.active_pane.clone();
        let item = pane.read(cx).active_item().map(|i| i.boxed_clone());
        let request = item.as_ref().and_then(|i| i.view_request(cx));
        let target = request.as_ref().and_then(|r| r.target.clone());
        let tab_cluster = target
            .as_ref()
            .map(|t| t.cluster.clone())
            .filter(|c| !c.as_str().is_empty());
        let scoped = item.as_ref().and_then(|i| i.scope_namespaces(cx));

        if tab_cluster.as_ref() == Some(&cluster) {
            let Some(namespaces) = action.namespaces.clone() else {
                return;
            };
            match (&item, scoped) {
                (Some(item), Some(_)) => {
                    item.set_scope_namespaces(namespaces, window, cx);
                    self.followed_tab = None;
                    self.follow_active_tab(cx);
                }
                // Overview, Nodes, one object: the namespace new tabs start in. A view that
                // exists once and shows a namespace moves to it.
                _ => {
                    set_shown_namespace(namespaces.clone(), cx);
                    if let (Some(request), Some(mut target)) = (request, target)
                        && target.name.is_none()
                        && kubyl_core::ViewRegistry::is_single_instance(cx, &request.kind)
                    {
                        target.namespace = match namespaces.as_slice() {
                            [one] => Some(one.clone()),
                            _ => None,
                        };
                        let moved = ViewRequest::for_resource(request.kind, target);
                        self.move_single_instance(&moved, window, cx);
                    }
                }
            }
            cx.notify();
            return;
        }

        let namespaces = action.namespaces.clone().unwrap_or_else(|| {
            manager
                .read(cx)
                .initial_namespace(&cluster)
                .into_iter()
                .collect()
        });
        let movable = target.filter(|t| t.name.is_none() && tab_cluster.is_some());
        match (request, movable) {
            // A list or a cluster view: the same view in the other cluster, in place.
            (Some(request), Some(mut target)) => {
                target.cluster = cluster;
                target.namespace = match namespaces.as_slice() {
                    [one] => Some(one.clone()),
                    _ => None,
                };
                let request = ViewRequest::for_resource(request.kind, target);
                let new = build_view(&request, window, cx);
                if new.scope_namespaces(cx).is_some() {
                    new.set_scope_namespaces(namespaces, window, cx);
                }
                pane.update(cx, |pane, cx| pane.replace_active(new, window, cx));
                self.followed_tab = None;
                self.follow_active_tab(cx);
            }
            // One object of another cluster, or Welcome: the cluster's Overview, next to the
            // object or in Welcome's place.
            (Some(request), None)
                if tab_cluster.is_some() || request.kind == kubyl_core::ViewKind::Welcome =>
            {
                show_scope(&cluster, &namespaces, cx);
                let overview = ViewRequest::for_resource(
                    kubyl_core::ViewKind::Overview,
                    kubyl_core::ResourceRef::list(cluster, kubyl_core::Gvr::new("", "", ""), None),
                );
                if request.kind == kubyl_core::ViewKind::Welcome {
                    let new = build_view(&overview, window, cx);
                    pane.update(cx, |pane, cx| pane.replace_active(new, window, cx));
                } else {
                    self.open(&overview, window, cx);
                }
            }
            // A tab without a scope (Settings): the cluster new tabs open in.
            _ => show_scope(&cluster, &namespaces, cx),
        }
        cx.notify();
    }

    /// Picking a cluster while the pane only shows Welcome lands on that cluster's Overview:
    /// Welcome is for setting up, not for a connected cluster.
    fn active_context_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        if ActiveContext::follows_tab(cx)
            || !kubyl_core::ViewRegistry::is_registered(cx, &kubyl_core::ViewKind::Overview)
        {
            return;
        }
        let Some(cluster) = ActiveContext::global(cx)
            .cluster
            .as_ref()
            .map(|c| c.id.clone())
        else {
            return;
        };
        let pane = self.active_pane.clone();
        let items = pane.read(cx).items();
        let only_welcome = !items.is_empty()
            && items.iter().all(|item| {
                item.view_request(cx).map(|r| r.kind) == Some(kubyl_core::ViewKind::Welcome)
            });
        if !only_welcome {
            return;
        }
        let count = items.len();
        let request = ViewRequest::for_resource(
            kubyl_core::ViewKind::Overview,
            kubyl_core::ResourceRef::list(cluster, kubyl_core::Gvr::new("", "", ""), None),
        );
        self.open(&request, window, cx);
        pane.update(cx, |pane, cx| {
            for index in (0..count).rev() {
                pane.close(index, window, cx);
            }
        });
    }

    fn show_new_notifications(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let new: Vec<_> = NotificationCenter::global(cx)
            .since(self.toasts_shown)
            .cloned()
            .collect();
        for (id, notification) in new {
            kubyl_ui::show_notification(&notification, window, cx);
            self.toasts_shown = id;
        }
        cx.notify();
    }

    /// Whether a pane fills the window: no dock is on screen then, whatever `self.docks` says.
    fn zoomed(&self) -> bool {
        self.zoomed.as_ref().and_then(|z| z.upgrade()).is_some()
    }

    fn toggle_dock(&mut self, position: DockPosition, window: &mut Window, cx: &mut Context<Self>) {
        // A zoomed pane hides every dock, so the toggle reads "off": clicking it un-zooms and
        // shows the dock (instead of hiding one that was open before zooming).
        let zoomed = self.zoomed();
        let dock = match position {
            DockPosition::Left => &mut self.docks.sidebar,
            DockPosition::Right => &mut self.docks.right,
            DockPosition::Bottom => &mut self.docks.bottom,
        };
        dock.visible = zoomed || !dock.visible;
        let visible = dock.visible;
        if self.zoomed.take().and_then(|z| z.upgrade()).is_some() {
            for pane in self.center.panes() {
                pane.update(cx, |p, cx| p.set_zoomed(false, cx));
            }
        }
        // Moving focus away from a hidden dock keeps keyboard input working.
        let focus = match (position, visible) {
            (DockPosition::Left, true) => Some(self.sidebar.focus_handle(cx)),
            (DockPosition::Right, true) => Some(self.right_dock.focus_handle(cx)),
            (DockPosition::Bottom, true) => Some(self.bottom_dock.focus_handle(cx)),
            _ => None,
        };
        match focus {
            Some(focus) => focus.focus(window, cx),
            None => focus_pane(&self.active_pane, window, cx),
        }
        self.save_layout(window, cx);
        cx.notify();
    }

    fn active_tab_id(&self, cx: &App) -> Option<gpui::EntityId> {
        self.active_pane
            .read(cx)
            .active_item()
            .map(|item| item.entity_id())
    }

    /// Another tab became active: its selection, not the previous tab's, drives the Details
    /// panel and the actions. A view publishes its own again when it takes focus.
    fn active_tab_changed(&mut self, cx: &mut Context<Self>) {
        let active = self.active_tab_id(cx);
        if active == self.active_tab {
            return;
        }
        self.active_tab = active;
        if self.selection_tab.is_none() || self.selection_tab == active {
            return;
        }
        let this = cx.entity().downgrade();
        cx.defer(move |cx| {
            let stale = this
                .read_with(cx, |ws, _| {
                    ws.selection_tab.is_some() && ws.selection_tab != ws.active_tab
                })
                .unwrap_or(false);
            if stale {
                use kubyl_resources::selection::ResourceSelection;
                let caps = ResourceSelection::global(cx).caps.clone();
                ResourceSelection::set(
                    cx,
                    ResourceSelection {
                        items: Vec::new(),
                        caps,
                    },
                );
            }
        });
    }

    fn selection_changed(&mut self, key: Option<String>, cx: &mut Context<Self>) {
        if key.is_none() || key == self.last_selection {
            return;
        }
        self.last_selection = key;
        self.right_dock
            .update(cx, |dock, cx| dock.follow_selection("details", cx));
    }

    /// Shows the dock holding the panel `id`, activates the panel and focuses it.
    fn activate_dock_panel(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        for position in [DockPosition::Right, DockPosition::Bottom] {
            let dock = match position {
                DockPosition::Bottom => self.bottom_dock.clone(),
                _ => self.right_dock.clone(),
            };
            if !dock.update(cx, |dock, cx| dock.activate_panel(id, cx)) {
                continue;
            }
            let layout = match position {
                DockPosition::Bottom => &mut self.docks.bottom,
                _ => &mut self.docks.right,
            };
            let was_visible = std::mem::replace(&mut layout.visible, true);
            // A zoomed pane hides every dock, visible or not: un-zoom so the panel shows.
            let unzoomed = self.zoomed.take().and_then(|z| z.upgrade()).is_some();
            if unzoomed {
                for pane in self.center.panes() {
                    pane.update(cx, |p, cx| p.set_zoomed(false, cx));
                }
            }
            if !was_visible || unzoomed {
                self.save_layout(window, cx);
            }
            let focus = dock.read(cx).active_focus_handle(cx);
            focus.focus(window, cx);
            cx.notify();
            return;
        }
        tracing::warn!(panel = id, "no dock panel with this id");
    }

    fn rem_scale(window: &Window) -> f32 {
        f32::from(window.rem_size()) / 16.0
    }

    /// Reads dock sizes back from the resizable groups after the user dragged a handle.
    fn sync_dock_sizes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let scale = Self::rem_scale(window);
        let body = self.body_state.read(cx).sizes().clone();
        if let [sidebar, _] = body.as_slice()
            && self.docks.sidebar.visible
            && *sidebar > px(0.0)
        {
            self.docks.sidebar.size = f32::from(*sidebar) / scale;
        }
        let main = self.main_state.read(cx).sizes().clone();
        if let [_, right] = main.as_slice()
            && self.docks.right.visible
            && *right > px(0.0)
        {
            self.docks.right.size = f32::from(*right) / scale;
        }
        let center = self.center_state.read(cx).sizes().clone();
        if let [_, bottom] = center.as_slice()
            && self.docks.bottom.visible
            && *bottom > px(0.0)
        {
            self.docks.bottom.size = f32::from(*bottom) / scale;
        }
        // The cached sidebar repaints for its own notify; one from inside a draw (render_body)
        // may come too late for a resize that ended without a mouse-up.
        let sidebar_width = self.docks.sidebar.size * scale;
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.set_width(sidebar_width, cx));
        self.save_layout(window, cx);
    }

    fn save_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let bounds = window.bounds();
        let layout = WorkspaceLayout {
            window_size: Some((f32::from(bounds.size.width), f32::from(bounds.size.height))),
            window_maximized: window.is_maximized(),
            sidebar: self.docks.sidebar,
            right_dock: self.docks.right,
            bottom_dock: self.docks.bottom,
            center: self.center.layout(cx),
        };
        State::set(cx, &layout);
    }

    fn render_status_bar(&self, cx: &mut Context<Self>) -> StatusBar {
        let colors = cx.colors().clone();
        let context = ActiveContext::global(cx).clone();
        let connection = match &context.cluster {
            Some(cluster) => div()
                .flex()
                .items_center()
                .gap(u(5.0))
                .child(StatusDot::new(if cluster.connected {
                    colors.green
                } else {
                    colors.red
                }))
                .child(if cluster.connected {
                    "Connected"
                } else {
                    "Disconnected"
                })
                .into_any_element(),
            None => StatusBarText::new("No cluster")
                .icon(IconName::ShipWheel, None)
                .into_any_element(),
        };
        let mut bar = StatusBar::new().left(connection);
        for item in &self.status_left {
            bar = bar.left(item.clone());
        }
        for item in &self.status_right {
            bar = bar.right(item.clone());
        }
        bar.right(
            IconButton::new("toggle-bottom-dock", IconName::Terminal)
                .icon_size(12.0)
                .toggled(self.docks.bottom.visible && !self.zoomed())
                .on_click(|_, window, cx| window.dispatch_action(Box::new(ToggleBottomDock), cx)),
        )
    }

    /// The toolbar above the panes: the active tab's title, the scope as subtitle, ⌘K, the bell
    /// and the dock toggles.
    fn render_toolbar(&self, unread: usize, cx: &mut Context<Self>) -> WindowToolbar {
        let context = ActiveContext::global(cx).clone();
        let title = self
            .active_pane
            .read(cx)
            .active_item()
            .map(|item| item.title(cx))
            .unwrap_or_else(|| SharedString::new_static("Kubyl"));
        let subtitle = context.cluster.as_ref().map(|cluster| {
            let namespace = context.namespace.as_deref().unwrap_or("all namespaces");
            SharedString::from(format!("{} · {namespace}", cluster.name))
        });
        // What's on screen: a zoomed pane hides the sidebar (and with it the traffic lights'
        // space and, on Windows and Linux, the app menus) even when its dock is "visible".
        let zoomed = self.zoomed();
        let sidebar = self.docks.sidebar.visible && !zoomed;
        WindowToolbar::new(title)
            .subtitle(subtitle)
            .close_action(Box::new(CloseWindow))
            .unread(unread)
            .menu_button(
                (!cfg!(target_os = "macos") && !sidebar)
                    .then(|| kubyl_ui::app_menu_button(cx.colors()).into_any_element()),
            )
            .inset_traffic_lights(!sidebar)
            .end_child(
                IconButton::new("toggle-sidebar", IconName::Columns)
                    .icon_size(14.0)
                    .toggled(sidebar)
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(ToggleLeftDock), cx)),
            )
            .end_child(
                IconButton::new("toggle-right-dock", IconName::PanelRight)
                    .icon_size(14.0)
                    .toggled(self.docks.right.visible && !zoomed)
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(ToggleRightDock), cx)
                    }),
            )
    }

    fn render_body(
        &mut self,
        toolbar: WindowToolbar,
        status_bar: StatusBar,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let main_column = |content: AnyElement| {
            v_flex()
                .size_full()
                .min_w_0()
                .child(toolbar)
                .child(div().flex_1().min_h_0().flex().child(content))
                .child(status_bar)
        };
        if let Some(zoomed) = self.zoomed.as_ref().and_then(|z| z.upgrade()) {
            return main_column(div().size_full().child(zoomed).into_any_element())
                .into_any_element();
        }
        let scale = Self::rem_scale(window);
        let size = |dock: &DockLayout| -> Pixels { px(dock.size * scale) };
        let sidebar_width = self.docks.sidebar.size * scale;
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.set_width(sidebar_width, cx));
        let this = cx.entity().downgrade();
        let on_resize = move |_: &Entity<ResizableState>, window: &mut Window, cx: &mut App| {
            this.update(cx, |this, cx| this.sync_dock_sizes(window, cx))
                .ok();
        };
        let center = v_resizable("workspace-center")
            .with_state(&self.center_state)
            .on_resize(on_resize.clone())
            .child(resizable_panel().child(self.center.render()))
            .child(
                resizable_panel()
                    .size(size(&self.docks.bottom))
                    .size_range(px(120.0 * scale)..px(900.0 * scale))
                    .flex_none()
                    .visible(self.docks.bottom.visible)
                    .child(self.bottom_dock.clone()),
            );
        let main = h_resizable("workspace-main")
            .with_state(&self.main_state)
            .on_resize(on_resize.clone())
            .child(resizable_panel().child(center))
            .child(
                resizable_panel()
                    .size(size(&self.docks.right))
                    .size_range(px(220.0 * scale)..px(720.0 * scale))
                    .flex_none()
                    .visible(self.docks.right.visible)
                    .child(self.right_dock.clone()),
            );
        h_resizable("workspace-body")
            .with_state(&self.body_state)
            .on_resize(on_resize)
            .child(
                resizable_panel()
                    .size(size(&self.docks.sidebar))
                    .size_range(px(180.0 * scale)..px(640.0 * scale))
                    .flex_none()
                    .visible(self.docks.sidebar.visible)
                    // Cached: it repaints when one of its views notifies (or the window refreshes),
                    // not on every repaint of the panes, which redraw the whole window.
                    .child(
                        AnyView::from(self.sidebar.clone())
                            .cached(StyleRefinement::default().size_full()),
                    ),
            )
            .child(resizable_panel().child(main_column(main.into_any_element())))
            .into_any_element()
    }

    fn render_overlay(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let overlay = self.overlay.as_ref()?;
        let this = cx.entity().downgrade();
        let dismiss = move |_: &mut Window, cx: &mut App| {
            this.update(cx, |this, cx| {
                this.overlay = None;
                cx.notify();
            })
            .ok();
        };
        let close_button = {
            let dismiss = dismiss.clone();
            Button::new("close-overlay")
                .label("Close")
                .on_click(move |_, window, cx| dismiss(window, cx))
        };
        let colors = cx.colors().clone();
        Some(
            match overlay {
                Overlay::About => Modal::new("About Kubyl")
                    .child(
                        gpui::img("logo/png/app-icon-128.png")
                            .size(u(64.0))
                            .flex_none(),
                    )
                    .child(
                        div()
                            .text_color(colors.text)
                            .child(format!("Kubyl {}", env!("CARGO_PKG_VERSION"))),
                    )
                    .child("A native Kubernetes client, built with kube-rs and GPUI.")
                    .child(div().text_size(u(12.0)).text_color(colors.text_dim).child(
                        "Licensed under MIT OR Apache-2.0. IBM Plex (OFL), Lucide icons (ISC).",
                    ))
                    .footer(close_button)
                    .on_dismiss(dismiss),
                Overlay::Notifications => {
                    let recent: Vec<_> = NotificationCenter::global(cx)
                        .since(0)
                        .map(|(_, n)| n.clone())
                        .collect();
                    let mut modal = Modal::new("Notifications").width(520.0);
                    if recent.is_empty() {
                        modal = modal.child("No notifications yet.");
                    }
                    // Long messages (errors with URLs and contexts) wrap inside the dialog, and a
                    // long history scrolls instead of growing past the window.
                    let rows = recent.into_iter().rev().map(|notification| {
                        let color = match notification.level {
                            kubyl_core::NotificationLevel::Info => colors.accent,
                            kubyl_core::NotificationLevel::Success => colors.green,
                            kubyl_core::NotificationLevel::Warning => colors.yellow,
                            kubyl_core::NotificationLevel::Error => colors.red,
                        };
                        div()
                            .flex()
                            .items_start()
                            .gap(u(8.0))
                            // Centers the dot on the first line of text.
                            .child(div().flex_none().pt(u(6.0)).child(StatusDot::new(color)))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .when_some(notification.title, |this, title| {
                                        this.child(div().text_color(colors.text).child(title))
                                    })
                                    .child(div().w_full().child(notification.message)),
                            )
                    });
                    modal = modal.child(
                        v_flex()
                            .id("notification-history")
                            .max_h(u(420.0))
                            .overflow_y_scroll()
                            .gap(u(8.0))
                            .children(rows),
                    );
                    modal.footer(close_button).on_dismiss(dismiss)
                }
            }
            .into_any_element(),
        )
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        kubyl_ui::apply_zoom(window, cx);
        // Publish the active tab's view (the sidebar highlights it).
        let active = self
            .active_pane
            .read(cx)
            .active_item()
            .and_then(|item| item.view_request(cx));
        if kubyl_core::ActiveView::get(cx) != active.as_ref() {
            cx.defer(move |cx| cx.set_global(kubyl_core::ActiveView(active)));
        }
        // Panes showing different scopes name theirs in the tab bar.
        let panes = self.center.panes();
        let keys: Vec<_> = panes
            .iter()
            .filter_map(|pane| {
                pane.read(cx)
                    .active_item()
                    .and_then(|item| pane::scope_key(item, cx))
            })
            .collect();
        let differ = |part: fn(&(kubyl_core::ClusterId, String)) -> &str| {
            keys.iter().any(|k| part(k) != part(&keys[0]))
        };
        let (clusters, namespaces) = if panes.len() > 1 && !keys.is_empty() {
            (differ(|k| k.0.as_str()), differ(|k| k.1.as_str()))
        } else {
            (false, false)
        };
        let mixed = pane::MixedScopes {
            active: (clusters || namespaces).then(|| self.active_pane.entity_id()),
            focused: (panes.len() > 1).then(|| self.active_pane.entity_id()),
            clusters,
            namespaces,
        };
        if cx.try_global::<pane::MixedScopes>() != Some(&mixed) {
            cx.defer(move |cx| cx.set_global(mixed));
        }
        // And its namespaces (the scope card and the namespace picker show them).
        let namespaces = kubyl_core::TabNamespaces(
            self.active_pane
                .read(cx)
                .active_item()
                .and_then(|item| item.scope_namespaces(cx)),
        );
        if cx.try_global::<kubyl_core::TabNamespaces>() != Some(&namespaces) {
            cx.defer(move |cx| cx.set_global(namespaces));
        }
        self.active_tab_changed(cx);
        let colors = cx.colors().clone();
        let unread = NotificationCenter::global(cx)
            .latest_id()
            .saturating_sub(self.history_seen) as usize;
        let toolbar = self.render_toolbar(unread, cx);
        let status_bar = self.render_status_bar(cx);
        let body = self.render_body(toolbar, status_bar, window, cx);
        let overlay = self.render_overlay(cx);

        v_flex()
            .id("workspace")
            .key_context("Workspace")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .bg(colors.background)
            .text_color(colors.text)
            .font_family(kubyl_ui::fonts::UI)
            .text_size(u(kubyl_ui::sizes::UI_FONT))
            .on_action(kubyl_ui::copy_selected_text)
            .on_action(kubyl_ui::select_all_text)
            .on_action(cx.listener(|this, _: &ToggleLeftDock, window, cx| {
                this.toggle_dock(DockPosition::Left, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleRightDock, window, cx| {
                this.toggle_dock(DockPosition::Right, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleBottomDock, window, cx| {
                this.toggle_dock(DockPosition::Bottom, window, cx)
            }))
            .on_action(
                cx.listener(|this, action: &OpenView, window, cx| this.open(&action.0, window, cx)),
            )
            .on_action(cx.listener(|this, action: &ActivateDockPanel, window, cx| {
                this.activate_dock_panel(&action.0, window, cx)
            }))
            .on_action(cx.listener(|this, _: &CloseWindow, window, cx| {
                if this.may_close(window, cx) {
                    window.remove_window();
                }
            }))
            .on_action(cx.listener(|this, action: &ScopeActiveTab, window, cx| {
                this.scope_active_tab(action, window, cx)
            }))
            .on_action(|_: &ZoomIn, _, cx| kubyl_ui::zoom(cx, Some(1.0)))
            .on_action(|_: &ZoomOut, _, cx| kubyl_ui::zoom(cx, Some(-1.0)))
            .on_action(|_: &ResetZoom, _, cx| kubyl_ui::zoom(cx, None))
            .on_action(|_: &ToggleTheme, _, cx| {
                let dark = cx.global::<kubyl_ui::Theme>().dark;
                Settings::update::<AppearanceSettings>(cx, |s| {
                    s.theme = if dark {
                        ThemeChoice::Light
                    } else {
                        ThemeChoice::Dark
                    };
                });
            })
            .on_action(|_: &OpenSettings, window, cx| {
                window.dispatch_action(
                    Box::new(OpenView(ViewRequest::new(
                        crate::views::settings_view_kind(),
                    ))),
                    cx,
                );
            })
            .on_action(|_: &crate::app::OpenSettingsJson, _, cx| {
                crate::views::open_settings_json(cx)
            })
            // Kubeconfig files dropped anywhere on the window become sources.
            .on_drop(|paths: &ExternalPaths, _, cx| {
                kubyl_kube::ui::add_paths(paths.paths().to_vec(), cx)
            })
            // A mouse's back/forward buttons step through the active pane's tab history, like a
            // web browser.
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(|this, _, window, cx| {
                    let pane = this.active_pane.clone();
                    pane.update(cx, |pane, cx| {
                        pane.navigate(-1, window, cx);
                    });
                }),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                cx.listener(|this, _, window, cx| {
                    let pane = this.active_pane.clone();
                    pane.update(cx, |pane, cx| {
                        pane.navigate(1, window, cx);
                    });
                }),
            )
            .on_action(cx.listener(|this, _: &About, _, cx| {
                this.overlay = Some(Overlay::About);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ShowNotifications, _, cx| {
                this.history_seen = NotificationCenter::global(cx).latest_id();
                this.overlay = Some(Overlay::Notifications);
                cx.notify();
            }))
            .child(kubyl_ui::SelectionFrame)
            .child(div().flex_1().min_h_0().flex().child(body))
            .children(overlay)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use layout::PaneLayout;

    fn init(cx: &mut TestAppContext) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        cx.update(|cx| {
            kubyl_core::init(cx);
            kubyl_settings::init_with_dir(cx, dir.path());
            kubyl_ui::init(cx);
            crate::app::init(cx);
        });
        dir
    }

    fn open(cx: &mut TestAppContext, layout: WorkspaceLayout) -> gpui::WindowHandle<Workspace> {
        cx.add_window(|window, cx| Workspace::new(layout, window, cx))
    }

    #[gpui::test]
    fn default_layout_opens_the_welcome_tab(cx: &mut TestAppContext) {
        let _dir = init(cx);
        let window = open(cx, WorkspaceLayout::default());
        window
            .update(cx, |workspace, _, cx| {
                let pane = workspace.active_pane.read(cx);
                let titles: Vec<_> = pane.items().iter().map(|i| i.title(cx)).collect();
                assert_eq!(titles.len(), 1);
                assert_eq!(titles[0].as_ref(), "Welcome");
            })
            .unwrap();
    }

    /// Tabs whose cluster id changed (a context got grouped) are rebuilt with the new id and
    /// saved with it.
    #[gpui::test]
    fn tabs_follow_cluster_ids(cx: &mut TestAppContext) {
        use kubyl_core::{ClusterId, ClusterIds, Gvr, ResourceRef, ViewKind};
        let _dir = init(cx);
        let old = ClusterId::new("shop/c/u@/k");
        let tab = ViewRequest::for_resource(
            ViewKind::Custom("not-registered".into()),
            ResourceRef::list(old.clone(), Gvr::new("", "v1", "pods"), None),
        );
        let layout = WorkspaceLayout {
            center: PaneLayout::Pane {
                tabs: vec![tab],
                active: 0,
            },
            ..Default::default()
        };
        let window = open(cx, layout);
        let cluster_of = |cx: &mut TestAppContext| {
            window
                .update(cx, |workspace, _, cx| {
                    let pane = workspace.active_pane.read(cx);
                    pane.items()[0]
                        .view_request(cx)
                        .and_then(|r| r.target)
                        .map(|t| t.cluster)
                })
                .unwrap()
        };
        assert_eq!(cluster_of(cx), Some(old.clone()));
        cx.update(|cx| {
            ClusterIds::install(cx, |id, _| {
                if id.as_str() == "shop/c/u@/k" {
                    ClusterId::new("group:c,u@/k/")
                } else {
                    id.clone()
                }
            });
            ClusterIds::changed(cx);
        });
        cx.run_until_parked();
        assert_eq!(
            cluster_of(cx).map(|c| c.to_string()).as_deref(),
            Some("group:c,u@/k/")
        );
        window
            .update(cx, |workspace, _, cx| {
                let PaneLayout::Pane { tabs, .. } = workspace.center.layout(cx) else {
                    panic!("one pane");
                };
                assert_eq!(
                    tabs[0].target.as_ref().unwrap().cluster.as_str(),
                    "group:c,u@/k/"
                );
            })
            .unwrap();
    }

    /// A tab with unsaved changes (for `tabs_with_unsaved_changes_keep_their_view`).
    struct DirtyTab {
        request: ViewRequest,
        focus: gpui::FocusHandle,
    }

    impl gpui::Render for DirtyTab {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut Context<Self>,
        ) -> impl gpui::IntoElement {
            gpui::div().size_full().track_focus(&self.focus)
        }
    }

    impl gpui::Focusable for DirtyTab {
        fn focus_handle(&self, _: &App) -> gpui::FocusHandle {
            self.focus.clone()
        }
    }

    impl kubyl_core::TabView for DirtyTab {
        fn tab_title(&self, _: &App) -> gpui::SharedString {
            "dirty".into()
        }

        fn is_dirty(&self, _: &App) -> bool {
            true
        }

        fn view_request(&self, _: &App) -> Option<ViewRequest> {
            Some(self.request.clone())
        }
    }

    #[gpui::test]
    fn tabs_with_unsaved_changes_keep_their_view(cx: &mut TestAppContext) {
        use kubyl_core::{ClusterId, ClusterIds, Gvr, ResourceRef, ViewKind, ViewRegistry};
        let _dir = init(cx);
        cx.update(|cx| {
            ViewRegistry::register(cx, ViewKind::Custom("dirty".into()), |request, _, cx| {
                let request = request.clone();
                Some(Box::new(cx.new(|cx| DirtyTab {
                    request,
                    focus: cx.focus_handle(),
                })))
            });
        });
        let old = ClusterId::new("shop/c/u@/k");
        let tab = |kind: &str| {
            ViewRequest::for_resource(
                ViewKind::Custom(kind.into()),
                ResourceRef::list(old.clone(), Gvr::new("", "v1", "pods"), None),
            )
        };
        let layout = WorkspaceLayout {
            center: PaneLayout::Pane {
                tabs: vec![tab("dirty"), tab("not-registered")],
                active: 0,
            },
            ..Default::default()
        };
        let window = open(cx, layout);
        let items = |cx: &mut TestAppContext| {
            window
                .update(cx, |workspace, _, cx| {
                    workspace
                        .active_pane
                        .read(cx)
                        .items()
                        .iter()
                        .map(|i| {
                            (
                                i.entity_id(),
                                i.view_request(cx).unwrap().target.unwrap().cluster,
                            )
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap()
        };
        let before = items(cx);
        cx.update(|cx| {
            ClusterIds::install(cx, |id, _| {
                if id.as_str() == "shop/c/u@/k" {
                    ClusterId::new("group:c,u@/k/")
                } else {
                    id.clone()
                }
            });
            ClusterIds::changed(cx);
        });
        cx.run_until_parked();
        let after = items(cx);
        assert_eq!(
            after[0], before[0],
            "the dirty tab keeps its view and edits"
        );
        assert_ne!(after[1].0, before[1].0, "a clean tab is rebuilt");
        assert_eq!(after[1].1.as_str(), "group:c,u@/k/");
    }

    #[gpui::test]
    fn split_close_and_zoom(cx: &mut TestAppContext) {
        let _dir = init(cx);
        let window = open(cx, WorkspaceLayout::default());
        window
            .update(cx, |workspace, window, cx| {
                let first = workspace.active_pane.clone();
                workspace.split(&first, SplitAxis::Horizontal, window, cx);
                assert_eq!(workspace.center.panes().len(), 2);
                let second = workspace.active_pane.clone();
                assert_ne!(first, second);
                assert!(matches!(
                    workspace.center.layout(cx),
                    PaneLayout::Split {
                        axis: SplitAxis::Horizontal,
                        ..
                    }
                ));

                workspace.toggle_zoom(&second, cx);
                assert!(workspace.zoomed.is_some());
                workspace.toggle_zoom(&second, cx);
                assert!(workspace.zoomed.is_none());

                // Closing every tab of the new pane removes it from the split.
                second.update(cx, |pane, cx| {
                    while !pane.items().is_empty() {
                        pane.close(0, window, cx);
                    }
                });
            })
            .unwrap();
        cx.run_until_parked();
        window
            .update(cx, |workspace, _, cx| {
                assert_eq!(workspace.center.panes().len(), 1);
                assert!(matches!(
                    workspace.center.layout(cx),
                    PaneLayout::Pane { .. }
                ));
            })
            .unwrap();
    }

    /// A window as the app opens it (dialogs need `Root`) with a dirty tab after the welcome one.
    fn open_with_unsaved(
        cx: &mut TestAppContext,
    ) -> (gpui::AnyWindowHandle, Entity<Workspace>, EntityId) {
        let mut opened = None;
        let window = cx.add_window(|window, cx| {
            let workspace = cx.new(|cx| Workspace::new(WorkspaceLayout::default(), window, cx));
            opened = Some(workspace.clone());
            gpui_component::Root::new(workspace, window, cx)
        });
        let workspace = opened.unwrap();
        let id = window
            .update(cx, |_, window, cx| {
                let tab = cx.new(|cx| DirtyTab {
                    request: ViewRequest::new(kubyl_core::ViewKind::Custom("dirty".into())),
                    focus: cx.focus_handle(),
                });
                let id = tab.entity_id();
                let pane = workspace.read(cx).active_pane.clone();
                pane.update(cx, |pane, cx| {
                    pane.add_item(Box::new(tab), true, window, cx)
                });
                id
            })
            .unwrap();
        cx.run_until_parked();
        (window.into(), workspace, id)
    }

    fn has_tab(workspace: &Entity<Workspace>, id: EntityId, cx: &mut TestAppContext) -> bool {
        cx.read(|cx| {
            let pane = workspace.read(cx).active_pane.read(cx);
            pane.items().iter().any(|i| i.entity_id() == id)
        })
    }

    /// Clicks a button of the open dialog, once it has moved into place, and lets it close.
    fn click(cx: &mut gpui::VisualTestContext, id: &'static str) {
        let settle = |cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            cx.executor()
                .advance_clock(std::time::Duration::from_secs(1));
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
        };
        settle(cx);
        let bounds = cx
            .debug_bounds(id)
            .unwrap_or_else(|| panic!("no {id} button"));
        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        // The click may have closed the window.
        if !cx.windows().is_empty() {
            settle(cx);
        }
    }

    #[gpui::test]
    fn closing_an_unsaved_tab_asks_first(cx: &mut TestAppContext) {
        let _dir = init(cx);
        let (window, workspace, tab) = open_with_unsaved(cx);
        let mut visual = gpui::VisualTestContext::from_window(window, cx);

        visual.dispatch_action(CloseActiveTab);
        visual.run_until_parked();
        assert!(has_tab(&workspace, tab, &mut visual), "asked, not closed");
        click(&mut visual, "dialog-cancel");
        assert!(has_tab(&workspace, tab, &mut visual), "cancel keeps it");

        // Asked again after a cancel, and closed on yes.
        visual.dispatch_action(CloseActiveTab);
        click(&mut visual, "dialog-confirm");
        assert!(!has_tab(&workspace, tab, &mut visual));

        // A clean tab closes at once.
        visual.dispatch_action(CloseActiveTab);
        visual.run_until_parked();
        assert!(visual.read(|cx| workspace.read(cx).active_pane.read(cx).items().is_empty()));
    }

    #[gpui::test]
    fn closing_a_window_or_quitting_asks_about_unsaved_tabs(cx: &mut TestAppContext) {
        let _dir = init(cx);
        let (window, workspace, tab) = open_with_unsaved(cx);
        let mut visual = gpui::VisualTestContext::from_window(window, cx);

        // The window's close button, the menu and quitting; each may be cancelled.
        assert!(!visual.simulate_close(), "the close button is held back");
        click(&mut visual, "dialog-cancel");
        visual.dispatch_action(CloseWindow);
        click(&mut visual, "dialog-cancel");
        visual.dispatch_action(crate::app::Quit);
        click(&mut visual, "dialog-cancel");
        assert_eq!(visual.windows().len(), 1);
        assert!(has_tab(&workspace, tab, &mut visual));

        visual.dispatch_action(CloseWindow);
        click(&mut visual, "dialog-confirm");
        assert!(cx.windows().is_empty(), "closed on yes");
    }

    /// A tab that asks to be closed once `close` is set.
    struct Closable {
        focus: gpui::FocusHandle,
        close: bool,
    }

    impl Render for Closable {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    impl gpui::Focusable for Closable {
        fn focus_handle(&self, _: &App) -> gpui::FocusHandle {
            self.focus.clone()
        }
    }

    impl kubyl_core::TabView for Closable {
        fn tab_title(&self, _: &App) -> SharedString {
            "closable".into()
        }

        fn wants_close(&self, _: &App) -> bool {
            self.close
        }
    }

    #[gpui::test]
    fn tabs_that_want_to_close_are_closed(cx: &mut TestAppContext) {
        let _dir = init(cx);
        let window = open(cx, WorkspaceLayout::default());
        let tab = window
            .update(cx, |workspace, window, cx| {
                let tab = cx.new(|cx| Closable {
                    focus: cx.focus_handle(),
                    close: false,
                });
                workspace.active_pane.update(cx, |pane, cx| {
                    pane.add_item(Box::new(tab.clone()), true, window, cx)
                });
                tab
            })
            .unwrap();
        let count = |cx: &mut TestAppContext| {
            window
                .update(cx, |workspace, _, cx| {
                    workspace.active_pane.read(cx).items().len()
                })
                .unwrap()
        };
        cx.run_until_parked();
        let before = count(cx);
        tab.update(cx, |tab, cx| {
            tab.close = true;
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(count(cx), before - 1);
    }

    #[gpui::test]
    fn opening_the_same_view_twice_reuses_the_tab(cx: &mut TestAppContext) {
        let _dir = init(cx);
        let window = open(cx, WorkspaceLayout::default());
        window
            .update(cx, |workspace, window, cx| {
                let request = ViewRequest::new(kubyl_core::ViewKind::Overview);
                workspace.open(&request, window, cx);
                workspace.open(&request, window, cx);
                assert_eq!(workspace.active_pane.read(cx).items().len(), 2);
            })
            .unwrap();
    }

    /// A tab that shows exactly what its request says.
    struct Plain {
        request: ViewRequest,
        focus: gpui::FocusHandle,
    }

    impl Render for Plain {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    impl gpui::Focusable for Plain {
        fn focus_handle(&self, _: &App) -> gpui::FocusHandle {
            self.focus.clone()
        }
    }

    impl kubyl_core::TabView for Plain {
        fn tab_title(&self, _: &App) -> SharedString {
            "plain".into()
        }

        fn view_request(&self, _: &App) -> Option<ViewRequest> {
            Some(self.request.clone())
        }
    }

    /// Security, Events, Route flow…: one tab, which moves to the cluster and namespace asked
    /// for instead of a second tab opening.
    #[gpui::test]
    fn a_single_instance_view_moves_instead_of_opening_again(cx: &mut TestAppContext) {
        use kubyl_core::{ClusterId, Gvr, ResourceRef, ViewKind, ViewRegistry};
        let _dir = init(cx);
        let kind = ViewKind::Custom("single".into());
        cx.update(|cx| {
            ViewRegistry::register(cx, kind.clone(), |request, _, cx| {
                let request = request.clone();
                Some(Box::new(cx.new(|cx| Plain {
                    request,
                    focus: cx.focus_handle(),
                })))
            });
            ViewRegistry::register_single_instance(cx, kind.clone());
        });
        let window = open(cx, WorkspaceLayout::default());
        let request = |cluster: &str, namespace: Option<&str>| {
            ViewRequest::for_resource(
                kind.clone(),
                ResourceRef::list(
                    ClusterId::new(cluster),
                    Gvr::new("", "", ""),
                    namespace.map(str::to_string),
                ),
            )
        };
        window
            .update(cx, |workspace, window, cx| {
                workspace.open(&request("a", None), window, cx);
                let before = workspace.active_pane.read(cx).items().len();
                workspace.open(&request("b", Some("shop")), window, cx);
                workspace.open(&request("b", Some("blog")), window, cx);
                let pane = workspace.active_pane.read(cx);
                assert_eq!(pane.items().len(), before, "no second tab");
                let target = pane
                    .active_item()
                    .and_then(|i| i.view_request(cx))
                    .and_then(|r| r.target)
                    .unwrap();
                assert_eq!(target.cluster.as_str(), "b");
                assert_eq!(target.namespace.as_deref(), Some("blog"));
            })
            .unwrap();
    }

    /// A list-like tab: its request doesn't carry the namespaces it shows.
    struct Scoped {
        focus: gpui::FocusHandle,
        namespaces: Vec<String>,
    }

    impl Render for Scoped {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    impl gpui::Focusable for Scoped {
        fn focus_handle(&self, _: &App) -> gpui::FocusHandle {
            self.focus.clone()
        }
    }

    impl kubyl_core::TabView for Scoped {
        fn tab_title(&self, _: &App) -> SharedString {
            "scoped".into()
        }

        fn scope_namespaces(&self, _: &App) -> Option<Vec<String>> {
            Some(self.namespaces.clone())
        }

        fn set_scope_namespaces(
            &mut self,
            namespaces: Vec<String>,
            _: &mut Window,
            _: &mut Context<Self>,
        ) {
            self.namespaces = namespaces;
        }

        fn view_request(&self, _: &App) -> Option<ViewRequest> {
            Some(ViewRequest::new(kubyl_core::ViewKind::Table))
        }
    }

    /// Opening a list that is already open in another namespace (a namespace favorite, the
    /// sidebar's row while the title bar shows another namespace) re-scopes the open tab
    /// instead of leaving it in the old one.
    #[gpui::test]
    fn reopening_a_list_moves_its_tab_to_the_requested_namespace(cx: &mut TestAppContext) {
        let _dir = init(cx);
        let window = open(cx, WorkspaceLayout::default());
        let scoped = |namespace: &str, cx: &mut Context<Workspace>| {
            let namespaces = vec![namespace.to_string()];
            cx.new(|cx| Scoped {
                focus: cx.focus_handle(),
                namespaces,
            })
        };
        let (first, second) = window
            .update(cx, |workspace, window, cx| {
                let first = scoped("team-a", cx);
                let second = scoped("team-b", cx);
                workspace.active_pane.update(cx, |pane, cx| {
                    pane.add_item(Box::new(first.clone()), true, window, cx);
                    pane.add_item(Box::new(second.clone()), true, window, cx);
                });
                (first, second)
            })
            .unwrap();
        window
            .update(cx, |workspace, _, cx| {
                let pane = workspace.active_pane.read(cx);
                assert_eq!(pane.items().len(), 2, "Welcome and the reused tab");
                assert_eq!(pane.active_item().unwrap().entity_id(), first.entity_id());
                assert_eq!(first.read(cx).namespaces, ["team-b"]);
            })
            .unwrap();
        drop(second);
    }

    #[gpui::test]
    fn back_and_forward_follow_the_active_tab(cx: &mut TestAppContext) {
        let _dir = init(cx);
        let window = open(cx, WorkspaceLayout::default());
        let active_kind = |workspace: &Workspace, cx: &App| {
            workspace
                .active_pane
                .read(cx)
                .active_item()
                .and_then(|i| i.view_request(cx))
                .map(|r| r.kind)
        };
        window
            .update(cx, |workspace, window, cx| {
                workspace.open(
                    &ViewRequest::new(kubyl_core::ViewKind::Overview),
                    window,
                    cx,
                );
                workspace.open(&ViewRequest::new(kubyl_core::ViewKind::Events), window, cx);
                let pane = workspace.active_pane.clone();
                assert!(pane.update(cx, |p, cx| p.navigate(-1, window, cx)));
                assert_eq!(
                    active_kind(workspace, cx),
                    Some(kubyl_core::ViewKind::Overview)
                );
                // Closing the tab we came from doesn't lose it: forward reopens it.
                pane.update(cx, |p, cx| {
                    let events = p
                        .items()
                        .iter()
                        .position(|i| {
                            i.view_request(cx).map(|r| r.kind) == Some(kubyl_core::ViewKind::Events)
                        })
                        .unwrap();
                    p.close(events, window, cx);
                });
                assert!(pane.update(cx, |p, cx| p.navigate(1, window, cx)));
                assert_eq!(
                    active_kind(workspace, cx),
                    Some(kubyl_core::ViewKind::Events)
                );
                assert!(!pane.update(cx, |p, cx| p.navigate(1, window, cx)));
            })
            .unwrap();
    }

    #[gpui::test]
    fn dragging_tabs_reorders_and_moves_them(cx: &mut TestAppContext) {
        use kubyl_core::ViewKind;
        let _dir = init(cx);
        let window = open(cx, WorkspaceLayout::default());
        let kinds = |pane: &Entity<Pane>, cx: &App| -> Vec<ViewKind> {
            pane.read(cx)
                .items()
                .iter()
                .filter_map(|i| i.view_request(cx).map(|r| r.kind))
                .collect()
        };
        let dragged = |pane: &Entity<Pane>, index: usize, cx: &App| {
            pane::DraggedTab::new(pane.downgrade(), pane.read(cx).items()[index].entity_id())
        };
        let (first, second) = window
            .update(cx, |workspace, window, cx| {
                workspace.open(&ViewRequest::new(ViewKind::Overview), window, cx);
                workspace.open(&ViewRequest::new(ViewKind::Events), window, cx);
                let first = workspace.active_pane.clone();
                assert_eq!(
                    kinds(&first, cx),
                    [ViewKind::Welcome, ViewKind::Overview, ViewKind::Events]
                );

                // Onto another tab: takes its place. Onto the empty space: goes last.
                let drag = dragged(&first, 0, cx);
                first.update(cx, |p, cx| p.drop_tab(&drag, Some(2), window, cx));
                assert_eq!(
                    kinds(&first, cx),
                    [ViewKind::Overview, ViewKind::Events, ViewKind::Welcome]
                );
                assert_eq!(first.read(cx).active_item().unwrap().entity_id(), drag.item);
                let drag = dragged(&first, 0, cx);
                first.update(cx, |p, cx| p.drop_tab(&drag, None, window, cx));
                assert_eq!(
                    kinds(&first, cx),
                    [ViewKind::Events, ViewKind::Welcome, ViewKind::Overview]
                );

                // Into another pane (the split starts with a copy of Overview).
                workspace.split(&first, SplitAxis::Horizontal, window, cx);
                let second = workspace.active_pane.clone();
                let drag = dragged(&first, 0, cx);
                second.update(cx, |p, cx| p.drop_tab(&drag, Some(0), window, cx));
                assert_eq!(kinds(&first, cx), [ViewKind::Welcome, ViewKind::Overview]);
                assert_eq!(kinds(&second, cx), [ViewKind::Events, ViewKind::Overview]);
                assert_eq!(
                    second.read(cx).active_item().unwrap().entity_id(),
                    drag.item
                );

                // A view the pane already shows isn't duplicated.
                let drag = dragged(&first, 1, cx);
                second.update(cx, |p, cx| p.drop_tab(&drag, Some(0), window, cx));
                assert_eq!(kinds(&first, cx), [ViewKind::Welcome]);
                assert_eq!(kinds(&second, cx), [ViewKind::Overview, ViewKind::Events]);

                // Moving the last tab out removes the pane.
                let drag = dragged(&first, 0, cx);
                second.update(cx, |p, cx| p.drop_tab(&drag, None, window, cx));
                (first, second)
            })
            .unwrap();
        cx.run_until_parked();
        window
            .update(cx, |workspace, _, cx| {
                assert_eq!(workspace.center.panes(), std::slice::from_ref(&second));
                assert!(first.read(cx).items().is_empty());
                assert_eq!(
                    kinds(&second, cx),
                    [ViewKind::Overview, ViewKind::Events, ViewKind::Welcome]
                );
            })
            .unwrap();
    }

    #[gpui::test]
    fn dropping_onto_a_duplicate_keeps_unsaved_edits(cx: &mut TestAppContext) {
        let _dir = init(cx);
        let window = open(cx, WorkspaceLayout::default());
        window
            .update(cx, |workspace, window, cx| {
                // Nothing builds this kind: the split's copy is a clean placeholder.
                let request = ViewRequest::new(kubyl_core::ViewKind::Custom("unsaved".into()));
                let dirty = cx.new(|cx| DirtyTab {
                    request: request.clone(),
                    focus: cx.focus_handle(),
                });
                let dirty_id = dirty.entity_id();
                let first = workspace.active_pane.clone();
                first.update(cx, |p, cx| p.add_item(Box::new(dirty), true, window, cx));
                workspace.split(&first, SplitAxis::Horizontal, window, cx);
                let second = workspace.active_pane.clone();
                let copy_id = second.read(cx).active_item().unwrap().entity_id();
                assert_ne!(copy_id, dirty_id);

                let drag = pane::DraggedTab::new(first.downgrade(), dirty_id);
                second.update(cx, |p, cx| p.drop_tab(&drag, None, window, cx));
                let ids: Vec<_> = second
                    .read(cx)
                    .items()
                    .iter()
                    .map(|i| i.entity_id())
                    .collect();
                assert!(
                    ids.contains(&dirty_id) && !ids.contains(&copy_id),
                    "{ids:?}"
                );
            })
            .unwrap();
    }

    #[gpui::test]
    fn keymap_presets_name_existing_actions(cx: &mut TestAppContext) {
        let _dir = init(cx);
        cx.update(|cx| {
            for preset in [kubyl_keymap::Preset::Default, kubyl_keymap::Preset::K9s] {
                for source in kubyl_keymap::preset_sources(preset) {
                    let blocks = kubyl_keymap::parse_file(source).unwrap();
                    let mut errors = Vec::new();
                    let bindings =
                        kubyl_keymap::load_blocks(&blocks, kubyl_keymap::PRESET, cx, &mut errors);
                    assert!(errors.is_empty(), "{preset:?}: {errors:?}");
                    assert!(!bindings.is_empty());
                }
            }
        });
    }

    #[gpui::test]
    fn toggling_docks_persists_the_layout(cx: &mut TestAppContext) {
        let _dir = init(cx);
        let window = open(cx, WorkspaceLayout::default());
        window
            .update(cx, |workspace, window, cx| {
                workspace.toggle_dock(DockPosition::Bottom, window, cx);
                workspace.toggle_dock(DockPosition::Left, window, cx);
            })
            .unwrap();
        cx.update(|cx| {
            let saved = State::get::<WorkspaceLayout>(cx);
            assert!(saved.bottom_dock.visible);
            assert!(!saved.sidebar.visible);
        });
    }

    struct TestPanel;

    impl kubyl_core::DockPanel for TestPanel {
        fn id(&self) -> &'static str {
            "test-panel"
        }

        fn position(&self) -> DockPosition {
            DockPosition::Bottom
        }

        fn build(&self, _: &mut Window, cx: &mut App) -> Box<dyn TabHandle> {
            Box::new(cx.new(|cx| PlaceholderView::for_dock(DockPosition::Bottom, cx)))
        }
    }

    #[gpui::test]
    fn toggling_a_dock_while_zoomed_shows_it(cx: &mut TestAppContext) {
        let _dir = init(cx);
        let window = open(cx, WorkspaceLayout::default());
        window
            .update(cx, |workspace, window, cx| {
                assert!(workspace.docks.sidebar.visible);
                let pane = workspace.active_pane.clone();
                workspace.toggle_zoom(&pane, cx);
                // Zoomed, the sidebar is off screen (the toolbar makes room for the window
                // controls): its toggle un-zooms and keeps it visible instead of hiding it.
                assert!(workspace.zoomed());
                workspace.toggle_dock(DockPosition::Left, window, cx);
                assert!(!workspace.zoomed());
                assert!(workspace.docks.sidebar.visible);
                // Not zoomed, it toggles as before.
                workspace.toggle_dock(DockPosition::Left, window, cx);
                assert!(!workspace.docks.sidebar.visible);
            })
            .unwrap();
    }

    #[gpui::test]
    fn activating_a_dock_panel_shows_its_dock(cx: &mut TestAppContext) {
        let _dir = init(cx);
        cx.update(|cx| ChromeRegistry::add_dock_panel(cx, TestPanel));
        let window = open(cx, WorkspaceLayout::default());
        window
            .update(cx, |workspace, window, cx| {
                assert!(!workspace.docks.bottom.visible);
                workspace.activate_dock_panel("test-panel", window, cx);
                assert!(workspace.docks.bottom.visible);
                // Unknown ids leave the layout alone.
                workspace.activate_dock_panel("missing", window, cx);
                assert!(workspace.docks.bottom.visible);
                // A zoomed pane hides the dock even though it's visible: activating un-zooms.
                let pane = workspace.active_pane.clone();
                workspace.toggle_zoom(&pane, cx);
                assert!(workspace.zoomed.is_some());
                workspace.activate_dock_panel("test-panel", window, cx);
                assert!(workspace.zoomed.is_none());
            })
            .unwrap();
    }
}
