//! The Applications view (board 12): every Application of a cluster with sync and health, the
//! running operation, auto-sync, source, revision, destination (a link when it's one of your
//! contexts) and the last sync; filters by sync, health, project and destination; the details
//! dock follows the selection.

use std::ops::Range;
use std::sync::Arc;

use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, FontWeight, IntoElement, Render,
    ScrollStrategy, SharedString, Subscription, UniformListScrollHandle, Window, div, prelude::*,
    uniform_list,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use kubyl_core::actions::OpenView;
use kubyl_core::{
    ActionRegistry, ActiveContext, ClusterId, ColumnDef, ColumnWidth, Gvr, ResourceRef, TabView,
    ViewKind, ViewRequest,
};
use kubyl_kube::{ConnectionEvent, ConnectionManager};
use kubyl_resources::{ResourceSelection, ResourceStores, Selected, StoreHandle, StoreStatus};
use kubyl_ui::{
    ActiveColors, Colors, EmptyState, FilterChip, Icon, IconButton, IconName, KeyHints, StatusPill,
    dropdown_button, fonts, h_flex, kv_link, sizes, truncate_middle, u, v_flex,
};

use crate::actions::{self, APPS_CONTEXT};
use crate::apps::{self, AppRow, Filters};
use crate::model::{Health, SyncStatus};
use crate::nav::{self, Move, TABLE};
use crate::state::{self, ArgoCd};
use crate::widgets::{self, Clipped as _, Sort};

/// `ViewKind::Custom` of the Applications view.
pub const VIEW_KIND: &str = "argocd_apps";
const ROW_HEIGHT: f32 = 32.0;

/// Opens the Applications view of `cluster` (in `namespace`, else all namespaces).
pub fn open(cluster: &ClusterId, namespace: Option<String>, window: &mut Window, cx: &mut App) {
    let gvr = state::resource(cluster, "applications", cx)
        .map(|(gvr, _)| gvr)
        .unwrap_or_else(|| Gvr::new(crate::model::GROUP, "v1alpha1", "applications"));
    window.dispatch_action(
        Box::new(OpenView(ViewRequest::for_resource(
            ViewKind::Custom(VIEW_KIND.into()),
            ResourceRef::list(cluster.clone(), gvr, namespace),
        ))),
        cx,
    );
}

/// The text widths of the columns cut in the middle (`None` before the first layout).
struct Fit {
    name: Option<f32>,
    source: Option<f32>,
    destination: Option<f32>,
}

fn columns() -> Vec<ColumnDef> {
    let flex = |weight: f32, min: f32| ColumnWidth::Flex { weight, min };
    // Fits next to the details dock at 1440 px.
    vec![
        ColumnDef::new("name", "Name", flex(1.3, 112.0)),
        ColumnDef::new("project", "Project", ColumnWidth::Fixed(84.0)),
        ColumnDef::new("sync", "Sync", ColumnWidth::Fixed(110.0)),
        ColumnDef::new("health", "Health", ColumnWidth::Fixed(102.0)),
        ColumnDef::new("auto", "Auto", ColumnWidth::Fixed(56.0)),
        ColumnDef::new("source", "Source @ Target", flex(1.5, 120.0)),
        ColumnDef::new("revision", "Revision", ColumnWidth::Fixed(68.0)),
        ColumnDef::new("destination", "Destination", flex(1.0, 100.0)),
        ColumnDef::new("last", "Last", ColumnWidth::Fixed(58.0)),
    ]
}

pub struct AppsView {
    cluster: ClusterId,
    /// `None`: all namespaces.
    namespace: Option<String>,
    gvr: Option<Gvr>,
    stores: Vec<StoreHandle>,
    all: Vec<AppRow>,
    rows: Vec<AppRow>,
    filters: Filters,
    sort: Sort,
    selected: Option<Arc<str>>,
    filter_input: Entity<InputState>,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    _store_observers: Vec<Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl AppsView {
    pub fn new(target: ResourceRef, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter_input = cx.new(|cx| InputState::new(window, cx).placeholder("Filter"));
        let mut subscriptions = vec![cx.subscribe_in(
            &filter_input,
            window,
            |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.filters.text = input.read(cx).value().to_string();
                    this.refresh(cx);
                }
                InputEvent::PressEnter { .. } => this.focus.focus(window, cx),
                _ => {}
            },
        )];
        if let Some(manager) = ConnectionManager::try_global(cx) {
            let cluster = target.cluster.clone();
            subscriptions.push(cx.subscribe(&manager, move |this, _, event: &ConnectionEvent, cx| {
                if matches!(event, ConnectionEvent::DiscoveryChanged(id) | ConnectionEvent::StateChanged(id) if *id == cluster)
                {
                    this.sync_stores(cx);
                }
            }));
        }
        if let Some(argo) = ArgoCd::try_global(cx) {
            subscriptions.push(cx.observe(&argo, |this, _, cx| {
                // Detection finished: the fallback namespaces may be known now.
                this.sync_stores(cx);
                cx.notify();
            }));
        }
        let mut this = Self {
            cluster: target.cluster.clone(),
            namespace: target.namespace.clone(),
            gvr: None,
            stores: Vec::new(),
            all: Vec::new(),
            rows: Vec::new(),
            filters: Filters::default(),
            sort: Sort {
                column: "name".into(),
                ascending: true,
            },
            selected: None,
            filter_input,
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            _store_observers: Vec::new(),
            _subscriptions: subscriptions,
        };
        this.sync_stores(cx);
        this
    }

    /// Watches the Applications: all namespaces, or (when that's forbidden) the namespaces
    /// Argo CD manages.
    fn sync_stores(&mut self, cx: &mut Context<Self>) {
        let gvr = state::resource(&self.cluster, "applications", cx).map(|(gvr, _)| gvr);
        let Some(gvr) = gvr else {
            if self.gvr.take().is_some() || !self.stores.is_empty() {
                self.stores.clear();
                self._store_observers.clear();
                self.refresh(cx);
            }
            return;
        };
        let mut keys = vec![match &self.namespace {
            Some(ns) => apps::namespace_key(&self.cluster, &gvr, ns),
            None => apps::all_key(&self.cluster, &gvr),
        }];
        let forbidden = self
            .stores
            .first()
            .is_some_and(|s| matches!(s.read(cx).status(), StoreStatus::Forbidden));
        if forbidden && self.namespace.is_none() {
            let installs = ArgoCd::try_global(cx)
                .map(|a| a.read(cx).installs(&self.cluster))
                .unwrap_or_default();
            for install in installs.iter() {
                for ns in std::iter::once(&install.namespace).chain(install.app_namespaces.iter()) {
                    if !ns.contains('*') && !ns.contains('?') {
                        keys.push(apps::namespace_key(&self.cluster, &gvr, ns));
                    }
                }
            }
        }
        let current: Vec<_> = self
            .stores
            .iter()
            .map(|s| s.read(cx).key().clone())
            .collect();
        if self.gvr.as_ref() == Some(&gvr) && current == keys {
            return;
        }
        self.gvr = Some(gvr);
        self.stores = keys
            .into_iter()
            .map(|key| ResourceStores::acquire(cx, key))
            .collect();
        self._store_observers = self
            .stores
            .iter()
            .map(|store| {
                cx.observe(store.entity(), |this, store, cx| {
                    let forbidden = matches!(store.read(cx).status(), StoreStatus::Forbidden);
                    if forbidden && this.stores.len() == 1 {
                        this.sync_stores(cx);
                    }
                    this.refresh(cx);
                })
            })
            .collect();
        self.refresh(cx);
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let known = apps::known_clusters(cx);
        let mut seen = std::collections::HashSet::new();
        let mut all = Vec::new();
        for store in &self.stores {
            for object in store.read(cx).objects().values() {
                if let Some(row) = AppRow::new(object.clone(), &self.cluster, &known)
                    && seen.insert(row.key.clone())
                {
                    all.push(row);
                }
            }
        }
        self.all = all;
        let mut rows: Vec<AppRow> = self
            .all
            .iter()
            .filter(|r| self.filters.matches(r))
            .cloned()
            .collect();
        apps::sort_rows(&mut rows, &self.sort.column, self.sort.ascending);
        self.rows = rows;
        cx.notify();
    }

    /// `namespace/name` of the rows shown, in order.
    pub fn row_names(&self) -> Vec<String> {
        self.rows
            .iter()
            .map(|r| format!("{}/{}", r.namespace(), r.name()))
            .collect()
    }

    fn selected_index(&self) -> Option<usize> {
        let key = self.selected.as_ref()?;
        self.rows.iter().position(|r| &r.key == key)
    }

    fn row_ref(&self, row: &AppRow) -> Option<ResourceRef> {
        Some(ResourceRef::object(
            self.cluster.clone(),
            self.gvr.clone()?,
            Some(row.namespace().to_string()),
            row.name().to_string(),
        ))
    }

    fn select(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        self.selected = index.and_then(|i| self.rows.get(i)).map(|r| r.key.clone());
        if let Some(index) = index {
            self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
        }
        self.publish_selection(cx);
        cx.notify();
    }

    /// The details dock and the actions follow the selection.
    fn publish_selection(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self
            .selected_index()
            .and_then(|i| self.rows.get(i))
            .cloned()
        else {
            return;
        };
        let Some(target) = self.row_ref(&row) else {
            return;
        };
        let store = self
            .stores
            .iter()
            .find(|s| s.read(cx).get(&row.key).is_some())
            .map(|s| s.entity().clone());
        let caps = ConnectionManager::try_global(cx)
            .map(|m| m.read(cx).caps(&self.cluster))
            .unwrap_or_default();
        ResourceSelection::set(
            cx,
            ResourceSelection {
                items: vec![Selected {
                    target,
                    kind: "Application".into(),
                    object: Some(row.object.clone()),
                    store,
                }],
                caps,
            },
        );
    }

    fn move_selection(&mut self, movement: Move, cx: &mut Context<Self>) {
        let next = nav::step(self.selected_index(), self.rows.len(), movement);
        self.select(next, cx);
    }

    fn open_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self
            .selected_index()
            .and_then(|i| self.rows.get(i))
            .and_then(|r| self.row_ref(r))
        else {
            return;
        };
        actions::open_app(target, None, window, cx);
    }

    fn set_sort(&mut self, column: SharedString, cx: &mut Context<Self>) {
        if self.sort.column == column {
            self.sort.ascending = !self.sort.ascending;
        } else {
            self.sort = Sort {
                column,
                ascending: true,
            };
        }
        self.refresh(cx);
    }

    fn toggle_sync(&mut self, status: SyncStatus, cx: &mut Context<Self>) {
        if !self.filters.sync.remove(&status) {
            self.filters.sync.insert(status);
        }
        self.refresh(cx);
    }

    fn toggle_health(&mut self, health: Health, cx: &mut Context<Self>) {
        if !self.filters.health.remove(&health) {
            self.filters.health.insert(health);
        }
        self.refresh(cx);
    }

    fn status_label(&self, cx: &App) -> Option<String> {
        let store = self.stores.first()?.read(cx);
        match store.status() {
            StoreStatus::Waiting | StoreStatus::Loading => Some("Loading applications…".into()),
            StoreStatus::Forbidden if self.stores.len() == 1 => {
                Some("You may not list Applications here.".into())
            }
            StoreStatus::Unsupported => {
                Some("This cluster doesn't serve Argo CD Applications (anymore).".into())
            }
            StoreStatus::Error(err) => Some(format!("Watch failed: {err}")),
            _ => None,
        }
    }

    // ----- Rendering -----

    fn render_toolbar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let colors = cx.colors().clone();
        let (projects, destinations) = apps::choices(&self.all);
        let weak = cx.entity().downgrade();
        let dropdown = |id: &'static str,
                        label: &'static str,
                        current: Option<String>,
                        choices: Vec<String>,
                        set: fn(&mut Filters, Option<String>)| {
            let weak = weak.clone();
            let title = match &current {
                Some(value) => truncate_middle(value, 28),
                None => SharedString::from(label),
            };
            dropdown_button(id, title, None, &colors)
                .flex_none()
                .dropdown_menu(move |menu, _, _| {
                    let mut menu = menu.max_h(gpui::px(420.0)).scrollable(true);
                    let all = weak.clone();
                    menu = menu.item(
                        PopupMenuItem::new(format!("All {}", label.to_lowercase() + "s"))
                            .checked(current.is_none())
                            .on_click(move |_, _, cx| {
                                all.update(cx, |this, cx| {
                                    set(&mut this.filters, None);
                                    this.refresh(cx);
                                })
                                .ok();
                            }),
                    );
                    menu = menu.separator();
                    for choice in &choices {
                        let weak = weak.clone();
                        let value = choice.clone();
                        menu = menu.item(
                            PopupMenuItem::new(choice.clone())
                                .checked(current.as_deref() == Some(choice.as_str()))
                                .on_click(move |_, _, cx| {
                                    let value = value.clone();
                                    weak.update(cx, |this, cx| {
                                        set(&mut this.filters, Some(value));
                                        this.refresh(cx);
                                    })
                                    .ok();
                                }),
                        );
                    }
                    menu
                })
        };
        let project = dropdown(
            "argo-project",
            "Project",
            self.filters.project.clone(),
            projects,
            |f, v| f.project = v,
        );
        let destination = dropdown(
            "argo-destination",
            "Destination",
            self.filters.destination.clone(),
            destinations,
            |f, v| f.destination = v,
        );

        let api_state = ArgoCd::try_global(cx)
            .map(|a| a.read(cx).api_state(&self.cluster))
            .unwrap_or_default();
        let cluster = self.cluster.clone();
        let mode = super::mode_button("argo-apps-mode", &cluster, &api_state, cx);
        let ui_cluster = self.cluster.clone();
        let argo_ui = div()
            .id("argo-apps-ui")
            .tooltip(|window, cx| {
                gpui_component::tooltip::Tooltip::new("Open Argo CD UI").build(window, cx)
            })
            .child(
                IconButton::new("argo-apps-ui-button", IconName::Globe)
                    .icon_size(14.0)
                    .on_click(move |_, window, cx| actions::open_argo_ui(&ui_cluster, window, cx)),
            );
        let live = self.stores.first().map(|s| s.read(cx).status().clone());
        let live = widgets::live_indicator(live.as_ref());
        let chips = self.render_chips(window, cx);
        kubyl_ui::view_bar()
            .child(chips)
            .child(
                h_flex()
                    .flex_none()
                    .gap(u(2.0))
                    .child(project)
                    .child(destination)
                    .child(mode)
                    .child(argo_ui),
            )
            .child(div().flex_none().child(live))
    }

    fn render_chips(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let colors = cx.colors().clone();
        let scope: Vec<&AppRow> = self
            .all
            .iter()
            .filter(|r| self.filters.matches_scope(r))
            .collect();
        let total = scope.len();
        let counts = apps::counts(scope);
        let filtered = !self.filters.sync.is_empty() || !self.filters.health.is_empty();
        // Clips instead of drawing the filter under the menus when the pane is narrow.
        let mut row = h_flex()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .gap(u(6.0))
            .child(
                FilterChip::new("argo-all-chip", "All")
                    .count(total)
                    .selected(!filtered)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.filters.sync.clear();
                        this.filters.health.clear();
                        this.refresh(cx);
                    })),
            );
        for (status, count) in counts.sync {
            let selected = self.filters.sync.contains(&status);
            if count == 0 && !selected {
                continue;
            }
            let color = widgets::sync_color(status, &colors);
            let alert = (status == SyncStatus::OutOfSync && count > 0).then_some(color);
            row = row.child(
                FilterChip::new(
                    SharedString::from(format!("sync-chip-{}", status.label())),
                    status.label(),
                )
                .count(count)
                .dot(color)
                .alert(alert)
                .selected(selected)
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_sync(status, cx))),
            );
        }
        row = row.child(kubyl_ui::vsep(&colors));
        for (health, count) in counts.health {
            let selected = self.filters.health.contains(&health);
            if count == 0 && !selected {
                continue;
            }
            let color = widgets::health_color(health, &colors);
            let alert = (color == colors.red || color == colors.yellow).then_some(color);
            row = row.child(
                FilterChip::new(
                    SharedString::from(format!("health-chip-{}", health.label())),
                    health.label(),
                )
                .count(count)
                .dot(color)
                .alert(alert)
                .selected(selected)
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_health(health, cx))),
            );
        }
        let filter_focused = self
            .filter_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        row.child(kubyl_ui::vsep(&colors)).child(
            kubyl_ui::filter_field(filter_focused, &colors)
                .min_w(u(120.0))
                .overflow_hidden()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_color(colors.text)
                        .child(Input::new(&self.filter_input).appearance(false)),
                ),
        )
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let colors = cx.colors().clone();
        let sort = self.sort.clone();
        h_flex()
            .flex_none()
            .h(u(sizes::TABLE_HEADER))
            .px(u(16.0))
            .border_t_1()
            .border_b_1()
            .border_color(colors.border_variant)
            .text_size(u(11.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(colors.text_faint)
            .whitespace_nowrap()
            .overflow_hidden()
            .children(columns().into_iter().map(|def| {
                let id = def.id.clone();
                let sorted = (sort.column == def.id).then_some(sort.ascending);
                widgets::column_cell(&def).child(
                    h_flex()
                        .id(SharedString::from(format!("argo-sort-{id}")))
                        .gap(u(3.0))
                        .cursor_pointer()
                        .when(sorted.is_some(), |this| this.text_color(colors.text_muted))
                        .child(def.title.clone())
                        .when_some(sorted, |this, ascending| {
                            this.child(
                                Icon::new(if ascending {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ArrowUp
                                })
                                .size(10.0)
                                .color(colors.accent),
                            )
                        })
                        .on_click(cx.listener(move |this, _, _, cx| this.set_sort(id.clone(), cx))),
                )
            }))
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let colors = cx.colors().clone();
        let columns = columns();
        // Names, sources and destinations are cut in the middle to fit their column, from the
        // list's width at the last layout.
        let scale = f32::from(window.rem_size()) / 16.0;
        let list_width = f32::from(self.scroll.0.borrow().base_handle.bounds().size.width) / scale;
        let fit = Fit {
            name: widgets::column_width(&columns, "name", list_width),
            source: widgets::column_width(&columns, "source", list_width),
            destination: widgets::column_width(&columns, "destination", list_width),
        };
        let selected = self.selected_index();
        let own_namespaces: Vec<String> = ArgoCd::try_global(cx)
            .map(|a| {
                a.read(cx)
                    .installs(&self.cluster)
                    .iter()
                    .map(|i| i.namespace.clone())
                    .collect()
            })
            .unwrap_or_default();
        range
            .filter_map(|index| {
                let row = self.rows.get(index)?.clone();
                let element = widgets::row(
                    ("argo-app", index),
                    selected == Some(index),
                    ROW_HEIGHT,
                    &colors,
                )
                .children(columns.iter().map(|def| {
                    widgets::column_cell(def).child(self.cell(
                        &row,
                        def.id.as_ref(),
                        &own_namespaces,
                        &fit,
                        &colors,
                        cx,
                    ))
                }))
                .on_click(cx.listener(
                    move |this, event: &gpui::ClickEvent, window, cx| {
                        this.focus.focus(window, cx);
                        this.select(Some(index), cx);
                        if event.click_count() == 2 {
                            this.open_selected(window, cx);
                        }
                    },
                ));
                Some(element.into_any_element())
            })
            .collect()
    }

    fn cell(
        &self,
        row: &AppRow,
        column: &str,
        own_namespaces: &[String],
        fit: &Fit,
        colors: &Colors,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let app = &row.app;
        match column {
            "name" => {
                let foreign = !own_namespaces.is_empty()
                    && !own_namespaces.iter().any(|n| n == row.namespace());
                // 12 px mono, about 7.2 px a character.
                let max = fit.name.map_or(40, |w| widgets::chars_in(w, 7.2));
                h_flex()
                    .min_w_0()
                    .gap(u(4.0))
                    .font_family(fonts::MONO)
                    .text_size(u(12.0))
                    // The name wins; the namespace gives way.
                    .child(
                        div()
                            .flex_shrink_0()
                            .max_w_full()
                            .clipped()
                            .child(truncate_middle(row.name(), max)),
                    )
                    .when(foreign, |this| {
                        this.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_color(colors.text_dim)
                                .child(format!("· {}", row.namespace())),
                        )
                    })
                    .into_any_element()
            }
            "project" => div()
                .truncate()
                .text_color(colors.text_muted)
                .child(row.project().to_string())
                .into_any_element(),
            "sync" => match app.activity() {
                Some(activity) => kubyl_ui::Pill::new(activity.label(), kubyl_core::Tone::Warning)
                    .icon(IconName::RefreshCw)
                    .into_any_element(),
                None => StatusPill::new(app.sync().label(), widgets::sync_tone(app.sync()))
                    .into_any_element(),
            },
            "health" => StatusPill::new(app.health().label(), widgets::health_tone(app.health()))
                .into_any_element(),
            "auto" => {
                let policy = app.policy();
                if policy.auto_sync() {
                    // Auto-sync, then prune and self-heal when they're on; each says what it
                    // is on hover.
                    let flag = |id: &'static str, icon: IconName, tip: &'static str| {
                        div()
                            .id(id)
                            .flex_none()
                            .child(Icon::new(icon).size(12.0).color(colors.text_muted))
                            .tooltip(move |window, cx| {
                                gpui_component::tooltip::Tooltip::new(tip).build(window, cx)
                            })
                    };
                    h_flex()
                        .gap(u(5.0))
                        .child(
                            div()
                                .id("auto")
                                .flex_none()
                                .child(
                                    Icon::new(IconName::RefreshCw)
                                        .size(12.0)
                                        .color(colors.green),
                                )
                                .tooltip(|window, cx| {
                                    gpui_component::tooltip::Tooltip::new("Auto-sync")
                                        .build(window, cx)
                                }),
                        )
                        .when(policy.prune(), |this| {
                            this.child(flag("prune", IconName::Trash, "Prune"))
                        })
                        .when(policy.self_heal(), |this| {
                            this.child(flag("self-heal", IconName::Shield, "Self-heal"))
                        })
                        .into_any_element()
                } else {
                    div()
                        .text_size(u(11.5))
                        .text_color(colors.text_faint)
                        .child("Manual")
                        .into_any_element()
                }
            }
            "source" => {
                let (what, target) = row
                    .source
                    .split_once(" @ ")
                    .map(|(a, b)| (a.to_string(), Some(b.to_string())))
                    .unwrap_or((row.source.clone(), None));
                // 11.5 px mono is about 6.9 px a character; "@ HEAD" (12 px UI) keeps its room.
                let target_px = target
                    .as_ref()
                    .map_or(0.0, |t| 4.0 + (t.chars().count() + 2) as f32 * 7.0);
                let max = fit
                    .source
                    .map_or(40, |w| widgets::chars_in((w - target_px).max(0.0), 6.9));
                h_flex()
                    .min_w_0()
                    .gap(u(4.0))
                    .child(
                        div()
                            .min_w_0()
                            .clipped()
                            .font_family(fonts::MONO)
                            .text_size(u(11.5))
                            .child(truncate_middle(&what, max)),
                    )
                    .when_some(target, |this, target| {
                        this.child(
                            div()
                                .flex_none()
                                .text_size(u(12.0))
                                .text_color(colors.text_dim)
                                .child(format!("@ {target}")),
                        )
                    })
                    .into_any_element()
            }
            "revision" => widgets::mono(row.revision.clone()),
            "destination" => {
                // 13 px UI text, about 7 px a character.
                let max = fit.destination.map_or(32, |w| widgets::chars_in(w, 7.0));
                match row.destination_cluster.clone() {
                    Some(cluster) => {
                        let namespace = app.spec.destination.namespace.clone();
                        kv_link(
                            SharedString::from(format!("argo-dest-{}", row.key)),
                            truncate_middle(&row.destination, max),
                            colors,
                            move |_, window, cx| {
                                super::open_destination(&cluster, namespace.clone(), window, cx)
                            },
                        )
                        .clipped()
                        .into_any_element()
                    }
                    None => div()
                        .clipped()
                        .min_w_0()
                        .text_color(colors.text_muted)
                        .child(truncate_middle(&row.destination, max))
                        .into_any_element(),
                }
            }
            "last" => match app.last_result() {
                Some((phase, at)) => h_flex()
                    .gap(u(5.0))
                    .text_size(u(12.0))
                    .text_color(colors.text_muted)
                    .child(widgets::result_icon(phase, colors).size(12.0))
                    .child(widgets::age_of(at))
                    .into_any_element(),
                None => div()
                    .text_color(colors.text_faint)
                    .child("—")
                    .into_any_element(),
            },
            _ => {
                let _ = cx;
                div().into_any_element()
            }
        }
    }
}

impl Focusable for AppsView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TabView for AppsView {
    fn tab_title(&self, _: &App) -> SharedString {
        "Applications".into()
    }

    fn tab_icon(&self, _: &App) -> Option<SharedString> {
        Some(IconName::Layers.path())
    }

    fn tab_dot(&self, cx: &App) -> Option<gpui::Hsla> {
        // The cluster's color when it isn't the active one.
        let active = ActiveContext::global(cx)
            .cluster
            .as_ref()
            .map(|c| c.id.clone());
        (active.as_ref() != Some(&self.cluster))
            .then(|| ConnectionManager::try_global(cx).map(|m| m.read(cx).color(&self.cluster, cx)))
            .flatten()
    }

    fn view_request(&self, _: &App) -> Option<ViewRequest> {
        let gvr = self
            .gvr
            .clone()
            .unwrap_or_else(|| Gvr::new(crate::model::GROUP, "v1alpha1", "applications"));
        Some(ViewRequest::for_resource(
            ViewKind::Custom(VIEW_KIND.into()),
            ResourceRef::list(self.cluster.clone(), gvr, self.namespace.clone()),
        ))
    }
}

impl Render for AppsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let toolbar = self.render_toolbar(window, cx);
        let header = self.render_header(cx);
        let status = self.status_label(cx);
        let body = if self.rows.is_empty() {
            let message = status.unwrap_or_else(|| {
                if self.all.is_empty() {
                    match &self.namespace {
                        Some(ns) => format!("No Applications in {ns}."),
                        None => "No Applications.".into(),
                    }
                } else {
                    "No Applications match the filters.".into()
                }
            });
            EmptyState::new(message).into_any_element()
        } else {
            uniform_list(
                "argo-apps-rows",
                self.rows.len(),
                cx.processor(|this, range: Range<usize>, window, cx| {
                    this.render_rows(range, window, cx)
                }),
            )
            .flex_1()
            .track_scroll(&self.scroll)
            .into_any_element()
        };
        let mut hints: Vec<(SharedString, SharedString)> = vec![("enter".into(), "Open".into())];
        hints.extend(ActionRegistry::global(cx).hints(APPS_CONTEXT));
        hints.push(("/".into(), "Filter".into()));
        v_flex()
            .key_context(APPS_CONTEXT)
            .size_full()
            .bg(colors.background)
            .text_color(colors.text)
            .on_action(cx.listener(|this, _: &super::FocusFilter, window, cx| {
                let focus = this.filter_input.read(cx).focus_handle(cx);
                focus.focus(window, cx);
            }))
            .child(toolbar)
            .child(
                v_flex()
                    .id("argo-apps-table")
                    .key_context(TABLE)
                    .track_focus(&self.focus)
                    .flex_1()
                    .min_h_0()
                    .on_action(cx.listener(|this, _: &nav::SelectNext, _, cx| {
                        this.move_selection(Move::Next, cx)
                    }))
                    .on_action(cx.listener(|this, _: &nav::SelectPrevious, _, cx| {
                        this.move_selection(Move::Previous, cx)
                    }))
                    .on_action(cx.listener(|this, _: &nav::SelectFirst, _, cx| {
                        this.move_selection(Move::First, cx)
                    }))
                    .on_action(cx.listener(|this, _: &nav::SelectLast, _, cx| {
                        this.move_selection(Move::Last, cx)
                    }))
                    .on_action(cx.listener(|this, _: &nav::SelectPageDown, _, cx| {
                        this.move_selection(Move::PageDown, cx)
                    }))
                    .on_action(cx.listener(|this, _: &nav::SelectPageUp, _, cx| {
                        this.move_selection(Move::PageUp, cx)
                    }))
                    .on_action(cx.listener(|this, _: &nav::Confirm, window, cx| {
                        this.open_selected(window, cx)
                    }))
                    .child(header)
                    .child(body),
            )
            .child(KeyHints::new(hints))
            .font_family(fonts::UI)
    }
}
