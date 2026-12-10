//! The Helm releases list (board 7, phase 12): the releases of a cluster, failed and pending
//! first. The selected release (summary, history, resources) shows in the right dock's Details
//! panel ([`kubyl_core::Inspector`]). The Operators tab renders the list on its "Helm releases"
//! sub-tab; values, manifest and notes open in the release's own tab ([`crate::release`]).
//!
//! The view owns its selection, keys and details; the embedding view owns the filter and passes
//! the query in ([`ReleasesView::set_query`]).

use std::ops::Range;
use std::sync::Arc;

use gpui::{
    AnyElement, AnyView, App, AppContext as _, Context, Entity, FocusHandle, Focusable, FontWeight,
    IntoElement, Render, ScrollStrategy, Subscription, Task, UniformListScrollHandle, Window,
    actions, div, prelude::*, px, uniform_list,
};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use kubyl_core::actions::OpenView;
use kubyl_core::inspector::delegate;
use kubyl_core::{
    ActionRegistry, ActionSpec, ActiveView, ClusterId, ColumnDef, ColumnWidth, CustomDetails, Gvk,
    Gvr, Inspector, ResourceRef, Tone, ViewKind, ViewRegistry, ViewRequest, spawn_kube,
};
use kubyl_kube::ConnectionManager;
use kubyl_ui::{
    ActiveColors, Button, Chip, Colors, EmptyState, FilterChip, Icon, IconName, IssueCard, KvList,
    Pill, Section, StatusPill, dropdown_button, fonts, h_flex, kv_link, kv_mono, kv_text, sizes, u,
    v_flex,
};

use crate::present::{self, ManifestObject};
use crate::release::ReleaseTab;
use crate::service::{Helm, HelmLease, ReleaseRow, Snapshot, SummaryState};
use crate::widgets;

/// Key context of the list (keys work there, never in the embedding view's filter).
pub const CONTEXT: &str = "HelmReleases";

/// One-line rows: the release name, then its namespace.
const ROW_HEIGHT: f32 = sizes::TABLE_ROW;

actions!(
    helm_releases,
    [
        /// Opens the selected Helm release.
        OpenRelease,
        /// Opens the selected release on its values.
        ReleaseValues,
        /// Opens the selected release on its manifest.
        ReleaseManifest,
        /// Opens the selected release on its history.
        ReleaseHistory,
        /// Copies a `helm` command for the selected release.
        HelmCommands,
        /// Upgrades the selected release.
        Upgrade,
        /// Rolls the selected release back.
        RollBack,
        /// Uninstalls the selected release.
        Uninstall,
        /// Installs a chart (into the list's cluster).
        Install,
        /// Asks the agent about the selected release.
        AskAgent,
    ]
);

pub(crate) fn init(cx: &mut App) {
    for (spec, keys) in [
        (
            ActionSpec::new("Helm: Open Release", OpenRelease).hint("Open release"),
            "enter",
        ),
        (
            ActionSpec::new("Helm: Values", ReleaseValues).hint("Values"),
            "v",
        ),
        (
            ActionSpec::new("Helm: Manifest", ReleaseManifest).hint("Manifest"),
            "m",
        ),
        (
            ActionSpec::new("Helm: History", ReleaseHistory).hint("History"),
            "h",
        ),
        (
            ActionSpec::new("Helm Releases: Upgrade…", Upgrade).hint("Upgrade…"),
            "u",
        ),
        (
            ActionSpec::new("Helm Releases: Roll Back…", RollBack).hint("Roll back…"),
            "b",
        ),
        (
            ActionSpec::new("Helm Releases: Uninstall…", Uninstall).hint("Uninstall…"),
            "ctrl-d",
        ),
        (
            ActionSpec::new("Helm Releases: Install Chart…", Install).hint("Install chart…"),
            "i",
        ),
        (
            ActionSpec::new("Helm Releases: Ask Agent", AskAgent).hint("Ask agent"),
            "shift-a",
        ),
        (
            ActionSpec::new("Helm: Copy helm Command…", HelmCommands).hint("Copy helm command"),
            "c",
        ),
    ] {
        ActionRegistry::register(cx, spec.bind(keys, Some(CONTEXT)));
    }
}

/// The objects of the selected release (from its manifest; nothing secret is kept).
pub(crate) enum HelmResources {
    Loading(#[allow(dead_code)] Task<()>),
    Ready(Vec<ManifestObject>),
    Failed(String),
}

pub fn release_key(row: &ReleaseRow) -> String {
    format!("helm:{}/{}/{}", row.namespace, row.name, row.driver.label())
}

pub fn status_tone(status: &str) -> Tone {
    match status {
        "deployed" => Tone::Good,
        "failed" => Tone::Bad,
        "superseded" | "uninstalled" => Tone::Muted,
        "uninstalling" => Tone::Warning,
        s if s.starts_with("pending") => Tone::Warning,
        _ => Tone::Neutral,
    }
}

/// The kubeconfig file and context of a cluster, for `helm --kubeconfig --kube-context`.
pub fn kube_target(cluster: &ClusterId, cx: &App) -> Option<present::KubeTarget> {
    let manager = ConnectionManager::try_global(cx)?.read(cx);
    let info = manager.context(cluster)?;
    Some(present::KubeTarget {
        context: info.context.clone(),
        kubeconfig: info.file.clone(),
    })
}

/// The releases of `cluster`, if its watches run.
pub fn snapshot(cluster: &ClusterId, cx: &App) -> Option<Arc<Snapshot>> {
    Helm::global(cx)?.read(cx).snapshot(cluster, cx)
}

/// The status chips over the list (`All · Failing · Pending`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StatusFilter {
    Failing,
    Pending,
}

impl StatusFilter {
    fn matches(self, status: &str) -> bool {
        match self {
            StatusFilter::Failing => status == "failed",
            StatusFilter::Pending => status.starts_with("pending") || status == "uninstalling",
        }
    }
}

/// The release list of one cluster; its selection's details go to the Details panel.
pub struct ReleasesView {
    status: Option<StatusFilter>,
    cluster: ClusterId,
    /// Namespace the list is limited to (opened from a favorite).
    namespace: Option<String>,
    query: String,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    selected: Option<String>,
    /// The selected release shows in the Details panel (the Details action toggles it).
    details_open: bool,
    /// The tab the list lives in: its details show while that tab is active.
    scope: Option<ViewRequest>,
    /// The details view for the panel (built once) and the key last published to it.
    inspector: Option<AnyView>,
    published: Option<Option<String>>,
    /// The keys of the rows, in order (keyboard navigation).
    keys: Vec<String>,
    /// The rows the list shows (built on render, read by its `uniform_list`).
    rows: Vec<ReleaseRow>,
    resources: Option<(String, HelmResources)>,
    _lease: Option<HelmLease>,
    _subscriptions: Vec<Subscription>,
}

impl ReleasesView {
    pub fn new(cluster: ClusterId, cx: &mut Context<Self>) -> Self {
        let mut subscriptions = Vec::new();
        if let Some(helm) = Helm::global(cx) {
            subscriptions.push(cx.observe(&helm, |_, _, cx| cx.notify()));
        }
        if let Some(ops) = crate::ops::HelmOps::global(cx) {
            subscriptions.push(cx.observe(&ops, |_, _, cx| cx.notify()));
        }
        if let Some(manager) = ConnectionManager::try_global(cx) {
            subscriptions.push(cx.observe(&manager, |_, _, cx| cx.notify()));
        }
        // Activating the tab puts its release back into the Details panel.
        subscriptions.push(cx.observe_global::<ActiveView>(|this, cx| {
            if this.scope.is_some() && ActiveView::get(cx) == this.scope.as_ref() {
                this.published = None;
                this.sync_inspector(cx);
            }
        }));
        let lease = Helm::watch(&cluster, cx);
        let scope = Some(operators_request(&cluster));
        Self {
            status: None,
            cluster,
            namespace: None,
            query: String::new(),
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            selected: None,
            details_open: true,
            scope,
            inspector: None,
            published: None,
            keys: Vec::new(),
            rows: Vec::new(),
            resources: None,
            _lease: lease,
            _subscriptions: subscriptions,
        }
    }

    pub fn cluster(&self) -> &ClusterId {
        &self.cluster
    }

    /// The tab the list is embedded in (default: the cluster's Operators tab). Its details show
    /// in the Details panel while that tab is active; `None` shows them whatever tab is.
    pub fn set_scope(&mut self, scope: Option<ViewRequest>, cx: &mut Context<Self>) {
        self.scope = scope;
        self.published = None;
        self.sync_inspector(cx);
    }

    /// The list is hidden (the embedding view shows another sub-tab): its release leaves the
    /// Details panel until the list is shown again (renders).
    pub fn hide_details(&mut self, cx: &mut Context<Self>) {
        self.published = None;
        Inspector::clear(cx);
    }

    /// Puts the selected release into the Details panel, or clears it.
    fn sync_inspector(&mut self, cx: &mut Context<Self>) {
        let key = self.details_open.then(|| self.selected.clone()).flatten();
        if self.published.as_ref() == Some(&key) {
            return;
        }
        let row = key.as_ref().and_then(|_| self.selected_release(cx));
        let Some(row) = row else {
            self.published = Some(key);
            Inspector::clear(cx);
            return;
        };
        let view = match &self.inspector {
            Some(view) => view.clone(),
            None => {
                let view = delegate(cx, Self::render_details);
                self.inspector = Some(view.clone());
                view
            }
        };
        let shown = Inspector::show(
            cx,
            CustomDetails::new(row.name.clone(), view)
                .icon(IconName::Anchor.path())
                .scope(self.scope.clone()),
        );
        // A background tab publishes again once it's active.
        if shown {
            self.published = Some(key);
        }
    }

    /// The filter (lowercase words, all must match).
    pub fn set_query(&mut self, query: String, cx: &mut Context<Self>) {
        if self.query != query {
            self.query = query;
            self.scroll.scroll_to_item(0, ScrollStrategy::Top);
            cx.notify();
        }
    }

    pub fn namespace(&self) -> Option<&str> {
        self.namespace.as_deref()
    }

    pub fn set_namespace(&mut self, namespace: Option<String>, cx: &mut Context<Self>) {
        self.namespace = namespace;
        cx.notify();
    }

    pub fn selected_key(&self) -> Option<&String> {
        self.selected.as_ref()
    }

    pub fn select(&mut self, key: String, cx: &mut Context<Self>) {
        if let Some(index) = self.keys.iter().position(|k| k == &key) {
            self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
        }
        self.selected = Some(key);
        self.details_open = true;
        self.sync_inspector(cx);
        cx.notify();
    }

    pub fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.keys.is_empty() {
            return;
        }
        let current = self
            .selected
            .as_ref()
            .and_then(|k| self.keys.iter().position(|x| x == k));
        let next = match current {
            None => 0,
            Some(i) => (i as isize + delta).clamp(0, self.keys.len() as isize - 1) as usize,
        };
        let key = self.keys[next].clone();
        if let Some(index) = self.keys.iter().position(|k| k == &key) {
            self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
        }
        self.selected = Some(key);
        self.sync_inspector(cx);
        cx.notify();
    }

    pub fn toggle_details(&mut self, cx: &mut Context<Self>) {
        self.details_open = !self.details_open || self.selected.is_none();
        if self.selected.is_none()
            && let Some(first) = self.keys.first().cloned()
        {
            self.selected = Some(first);
        }
        self.sync_inspector(cx);
        cx.notify();
    }

    fn matches(query: &str, haystack: &str) -> bool {
        let haystack = haystack.to_lowercase();
        query.split_whitespace().all(|w| haystack.contains(w))
    }

    pub fn selected_release(&self, cx: &App) -> Option<ReleaseRow> {
        let key = self.selected.as_ref()?;
        snapshot(&self.cluster, cx)?
            .releases
            .iter()
            .find(|r| &release_key(r) == key)
            .cloned()
    }

    /// The rows after the namespace and the filter: failed and pending releases first (they
    /// need attention), then by name.
    fn build_rows(&mut self, snapshot: &Snapshot) {
        let query = self.query.trim().to_lowercase();
        let namespace = self.namespace.clone();
        self.rows = snapshot
            .releases
            .iter()
            .filter(|r| namespace.as_ref().is_none_or(|ns| &r.namespace == ns))
            .filter(|r| self.status.is_none_or(|f| f.matches(&r.latest().status)))
            .filter(|r| {
                query.is_empty() || {
                    let chart = r.summary().map(|s| s.chart_label()).unwrap_or_default();
                    Self::matches(
                        &query,
                        &format!("{} {} {} {}", r.name, r.namespace, chart, r.latest().status),
                    )
                }
            })
            .cloned()
            .collect();
        self.rows.sort_by(|a, b| {
            (attention_rank(&a.latest().status), &a.name, &a.namespace).cmp(&(
                attention_rank(&b.latest().status),
                &b.name,
                &b.namespace,
            ))
        });
        self.keys = self.rows.iter().map(release_key).collect();
        if self.selected.is_none()
            && let Some(first) = self.keys.first().cloned()
        {
            self.selected = Some(first);
        }
    }

    fn columns(&self) -> Vec<ColumnDef> {
        vec![
            ColumnDef::new(
                "name",
                "Release",
                ColumnWidth::Flex {
                    weight: 1.2,
                    min: 170.0,
                },
            ),
            ColumnDef::new(
                "chart",
                "Chart",
                ColumnWidth::Flex {
                    weight: 1.2,
                    min: 150.0,
                },
            ),
            ColumnDef::new("app", "App", ColumnWidth::Fixed(96.0)),
            ColumnDef::new("revision", "Rev", ColumnWidth::Fixed(56.0)),
            ColumnDef::new("status", "Status", ColumnWidth::Fixed(140.0)),
            ColumnDef::new("updated", "Updated", ColumnWidth::Fixed(80.0)),
        ]
    }

    fn render_problem(
        &self,
        problem: String,
        scope: Option<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.colors().clone();
        let namespaces = ConnectionManager::try_global(cx)
            .map(|m| m.read(cx).namespaces(&self.cluster).names)
            .unwrap_or_default();
        let cluster = self.cluster.clone();
        let current = scope.clone();
        let menu = dropdown_button(
            "helm-scope",
            scope.unwrap_or_else(|| "All namespaces".into()),
            None,
            &colors,
        )
        .flex_none()
        .dropdown_menu(move |mut menu, _, _| {
            menu = menu.max_h(px(360.0)).scrollable(true);
            let pick = |value: Option<String>| {
                let cluster = cluster.clone();
                move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                    if let Some(helm) = Helm::global(cx) {
                        let value = value.clone();
                        helm.update(cx, |h, cx| h.set_scope(&cluster, value, cx));
                    }
                }
            };
            menu = menu.item(
                PopupMenuItem::new("All namespaces (needs list on secrets cluster-wide)")
                    .checked(current.is_none())
                    .on_click(pick(None)),
            );
            for ns in &namespaces {
                menu = menu.item(
                    PopupMenuItem::new(ns.clone())
                        .checked(current.as_ref() == Some(ns))
                        .on_click(pick(Some(ns.clone()))),
                );
            }
            menu
        });
        h_flex()
            .flex_none()
            .px(u(12.0))
            .py(u(6.0))
            .gap(u(8.0))
            .bg(colors.yellow.opacity(0.1))
            .border_b_1()
            .border_color(colors.yellow.opacity(0.3))
            .text_size(u(12.5))
            .child(Icon::new(IconName::Lock).size(13.0).color(colors.yellow))
            .child(div().flex_1().min_w_0().child(problem))
            .child(menu)
            .into_any_element()
    }

    fn render_rows(&mut self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let colors = cx.colors().clone();
        let columns = self.columns();
        let selected = self.selected.clone();
        range
            .filter_map(|index| {
                let row = self.rows.get(index)?.clone();
                let key = release_key(&row);
                Some(
                    widgets::row(
                        ("helm-row", index),
                        selected.as_ref() == Some(&key),
                        ROW_HEIGHT,
                        &colors,
                    )
                    .children(columns.iter().map(|def| {
                        widgets::column_cell(def).child(cell(&row, def.id.as_ref(), &colors))
                    }))
                    .on_click(
                        cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                            this.focus.focus(window, cx);
                            this.selected = Some(key.clone());
                            this.details_open = true;
                            this.sync_inspector(cx);
                            cx.notify();
                            if event.click_count() == 2 {
                                this.open_release(None, window, cx);
                            }
                        }),
                    )
                    .into_any_element(),
                )
            })
            .collect()
    }

    /// Loads the selected release's objects (its manifest, decoded on Tokio; only kinds and
    /// names are kept).
    fn ensure_resources(&mut self, row: &ReleaseRow, cx: &mut Context<Self>) {
        let key = format!("{}#{}", release_key(row), row.latest().revision);
        if self.resources.as_ref().is_some_and(|(k, _)| k == &key) {
            return;
        }
        let Some(client) =
            ConnectionManager::try_global(cx).and_then(|m| m.read(cx).client(&self.cluster))
        else {
            return;
        };
        let load = spawn_kube(cx, {
            let (driver, namespace, object) = (
                row.driver,
                row.namespace.clone(),
                row.latest().object.clone(),
            );
            async move {
                let release = crate::service::load(client, driver, namespace, object).await?;
                Ok::<_, String>(present::manifest_objects(&release.manifest))
            }
        });
        let task_key = key.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = load.await;
            this.update(cx, |this, cx| {
                if this.resources.as_ref().is_some_and(|(k, _)| k == &task_key) {
                    this.resources = Some((
                        task_key,
                        match result {
                            Ok(objects) => HelmResources::Ready(objects),
                            Err(err) => HelmResources::Failed(err),
                        },
                    ));
                    cx.notify();
                }
            })
            .ok();
        });
        self.resources = Some((key, HelmResources::Loading(task)));
    }

    /// The selected release for the Details panel: summary, history, resources.
    fn render_details(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(row) = self.selected_release(cx) else {
            return EmptyState::new("Select a release.").into_any_element();
        };
        self.ensure_resources(&row, cx);
        let colors = cx.colors().clone();
        let latest = row.latest().clone();
        let writable = !crate::cli::read_only(&self.cluster, cx);
        let failed = latest.status == "failed";
        let description = row.summary().and_then(|s| s.description.clone());
        let mut summary = widgets::plain_section().when(failed, |this| {
            let can_roll_back = writable && row.revisions.len() > 1;
            this.child(
                IssueCard::new(format!("Rev {} failed", latest.revision))
                    .when_some(description.clone(), |this, d| this.message(d))
                    .when(can_roll_back, |this| {
                        this.action(
                            Button::new("release-issue-rollback")
                                .small()
                                .icon(IconName::RotateCcw)
                                .label("Roll back…")
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.rollback(window, cx)),
                                ),
                        )
                    }),
            )
        });
        match &row.summary {
            SummaryState::Ready(s) => {
                let rows = KvList::new()
                    .row(
                        "Chart",
                        kv_mono("chart", format!("{} {}", s.chart.name, s.chart.version)),
                    )
                    .row(
                        "App version",
                        kv_mono(
                            "app-version",
                            s.chart.app_version.clone().unwrap_or_else(|| "—".into()),
                        ),
                    )
                    .row_opt(
                        "First deployed",
                        s.first_deployed.map(|first| {
                            kv_text(
                                "first-deployed",
                                format!("{} ago", widgets::ago(Some(first))),
                            )
                        }),
                    )
                    .row_opt(
                        "Description",
                        s.description
                            .clone()
                            .map(|description| kv_text("description", description)),
                    )
                    .row(
                        "Stored in",
                        kv_text(
                            "stored-in",
                            format!("{}s · {}", row.driver.label(), latest.object),
                        ),
                    );
                summary = summary.child(rows);
            }
            SummaryState::Loading => {
                summary = summary.child(
                    div()
                        .text_size(u(12.0))
                        .text_color(colors.text_dim)
                        .child("Reading the release…"),
                );
            }
            SummaryState::Failed(err) => {
                summary = summary.child(widgets::note(
                    IconName::TriangleAlert,
                    colors.yellow,
                    err.clone(),
                    &colors,
                ));
            }
        }
        // One primary action; the rest wait in "⋯" (Uninstall last, after a separator).
        let weak = cx.entity().downgrade();
        let can_roll_back = row.revisions.len() > 1;
        let more = kubyl_ui::dropdown_icon_button("release-more", IconName::Ellipsis, &colors)
            .flex_none()
            .tooltip("More actions")
            .dropdown_menu(move |mut menu, _, _| {
                let run = |f: fn(&mut ReleasesView, &mut Window, &mut Context<ReleasesView>)| {
                    let weak = weak.clone();
                    move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
                        weak.update(cx, |this, cx| f(this, window, cx)).ok();
                    }
                };
                if writable {
                    menu = menu
                        .item(PopupMenuItem::new("Upgrade…").on_click(run(ReleasesView::upgrade)))
                        .item(
                            PopupMenuItem::new("Roll back…")
                                .disabled(!can_roll_back)
                                .on_click(run(ReleasesView::rollback)),
                        );
                }
                menu = menu
                    .item(
                        PopupMenuItem::new("Copy helm command…")
                            .on_click(run(ReleasesView::commands)),
                    )
                    .item(PopupMenuItem::new("Ask agent").on_click(run(ReleasesView::ask_agent)));
                if writable {
                    menu = menu.separator().item(
                        PopupMenuItem::new("Uninstall…").on_click(run(ReleasesView::uninstall)),
                    );
                }
                menu
            });
        summary = summary.child(
            h_flex()
                .pt(u(4.0))
                .gap(u(6.0))
                .child(
                    Button::new("release-open")
                        .primary()
                        .icon(IconName::Anchor)
                        .label("Open release")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.open_release(None, window, cx)),
                        ),
                )
                .child(more),
        );
        if let Some(op) = crate::ops::HelmOps::global(cx).and_then(|ops| {
            ops.read(cx)
                .running_on(&self.cluster, &row.namespace, &row.name)
                .map(|op| op.title())
        }) {
            summary = summary.child(widgets::note(
                IconName::RefreshCw,
                colors.yellow,
                op,
                &colors,
            ));
        }
        if latest.status.starts_with("pending-")
            && crate::ops::HelmOps::global(cx).is_none_or(|ops| {
                ops.read(cx)
                    .running_on(&self.cluster, &row.namespace, &row.name)
                    .is_none()
            })
        {
            summary = summary.child(widgets::note(
                IconName::TriangleAlert,
                colors.yellow,
                stuck_hint(&row),
                &colors,
            ));
        }
        let mut history = Section::new("section-history", "History");
        let shown = row.revisions.len().min(10);
        for (index, revision) in row.revisions.iter().take(10).enumerate() {
            let note = (index == 0).then(|| description.clone()).flatten();
            history = history.child(widgets::timeline_item(
                ("release-revision", index),
                widgets::TimelineEntry {
                    revision: revision.revision,
                    status: revision.status.clone(),
                    tone: status_tone(&revision.status),
                    when: format!("{} ago", widgets::ago(revision.modified)),
                    note: note.filter(|_| !failed),
                    current: index == 0,
                    last: index + 1 == shown,
                },
                &colors,
            ));
        }
        if row.revisions.len() > 10 {
            history = history.child(
                div()
                    .text_size(u(11.5))
                    .text_color(colors.text_dim)
                    .child(format!("and {} older", row.revisions.len() - 10)),
            );
        }
        let resources = match self.resources.as_ref().map(|(_, r)| r) {
            Some(HelmResources::Ready(objects)) => {
                let mut own: Vec<&ManifestObject> = objects.iter().filter(|o| !o.hook).collect();
                own.sort_by_key(|o| (present::kind_rank(&o.kind), o.kind.clone(), o.name.clone()));
                let section = Section::new("section-resources", "Resources").count(own.len());
                // In a card, like every other key/value list in the dock.
                let mut list = KvList::new();
                let discovery = ConnectionManager::try_global(cx)
                    .and_then(|m| m.read(cx).discovery(&self.cluster));
                for (i, object) in own.iter().take(14).enumerate() {
                    let target = discovery.as_ref().and_then(|d| {
                        let (group, version) = object
                            .api_version
                            .split_once('/')
                            .unwrap_or(("", object.api_version.as_str()));
                        let info = d.by_gvk(&Gvk::new(group, version, &object.kind))?;
                        let namespace = info.namespaced.then(|| {
                            object
                                .namespace
                                .clone()
                                .unwrap_or_else(|| row.namespace.clone())
                        });
                        Some(ResourceRef::object(
                            self.cluster.clone(),
                            info.gvr.clone(),
                            namespace,
                            object.name.clone(),
                        ))
                    });
                    list = list.row(
                        object.kind.clone(),
                        match target {
                            Some(target) => kv_link(
                                ("release-object", i),
                                object.name.clone(),
                                &colors,
                                move |_, window, cx| {
                                    let kind = ViewRegistry::object_view(cx, &target.gvr);
                                    window.dispatch_action(
                                        Box::new(OpenView(ViewRequest::for_resource(
                                            kind,
                                            target.clone(),
                                        ))),
                                        cx,
                                    );
                                },
                            )
                            .font_family(fonts::MONO)
                            .text_size(u(11.5))
                            .into_any_element(),
                            None => kv_mono(("release-object", i), object.name.clone()),
                        },
                    );
                }
                let mut section = section.when(!list.is_empty(), |this| this.child(list));
                if own.len() > 14 {
                    section = section.child(
                        div()
                            .text_size(u(11.5))
                            .text_color(colors.text_dim)
                            .child(format!("and {} more", own.len() - 14)),
                    );
                }
                section
            }
            Some(HelmResources::Failed(err)) => Section::new("section-resources", "Resources")
                .child(widgets::note(
                    IconName::TriangleAlert,
                    colors.yellow,
                    err.clone(),
                    &colors,
                )),
            _ => Section::new("section-resources", "Resources").child(
                div()
                    .text_size(u(12.0))
                    .text_color(colors.text_dim)
                    .child("Reading the manifest…"),
            ),
        };
        let version = row.summary().map(|s| s.chart.version.clone());
        v_flex()
            .size_full()
            .text_color(colors.text)
            .child(
                v_flex()
                    .flex_none()
                    .px(u(16.0))
                    .pt(u(14.0))
                    .pb(u(12.0))
                    .gap(u(6.0))
                    .border_b_1()
                    .border_color(colors.border_variant)
                    .child(
                        h_flex()
                            .gap(u(6.0))
                            .text_size(u(11.0))
                            .text_color(colors.text_faint)
                            .child(Icon::new(IconName::Anchor).size(13.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .child(format!("Helm release · {}", row.namespace)),
                            ),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(u(15.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(row.name.clone()),
                    )
                    .child(
                        h_flex()
                            .gap(u(5.0))
                            .flex_wrap()
                            .child(StatusPill::new(
                                latest.status.clone(),
                                status_tone(&latest.status),
                            ))
                            .child(Pill::neutral(format!("rev {}", latest.revision)))
                            .when_some(version.filter(|v| !v.is_empty()), |this, v| {
                                this.child(Pill::neutral(v).mono())
                            }),
                    ),
            )
            .child(
                v_flex()
                    .id("release-details")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(summary)
                    .child(widgets::plain_section().child(history))
                    .child(widgets::plain_section().child(resources)),
            )
            .into_any_element()
    }

    pub fn open_release(
        &mut self,
        tab: Option<ReleaseTab>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = self.selected_release(cx) else {
            return;
        };
        crate::release::open(&self.cluster, &row, tab, window, cx);
    }

    pub fn upgrade(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(row) = self.selected_release(cx) {
            crate::dialogs::open_upgrade(self.cluster.clone(), row, window, cx);
        }
    }

    pub fn rollback(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(row) = self.selected_release(cx) {
            crate::dialogs::open_rollback(self.cluster.clone(), row, None, window, cx);
        }
    }

    pub fn uninstall(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(row) = self.selected_release(cx) {
            crate::dialogs::open_uninstall(self.cluster.clone(), row, window, cx);
        }
    }

    pub fn install(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        crate::dialogs::open_install(
            crate::dialogs::InstallRequest {
                cluster: Some(self.cluster.clone()),
                namespace: self.namespace.clone(),
                ..Default::default()
            },
            window,
            cx,
        );
    }

    pub fn ask_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(row) = self.selected_release(cx) {
            crate::release::ask_agent(&self.cluster, &row, window, cx);
        }
    }

    pub fn commands(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.selected_release(cx) else {
            return;
        };
        let latest = row.latest().revision;
        let commands = present::commands(
            &row.name,
            &row.namespace,
            latest,
            latest,
            row.driver,
            kube_target(&self.cluster, cx).as_ref(),
        );
        crate::dialogs::open_helm_commands(
            format!("helm commands for {}", row.name),
            commands,
            window,
            cx,
        );
    }
}

impl Focusable for ReleasesView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ReleasesView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let focus_area = div()
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .flex()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .on_action(
                cx.listener(|this, _: &OpenRelease, window, cx| {
                    this.open_release(None, window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &ReleaseValues, window, cx| {
                this.open_release(Some(ReleaseTab::Values), window, cx)
            }))
            .on_action(cx.listener(|this, _: &ReleaseManifest, window, cx| {
                this.open_release(Some(ReleaseTab::Manifest), window, cx)
            }))
            .on_action(cx.listener(|this, _: &ReleaseHistory, window, cx| {
                this.open_release(Some(ReleaseTab::History), window, cx)
            }))
            .on_action(cx.listener(|this, _: &HelmCommands, window, cx| this.commands(window, cx)))
            .on_action(cx.listener(|this, _: &Upgrade, window, cx| this.upgrade(window, cx)))
            .on_action(
                cx.listener(|this, _: &crate::UpgradeRelease, window, cx| this.upgrade(window, cx)),
            )
            .on_action(cx.listener(|this, _: &RollBack, window, cx| this.rollback(window, cx)))
            .on_action(
                cx.listener(|this, _: &crate::RollBackRelease, window, cx| {
                    this.rollback(window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &Uninstall, window, cx| this.uninstall(window, cx)))
            .on_action(
                cx.listener(|this, _: &crate::UninstallRelease, window, cx| {
                    this.uninstall(window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &Install, window, cx| this.install(window, cx)))
            .on_action(
                cx.listener(|this, _: &crate::InstallChart, window, cx| this.install(window, cx)),
            )
            .on_action(cx.listener(|this, _: &AskAgent, window, cx| this.ask_agent(window, cx)));
        let Some(snapshot) = snapshot(&self.cluster, cx) else {
            self.keys.clear();
            self.defer_sync(cx);
            return v_flex()
                .size_full()
                .child(focus_area.child(EmptyState::new("Connecting to the cluster…")));
        };
        self.build_rows(&snapshot);
        self.defer_sync(cx);
        let namespace = self.namespace.clone();
        let mut banners: Vec<AnyElement> = Vec::new();
        if let Some(problem) = &snapshot.problem {
            banners.push(self.render_problem(problem.clone(), snapshot.scope.clone(), cx));
        }
        if let Some(ns) = &namespace {
            banners.push(
                h_flex()
                    .flex_none()
                    .h(u(34.0))
                    .px(u(12.0))
                    .gap(u(8.0))
                    .border_b_1()
                    .border_color(colors.border_variant)
                    .text_size(u(12.0))
                    .text_color(colors.text_muted)
                    .child("Namespace")
                    .child(
                        div()
                            .id("helm-namespace-chip")
                            .cursor_pointer()
                            .child(Chip::new(ns.clone()).mono().selected(true).removable())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.namespace = None;
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
            );
        }
        let body = if self.rows.is_empty() {
            EmptyState::new(
                if snapshot.loading {
                    "Loading Helm releases…"
                } else if snapshot.releases.is_empty() {
                    if snapshot.problem.is_some() {
                        "No Helm releases Kubyl can read."
                    } else {
                        "No Helm releases (Kubyl reads Helm 3 releases stored in Secrets or ConfigMaps)."
                    }
                } else if self.status.is_some() {
                    "No releases with this status."
                } else {
                    "No releases match the filter."
                },
            )
            .into_any_element()
        } else {
            let columns = self.columns();
            v_flex()
                .flex_1()
                .min_h_0()
                .border_t_1()
                .border_color(colors.border_variant)
                .child(widgets::header(&columns, &colors))
                .child(
                    uniform_list(
                        "helm-rows",
                        self.rows.len(),
                        cx.processor(|this, range: Range<usize>, _, cx| {
                            this.render_rows(range, cx)
                        }),
                    )
                    .flex_1()
                    .track_scroll(&self.scroll),
                )
                .into_any_element()
        };
        v_flex().size_full().children(banners).child(
            focus_area
                .items_start()
                .child(v_flex().flex_1().min_w_0().h_full().child(body)),
        )
    }
}

impl ReleasesView {
    /// The status chips (`All · Failing · Pending`) for the host's view bar, right after its
    /// sub-tab switcher. Zero-count chips hide unless selected; "All" always shows.
    pub fn status_chips(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.colors().clone();
        let Some(snapshot) = snapshot(&self.cluster, cx) else {
            return div().into_any_element();
        };
        let namespace = self.namespace.clone();
        let (failing, pending, total) = snapshot
            .releases
            .iter()
            .filter(|r| namespace.as_ref().is_none_or(|ns| &r.namespace == ns))
            .fold((0, 0, 0), |(f, p, t), r| {
                let status = &r.latest().status;
                (
                    f + usize::from(StatusFilter::Failing.matches(status)),
                    p + usize::from(StatusFilter::Pending.matches(status)),
                    t + 1,
                )
            });
        let chip = |id: &'static str,
                    label: &'static str,
                    count: usize,
                    dot: Option<gpui::Hsla>,
                    filter: Option<StatusFilter>,
                    cx: &mut Context<Self>| {
            if count == 0 && filter.is_some() && self.status != filter {
                return None;
            }
            let alert = dot.filter(|_| count > 0);
            Some(
                FilterChip::new(id, label)
                    .count(count)
                    .when_some(alert, |this, dot| this.dot(dot))
                    .alert(alert)
                    .selected(self.status == filter)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.status = if this.status == filter { None } else { filter };
                        cx.notify();
                    })),
            )
        };
        h_flex()
            .flex_none()
            .gap(u(6.0))
            .children(chip("helm-chip-all", "All", total, None, None, cx))
            .children(chip(
                "helm-chip-failing",
                "Failing",
                failing,
                Some(colors.red),
                Some(StatusFilter::Failing),
                cx,
            ))
            .children(chip(
                "helm-chip-pending",
                "Pending",
                pending,
                Some(colors.yellow),
                Some(StatusFilter::Pending),
                cx,
            ))
            .into_any_element()
    }

    /// After a render picked a selection (the first row) or lost it: publishes it once the
    /// frame is done (a global set during render would redraw the dock mid-frame).
    fn defer_sync(&mut self, cx: &mut Context<Self>) {
        let key = self.details_open.then(|| self.selected.clone()).flatten();
        if self.published.as_ref() == Some(&key) {
            return;
        }
        let this = cx.weak_entity();
        cx.defer(move |cx| {
            this.update(cx, |this, cx| this.sync_inspector(cx)).ok();
        });
    }
}

/// Failed releases first, then pending ones (an interrupted operation blocks new ones), then
/// the rest.
fn attention_rank(status: &str) -> u8 {
    if StatusFilter::Failing.matches(status) {
        0
    } else if StatusFilter::Pending.matches(status) {
        1
    } else {
        2
    }
}

/// The request of the cluster's Operators tab, which embeds the list (see
/// `kubyl_operators::view::request`; the embedder may set another with
/// [`ReleasesView::set_scope`]).
fn operators_request(cluster: &ClusterId) -> ViewRequest {
    ViewRequest::for_resource(
        ViewKind::Operators,
        ResourceRef::list(cluster.clone(), Gvr::new("", "", ""), None),
    )
}

/// What to do about a release left `pending-*` (an interrupted install, upgrade or rollback).
pub fn stuck_hint(row: &ReleaseRow) -> String {
    let status = &row.latest().status;
    let deployed = row
        .revisions
        .iter()
        .skip(1)
        .find(|r| matches!(r.status.as_str(), "deployed" | "superseded"));
    match deployed {
        Some(revision) => format!(
            "The release is {status}: no Kubyl operation runs on it. If no helm runs elsewhere, an operation was interrupted and Helm refuses new ones until you roll back to revision {} (the last deployed one).",
            revision.revision
        ),
        None => format!(
            "The release is {status} and never deployed: if no helm runs elsewhere, uninstall it and install again."
        ),
    }
}

/// Makes a [`ReleasesView`] for `cluster`.
pub fn new_view(cluster: ClusterId, cx: &mut App) -> Entity<ReleasesView> {
    cx.new(|cx| ReleasesView::new(cluster, cx))
}

fn cell(row: &ReleaseRow, column: &str, colors: &Colors) -> AnyElement {
    let summary = row.summary();
    let dim = |text: String| {
        div()
            .truncate()
            .font_family(fonts::MONO)
            .text_size(u(12.0))
            .text_color(colors.text_muted)
            .child(text)
            .into_any_element()
    };
    match column {
        "name" => h_flex()
            .min_w_0()
            .gap(u(6.0))
            .child(
                div()
                    .flex_shrink_0()
                    .max_w_full()
                    .truncate()
                    .child(row.name.clone()),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(u(11.5))
                    .text_color(colors.text_faint)
                    .child(row.namespace.clone()),
            )
            .into_any_element(),
        "chart" => match (&row.summary, summary) {
            (_, Some(s)) => h_flex()
                .min_w_0()
                .gap(u(5.0))
                .font_family(fonts::MONO)
                .text_size(u(12.0))
                .child(
                    div()
                        .flex_shrink_0()
                        .max_w_full()
                        .truncate()
                        .child(s.chart.name.clone()),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(colors.text_faint)
                        .child(s.chart.version.clone()),
                )
                .into_any_element(),
            (SummaryState::Failed(_), _) => dim("unreadable".into()),
            _ => dim("…".into()),
        },
        "app" => dim(summary
            .and_then(|s| s.chart.app_version.clone())
            .unwrap_or_default()),
        "revision" => div()
            .w_full()
            .flex()
            .justify_end()
            .pr(u(16.0))
            .font_family(fonts::MONO)
            .text_size(u(12.0))
            .child(row.latest().revision.to_string())
            .into_any_element(),
        "status" => StatusPill::new(
            row.latest().status.clone(),
            status_tone(&row.latest().status),
        )
        .into_any_element(),
        "updated" => div()
            .truncate()
            .text_size(u(12.0))
            .text_color(colors.text_faint)
            .child(format!("{} ago", widgets::ago(row.latest().modified)))
            .into_any_element(),
        _ => div().into_any_element(),
    }
}
