//! The resource list (board 1 · Pods): a live, virtualized table of any kind.
//!
//! A list has one or more *sources*, each a shared watch ([`kubyl_resources::ResourceStores`]):
//! - one cluster, one namespace (or all namespaces, or a cluster-scoped kind): one source;
//! - several namespaces: one cluster-wide source filtered client-side when the user may list
//!   across namespaces, else one source per namespace;
//! - the Favorites workspace: one source per favorite, across clusters, with a cluster column.
//!
//! Kinds with a hand-written column set watch full objects. Everything else watches metadata
//! only and gets its columns from the server-side `Table` (CRD printer columns), refetched at
//! most once per second while objects change.

mod rows;
mod table;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, IntoElement, KeyBinding,
    KeyContext, Pixels, Render, SharedString, Subscription, Task, UniformListScrollHandle, Window,
    actions, prelude::*,
};
use gpui_component::input::{InputEvent, InputState};
use kubyl_core::{
    ActionRegistry, ActionSpec, ActiveContext, CellValue, ClusterId, ColumnDef, ColumnProvider,
    ColumnWidth, Gvr, Notification, NotificationCenter, ResourceColumns, ResourceRef, TabContext,
    TabNamespace, TabView, ViewKind, ViewRequest,
};
use kubyl_kube::access::AccessQuery;
use kubyl_kube::{ConnectionEvent, ConnectionManager};
use kubyl_resources::columns::RelatedIndex;
use kubyl_resources::table::ServerTable;
use kubyl_resources::{
    Filter, ResourceSelection, ResourceStores, Selected, StoreHandle, StoreKey, StoreMode,
    StoreStatus, format,
};
use kubyl_settings::{State, StateSection};
use kubyl_ui::IconName;
use serde::{Deserialize, Serialize};

use crate::catalog;
use crate::favorites::{self, Favorites};
use crate::rbac::{RBAC_RETRY, RbacRequests};
pub use rows::{Row, RowId, SortKey, natural_cmp};

actions!(
    resource_list,
    [
        SelectNext,
        SelectPrevious,
        SelectFirst,
        SelectLast,
        SelectPageDown,
        SelectPageUp,
        ExtendNext,
        ExtendPrevious,
        ToggleMark,
        SelectAll,
        OpenSelected,
        FocusFilter,
        FocusTable,
        ToggleWide,
        /// Copies the selected text, else the names of the selected rows.
        CopySelection,
    ]
);

/// Key context of the table; resource actions bind in it (plus `kind == Pod` etc.).
pub const CONTEXT: &str = "ResourceList";
const FILTER_CONTEXT: &str = "ResourceFilter";
const PAGE: usize = 20;
/// Minimum time between two server-side table fetches of one source.
const TABLE_REFRESH: Duration = Duration::from_secs(1);

pub(crate) fn init(cx: &mut App) {
    let list = Some(CONTEXT);
    cx.bind_keys([
        KeyBinding::new("down", SelectNext, list),
        KeyBinding::new("j", SelectNext, list),
        KeyBinding::new("up", SelectPrevious, list),
        KeyBinding::new("k", SelectPrevious, list),
        KeyBinding::new("home", SelectFirst, list),
        KeyBinding::new("g g", SelectFirst, list),
        KeyBinding::new("end", SelectLast, list),
        KeyBinding::new("shift-g", SelectLast, list),
        KeyBinding::new("pagedown", SelectPageDown, list),
        KeyBinding::new("ctrl-f", SelectPageDown, list),
        KeyBinding::new("pageup", SelectPageUp, list),
        KeyBinding::new("ctrl-b", SelectPageUp, list),
        KeyBinding::new("shift-down", ExtendNext, list),
        KeyBinding::new("shift-j", ExtendNext, list),
        KeyBinding::new("shift-up", ExtendPrevious, list),
        KeyBinding::new("shift-k", ExtendPrevious, list),
        KeyBinding::new("enter", OpenSelected, list),
        kubyl_core::keys::binding("secondary-c", CopySelection, list, cx),
        KeyBinding::new("escape", FocusTable, Some(FILTER_CONTEXT)),
        KeyBinding::new("down", FocusTable, Some(FILTER_CONTEXT)),
    ]);
    // In the registry so the palette's `>` mode finds them (the registry also binds the keys).
    for (spec, keys) in [
        (
            ActionSpec::new("List: Filter", FocusFilter).hint("Filter"),
            "/",
        ),
        (ActionSpec::new("List: Mark Row", ToggleMark), "space"),
        (
            ActionSpec::new("List: Select All", SelectAll),
            "secondary-a",
        ),
        (
            ActionSpec::new("List: Toggle Wide Columns", ToggleWide),
            "ctrl-w",
        ),
    ] {
        ActionRegistry::register(cx, spec.bind(keys, list));
    }
    // No default key: the palette and the table's menu offer it.
    ActionRegistry::register(
        cx,
        ActionSpec::new("List: Export CSV", kubyl_core::actions::ExportCsv).in_context(CONTEXT),
    );
}

/// Replaces the filter of the focused list (the palette's `/` mode).
#[derive(Clone, Debug, PartialEq, Deserialize, schemars::JsonSchema, gpui::Action)]
#[action(namespace = resource_list)]
pub struct SetFilter {
    pub query: String,
}

/// Hidden columns and the wide toggle, per kind (`state.json` → `lists`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct ListPrefs {
    hidden: Vec<String>,
    wide: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct ListsState {
    kinds: std::collections::BTreeMap<String, ListPrefs>,
}

impl StateSection for ListsState {
    const KEY: &'static str = "lists";
}

/// What one source watches.
#[derive(Clone, Debug, PartialEq)]
struct ScopeSpec {
    cluster: ClusterId,
    namespace: Option<String>,
    labels: Option<String>,
    /// Client-side namespace filter for a cluster-wide watch of several namespaces.
    only: Option<Vec<String>>,
    /// Favorite label shown in the cluster column.
    label: Option<SharedString>,
    mode: StoreMode,
}

#[derive(Default)]
struct TableFetch {
    in_flight: bool,
    dirty: bool,
    last: Option<Instant>,
    task: Option<Task<()>>,
}

struct Source {
    spec: ScopeSpec,
    /// The resolved resource on this cluster (version from discovery).
    gvr: Gvr,
    kind: Option<String>,
    store: StoreHandle,
    table: Option<Arc<ServerTable>>,
    table_error: Option<String>,
    fetch: TableFetch,
    _observe: Subscription,
}

/// The watches of another kind that a shown column needs (a policy's bindings, the claims
/// holding a slice's devices: `kubyl_resources::columns::RELATED_COLUMNS`), one set per source,
/// and the index the cells look up, rebuilt when one of the stores changes.
struct RelatedSource {
    spec: RelatedSpec,
    stores: Vec<StoreHandle>,
    /// The stores' generations `index` was built from.
    built: Vec<u64>,
    index: RelatedIndex,
    _observers: Vec<Subscription>,
}

/// What a [`RelatedSource`] watches.
#[derive(Clone, Debug, PartialEq)]
struct RelatedSpec {
    source: usize,
    /// The source's cluster and namespace scope: a change rebuilds the watches.
    cluster: ClusterId,
    scope: Option<String>,
    kind: String,
    column: &'static str,
    gvr: Gvr,
    /// One watch per namespace; `None`: one watch in the source's scope (the whole cluster for
    /// a cluster-scoped related kind).
    namespaces: Option<Vec<String>>,
}

/// Above this many namespaces with rows, a per-row-namespace related column watches the whole
/// cluster instead of each namespace.
const RELATED_NAMESPACES_MAX: usize = 10;

/// How the list's columns are produced.
#[derive(Clone)]
enum Columns {
    Provider(Arc<dyn ColumnProvider>),
    Server,
}

/// Single cluster, or the Favorites workspace.
#[derive(Clone, Debug, PartialEq)]
enum Mode {
    Cluster(ClusterId),
    Favorites,
}

struct Resize {
    column: SharedString,
    start_x: Pixels,
    start_width: f32,
}

pub struct ResourceListView {
    mode: Mode,
    /// The requested resource (group + plural; the version is resolved per cluster).
    gvr: Gvr,
    kind: Option<String>,
    namespaced: bool,
    /// Selected namespaces (cluster mode). Empty: all namespaces.
    namespaces: Vec<String>,
    sources: Vec<Source>,
    related: Vec<RelatedSource>,
    columns_source: Columns,
    columns: Vec<ColumnDef>,
    rows: Vec<rows::Row>,
    failing: usize,
    /// Pods per status chip (before the chip filter), and the chip that filters the rows.
    pub(crate) pod_counts: PodCounts,
    pub(crate) pod_filter: Option<PodBucket>,
    /// The cluster has no metrics source: the CPU and Memory columns are hidden.
    pub(crate) no_metrics: bool,
    sort: Option<(SharedString, bool)>,
    sort_cache: HashMap<RowId, (usize, SortKey)>,
    name_keys: HashMap<RowId, Arc<rows::NameKey>>,
    /// Per object version: failing, and the pod's status chip.
    health: HashMap<RowId, (usize, bool, Option<PodBucket>)>,
    filter_input: Entity<InputState>,
    filter: Filter,
    filter_error: Option<String>,
    selected: Option<RowId>,
    selected_index: Option<usize>,
    marked: HashSet<RowId>,
    anchor: Option<usize>,
    prefs: ListPrefs,
    widths: HashMap<SharedString, f32>,
    resize: Option<Resize>,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    rbac_requested: RbacRequests,
    /// The first row was selected automatically once.
    auto_selected: bool,
    /// The cells of the last render, compared once a second to repaint the ones that follow
    /// the clock (Age, Last seen) when their text changes, and only then.
    pub(crate) shown: Option<ShownCells>,
    /// The window this list lives in, for work that finishes later and needs it.
    window_handle: gpui::AnyWindowHandle,
    _ticker: Task<()>,
    _subscriptions: Vec<Subscription>,
}

/// What a cell shows, comparable: a button without its action.
pub(crate) type ShownCell = kubyl_base::columns::CellValue<(
    SharedString,
    Option<SharedString>,
    Option<SharedString>,
    bool,
    bool,
)>;

pub(crate) fn shown_cell(value: &CellValue) -> ShownCell {
    value
        .clone()
        .map_buttons(|b| (b.label, b.icon, b.tooltip, b.active, b.link))
}

/// The rows and columns of the last render and their cells, row by row.
pub(crate) struct ShownCells {
    pub(crate) range: std::ops::Range<usize>,
    pub(crate) columns: Vec<ColumnDef>,
    pub(crate) cells: Vec<ShownCell>,
}

/// Opens the list of `gvr` in `cluster` (in `namespace`, else the active one) with `filter`
/// applied, e.g. a workload's label selector to show its pods.
pub fn open_filtered(
    cluster: ClusterId,
    gvr: Gvr,
    namespace: Option<String>,
    filter: String,
    window: &mut Window,
    cx: &mut App,
) {
    cx.set_global(PendingFilter(Some((cluster.clone(), gvr.clone(), filter))));
    window.dispatch_action(
        Box::new(kubyl_core::actions::OpenView(ViewRequest::for_resource(
            ViewKind::Table,
            ResourceRef::list(cluster, gvr, namespace),
        ))),
        cx,
    );
}

/// A filter to apply to the next list that opens for `(cluster, gvr)` (favorites with a label
/// selector).
#[derive(Default)]
pub(crate) struct PendingFilter(pub Option<(ClusterId, Gvr, String)>);

impl gpui::Global for PendingFilter {}

impl ResourceListView {
    /// A list of `target.gvr` in `target.cluster`. `target.namespace` preselects a namespace;
    /// otherwise the active namespace is used when this is the active cluster.
    pub fn new(target: ResourceRef, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let namespaces = match &target.namespace {
            Some(ns) => vec![ns.clone()],
            None => {
                let active = ActiveContext::global(cx);
                if active.cluster.as_ref().map(|c| &c.id) == Some(&target.cluster) {
                    active.namespace.iter().map(|n| n.to_string()).collect()
                } else {
                    Vec::new()
                }
            }
        };
        let mut this = Self::build(
            Mode::Cluster(target.cluster.clone()),
            target.gvr,
            window,
            cx,
        );
        this.namespaces = namespaces;
        let pending = cx
            .try_global::<PendingFilter>()
            .and_then(|p| p.0.clone())
            .filter(|(c, g, _)| c == &target.cluster && g.resource == this.gvr.resource);
        if let Some((_, _, filter)) = pending {
            cx.set_global(PendingFilter(None));
            this.filter_input
                .update(cx, |input, cx| input.set_value(filter.clone(), window, cx));
            this.set_filter(&filter);
        }
        this.resolve_kind(cx);
        this.sync_sources(window, cx);
        this
    }

    /// The Favorites workspace: `gvr` in every favorite, merged, with a cluster column.
    pub fn favorites(gvr: Gvr, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::build(Mode::Favorites, gvr, window, cx);
        let favorites = Favorites::global(cx);
        this._subscriptions
            .push(cx.observe_in(&favorites, window, |this, _, window, cx| {
                this.sync_sources(window, cx)
            }));
        this.resolve_kind(cx);
        this.sync_sources(window, cx);
        this
    }

    fn build(mode: Mode, gvr: Gvr, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter_input = cx.new(|cx| InputState::new(window, cx).placeholder("Filter"));
        let mut subscriptions = vec![
            cx.subscribe_in(
                &filter_input,
                window,
                |this, input, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => {
                        let text = input.read(cx).value().to_string();
                        this.set_filter(&text);
                        this.refresh_rows(window, cx);
                    }
                    InputEvent::PressEnter { .. } => this.focus.focus(window, cx),
                    _ => {}
                },
            ),
            cx.observe_global_in::<ActiveContext>(window, |this, window, cx| {
                this.active_context_changed(window, cx)
            }),
            cx.observe_global_in::<kubyl_resources::metrics::Metrics>(
                window,
                |this, window, cx| this.metrics_changed(window, cx),
            ),
        ];
        if let Some(manager) = ConnectionManager::try_global(cx) {
            subscriptions.push(cx.subscribe_in(
                &manager,
                window,
                |this, _, event: &ConnectionEvent, window, cx| {
                    this.connection_event(event, window, cx)
                },
            ));
        }
        let focus = cx.focus_handle();
        subscriptions.push(cx.on_focus_in(&focus, window, |this, window, cx| {
            // Text selected elsewhere (a details panel) must not win `⌘C` over the rows.
            kubyl_ui::clear_text_selection(window, cx);
            this.publish_selection(cx)
        }));

        // Ages follow the clock. A repaint redraws the whole window, so it happens only when a
        // shown cell's text changed (every second for young objects, rarely for old ones).
        let ticker = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let alive = this.update(cx, |this, cx| {
                    if this.shown_cells_changed(cx) {
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        let prefs = State::get::<ListsState>(cx)
            .kinds
            .get(&prefs_key(&gvr))
            .cloned()
            .unwrap_or_default();
        let default_sort = if gvr.resource == "events" {
            Some(("last_seen".into(), true))
        } else {
            None
        };
        Self {
            mode,
            gvr,
            kind: None,
            namespaced: true,
            namespaces: Vec::new(),
            sources: Vec::new(),
            related: Vec::new(),
            columns_source: Columns::Server,
            columns: Vec::new(),
            rows: Vec::new(),
            failing: 0,
            pod_counts: PodCounts::default(),
            pod_filter: None,
            no_metrics: false,
            sort: default_sort,
            sort_cache: HashMap::new(),
            name_keys: HashMap::new(),
            health: HashMap::new(),
            filter_input,
            filter: Filter::default(),
            filter_error: None,
            selected: None,
            selected_index: None,
            marked: HashSet::new(),
            anchor: None,
            prefs,
            widths: HashMap::new(),
            resize: None,
            scroll: UniformListScrollHandle::new(),
            focus,
            rbac_requested: RbacRequests::default(),
            auto_selected: false,
            shown: None,
            window_handle: window.window_handle(),
            _ticker: ticker,
            _subscriptions: subscriptions,
        }
    }

    fn cluster(&self) -> Option<&ClusterId> {
        match &self.mode {
            Mode::Cluster(id) => Some(id),
            Mode::Favorites => None,
        }
    }

    /// Looks the kind up in discovery (any source cluster) and picks the column provider.
    fn resolve_kind(&mut self, cx: &mut Context<Self>) {
        let clusters: Vec<ClusterId> = match &self.mode {
            Mode::Cluster(id) => vec![id.clone()],
            Mode::Favorites => self
                .favorite_scopes(cx)
                .into_iter()
                .map(|s| s.cluster)
                .collect(),
        };
        let Some(manager) = ConnectionManager::try_global(cx) else {
            return;
        };
        let info = clusters.iter().find_map(|id| {
            let discovery = manager.read(cx).discovery(id)?;
            catalog::find(&discovery, &self.gvr.group, &self.gvr.resource).cloned()
        });
        if let Some(info) = info {
            self.kind = Some(info.gvk.kind.clone());
            self.namespaced = info.namespaced;
            self.columns_source = match ResourceColumns::get(cx, &info.gvk) {
                Some(provider) => Columns::Provider(provider),
                None => Columns::Server,
            };
            self.update_columns(cx);
        }
    }

    /// The clusters whose objects the table shows (column providers may depend on them).
    fn table_clusters(&self) -> Vec<ClusterId> {
        match &self.mode {
            Mode::Cluster(id) => vec![id.clone()],
            Mode::Favorites => {
                let mut clusters: Vec<ClusterId> = Vec::new();
                for source in &self.sources {
                    if !clusters.contains(&source.spec.cluster) {
                        clusters.push(source.spec.cluster.clone());
                    }
                }
                clusters
            }
        }
    }

    fn update_columns(&mut self, cx: &App) {
        let base = match &self.columns_source {
            Columns::Provider(provider) => provider.columns_in(&self.table_clusters(), cx),
            Columns::Server => self
                .sources
                .iter()
                .find_map(|s| s.table.as_ref())
                .map(|t| t.column_defs())
                .unwrap_or_else(|| {
                    vec![
                        ColumnDef::new(
                            "name",
                            "Name",
                            ColumnWidth::Flex {
                                weight: 1.0,
                                min: 180.0,
                            },
                        )
                        .mono(),
                        ColumnDef::new("age", "Age", ColumnWidth::Fixed(60.0)).mono(),
                    ]
                }),
        };
        let mut columns = Vec::with_capacity(base.len() + 2);
        let name_at = base.iter().position(|c| c.id.as_ref() == "name");
        let mut injected = Vec::new();
        if self.mode == Mode::Favorites {
            injected.push(ColumnDef::new(
                "cluster",
                "Cluster",
                ColumnWidth::Fixed(150.0),
            ));
        }
        if self.namespaced && (self.mode == Mode::Favorites || self.namespaces.len() != 1) {
            injected
                .push(ColumnDef::new("namespace", "Namespace", ColumnWidth::Fixed(130.0)).mono());
        }
        let insert_at = match name_at {
            Some(ix) if base[ix].wide => 0,
            Some(ix) => ix + 1,
            None => 0,
        };
        for (ix, column) in base.into_iter().enumerate() {
            if ix == insert_at {
                columns.append(&mut injected);
            }
            columns.push(column);
        }
        columns.append(&mut injected);
        self.columns = columns;
    }

    fn favorite_scopes(&self, cx: &App) -> Vec<ScopeSpec> {
        let favorites = Favorites::global(cx);
        let favorites = favorites.read(cx);
        favorites
            .items()
            .iter()
            .enumerate()
            .filter(|(ix, _)| !favorites.is_excluded_from_workspace(*ix))
            // Saved views (an Overview, a Logs tab…) aren't lists of this kind.
            .filter(|(_, favorite)| favorite.view.is_none())
            .filter_map(|(_, favorite)| {
                Some(ScopeSpec {
                    cluster: favorites::cluster_of(favorite, cx)?,
                    namespace: favorite.namespace.clone(),
                    labels: favorite.selector.clone(),
                    only: None,
                    label: favorite.alias.clone().map(SharedString::from),
                    mode: StoreMode::Full,
                })
            })
            .collect()
    }

    fn desired_scopes(&mut self, cx: &mut Context<Self>) -> Vec<ScopeSpec> {
        let mode = match self.columns_source {
            Columns::Provider(_) => StoreMode::Full,
            Columns::Server => StoreMode::Metadata,
        };
        let cluster = match &self.mode {
            Mode::Favorites => {
                return self
                    .favorite_scopes(cx)
                    .into_iter()
                    .map(|s| ScopeSpec { mode, ..s })
                    .collect();
            }
            Mode::Cluster(id) => id.clone(),
        };
        let spec = |namespace: Option<String>, only: Option<Vec<String>>| ScopeSpec {
            cluster: cluster.clone(),
            namespace,
            labels: None,
            only,
            label: None,
            mode,
        };
        if !self.namespaced || self.namespaces.is_empty() {
            return vec![spec(None, None)];
        }
        if let [namespace] = self.namespaces.as_slice() {
            return vec![spec(Some(namespace.clone()), None)];
        }
        // Several namespaces: one cluster-wide watch if allowed, else one per namespace.
        let query = AccessQuery::new("list", &self.gvr, None);
        let allowed = ConnectionManager::try_global(cx)
            .and_then(|m| m.read(cx).cached_can_i(&cluster, &query));
        if allowed.is_none() {
            self.request_access(cluster.clone(), query, true, cx);
        }
        if allowed == Some(true) {
            vec![spec(None, Some(self.namespaces.clone()))]
        } else {
            self.namespaces
                .iter()
                .map(|ns| spec(Some(ns.clone()), None))
                .collect()
        }
    }

    /// Asks the API server (once per connection, and again after a failed check) whether
    /// `query` is allowed, then re-syncs. `selects_sources` marks a query that decides which
    /// watches run: a failed check then re-syncs the sources after the pause, not only repaints.
    fn request_access(
        &mut self,
        cluster: ClusterId,
        query: AccessQuery,
        selects_sources: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.rbac_requested.first(&cluster, &query) {
            return;
        }
        let Some(manager) = ConnectionManager::try_global(cx) else {
            return;
        };
        let task = manager.update(cx, |m, cx| m.can_i(&cluster, query.clone(), cx));
        let window = self.window_handle;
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
                    this.rbac_requested.forget(&cluster, &query);
                    // The next render retries the check, even if no shown cell changed.
                    cx.notify();
                }
            })
            .ok();
            if !answered && selects_sources {
                // `desired_scopes` asks again and picks the sources for the new answer.
                window
                    .update(cx, |_, window, cx| {
                        this.update(cx, |this, cx| this.sync_sources(window, cx))
                            .ok();
                    })
                    .ok();
            }
        })
        .detach();
    }

    /// Makes the sources match the current scope (namespaces, favorites, discovery).
    fn sync_sources(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let desired = self.desired_scopes(cx);
        let current: Vec<&ScopeSpec> = self.sources.iter().map(|s| &s.spec).collect();
        if current.len() == desired.len() && current.iter().zip(&desired).all(|(a, b)| *a == b) {
            // Discovery may have come since: the related watches can start now.
            self.sync_related(window, cx);
            return;
        }
        let manager = ConnectionManager::try_global(cx);
        let mut sources = Vec::with_capacity(desired.len());
        for (ix, spec) in desired.into_iter().enumerate() {
            let info = manager.as_ref().and_then(|m| {
                let discovery = m.read(cx).discovery(&spec.cluster)?;
                catalog::find(&discovery, &self.gvr.group, &self.gvr.resource).cloned()
            });
            let gvr = info
                .as_ref()
                .map(|i| i.gvr.clone())
                .unwrap_or(self.gvr.clone());
            let mut key = StoreKey::new(spec.cluster.clone(), gvr.clone(), spec.namespace.clone());
            key.mode = spec.mode;
            if let Some(labels) = &spec.labels {
                key = key.labels(labels.clone());
            }
            let store = ResourceStores::acquire(cx, key);
            let observe = cx.observe_in(store.entity(), window, move |this, _, window, cx| {
                this.source_changed(ix, window, cx)
            });
            sources.push(Source {
                spec,
                gvr,
                kind: info.map(|i| i.gvk.kind),
                store,
                table: None,
                table_error: None,
                fetch: TableFetch::default(),
                _observe: observe,
            });
        }
        self.sources = sources;
        self.sync_related(window, cx);
        self.sort_cache.clear();
        self.update_columns(cx);
        for ix in 0..self.sources.len() {
            self.source_changed(ix, window, cx);
        }
        self.refresh_rows(window, cx);
    }

    /// The related watches the shown columns need, per source: in the source's namespace, the
    /// whole cluster for a cluster-scoped kind, or only the namespaces holding rows for a
    /// per-row-namespace column of a cluster-wide list.
    fn related_specs(&self, cx: &App) -> Vec<RelatedSpec> {
        let Some(kind) = self.kind.as_deref() else {
            return Vec::new();
        };
        let mut wanted: Vec<&kubyl_resources::columns::RelatedColumn> =
            kubyl_resources::columns::RELATED_COLUMNS
                .iter()
                .filter(|r| r.group == self.gvr.group && r.kind == kind)
                .collect();
        if wanted.is_empty() {
            return Vec::new();
        }
        // Hidden columns (or wide ones outside wide mode) need no watch.
        let visible: Vec<SharedString> = self.visible_columns().into_iter().map(|c| c.id).collect();
        wanted.retain(|r| visible.iter().any(|v| v.as_ref() == r.column));
        let Some(manager) = ConnectionManager::try_global(cx) else {
            return Vec::new();
        };
        let mut specs = Vec::new();
        for (ix, source) in self.sources.iter().enumerate() {
            let Some(discovery) = manager.read(cx).discovery(&source.spec.cluster) else {
                continue;
            };
            for related in &wanted {
                let Some(info) =
                    catalog::find(&discovery, related.related_group, related.related_resource)
                else {
                    continue;
                };
                let namespaces = (info.namespaced
                    && related.per_row_namespace
                    && source.spec.namespace.is_none())
                .then(|| row_namespaces(source, cx))
                .flatten();
                specs.push(RelatedSpec {
                    source: ix,
                    cluster: source.spec.cluster.clone(),
                    scope: source.spec.namespace.clone(),
                    kind: kind.to_string(),
                    column: related.column,
                    gvr: info.gvr.clone(),
                    namespaces: if info.namespaced { namespaces } else { None },
                });
            }
        }
        specs
    }

    /// Makes the related watches match [`Self::related_specs`] (the shown columns, the
    /// sources, discovery and, per row namespace, the rows).
    fn sync_related(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let specs = self.related_specs(cx);
        if specs.len() == self.related.len()
            && specs.iter().zip(&self.related).all(|(a, b)| *a == b.spec)
        {
            return;
        }
        // New handles first, so stores both sets share aren't torn down in between.
        let mut related = Vec::with_capacity(specs.len());
        for spec in specs {
            let source = &self.sources[spec.source];
            let namespaced = spec.namespaces.clone();
            let scopes: Vec<Option<String>> = match namespaced {
                Some(namespaces) => namespaces.into_iter().map(Some).collect(),
                None => {
                    let namespaced = ConnectionManager::try_global(cx)
                        .and_then(|m| m.read(cx).discovery(&source.spec.cluster))
                        .and_then(|d| {
                            catalog::find(&d, &spec.gvr.group, &spec.gvr.resource)
                                .map(|i| i.namespaced)
                        })
                        .unwrap_or(false);
                    vec![if namespaced {
                        source.spec.namespace.clone()
                    } else {
                        None
                    }]
                }
            };
            let mut stores = Vec::with_capacity(scopes.len());
            let mut observers = Vec::with_capacity(scopes.len());
            for namespace in scopes {
                let key = StoreKey::new(source.spec.cluster.clone(), spec.gvr.clone(), namespace);
                let store = ResourceStores::acquire(cx, key);
                observers.push(
                    cx.observe_in(store.entity(), window, |this, _, window, cx| {
                        this.related_changed(window, cx)
                    }),
                );
                stores.push(store);
            }
            related.push(RelatedSource {
                spec,
                stores,
                built: Vec::new(),
                index: RelatedIndex::Empty,
                _observers: observers,
            });
        }
        self.related = related;
        self.related_changed(window, cx);
    }

    /// Rebuilds the indexes whose stores changed; re-sorts when sorted by their column.
    fn related_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut changed: Vec<&'static str> = Vec::new();
        for related in &mut self.related {
            let generations: Vec<u64> = related
                .stores
                .iter()
                .map(|s| s.read(cx).generation())
                .collect();
            if generations == related.built && !related.built.is_empty() {
                continue;
            }
            related.index = RelatedIndex::build(
                &related.spec.kind,
                related.spec.column,
                related
                    .stores
                    .iter()
                    .flat_map(|s| s.read(cx).objects().values().map(|o| &**o)),
            );
            related.built = generations;
            changed.push(related.spec.column);
        }
        if changed.is_empty() {
            return;
        }
        let sorted_by_it = self
            .sort
            .as_ref()
            .is_some_and(|(column, _)| changed.contains(&column.as_ref()));
        if sorted_by_it {
            self.sort_cache.clear();
            self.refresh_rows(window, cx);
        } else {
            cx.notify();
        }
    }

    fn source_changed(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .sources
            .get(ix)
            .is_some_and(|s| s.spec.mode == StoreMode::Metadata)
        {
            self.schedule_table_fetch(ix, cx);
        }
        // Rows in new namespaces may need related watches there.
        if self.related.iter().any(|r| r.spec.namespaces.is_some()) || self.related.is_empty() {
            self.sync_related(window, cx);
        }
        self.refresh_rows(window, cx);
    }

    /// Refetches the server-side table of a metadata source, at most once per second.
    fn schedule_table_fetch(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(source) = self.sources.get_mut(ix) else {
            return;
        };
        if !source.store.read(cx).status().is_ready() {
            return;
        }
        if source.fetch.in_flight {
            source.fetch.dirty = true;
            return;
        }
        let wait = source
            .fetch
            .last
            .map(|last| TABLE_REFRESH.saturating_sub(last.elapsed()))
            .unwrap_or_default();
        let Some(client) =
            ConnectionManager::try_global(cx).and_then(|m| m.read(cx).client(&source.spec.cluster))
        else {
            return;
        };
        let gvr = source.gvr.clone();
        let namespace = source.spec.namespace.clone();
        let labels = source.spec.labels.clone();
        let generation = source.store.read(cx).generation();
        source.fetch.in_flight = true;
        source.fetch.dirty = false;
        let executor = cx.background_executor().clone();
        let fetch = kubyl_core::spawn_kube(cx, async move {
            kubyl_resources::table::fetch_table(client, gvr, namespace, labels, None).await
        });
        source.fetch.task = Some(cx.spawn(async move |this, cx| {
            if !wait.is_zero() {
                executor.timer(wait).await;
            }
            let result = fetch.await;
            this.update(cx, |this, cx| {
                let Some(source) = this.sources.get_mut(ix) else {
                    return;
                };
                source.fetch.in_flight = false;
                source.fetch.last = Some(Instant::now());
                match result {
                    Ok(table) => {
                        tracing::debug!(
                            resource = %source.gvr,
                            rows = table.rows.len(),
                            columns = ?table.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
                            "server-side table fetched"
                        );
                        source.table = Some(table);
                        source.table_error = None;
                    }
                    Err(err) => source.table_error = Some(err.to_string()),
                }
                let again = source.fetch.dirty || source.store.read(cx).generation() != generation;
                this.sort_cache.clear();
                this.update_columns(cx);
                if again {
                    this.schedule_table_fetch(ix, cx);
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Shows `text` in the filter input and applies it.
    fn apply_filter(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.filter_input.update(cx, |input, cx| {
            input.set_value(text.to_string(), window, cx)
        });
        self.set_filter(text);
        self.refresh_rows(window, cx);
    }

    fn set_filter(&mut self, text: &str) {
        match Filter::parse(text) {
            Ok(filter) => {
                self.filter = filter;
                self.filter_error = None;
            }
            Err(err) => self.filter_error = Some(err),
        }
    }

    /// Recomputes the visible rows (filter, namespace restriction, sort) and keeps the
    /// selection on the same object.
    fn refresh_rows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let started = Instant::now();
        let mut rows = Vec::new();
        for (ix, source) in self.sources.iter().enumerate() {
            let only = source.spec.only.as_ref();
            for (key, object) in source.store.read(cx).objects() {
                if let Some(only) = only
                    && !format::namespace(object).is_some_and(|ns| only.iter().any(|o| o == ns))
                {
                    continue;
                }
                if !self.filter.is_empty() && !self.filter.matches(object) {
                    continue;
                }
                rows.push(rows::Row {
                    source: ix,
                    cluster: source.spec.cluster.clone(),
                    key: key.clone(),
                    object: object.clone(),
                });
            }
        }
        let group = self.gvr.group.clone();
        let pods = self.shows_pods();
        // Health is cached per object version (the Arc changes when the object does).
        let mut health = HashMap::with_capacity(rows.len());
        self.failing = 0;
        self.pod_counts = PodCounts::default();
        if let Some(kind) = &self.kind {
            for row in &rows {
                let id = row.id();
                let pointer = Arc::as_ptr(&row.object) as usize;
                let (failing, bucket) = match self.health.get(&id) {
                    Some((cached, failing, bucket)) if *cached == pointer => (*failing, *bucket),
                    _ => {
                        let failing =
                            kubyl_resources::columns::is_failing(&group, kind, &row.object);
                        let bucket = pods.then(|| PodBucket::of(&row.object, failing)).flatten();
                        (failing, bucket)
                    }
                };
                self.failing += failing as usize;
                self.pod_counts.add(bucket);
                health.insert(id, (pointer, failing, bucket));
            }
        }
        self.health = health;
        // A status chip filters pods.
        if let Some(filter) = self.pod_filter.filter(|_| pods) {
            rows.retain(|row| {
                self.health
                    .get(&row.id())
                    .is_some_and(|(_, _, bucket)| *bucket == Some(filter))
            });
        }
        self.sort_rows(&mut rows, cx);
        // Without a chosen sort, problems come first: failing objects lead, then pending pods,
        // each by name (the sort is stable).
        if self.problems_first() {
            rows.sort_by_key(|row| {
                problem_rank(
                    self.health
                        .get(&row.id())
                        .map(|(_, failing, bucket)| (*failing, *bucket)),
                )
            });
        }
        let mut index = rows::keep_selection(&rows, self.selected.as_ref(), self.selected_index);
        // Like k9s, the cursor starts on the first row.
        if index.is_none() && !self.auto_selected && !rows.is_empty() {
            self.auto_selected = true;
            index = Some(0);
        }
        if !self.marked.is_empty() {
            let present: HashSet<RowId> = rows.iter().map(|r| r.id()).collect();
            self.marked.retain(|id| present.contains(id));
        }
        tracing::debug!(
            rows = rows.len(),
            elapsed_us = started.elapsed().as_micros() as u64,
            "list rows refreshed"
        );
        self.rows = rows;
        let previous = self.selected.clone();
        self.selected_index = index;
        self.selected = index.map(|i| self.rows[i].id());
        if self.selected != previous && self.focus.contains_focused(window, cx) {
            self.publish_selection(cx);
        }
        cx.notify();
    }

    fn sort_rows(&mut self, rows: &mut [rows::Row], cx: &App) {
        let (column, ascending) = self.sort.clone().unwrap_or_else(|| ("name".into(), true));
        // Name keys never change for a row, so they're computed once per object.
        let mut name_keys = HashMap::with_capacity(rows.len());
        let names: Vec<Arc<rows::NameKey>> = rows
            .iter()
            .map(|row| {
                let id = row.id();
                let key = self
                    .name_keys
                    .get(&id)
                    .cloned()
                    .unwrap_or_else(|| Arc::new(rows::name_key(&row.object)));
                name_keys.insert(id, key.clone());
                key
            })
            .collect();
        self.name_keys = name_keys;
        let keys: Option<Vec<SortKey>> = (column.as_ref() != "name")
            .then(|| rows.iter().map(|r| self.sort_key(r, &column, cx)).collect());
        let mut order: Vec<usize> = (0..rows.len()).collect();
        order.sort_by(|&a, &b| {
            let ordering = match &keys {
                Some(keys) => keys[a].compare(&keys[b]),
                None => names[a].cmp(&names[b]),
            };
            let ordering = if ascending {
                ordering
            } else {
                ordering.reverse()
            };
            ordering.then_with(|| names[a].cmp(&names[b]))
        });
        let sorted: Vec<rows::Row> = order.into_iter().map(|i| rows[i].clone()).collect();
        rows.clone_from_slice(&sorted);
    }

    fn sort_key(&mut self, row: &rows::Row, column: &str, cx: &App) -> SortKey {
        match column {
            "namespace" => {
                return SortKey::Text(format::namespace(&row.object).unwrap_or_default().into());
            }
            // Ascending age = youngest first.
            "age" => {
                return format::creation(&row.object)
                    .map(|t| SortKey::Number(-(t.as_second() as f64)))
                    .unwrap_or(SortKey::Missing);
            }
            "last_seen" => {
                return kubyl_resources::columns::event_time(&row.object)
                    .map(|t| SortKey::Number(-(t.as_second() as f64)))
                    .unwrap_or(SortKey::Missing);
            }
            _ => {}
        }
        let pointer = Arc::as_ptr(&row.object) as usize;
        let id = row.id();
        if let Some((cached, key)) = self.sort_cache.get(&id)
            && *cached == pointer
        {
            return key.clone();
        }
        let key = self
            .columns
            .iter()
            .find(|c| c.id.as_ref() == column)
            .map(|def| SortKey::of_cell(&self.cell(row, def, cx)))
            .unwrap_or(SortKey::Missing);
        self.sort_cache.insert(id, (pointer, key.clone()));
        key
    }

    /// Whether a cell of the last render would read differently now (an age ticked over).
    /// Nothing rendered yet: no.
    fn shown_cells_changed(&self, cx: &App) -> bool {
        let Some(shown) = &self.shown else {
            return false;
        };
        let mut cells = shown.cells.iter();
        for index in shown.range.clone() {
            let Some(row) = self.rows.get(index) else {
                return true;
            };
            for column in &shown.columns {
                if cells.next() != Some(&shown_cell(&self.cell(row, column, cx))) {
                    return true;
                }
            }
        }
        cells.next().is_some()
    }

    /// The value of one cell.
    pub(crate) fn cell(&self, row: &rows::Row, column: &ColumnDef, cx: &App) -> CellValue {
        let source = &self.sources[row.source];
        let object = &row.object;
        match column.id.as_ref() {
            "cluster" => {
                let name = ConnectionManager::try_global(cx)
                    .map(|m| m.read(cx).display_name(&source.spec.cluster).to_string())
                    .unwrap_or_else(|| source.spec.cluster.to_string());
                return CellValue::Text(match &source.spec.label {
                    Some(label) => format!("{name} · {label}").into(),
                    None => name.into(),
                });
            }
            "namespace" => {
                return CellValue::Tinted {
                    label: format::namespace(object)
                        .unwrap_or_default()
                        .to_string()
                        .into(),
                    tone: kubyl_core::Tone::Neutral,
                };
            }
            "cpu" | "memory" => {
                if let Some(kind @ ("Pod" | "Node")) =
                    source.kind.as_deref().or(self.kind.as_deref())
                {
                    return kubyl_resources::metrics::usage_cell(
                        cx,
                        &source.spec.cluster,
                        kind,
                        object,
                        &column.id,
                    );
                }
            }
            _ => {}
        }
        if let Some(related) = self
            .related
            .iter()
            .find(|r| r.spec.source == row.source && r.spec.column == column.id.as_ref())
        {
            return kubyl_resources::columns::related_cell(
                &related.spec.kind,
                &column.id,
                object,
                &related.index,
            )
            .map_buttons(|button: std::convert::Infallible| match button {});
        }
        match &self.columns_source {
            Columns::Provider(provider) => {
                provider.cell_in(&source.spec.cluster, object, &column.id, cx)
            }
            Columns::Server => match column.id.as_ref() {
                "name" => CellValue::Text(format::name(object).to_string().into()),
                "age" => CellValue::Tinted {
                    label: format::object_age(object, jiff::Timestamp::now()).into(),
                    tone: kubyl_core::Tone::Neutral,
                },
                id => source
                    .table
                    .as_ref()
                    .map(|t| t.cell(&row.key, id))
                    .unwrap_or(CellValue::Empty),
            },
        }
    }

    /// The table as shown (visible columns, current sort and filter, related columns
    /// included) as header and records of text.
    pub(crate) fn csv_table(&self, cx: &App) -> (Vec<String>, Vec<Vec<String>>) {
        let kind = export_kind(&self.gvr, self.kind.as_deref());
        let columns = exportable_columns(self.visible_columns(), &self.gvr.group, kind);
        csv_records(&columns, &self.rows, |row, def| self.cell(row, def, cx))
    }

    /// "Export CSV": asks where to save the visible table.
    pub(crate) fn export_csv(&mut self, cx: &mut Context<Self>) {
        let (header, rows) = self.csv_table(cx);
        if rows.is_empty() {
            NotificationCenter::push(cx, Notification::info("The table has no rows to export."));
            return;
        }
        let name = match self.namespaces.as_slice() {
            [one] if self.mode != Mode::Favorites => format!("{}-{one}", self.gvr.resource),
            _ => self.gvr.resource.clone(),
        };
        let file = kubyl_core::export::file_name(&name, "csv", jiff::Timestamp::now());
        let what = format!(
            "{} {}",
            rows.len(),
            if rows.len() == 1 { "row" } else { "rows" }
        );
        let text = kubyl_core::csv::write(&header, &rows);
        kubyl_core::export::save_text(cx, &file, what, text);
    }

    /// The list shows core pods (status chips).
    pub(crate) fn shows_pods(&self) -> bool {
        self.gvr.group.is_empty() && self.gvr.resource == "pods"
    }

    /// Problems lead the rows: no sort was chosen and something fails (or a pod is pending).
    pub(crate) fn problems_first(&self) -> bool {
        self.sort.is_none() && (self.failing > 0 || self.pod_counts.get(PodBucket::Pending) > 0)
    }

    /// Filters the pods by a status chip (`None`: all). Clicking the active chip clears it.
    pub(crate) fn set_pod_filter(
        &mut self,
        filter: Option<PodBucket>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pod_filter = if self.pod_filter == filter {
            None
        } else {
            filter
        };
        self.refresh_rows(window, cx);
    }

    /// No metrics source for any cluster of the table (no provider, or every cluster's
    /// source is unavailable). Still detecting counts as available, so columns don't flicker.
    pub(crate) fn metrics_unavailable(&self, cx: &App) -> bool {
        let Some(provider) = kubyl_resources::metrics::Metrics::provider(cx) else {
            return true;
        };
        let clusters = self.table_clusters();
        !clusters.is_empty()
            && clusters.iter().all(|cluster| {
                matches!(
                    provider.source_status(cluster, cx),
                    kubyl_resources::metrics::SourceStatus::Unavailable(_)
                )
            })
    }

    /// Columns shown right now (wide and hidden columns applied, CPU and Memory only with a
    /// metrics source).
    pub(crate) fn visible_columns(&self) -> Vec<ColumnDef> {
        self.columns
            .iter()
            .filter(|c| self.prefs.wide || !c.wide)
            .filter(|c| !(self.no_metrics && matches!(c.id.as_ref(), "cpu" | "memory")))
            .filter(|c| {
                c.id.as_ref() == "name" || !self.prefs.hidden.iter().any(|h| h == c.id.as_ref())
            })
            .map(|c| {
                let mut c = c.clone();
                if let Some(width) = self.widths.get(&c.id) {
                    c.width = ColumnWidth::Fixed(*width);
                }
                c
            })
            .collect()
    }

    fn save_prefs(&self, cx: &mut App) {
        let key = prefs_key(&self.gvr);
        let prefs = self.prefs.clone();
        State::update::<ListsState>(cx, |state| {
            state.kinds.insert(key, prefs);
        });
    }

    fn toggle_column(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.prefs.hidden.iter().position(|h| h == id) {
            self.prefs.hidden.remove(ix);
        } else {
            self.prefs.hidden.push(id.to_string());
        }
        self.save_prefs(cx);
        // A hidden related column needs no watch.
        self.sync_related(window, cx);
        cx.notify();
    }

    fn toggle_wide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.prefs.wide = !self.prefs.wide;
        self.save_prefs(cx);
        self.sync_related(window, cx);
        cx.notify();
    }

    fn set_sort(&mut self, column: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        self.sort = match &self.sort {
            Some((current, ascending)) if *current == column => Some((column, !ascending)),
            _ => Some((column, true)),
        };
        self.refresh_rows(window, cx);
    }

    // ----- Namespaces -----

    /// Replaces the namespace selection (empty = all namespaces).
    fn set_namespaces(
        &mut self,
        namespaces: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if namespaces == self.namespaces {
            return;
        }
        self.namespaces = namespaces;
        self.update_columns(cx);
        self.sync_sources(window, cx);
    }

    /// New usage numbers: re-sort when sorted by CPU or memory, else repaint when a shown cell
    /// reads differently (usage of other clusters, or of rows out of view, arrives too) or the
    /// CPU and Memory columns come or go.
    fn metrics_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.gvr.group.is_empty() || !matches!(self.gvr.resource.as_str(), "pods" | "nodes") {
            return;
        }
        if self
            .sort
            .as_ref()
            .is_some_and(|(column, _)| matches!(column.as_ref(), "cpu" | "memory"))
        {
            self.sort_cache.clear();
            self.refresh_rows(window, cx);
        } else if self.no_metrics != self.metrics_unavailable(cx) || self.shown_cells_changed(cx) {
            cx.notify();
        }
    }

    fn active_context_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cluster) = self.cluster() else {
            return;
        };
        // Another tab's namespace shown in the title bar doesn't re-scope this list.
        if ActiveContext::follows_tab(cx) {
            return;
        }
        let active = ActiveContext::global(cx);
        if active.cluster.as_ref().map(|c| &c.id) != Some(cluster) {
            return;
        }
        let wanted: Vec<String> = active.namespace.iter().map(|n| n.to_string()).collect();
        // A multi-namespace selection made here stays until the title bar picks one.
        if self.namespaces.len() > 1 && wanted.is_empty() {
            return;
        }
        if wanted != self.namespaces {
            self.set_namespaces(wanted, window, cx);
        }
    }

    fn connection_event(
        &mut self,
        event: &ConnectionEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cluster = match event {
            ConnectionEvent::DiscoveryChanged(id)
            | ConnectionEvent::StateChanged(id)
            | ConnectionEvent::NamespacesChanged(id) => id,
            ConnectionEvent::ContextsChanged => {
                if self.mode == Mode::Favorites {
                    self.sync_sources(window, cx);
                }
                return;
            }
            _ => return,
        };
        // A reconnect starts with an empty access cache: ask again.
        if matches!(event, ConnectionEvent::StateChanged(_)) {
            self.rbac_requested.reset(cluster);
        }
        let relevant = match &self.mode {
            Mode::Cluster(id) => id == cluster,
            Mode::Favorites => self.sources.iter().any(|s| &s.spec.cluster == cluster),
        };
        if !relevant {
            return;
        }
        let discovery = matches!(event, ConnectionEvent::DiscoveryChanged(_));
        if discovery {
            let before = self.kind.clone();
            self.resolve_kind(cx);
            if before != self.kind {
                self.sources.clear();
            }
        }
        self.sync_sources(window, cx);
        // Column providers may depend on what the cluster serves (`columns_in`).
        if discovery {
            self.update_columns(cx);
        }
        cx.notify();
    }

    // ----- Selection -----

    fn select_index(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        let index = index
            .filter(|_| !self.rows.is_empty())
            .map(|i| i.min(self.rows.len() - 1));
        self.selected_index = index;
        self.selected = index.map(|i| self.rows[i].id());
        if let Some(index) = index {
            self.scroll
                .scroll_to_item(index, gpui::ScrollStrategy::Nearest);
        }
        self.publish_selection(cx);
        cx.notify();
    }

    fn move_selection(&mut self, delta: isize, extend: bool, cx: &mut Context<Self>) {
        let next = match self.selected_index {
            Some(ix) => ix.saturating_add_signed(delta),
            None => 0,
        };
        if extend {
            let anchor = self.anchor.or(self.selected_index).unwrap_or(0);
            self.anchor = Some(anchor);
            self.mark_range(anchor, next.min(self.rows.len().saturating_sub(1)));
        } else {
            self.anchor = None;
            self.marked.clear();
        }
        self.select_index(Some(next), cx);
    }

    fn mark_range(&mut self, from: usize, to: usize) {
        self.marked.clear();
        let (lo, hi) = if from <= to { (from, to) } else { (to, from) };
        for row in self.rows.iter().take(hi + 1).skip(lo) {
            self.marked.insert(row.id());
        }
    }

    /// Row click: plain selects, shift extends, secondary (⌘/Ctrl) toggles.
    pub(crate) fn click_row(
        &mut self,
        index: usize,
        modifiers: gpui::Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus.focus(window, cx);
        if modifiers.shift {
            let anchor = self.anchor.or(self.selected_index).unwrap_or(index);
            self.anchor = Some(anchor);
            self.mark_range(anchor, index);
        } else if modifiers.secondary(cx) {
            if let Some(row) = self.rows.get(index) {
                let id = row.id();
                if self.marked.is_empty()
                    && let Some(current) = self.selected.clone()
                {
                    self.marked.insert(current);
                }
                if !self.marked.remove(&id) {
                    self.marked.insert(id);
                }
            }
            self.anchor = Some(index);
        } else {
            self.marked.clear();
            self.anchor = Some(index);
        }
        self.select_index(Some(index), cx);
    }

    pub(crate) fn is_marked(&self, row: &rows::Row) -> bool {
        self.marked.contains(&row.id())
    }

    /// The resource ref of a row.
    pub(crate) fn row_ref(&self, row: &rows::Row) -> ResourceRef {
        let source = &self.sources[row.source];
        ResourceRef::object(
            source.spec.cluster.clone(),
            source.gvr.clone(),
            format::namespace(&row.object).map(String::from),
            format::name(&row.object).to_string(),
        )
    }

    /// Publishes the selection (marked rows, else the cursor row) for actions and the dock.
    fn publish_selection(&mut self, cx: &mut Context<Self>) {
        let mut rows: Vec<&rows::Row> = Vec::new();
        if let Some(index) = self.selected_index
            && let Some(row) = self.rows.get(index)
        {
            rows.push(row);
        }
        if !self.marked.is_empty() {
            rows.extend(
                self.rows
                    .iter()
                    .filter(|r| self.marked.contains(&r.id()) && Some(r.id()) != self.selected),
            );
            if self
                .selected
                .as_ref()
                .is_some_and(|s| !self.marked.contains(s))
            {
                rows.remove(0);
            }
        }
        let items: Vec<Selected> = rows
            .iter()
            .map(|row| {
                let source = &self.sources[row.source];
                Selected {
                    target: self.row_ref(row),
                    kind: source
                        .kind
                        .clone()
                        .or(self.kind.clone())
                        .unwrap_or_default(),
                    object: Some(row.object.clone()),
                    store: Some(source.store.entity().clone()),
                }
            })
            .collect();
        let caps = items
            .first()
            .and_then(|s| {
                ConnectionManager::try_global(cx).map(|m| m.read(cx).caps(&s.target.cluster))
            })
            .unwrap_or_default();
        ResourceSelection::set(cx, ResourceSelection { items, caps });
    }

    fn open_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.selected_index.and_then(|i| self.rows.get(i)) else {
            return;
        };
        let target = self.row_ref(row);
        // A kind's own view when a crate registered one (Argo CD Applications).
        let kind = kubyl_core::ViewRegistry::object_view(cx, &target.gvr);
        window.dispatch_action(
            Box::new(kubyl_core::actions::OpenView(ViewRequest::for_resource(
                kind, target,
            ))),
            cx,
        );
    }

    // ----- Rendering helpers -----

    /// Label for the kind (`Pods`).
    fn kind_label(&self) -> String {
        catalog::label_for(&self.gvr.group, &self.gvr.resource, self.kind.as_deref())
    }

    fn icon(&self) -> IconName {
        catalog::icon_for(&self.gvr.group, &self.gvr.resource)
    }

    /// The key context of the table: `ResourceList kind=Pod`.
    fn key_context(&self, cx: &App) -> KeyContext {
        let mut context = KeyContext::new_with_defaults(cx.platform_info().os);
        context.add(CONTEXT);
        if let Some(kind) = &self.kind {
            context.set("kind", kind.clone());
        }
        context
    }

    /// Key hints for the selected object (or the list), from the action registry.
    fn hints(&mut self, cx: &mut Context<Self>) -> Vec<(SharedString, SharedString)> {
        let target = self
            .selected_index
            .and_then(|i| self.rows.get(i))
            .map(|row| self.row_ref(row))
            .or_else(|| {
                let cluster = self.cluster().cloned()?;
                Some(ResourceRef::list(
                    cluster,
                    self.gvr.clone(),
                    self.namespaces.first().cloned(),
                ))
            });
        let Some(target) = target else {
            return Vec::new();
        };
        let manager = ConnectionManager::try_global(cx);
        let caps = manager
            .as_ref()
            .map(|m| m.read(cx).caps(&target.cluster))
            .unwrap_or_default();
        let context = self.key_context(cx);
        let mut hints: Vec<(SharedString, SharedString, Option<AccessQuery>)> =
            ActionRegistry::global(cx)
                .all()
                .iter()
                .filter(|spec| {
                    spec.context
                        .as_deref()
                        .is_some_and(|c| c.starts_with(CONTEXT))
                })
                .filter(|spec| spec_matches_context(spec, &context))
                .filter(|spec| spec.is_available(&target, &caps))
                .filter_map(|spec| {
                    let query = crate::actions::access_for(&spec.name, &target);
                    Some((spec.keystrokes.clone()?, spec.hint.clone()?, query))
                })
                .collect();
        let mut missing = Vec::new();
        if let Some(manager) = &manager {
            hints.retain(|(_, _, query)| match query {
                Some(query) => match manager.read(cx).cached_can_i(&target.cluster, query) {
                    Some(allowed) => allowed,
                    None => {
                        missing.push(query.clone());
                        true
                    }
                },
                None => true,
            });
        }
        for query in missing {
            self.request_access(target.cluster.clone(), query, false, cx);
        }
        let mut hints: Vec<(SharedString, SharedString)> =
            hints.into_iter().map(|(k, h, _)| (k, h)).collect();
        sort_hints(&mut hints);
        hints
    }

    fn status_summary(&self, cx: &App) -> (SharedString, kubyl_core::Tone) {
        let statuses: Vec<StoreStatus> = self
            .sources
            .iter()
            .map(|s| s.store.read(cx).status().clone())
            .collect();
        if statuses.is_empty() {
            return ("idle".into(), kubyl_core::Tone::Muted);
        }
        if statuses.contains(&StoreStatus::Forbidden) {
            return ("forbidden".into(), kubyl_core::Tone::Bad);
        }
        if statuses.iter().any(|s| matches!(s, StoreStatus::Error(_))) {
            return ("retrying".into(), kubyl_core::Tone::Warning);
        }
        if statuses.contains(&StoreStatus::Waiting) {
            return ("offline".into(), kubyl_core::Tone::Muted);
        }
        if statuses.contains(&StoreStatus::Loading) {
            return ("syncing".into(), kubyl_core::Tone::Info);
        }
        if statuses.contains(&StoreStatus::Paused) {
            return ("paused".into(), kubyl_core::Tone::Muted);
        }
        ("live".into(), kubyl_core::Tone::Good)
    }

    fn namespace_label(&self) -> String {
        if self.mode == Mode::Favorites {
            let clusters: HashSet<&ClusterId> =
                self.sources.iter().map(|s| &s.spec.cluster).collect();
            return format!(
                "{} favorites on {} clusters",
                self.sources.len(),
                clusters.len()
            );
        }
        if !self.namespaced {
            return "cluster-wide".into();
        }
        match self.namespaces.as_slice() {
            [] => "in all namespaces".into(),
            [one] => format!("in {one}"),
            many => format!("in {} namespaces", many.len()),
        }
    }

    /// The empty-state message, if there are no rows.
    fn empty_message(&self, cx: &App) -> Option<String> {
        if !self.rows.is_empty() {
            return None;
        }
        let label = self.kind_label().to_lowercase();
        let status = self
            .sources
            .first()
            .map(|s| s.store.read(cx).status().clone());
        Some(match status {
            None => "Nothing to show.".into(),
            Some(StoreStatus::Waiting) => "Waiting for the cluster connection…".into(),
            Some(StoreStatus::Loading) => format!("Loading {label}…"),
            Some(StoreStatus::Forbidden) => {
                if self.namespaced && self.namespaces.is_empty() {
                    format!("You may not list {label} across all namespaces. Pick a namespace.")
                } else {
                    format!("You may not list {label} here.")
                }
            }
            Some(StoreStatus::Unsupported) => format!("This cluster doesn't serve {label}."),
            Some(StoreStatus::Error(err)) => format!("Watch failed, retrying: {err}"),
            Some(StoreStatus::Paused) => {
                format!("The {label} watch is paused. Resume it in Active Sessions.")
            }
            Some(StoreStatus::Ready) if !self.filter.is_empty() => {
                format!("No {label} match the filter.")
            }
            Some(StoreStatus::Ready) => format!("No {label} {}.", self.namespace_label()),
        })
    }

    /// Adds the namespace of the selection (or the list's) to the favorites.
    pub(crate) fn favorite_namespace(&self, cx: &mut App) {
        let namespace = self
            .selected_index
            .and_then(|i| self.rows.get(i))
            .and_then(|r| format::namespace(&r.object).map(String::from))
            .or_else(|| self.namespaces.first().cloned());
        let (Some(cluster), Some(namespace)) = (self.cluster().cloned(), namespace) else {
            return;
        };
        crate::actions::add_favorite(&cluster, &namespace, cx);
    }
}

/// The kind the export guard checks: keyed on the resource too, as `kind` is unknown until
/// discovery resolves it.
fn export_kind<'a>(gvr: &Gvr, kind: Option<&'a str>) -> &'a str {
    if gvr.group.is_empty() && gvr.resource == "secrets" {
        "Secret"
    } else {
        kind.unwrap_or_default()
    }
}

/// The columns a CSV export holds: the visible ones, minus any a kind keeps out of exports
/// (Secret lists have key counts only).
fn exportable_columns(columns: Vec<ColumnDef>, group: &str, kind: &str) -> Vec<ColumnDef> {
    columns
        .into_iter()
        .filter(|c| kubyl_resources::columns::exportable(group, kind, &c.id))
        .collect()
}

/// Header and one record of cell text per row.
fn csv_records<R>(
    columns: &[ColumnDef],
    rows: &[R],
    cell: impl Fn(&R, &ColumnDef) -> CellValue,
) -> (Vec<String>, Vec<Vec<String>>) {
    let header = columns.iter().map(|c| c.title.to_string()).collect();
    let records = rows
        .iter()
        .map(|row| {
            columns
                .iter()
                .map(|def| kubyl_core::csv::cell_text(&cell(row, def), |b| b.label.as_ref()))
                .collect()
        })
        .collect();
    (header, records)
}

/// Whether a spec's context predicate could apply to this list's key context. Only simple
/// `ResourceList && kind == X` predicates are checked; anything else counts as a match.
fn spec_matches_context(spec: &kubyl_core::ActionSpec, context: &KeyContext) -> bool {
    let Some(predicate) = spec.context.as_deref() else {
        return true;
    };
    match gpui::KeyBindingContextPredicate::parse(predicate) {
        Ok(predicate) => predicate.eval(std::slice::from_ref(context)),
        Err(_) => true,
    }
}

/// Orders hints like k9s (`l s d e ⇧f ⌃k ⌃d`), then everything else in registration order.
/// k9s order: `l s d e ⇧f ⌃k ⌃d` first, `:` (palette) and `/` (filter) last, the rest in
/// registration order.
fn sort_hints(hints: &mut [(SharedString, SharedString)]) {
    const ORDER: &[&str] = &["l", "s", "d", "e", "shift-f", "ctrl-k", "ctrl-d"];
    const LAST: &[&str] = &[":", "/"];
    hints.sort_by_key(|(key, _)| {
        let key = key.as_ref();
        match (
            ORDER.iter().position(|o| *o == key),
            LAST.iter().position(|o| *o == key),
        ) {
            (Some(ix), _) => ix,
            (None, Some(ix)) => ORDER.len() + 1 + ix,
            (None, None) => ORDER.len(),
        }
    });
}

fn prefs_key(gvr: &Gvr) -> String {
    if gvr.group.is_empty() {
        gvr.resource.clone()
    } else {
        format!("{}.{}", gvr.resource, gvr.group)
    }
}

impl Focusable for ResourceListView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TabView for ResourceListView {
    fn tab_title(&self, _: &App) -> SharedString {
        match &self.mode {
            Mode::Cluster(_) => self.kind_label().into(),
            Mode::Favorites => format!("Favorites · {}", self.kind_label()).into(),
        }
    }

    fn tab_icon(&self, _: &App) -> Option<SharedString> {
        Some(match self.mode {
            Mode::Cluster(_) => self.icon().path(),
            Mode::Favorites => IconName::StarFilled.path(),
        })
    }

    fn view_request(&self, _: &App) -> Option<ViewRequest> {
        match &self.mode {
            Mode::Cluster(cluster) => Some(ViewRequest::for_resource(
                ViewKind::Table,
                ResourceRef::list(cluster.clone(), self.gvr.clone(), None),
            )),
            Mode::Favorites => Some(ViewRequest::for_resource(
                crate::favorites_view_kind(),
                ResourceRef::list(ClusterId::new(""), self.gvr.clone(), None),
            )),
        }
    }

    fn scope_namespaces(&self, _: &App) -> Option<Vec<String>> {
        (matches!(self.mode, Mode::Cluster(_)) && self.namespaced).then(|| self.namespaces.clone())
    }

    fn set_scope_namespaces(
        &mut self,
        namespaces: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_namespaces(namespaces, window, cx);
        cx.notify();
    }

    fn tab_context(&self, _: &App) -> Option<TabContext> {
        let Mode::Cluster(cluster) = &self.mode else {
            return None;
        };
        Some(TabContext {
            cluster: cluster.clone(),
            namespace: match self.namespaces.as_slice() {
                // Cluster-scoped kinds (Nodes) have no namespace to show.
                _ if !self.namespaced => TabNamespace::Keep,
                [] => TabNamespace::All,
                [namespace] => TabNamespace::One(namespace.clone()),
                // The title bar shows one namespace or all.
                _ => TabNamespace::Keep,
            },
        })
    }
}

impl Render for ResourceListView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        table::render(self, window, cx)
    }
}

/// The namespaces of a cluster-wide source's rows, for per-row-namespace related watches;
/// `None` (watch the whole cluster) above [`RELATED_NAMESPACES_MAX`].
/// The status chips of the pod list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PodBucket {
    Failing,
    Pending,
    Running,
    Completed,
}

impl PodBucket {
    pub(crate) const ALL: [PodBucket; 4] = [
        PodBucket::Failing,
        PodBucket::Pending,
        PodBucket::Running,
        PodBucket::Completed,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            PodBucket::Failing => "Failing",
            PodBucket::Pending => "Pending",
            PodBucket::Running => "Running",
            PodBucket::Completed => "Completed",
        }
    }

    /// The chip of a pod: failing (red status) first, else by phase. Pods in no chip (an
    /// unknown phase) only count for All.
    fn of(pod: &serde_json::Value, failing: bool) -> Option<Self> {
        if failing {
            return Some(PodBucket::Failing);
        }
        match pod["status"]["phase"].as_str().unwrap_or_default() {
            "Pending" => Some(PodBucket::Pending),
            "Running" => Some(PodBucket::Running),
            "Succeeded" => Some(PodBucket::Completed),
            _ => None,
        }
    }
}

/// How many pods each status chip has.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PodCounts {
    pub(crate) all: usize,
    by: [usize; 4],
}

impl PodCounts {
    fn add(&mut self, bucket: Option<PodBucket>) {
        self.all += 1;
        if let Some(bucket) = bucket {
            self.by[bucket as usize] += 1;
        }
    }

    pub(crate) fn get(&self, bucket: PodBucket) -> usize {
        self.by[bucket as usize]
    }
}

/// Where a row goes when problems come first: failing, then pending pods, then the rest.
fn problem_rank(health: Option<(bool, Option<PodBucket>)>) -> u8 {
    match health {
        Some((true, _)) => 0,
        Some((false, Some(PodBucket::Pending))) => 1,
        _ => 2,
    }
}

fn row_namespaces(source: &Source, cx: &App) -> Option<Vec<String>> {
    distinct_namespaces(
        source
            .store
            .read(cx)
            .objects()
            .values()
            .filter_map(|o| format::namespace(o)),
        source.spec.only.as_deref(),
        RELATED_NAMESPACES_MAX,
    )
}

/// The distinct namespaces among `namespaces` (only those in `only`, when given), sorted;
/// `None` when there are more than `max`.
fn distinct_namespaces<'a>(
    namespaces: impl IntoIterator<Item = &'a str>,
    only: Option<&[String]>,
    max: usize,
) -> Option<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for ns in namespaces {
        if only.is_some_and(|only| !only.iter().any(|o| o == ns)) {
            continue;
        }
        if !out.iter().any(|n| n == ns) {
            if out.len() == max {
                return None;
            }
            out.push(ns.to_string());
        }
    }
    out.sort();
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kubyl_core::CellButton;

    #[test]
    fn problems_rank_failing_then_pending() {
        let mut ranks = [
            problem_rank(Some((false, Some(PodBucket::Running)))),
            problem_rank(Some((false, Some(PodBucket::Pending)))),
            problem_rank(Some((true, Some(PodBucket::Failing)))),
            problem_rank(None),
        ];
        assert_eq!(ranks, [2, 1, 0, 2]);
        ranks.sort();
        assert_eq!(ranks, [0, 1, 2, 2]);
    }

    fn column(id: &str, title: &str) -> ColumnDef {
        ColumnDef::new(id.to_string(), title.to_string(), ColumnWidth::Fixed(80.0))
    }

    #[test]
    fn pods_fall_into_status_chips() {
        let pod = |phase: &str| serde_json::json!({"status": {"phase": phase}});
        assert_eq!(
            PodBucket::of(&pod("Running"), true),
            Some(PodBucket::Failing)
        );
        assert_eq!(
            PodBucket::of(&pod("Running"), false),
            Some(PodBucket::Running)
        );
        assert_eq!(
            PodBucket::of(&pod("Pending"), false),
            Some(PodBucket::Pending)
        );
        assert_eq!(
            PodBucket::of(&pod("Succeeded"), false),
            Some(PodBucket::Completed)
        );
        assert_eq!(PodBucket::of(&pod("Unknown"), false), None);
        let mut counts = PodCounts::default();
        for bucket in [Some(PodBucket::Failing), Some(PodBucket::Running), None] {
            counts.add(bucket);
        }
        assert_eq!(counts.all, 3);
        assert_eq!(counts.get(PodBucket::Failing), 1);
        assert_eq!(counts.get(PodBucket::Pending), 0);
    }

    #[test]
    fn csv_has_the_visible_columns_in_the_order_of_the_rows() {
        let columns = [column("name", "Name"), column("status", "Status")];
        // Rows arrive sorted and filtered, the export keeps their order.
        let rows = ["web-2", "web-1"];
        let (header, records) = csv_records(&columns, &rows, |row, def| match def.id.as_ref() {
            "name" => CellValue::Text((*row).into()),
            _ => CellValue::Status {
                label: "Running".into(),
                tone: kubyl_core::Tone::Good,
            },
        });
        let text = kubyl_core::csv::write(&header, &records);
        assert_eq!(text, "Name,Status\r\nweb-2,Running\r\nweb-1,Running\r\n");
    }

    #[test]
    fn csv_guards_object_controlled_text_and_flattens_links() {
        let columns = [column("name", "Name"), column("bindings", "Bindings")];
        let (header, records) =
            csv_records(&columns, &["=cmd|' /C calc'!A0"], |row, def| {
                match def.id.as_ref() {
                    "name" => CellValue::Text((*row).into()),
                    _ => CellValue::Buttons(vec![
                        CellButton::new("a", |_| unreachable!()),
                        CellButton::new("b,c", |_| unreachable!()),
                    ]),
                }
            });
        let text = kubyl_core::csv::write(&header, &records);
        assert_eq!(text, "Name,Bindings\r\n'=cmd|' /C calc'!A0,\"a, b,c\"\r\n");
    }

    #[test]
    fn secrets_are_guarded_before_discovery_names_the_kind() {
        assert_eq!(export_kind(&Gvr::new("", "v1", "secrets"), None), "Secret");
        assert_eq!(
            export_kind(&Gvr::new("apps", "v1", "deployments"), None),
            ""
        );
    }

    #[test]
    fn secret_exports_drop_every_column_but_counts() {
        let columns = vec![
            column("name", "Name"),
            column("type", "Type"),
            column("data", "Data"),
            column("value", "Value"),
            column("age", "Age"),
        ];
        let kept = exportable_columns(columns.clone(), "", "Secret");
        let ids: Vec<&str> = kept.iter().map(|c| c.id.as_ref()).collect();
        assert_eq!(ids, ["name", "type", "data", "age"]);
        assert_eq!(exportable_columns(columns, "", "ConfigMap").len(), 5);
    }

    #[test]
    fn related_watches_follow_the_namespaces_of_the_rows() {
        let rows = ["b", "a", "b", "c"];
        assert_eq!(
            distinct_namespaces(rows, None, RELATED_NAMESPACES_MAX),
            Some(vec!["a".to_string(), "b".into(), "c".into()])
        );
        // Only the selected namespaces of a source.
        let only = ["b".to_string()];
        assert_eq!(
            distinct_namespaces(rows, Some(&only), RELATED_NAMESPACES_MAX),
            Some(vec!["b".to_string()])
        );
        // No rows: no watch.
        assert_eq!(distinct_namespaces([], None, 2), Some(vec![]));
        // Up to the cap one watch per namespace, above it one for the whole cluster.
        assert_eq!(distinct_namespaces(["a", "b"], None, 2).unwrap().len(), 2);
        assert_eq!(distinct_namespaces(["a", "b", "c"], None, 2), None);
    }

    #[test]
    fn related_specs_differ_by_source_scope() {
        let spec = RelatedSpec {
            source: 0,
            cluster: ClusterId::new("a"),
            scope: None,
            kind: "ValidatingAdmissionPolicy".into(),
            column: "bindings",
            gvr: Gvr::new(
                "admissionregistration.k8s.io",
                "v1",
                "validatingadmissionpolicybindings",
            ),
            namespaces: None,
        };
        assert_eq!(spec, spec.clone());
        let other_scope = RelatedSpec {
            scope: Some("shop".into()),
            ..spec.clone()
        };
        assert_ne!(spec, other_scope);
        let other_cluster = RelatedSpec {
            cluster: ClusterId::new("b"),
            ..spec.clone()
        };
        assert_ne!(spec, other_cluster);
    }

    #[test]
    fn shown_buttons_compare_by_their_look() {
        let button = |label: &str| {
            CellValue::Buttons(vec![CellButton::new(label.to_string(), |_| {
                Box::new(ToggleWide)
            })])
        };
        assert_eq!(shown_cell(&button("80")), shown_cell(&button("80")));
        assert_ne!(shown_cell(&button("80")), shown_cell(&button("443")));
    }

    /// A list of `objects` in a window, drawn once, with Name and Age columns.
    fn drawn_list(
        objects: Vec<serde_json::Value>,
        cx: &mut gpui::TestAppContext,
    ) -> (
        Entity<ResourceListView>,
        &mut gpui::VisualTestContext,
        tempfile::TempDir,
    ) {
        let dir = tempfile::tempdir().unwrap();
        cx.update(|cx| {
            gpui_component::init(cx);
            kubyl_core::init(cx);
            kubyl_settings::init_with_dir(cx, dir.path());
            kubyl_ui::init(cx);
            kubyl_resources::init(cx);
        });
        let target = ResourceRef::list(
            ClusterId::new("test"),
            Gvr::new("", "v1", "pods"),
            Some("default".into()),
        );
        let (list, cx) = cx.add_window_view(|window, cx| ResourceListView::new(target, window, cx));
        list.update(cx, |list, cx| {
            list.columns = vec![column("name", "Name"), column("age", "Age")];
            list.rows = objects
                .into_iter()
                .map(|object| {
                    let name = format::name(&object).to_string();
                    rows::Row {
                        source: 0,
                        cluster: ClusterId::new("test"),
                        key: format!("default/{name}").into(),
                        object: Arc::new(object),
                    }
                })
                .collect();
            cx.notify();
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.refresh();
            let _ = window.draw(cx);
        });
        (list, cx, dir)
    }

    fn pod(name: &str, age: jiff::SignedDuration) -> serde_json::Value {
        let created = jiff::Timestamp::now() - age;
        serde_json::json!({
            "metadata": {
                "name": name,
                "namespace": "default",
                "creationTimestamp": created.strftime("%Y-%m-%dT%H:%M:%SZ").to_string(),
            }
        })
    }

    #[gpui::test]
    fn old_ages_do_not_repaint_the_list(cx: &mut gpui::TestAppContext) {
        let (list, cx, _dir) = drawn_list(
            vec![
                pod("old", jiff::SignedDuration::from_hours(30)),
                pod("older", jiff::SignedDuration::from_hours(24 * 40)),
            ],
            cx,
        );
        list.read_with(cx, |list, cx| {
            let shown = list.shown.as_ref().expect("the rows were rendered");
            assert_eq!(shown.range, 0..2);
            assert_eq!(shown.cells.len(), 4);
            // Day-old ages read the same a second later: no repaint.
            assert!(!list.shown_cells_changed(cx));
        });
    }

    #[gpui::test]
    fn a_shown_age_that_reads_differently_repaints(cx: &mut gpui::TestAppContext) {
        let (list, cx, _dir) =
            drawn_list(vec![pod("old", jiff::SignedDuration::from_hours(30))], cx);
        list.update(cx, |list, cx| {
            assert!(!list.shown_cells_changed(cx));
            // As if the clock moved on by days.
            let older = pod("old", jiff::SignedDuration::from_hours(24 * 40));
            list.rows[0].object = Arc::new(older);
            assert!(list.shown_cells_changed(cx));
            // Rows gone since the render: repaint.
            list.rows.clear();
            assert!(list.shown_cells_changed(cx));
        });
    }
}
