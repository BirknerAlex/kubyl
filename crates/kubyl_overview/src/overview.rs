//! `ViewKind::Overview` (board 4): the cluster dashboard, or a namespace's when the target has
//! a namespace (a favorite's "Open Namespace Overview").
//!
//! Counts, requests, limits and capacity come from shared watches (nodes, pods, workloads), so
//! they're live and work without any metrics source. Usage comes from `kubyl_metrics`: current
//! values from Prometheus or metrics-server, charts and sparklines from Prometheus range queries
//! (without Prometheus, KPI sparklines use the metrics-server samples collected while the
//! overview is open, and the charts make room for a "connect Prometheus" hint).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, Context, Entity, FocusHandle, Focusable,
    FontWeight, Hsla, IntoElement, Render, SharedString, Subscription, Task, Window, div,
    linear_color_stop, linear_gradient, prelude::*, relative,
};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use kubyl_charts::data::top_n;
use kubyl_charts::{
    ChartData, ChartKind, ColorRegistry, LineChart, Meter, Series, Sparkline, TimeRange,
    other_color, series_color,
};
use kubyl_core::actions::{OpenSettings, OpenView};
use kubyl_core::{
    ActiveContext, ChromeRegistry, ClusterId, Gvr, ResourceRef, TabView, Tone, ViewKind,
    ViewRequest,
};
use kubyl_kube::ConnectionManager;
use kubyl_kube::cluster_info::Distribution;
use kubyl_metrics::panels::Unit;
use kubyl_metrics::{MetricsService, RangeKey, RangeState, Source};
use kubyl_overview_core::attention::{self, Attention, NextStep, Problem};
use kubyl_resources::columns::{node_status, pod_status};
use kubyl_resources::format::{format_bytes, format_cpu, int_at, parse_quantity, str_at};
use kubyl_resources::metrics::{Usage, pod_limit, pod_resource};
use kubyl_resources::{ResourceSelection, ResourceStores, Selected, StoreHandle, StoreKey};
use kubyl_settings::{Settings, State};
use kubyl_ui::{
    ActiveColors, Button, Colors, EmptyState, Icon, IconName, Pill, ProdBadge, ProgressBar,
    Section, Segment, Segmented, StatusDot, StatusPill, dropdown_button, fonts, h_flex, sizes,
    tone_color, u, v_flex,
};
use serde_json::Value;

use crate::events::{EventsFeed, ui as event_ui};
use crate::settings::{OverviewSettings, OverviewState};

/// One breakdown chart: a query grouped by `label`, top N plus "other".
struct ChartSpec {
    title: &'static str,
    subtitle: &'static str,
    query: &'static str,
    /// The label that names a series (`namespace`, `pod`, `nodename`).
    label: &'static str,
    unit: Unit,
    /// Left out unless the Prometheus has this metric (node-exporter, CFS stats…).
    needs: &'static str,
}

/// The height of a section header row (title and trailing buttons or note).
const SECTION_HEADER: f32 = 24.0;
/// The width of an attention row's action (Open / Logs / Why?).
const ROW_ACTION_WIDTH: f32 = 56.0;
/// A node name's length in the Nodes card before it is cut in the middle.
const NODE_NAME_CHARS: usize = 32;

const CLUSTER_CHARTS: &[ChartSpec] = &[
    ChartSpec {
        title: "CPU by namespace",
        subtitle: "cores · rate(container_cpu_usage_seconds_total[5m])",
        query: "namespace_cpu",
        label: "namespace",
        unit: Unit::Cores,
        needs: "container_cpu_usage_seconds_total",
    },
    ChartSpec {
        title: "Memory working set",
        subtitle: "bytes · by namespace",
        query: "namespace_memory",
        label: "namespace",
        unit: Unit::Bytes,
        needs: "container_memory_working_set_bytes",
    },
    ChartSpec {
        title: "Network by namespace",
        subtitle: "received + transmitted · host-network pods excluded",
        query: "namespace_network",
        label: "namespace",
        unit: Unit::BytesPerSec,
        needs: "container_network_receive_bytes_total",
    },
    ChartSpec {
        title: "CPU throttling by namespace",
        subtitle: "throttled CFS periods · containers with limits",
        query: "namespace_throttling",
        label: "namespace",
        unit: Unit::Ratio,
        needs: "container_cpu_cfs_throttled_periods_total",
    },
    ChartSpec {
        title: "Disk IOPS by node",
        subtitle: "reads + writes · node-exporter",
        query: "node_disk_iops",
        label: "nodename",
        unit: Unit::PerSec,
        needs: "node_uname_info",
    },
    ChartSpec {
        title: "Dropped packets by node",
        subtitle: "in + out · node-exporter",
        query: "node_net_drops",
        label: "nodename",
        unit: Unit::PerSec,
        needs: "node_uname_info",
    },
];

const NAMESPACE_CHARTS: &[ChartSpec] = &[
    ChartSpec {
        title: "CPU by pod",
        subtitle: "cores · rate(container_cpu_usage_seconds_total[5m])",
        query: "pod_cpu",
        label: "pod",
        unit: Unit::Cores,
        needs: "container_cpu_usage_seconds_total",
    },
    ChartSpec {
        title: "Memory working set by pod",
        subtitle: "bytes · by pod",
        query: "pod_memory",
        label: "pod",
        unit: Unit::Bytes,
        needs: "container_memory_working_set_bytes",
    },
    ChartSpec {
        title: "Network by pod",
        subtitle: "received + transmitted",
        query: "pod_network",
        label: "pod",
        unit: Unit::BytesPerSec,
        needs: "container_network_receive_bytes_total",
    },
    ChartSpec {
        title: "CPU throttling by pod",
        subtitle: "throttled CFS periods · containers with limits",
        query: "pod_throttling",
        label: "pod",
        unit: Unit::Ratio,
        needs: "container_cpu_cfs_throttled_periods_total",
    },
];

/// The color scope of a series label: a namespace keeps its color on every chart that names
/// namespaces, in the overview and elsewhere.
fn color_scope(cluster: &ClusterId, label: &str) -> String {
    let kind = match label {
        "nodename" | "node" => "node",
        other => other,
    };
    format!("{cluster}/{kind}")
}

/// Totals over nodes and pods.
#[derive(Default)]
struct Totals {
    nodes: usize,
    ready: usize,
    cpu_allocatable: f64,
    memory_allocatable: f64,
    pods_allocatable: f64,
    pods: usize,
    running: usize,
    /// Pods with a red status (CrashLoopBackOff, ImagePullBackOff…). Filled from the attention
    /// list, like `pending`, so the banner and the Pods card agree.
    crashing: usize,
    /// Pods pending past the start-up grace period.
    pending: usize,
    /// Pods that ran to completion (not counted in `pods`).
    completed: usize,
    /// Cordoned nodes.
    cordoned: usize,
    cpu_requests: f64,
    cpu_limits: f64,
    memory_requests: f64,
    memory_limits: f64,
}

/// The health-line chip for pods: green only when every active pod runs, red while any is in
/// a red state, amber otherwise (Pending, ContainerCreating, Unknown…).
fn pods_check(totals: &Totals) -> Tone {
    if totals.crashing > 0 {
        Tone::Bad
    } else if totals.running < totals.pods {
        Tone::Warning
    } else {
        Tone::Good
    }
}

fn active(pod: &Value) -> bool {
    !matches!(str_at(pod, "/status/phase"), "Succeeded" | "Failed")
}

fn totals(nodes: Option<&StoreHandle>, pods: &StoreHandle, cx: &App) -> Totals {
    let mut t = Totals::default();
    if let Some(nodes) = nodes {
        for node in nodes.read(cx).objects().values() {
            t.nodes += 1;
            let status = node_status(node);
            t.ready += status.starts_with("Ready") as usize;
            t.cordoned += status.ends_with("SchedulingDisabled") as usize;
            let allocatable = |key: &str| {
                parse_quantity(str_at(node, &format!("/status/allocatable/{key}"))).unwrap_or(0.0)
            };
            t.cpu_allocatable += allocatable("cpu");
            t.memory_allocatable += allocatable("memory");
            t.pods_allocatable += allocatable("pods");
        }
    }
    for pod in pods.read(cx).objects().values() {
        if !active(pod) {
            t.completed += (str_at(pod, "/status/phase") == "Succeeded") as usize;
            continue;
        }
        t.pods += 1;
        // The Pods list's Running chip: phase Running and not failing (a crash-looping pod
        // is phase Running but counts as Failing there), so both show the same number.
        let phase = str_at(pod, "/status/phase");
        t.running +=
            (phase == "Running" && !kubyl_resources::columns::is_failing("", "Pod", pod)) as usize;
        let sum = |kind: &str, resource: &str| pod_resource(pod, kind, resource).unwrap_or(0.0);
        t.cpu_requests += sum("requests", "cpu");
        t.cpu_limits += sum("limits", "cpu");
        t.memory_requests += sum("requests", "memory");
        t.memory_limits += sum("limits", "memory");
    }
    t
}

fn percent(value: f64, of: f64) -> Option<f64> {
    (of > 0.0).then(|| value / of * 100.0)
}

/// `Amazon EKS`, `kind`…
fn distribution_name(distribution: Distribution) -> &'static str {
    match distribution {
        Distribution::Eks => "Amazon EKS",
        Distribution::Gke => "Google GKE",
        Distribution::Aks => "Azure AKS",
        other => other.label(),
    }
}

/// `1.2 cores` / `250m`.
fn cores(value: f64) -> String {
    format_cpu(value)
}

fn format_count(value: usize) -> String {
    let digits = value.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// A workload's readiness: `(ready, desired, label, tone)`.
fn workload_health(kind: &str, object: &Value) -> (i64, i64, &'static str, Tone) {
    let (ready, desired, updated) = match kind {
        "DaemonSet" => (
            int_at(object, "/status/numberReady"),
            int_at(object, "/status/desiredNumberScheduled"),
            int_at(object, "/status/updatedNumberScheduled"),
        ),
        _ => (
            int_at(object, "/status/readyReplicas"),
            object
                .pointer("/spec/replicas")
                .and_then(Value::as_i64)
                .unwrap_or(1),
            int_at(object, "/status/updatedReplicas"),
        ),
    };
    let (label, tone) = if desired == 0 {
        ("Scaled down", Tone::Muted)
    } else if ready >= desired && updated >= desired {
        ("Healthy", Tone::Good)
    } else if ready == 0 {
        ("Unavailable", Tone::Bad)
    } else {
        ("Progressing", Tone::Warning)
    };
    (ready, desired, label, tone)
}

pub struct OverviewView {
    cluster: ClusterId,
    /// Namespace variant.
    namespace: Option<String>,
    range: TimeRange,
    nodes: Option<StoreHandle>,
    pods: StoreHandle,
    workloads: Vec<(&'static str, StoreHandle)>,
    feed: Option<Entity<EventsFeed>>,
    charts: Vec<(&'static ChartSpec, Entity<LineChart>)>,
    selected_node: Option<String>,
    focus: FocusHandle,
    _ticker: Task<()>,
    /// Sections other crates add below the KPI tiles (`ChromeRegistry::add_overview_section`),
    /// built per scope.
    sections: Vec<gpui::AnyView>,
    /// Observers of the scope's stores and feed, replaced when the scope changes.
    _scope: Vec<Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl OverviewView {
    pub fn new(cluster: ClusterId, namespace: Option<String>, cx: &mut Context<Self>) -> Self {
        let range = State::get::<OverviewState>(cx)
            .range
            .as_deref()
            .and_then(TimeRange::from_label)
            .unwrap_or_default();
        let mut subscriptions =
            vec![cx.observe_global::<Settings>(|this, cx| this.refresh_charts(cx))];
        if let Some(service) = MetricsService::global(cx) {
            subscriptions.push(cx.observe(&service, |this, _, cx| {
                this.refresh_charts(cx);
                cx.notify();
            }));
        }
        if let Some(manager) = ConnectionManager::try_global(cx) {
            subscriptions.push(cx.observe(&manager, |_, _, cx| cx.notify()));
        }
        // Marks the data as wanted (the metrics cache forgets unwatched data) and ages labels.
        let ticker = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(5)).await;
                if this
                    .update(cx, |this, cx| {
                        this.refresh_charts(cx);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        // Replaced right away by `set_namespace`; the key is the same, so it's one watch.
        let pods = ResourceStores::acquire(
            cx,
            StoreKey::new(
                cluster.clone(),
                Gvr::new("", "v1", "pods"),
                namespace.clone(),
            ),
        );
        let mut this = Self {
            cluster,
            namespace: None,
            range,
            nodes: None,
            pods,
            workloads: Vec::new(),
            feed: None,
            charts: Vec::new(),
            selected_node: None,
            sections: Vec::new(),
            focus: cx.focus_handle(),
            _ticker: ticker,
            _scope: Vec::new(),
            _subscriptions: subscriptions,
        };
        this.set_namespace(namespace, cx);
        this
    }

    /// Switches between the cluster and a namespace's overview.
    fn set_namespace(&mut self, namespace: Option<String>, cx: &mut Context<Self>) {
        self.namespace = namespace.clone();
        self._scope.clear();
        let builders: Vec<_> = ChromeRegistry::global(cx).overview_sections().to_vec();
        self.sections = builders
            .iter()
            .filter_map(|section| section.build(&self.cluster, namespace.as_deref(), cx))
            .collect();
        let cluster = self.cluster.clone();
        let key = |resource: &str, group: &str, ns: Option<String>| {
            StoreKey::new(cluster.clone(), Gvr::new(group, "v1", resource), ns)
        };
        self.pods = ResourceStores::acquire(cx, key("pods", "", namespace.clone()));
        let mut stores = vec![self.pods.clone()];
        match &namespace {
            None => {
                let nodes = ResourceStores::acquire(cx, key("nodes", "", None));
                stores.push(nodes.clone());
                self.nodes = Some(nodes);
                self.workloads.clear();
                self.feed = None;
            }
            Some(ns) => {
                self.nodes = None;
                self.workloads = [
                    ("Deployment", "deployments"),
                    ("StatefulSet", "statefulsets"),
                    ("DaemonSet", "daemonsets"),
                ]
                .into_iter()
                .map(|(kind, resource)| {
                    (
                        kind,
                        ResourceStores::acquire(cx, key(resource, "apps", Some(ns.clone()))),
                    )
                })
                .collect();
                stores.extend(self.workloads.iter().map(|(_, s)| s.clone()));
                let feed = cx.new(EventsFeed::new);
                let cluster = self.cluster.clone();
                let ns = ns.clone();
                feed.update(cx, |feed, cx| feed.set_scope(Some(cluster), Some(ns), cx));
                self._scope.push(cx.observe(&feed, |_, _, cx| cx.notify()));
                self.feed = Some(feed);
            }
        }
        for store in stores {
            self._scope
                .push(cx.observe(store.entity(), |_, _, cx| cx.notify()));
        }
        let specs = match self.namespace {
            None => CLUSTER_CHARTS,
            Some(_) => NAMESPACE_CHARTS,
        };
        self.charts = specs
            .iter()
            .map(|spec| {
                let chart = cx.new(|_| {
                    let chart = LineChart::new(ChartKind::Line, move |v| spec.unit.format(v));
                    if spec.unit.binary() {
                        chart.binary_scale()
                    } else {
                        chart
                    }
                });
                (spec, chart)
            })
            .collect();
        self.refresh_charts(cx);
        cx.notify();
    }

    fn set_range(&mut self, range: TimeRange, cx: &mut Context<Self>) {
        self.range = range;
        State::update::<OverviewState>(cx, |state| state.range = Some(range.label().into()));
        self.refresh_charts(cx);
        cx.notify();
    }

    fn filters(&self) -> Vec<(&str, &str)> {
        self.namespace
            .as_deref()
            .map(|ns| vec![("namespace", ns)])
            .unwrap_or_default()
    }

    fn range_key(&self, query: &'static str) -> RangeKey {
        let mut key = RangeKey::new(query, self.range);
        for (label, value) in self.filters() {
            key = key.filter(label, value);
        }
        key
    }

    /// Pushes fresh range-query results into the charts. Series colors come from the shared
    /// [`ColorRegistry`], so a namespace (pod, node) is the same color on every chart.
    fn refresh_charts(&mut self, cx: &mut Context<Self>) {
        let Some(service) = MetricsService::global(cx) else {
            return;
        };
        // At most four series plus "other" per chart.
        let top = Settings::get::<OverviewSettings>(cx).top_n.clamp(1, 4);
        let colors = cx.colors().clone();
        for (spec, chart) in self.charts.clone() {
            let key = self.range_key(spec.query);
            let (named, times, placeholder) = match service.read(cx).range(&self.cluster, &key) {
                RangeState::Ready(result) => {
                    let named: Vec<(SharedString, Vec<Option<f64>>)> = result
                        .series
                        .iter()
                        .map(|s| {
                            (
                                SharedString::from(s.label(spec.label).to_string()),
                                result.aligned(s),
                            )
                        })
                        .filter(|(name, _)| !name.is_empty())
                        .collect();
                    (
                        Some(named),
                        result.times(),
                        SharedString::from("No samples in this range."),
                    )
                }
                RangeState::Failed(err) => (None, Vec::new(), err),
                RangeState::Loading => (None, Vec::new(), "Loading…".into()),
                RangeState::Unavailable => (None, Vec::new(), "Needs Prometheus.".into()),
            };
            let data = match named {
                Some(named) => {
                    let (top, other) = top_n(named, top);
                    let names: Vec<SharedString> = top.iter().map(|(n, _)| n.clone()).collect();
                    let slots =
                        ColorRegistry::assign(cx, &color_scope(&self.cluster, spec.label), &names);
                    let mut series: Vec<Series> = top
                        .into_iter()
                        .zip(slots)
                        .map(|((name, values), slot)| {
                            Series::new(name.clone(), name, series_color(slot, &colors), values)
                        })
                        .collect();
                    if let Some(values) = other {
                        series.push(
                            Series::new("__other", "other", other_color(&colors), values).dashed(),
                        );
                    }
                    ChartData {
                        times,
                        series,
                        ..Default::default()
                    }
                }
                None => ChartData::default(),
            };
            chart.update(cx, |chart, cx| {
                chart.set_placeholder(placeholder, cx);
                chart.set_data(data, cx);
            });
        }
    }

    /// Samples of a single-series range query for a KPI sparkline.
    fn spark(&self, query: &'static str, cx: &App) -> Vec<f64> {
        let Some(service) = MetricsService::global(cx) else {
            return Vec::new();
        };
        match service
            .read(cx)
            .range(&self.cluster, &self.range_key(query))
        {
            RangeState::Ready(result) => result.total().into_iter().flatten().collect(),
            _ => Vec::new(),
        }
    }

    fn select_node(&mut self, name: &str, cx: &mut Context<Self>) {
        self.selected_node = Some(name.to_string());
        self.publish_node(cx);
        cx.notify();
    }

    /// Makes the selected node the [`ResourceSelection`], so the explorer's Cordon/Drain
    /// actions (and the details dock) act on it.
    fn publish_node(&self, cx: &mut App) -> bool {
        let (Some(name), Some(nodes)) = (&self.selected_node, &self.nodes) else {
            return false;
        };
        let object = nodes.read(cx).get(name.as_str()).cloned();
        let caps = ConnectionManager::try_global(cx)
            .map(|m| m.read(cx).caps(&self.cluster))
            .unwrap_or_default();
        ResourceSelection::set(
            cx,
            ResourceSelection {
                items: vec![Selected {
                    target: ResourceRef::object(
                        self.cluster.clone(),
                        Gvr::new("", "v1", "nodes"),
                        None,
                        name.clone(),
                    ),
                    kind: "Node".into(),
                    object,
                    store: Some(nodes.entity().clone()),
                }],
                caps,
            },
        );
        true
    }

    fn open_details(&self, target: ResourceRef, window: &mut Window, cx: &mut App) {
        window.dispatch_action(
            Box::new(OpenView(ViewRequest::for_resource(
                ViewKind::Details,
                target,
            ))),
            cx,
        );
    }

    // ----- Rendering -----

    /// The slim view bar (the window toolbar already shows the title): what the cluster is, the
    /// scope switch, the metrics source and the time range.
    fn view_bar(&self, source: &Source, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let manager = ConnectionManager::try_global(cx);
        let (production, meta) = match &manager {
            Some(manager) => {
                let manager = manager.read(cx);
                let info = manager.cluster(&self.cluster).and_then(|c| c.info.as_ref());
                let mut meta = Vec::new();
                if let Some(info) = info {
                    let version = info
                        .version
                        .split(['-', '+'])
                        .next()
                        .unwrap_or(&info.version)
                        .to_string();
                    meta.push(distribution_name(info.distribution).to_string());
                    meta.push(version);
                }
                match &self.namespace {
                    None => {
                        if let Some(nodes) = &self.nodes {
                            meta.push(format!("{} nodes", nodes.read(cx).len()));
                        }
                        let namespaces = manager.namespaces(&self.cluster);
                        if namespaces.listed {
                            meta.push(format!("{} namespaces", namespaces.names.len()));
                        }
                    }
                    Some(ns) => {
                        meta.insert(
                            0,
                            format!("{ns} in {}", manager.display_name(&self.cluster)),
                        );
                    }
                }
                (manager.caps(&self.cluster).production, meta.join(" · "))
            }
            None => (false, String::new()),
        };
        let active_namespace = ActiveContext::global(cx)
            .cluster
            .as_ref()
            .filter(|c| c.id == self.cluster)
            .and_then(|_| ActiveContext::global(cx).namespace.clone());
        let scope_switch = match (&self.namespace, active_namespace) {
            (Some(_), _) => Some(("Cluster overview".to_string(), None)),
            (None, Some(ns)) => Some((format!("{ns} overview"), Some(ns.to_string()))),
            (None, None) => None,
        };
        h_flex()
            .flex_none()
            .h(u(sizes::CONTROL))
            .gap(u(8.0))
            .when(production && self.namespace.is_none(), |this| {
                this.child(ProdBadge)
            })
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(u(12.0))
                    .text_color(colors.text_faint)
                    .child(meta),
            )
            .when_some(scope_switch, |this, (label, namespace)| {
                this.child(
                    Button::new("overview-scope")
                        .small()
                        .ghost()
                        .icon(IconName::ArrowRight)
                        .label(label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_namespace(namespace.clone(), cx)
                        })),
                )
            })
            .child(div().flex_1())
            .child(
                div()
                    .min_w_0()
                    .flex_shrink(1.0)
                    .child(self.source_chip(source, &colors)),
            )
            .child(self.range_segment(source.has_history(), cx))
    }

    /// The time range as a segmented control; dimmed and inert without metrics history.
    fn range_segment(&self, enabled: bool, cx: &mut Context<Self>) -> impl IntoElement {
        Segmented::new().children(TimeRange::ALL.into_iter().map(|range| {
            Segment::new(
                SharedString::from(format!("overview-range-{}", range.label())),
                range.label(),
            )
            // Without history the control is inert, but the active range still reads as chosen.
            .selected(range == self.range)
            .disabled(!enabled)
            .on_click(cx.listener(move |this, _, _, cx| this.set_range(range, cx)))
        }))
    }

    /// `Prometheus · monitoring/prometheus-k8s` as a `.chip`; truncates first when the bar is
    /// narrow.
    fn source_chip(&self, source: &Source, colors: &Colors) -> impl IntoElement {
        let label = match source {
            Source::Prometheus { target } => format!("Prometheus · {}", target.label()),
            Source::MetricsServer { .. } => "metrics-server".into(),
            Source::None { .. } => "No metrics".into(),
            Source::Detecting | Source::Unknown => "Looking for metrics…".into(),
        };
        let cluster = self.cluster.clone();
        dropdown_button("overview-source", label, Some(IconName::Activity), colors)
            .min_w_0()
            .dropdown_menu(move |menu, _, _| {
                let cluster = cluster.clone();
                menu.item(PopupMenuItem::new("Look for Prometheus again").on_click(
                    move |_, _, cx| {
                        if let Some(service) = MetricsService::global(cx) {
                            service.update(cx, |s, cx| s.redetect(&cluster, cx));
                        }
                    },
                ))
                .item(
                    PopupMenuItem::new("Configure in settings.json…").on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(OpenSettings), cx)
                    }),
                )
            })
    }

    /// The health line (`.health`): one sentence on what is going on, green checks for what is
    /// fine.
    fn health_line(&self, items: &[Attention], totals: &Totals, cx: &App) -> impl IntoElement {
        let colors = cx.colors().clone();
        let healthy = items.is_empty();
        let (tint, fg, icon) = if healthy {
            (colors.green_soft, colors.green, IconName::CircleCheck)
        } else {
            (colors.yellow_soft, colors.yellow, IconName::TriangleAlert)
        };
        // Separate facts, laid out with a gap: a wrap never leaves a dangling `·`.
        let facts: Vec<String> = if healthy {
            match &self.namespace {
                None => vec![
                    format!("{} of {} nodes ready", totals.ready, totals.nodes),
                    format!("{} pods running", format_count(totals.running)),
                ],
                Some(_) => vec![format!("{} pods running", format_count(totals.running))],
            }
        } else {
            attention::summary(items)
                .split(" · ")
                .map(str::to_string)
                .collect()
        };
        let mut checks = Vec::new();
        match &self.namespace {
            None => checks.push((
                format!("{}/{} Nodes", totals.ready, totals.nodes),
                if totals.ready == totals.nodes {
                    Tone::Good
                } else {
                    Tone::Bad
                },
            )),
            Some(_) => {
                let (healthy, total) = self.workload_counts(cx);
                checks.push((
                    format!("{healthy}/{total} Workloads"),
                    if healthy == total {
                        Tone::Good
                    } else {
                        Tone::Warning
                    },
                ));
            }
        }
        checks.push((
            format!("{}/{} Pods running", totals.running, totals.pods),
            pods_check(totals),
        ));
        h_flex()
            .flex_none()
            .gap(u(12.0))
            .px(u(14.0))
            .py(u(12.0))
            .rounded(u(sizes::RADIUS_PANEL))
            .border_1()
            .border_color(colors.border_variant)
            .bg(linear_gradient(
                90.0,
                linear_color_stop(tint, 0.0),
                linear_color_stop(tint.opacity(0.0), 0.7),
            ))
            .child(
                div()
                    .flex_none()
                    .size(u(30.0))
                    .rounded(u(sizes::RADIUS))
                    .bg(tint)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Icon::new(icon).size(15.0).color(fg)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_size(u(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(attention::headline(items.len())),
                    )
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap_x(u(10.0))
                            .text_size(u(12.0))
                            .text_color(colors.text_muted)
                            .children(
                                facts
                                    .into_iter()
                                    .map(|fact| div().flex_none().whitespace_nowrap().child(fact)),
                            ),
                    ),
            )
            // Good checks stay quiet; only what is off is coloured.
            .children(checks.into_iter().map(|(label, tone)| match tone {
                Tone::Good => Pill::neutral(label).icon(IconName::Check),
                Tone::Bad => Pill::new(label, tone).icon(IconName::X),
                _ => Pill::new(label, tone).icon(IconName::TriangleAlert),
            }))
    }

    /// `(healthy, total)` workloads of the namespace variant.
    fn workload_counts(&self, cx: &App) -> (usize, usize) {
        self.workloads
            .iter()
            .flat_map(|(kind, store)| {
                store
                    .read(cx)
                    .objects()
                    .values()
                    .map(|w| workload_health(kind, w).3 == Tone::Good)
                    .collect::<Vec<_>>()
            })
            .fold((0, 0), |(h, t), ok| (h + ok as usize, t + 1))
    }

    fn kpis(
        &self,
        totals: &Totals,
        usage: Option<Usage>,
        source: &Source,
        cx: &App,
    ) -> impl IntoElement {
        let colors = cx.colors().clone();
        let sampled = match (source, MetricsService::global(cx)) {
            (Source::MetricsServer { .. }, Some(service)) if self.namespace.is_none() => {
                service.read(cx).sampled_totals(&self.cluster)
            }
            _ => Vec::new(),
        };
        let history = source.has_history();
        let spark = |query: &'static str, pick: &dyn Fn(&Usage) -> f64| {
            if history {
                self.spark(query, cx)
            } else {
                sampled.iter().map(|(_, u)| pick(u)).collect()
            }
        };
        let pct = |value: f64, of: f64| {
            percent(value, of)
                .map(|p| format!("{p:.0}%"))
                .unwrap_or_else(|| "—".into())
        };
        // The big number, without the `%` (that starts the unit): one decimal below 10% so a
        // quiet cluster doesn't read "0".
        let big_pct = |value: f64, of: f64| match percent(value, of) {
            Some(p) if p < 9.95 => format!("{p:.1}"),
            Some(p) => format!("{p:.0}"),
            None => "—".into(),
        };
        let over = |value: f64, of: f64| {
            if percent(value, of).is_some_and(|p| p > 100.0) {
                colors.yellow
            } else {
                colors.text_muted
            }
        };
        let namespace = self.namespace.is_some();
        let muted = colors.text_muted;

        // CPU
        let (cpu_big, cpu_unit, cpu_sub) = if namespace {
            (
                usage.map(|u| cores(u.cpu)).unwrap_or_else(|| "—".into()),
                format!("cores of {} requested", cores(totals.cpu_requests)),
                vec![(format!("Limits {}", cores(totals.cpu_limits)), muted)],
            )
        } else {
            (
                usage
                    .map(|u| big_pct(u.cpu, totals.cpu_allocatable))
                    .unwrap_or_else(|| "—".into()),
                format!(
                    "{}of {} cores",
                    if usage.is_some() { "% " } else { "" },
                    cores(totals.cpu_allocatable)
                ),
                vec![
                    (
                        format!(
                            "Requests {}",
                            pct(totals.cpu_requests, totals.cpu_allocatable)
                        ),
                        over(totals.cpu_requests, totals.cpu_allocatable),
                    ),
                    (
                        format!("Limits {}", pct(totals.cpu_limits, totals.cpu_allocatable)),
                        muted,
                    ),
                ],
            )
        };
        // Memory
        let (memory_big, memory_unit, memory_sub) = if namespace {
            (
                usage
                    .map(|u| format_bytes(u.memory))
                    .unwrap_or_else(|| "—".into()),
                format!("of {} requested", format_bytes(totals.memory_requests)),
                vec![(
                    format!("Limits {}", format_bytes(totals.memory_limits)),
                    muted,
                )],
            )
        } else {
            (
                usage
                    .map(|u| big_pct(u.memory, totals.memory_allocatable))
                    .unwrap_or_else(|| "—".into()),
                format!(
                    "{}of {}",
                    if usage.is_some() { "% " } else { "" },
                    format_bytes(totals.memory_allocatable)
                ),
                vec![
                    (
                        format!(
                            "Requests {}",
                            pct(totals.memory_requests, totals.memory_allocatable)
                        ),
                        over(totals.memory_requests, totals.memory_allocatable),
                    ),
                    (
                        format!(
                            "Limits {}",
                            pct(totals.memory_limits, totals.memory_allocatable)
                        ),
                        muted,
                    ),
                ],
            )
        };
        // Pods
        let mut pods_sub = Vec::new();
        if totals.crashing > 0 {
            pods_sub.push((format!("{} failing", totals.crashing), colors.red));
        }
        if totals.pending > 0 {
            pods_sub.push((format!("{} pending", totals.pending), colors.yellow));
        }
        if totals.completed > 0 {
            pods_sub.push((format!("{} completed", totals.completed), muted));
        }
        if !namespace {
            pods_sub.push((
                format!(
                    "{} of capacity",
                    pct(totals.pods as f64, totals.pods_allocatable)
                ),
                muted,
            ));
        } else if pods_sub.is_empty() {
            pods_sub.push(("none failing".into(), muted));
        }
        let pods_card = kpi(
            IconName::Box,
            "Pods",
            format_count(totals.running),
            format!("/ {} running", format_count(totals.pods)),
            pods_sub,
            spark("pods_running", &|_| 0.0),
            colors.text_muted,
            &colors,
        );
        // Nodes, or workloads in the namespace variant.
        let last = if namespace {
            let (healthy, total) = self.workload_counts(cx);
            let unhealthy = total - healthy;
            kpi(
                IconName::Layers,
                "Workloads",
                healthy.to_string(),
                format!("/ {total} healthy"),
                vec![if unhealthy > 0 {
                    (format!("{unhealthy} not ready"), colors.red)
                } else {
                    ("all ready".into(), muted)
                }],
                Vec::new(),
                colors.green,
                &colors,
            )
        } else {
            let not_ready = totals.nodes - totals.ready;
            let mut sub = Vec::new();
            if not_ready > 0 {
                sub.push((format!("{not_ready} not ready"), colors.red));
            }
            if totals.cordoned > 0 {
                sub.push((format!("{} cordoned", totals.cordoned), colors.yellow));
            }
            if sub.is_empty() {
                sub.push(("all ready".into(), muted));
            }
            kpi(
                IconName::Server,
                "Nodes",
                totals.ready.to_string(),
                format!("/ {} ready", totals.nodes),
                sub,
                spark("nodes_ready", &|_| 0.0),
                colors.text_muted,
                &colors,
            )
        };
        // Equal heights: the cards stretch to the tallest; their numbers stay top-aligned and
        // the sparklines sit at the bottom.
        h_flex()
            .flex_none()
            .items_stretch()
            .gap(u(12.0))
            .child(kpi(
                IconName::Cpu,
                "CPU",
                cpu_big,
                cpu_unit,
                cpu_sub,
                spark("cluster_cpu", &|u| u.cpu),
                colors.accent,
                &colors,
            ))
            .child(kpi(
                IconName::Database,
                "Memory",
                memory_big,
                memory_unit,
                memory_sub,
                spark("cluster_memory", &|u| u.memory),
                colors.green,
                &colors,
            ))
            .child(pods_card)
            .child(last)
    }

    /// "Needs attention": problems first, each with its next step.
    fn attention_panel(&self, items: &[Attention], cx: &App) -> impl IntoElement {
        const SHOWN: usize = 8;
        let colors = cx.colors().clone();
        let more = items.len().saturating_sub(SHOWN);
        let rows = items.iter().take(SHOWN).enumerate().map(|(i, item)| {
            let target = attention_target(&self.cluster, item);
            let step = item.step;
            let open_name = target.clone();
            h_flex()
                .items_start()
                .gap(u(10.0))
                .px(u(14.0))
                .py(u(11.0))
                .when(i + 1 < items.len().min(SHOWN) || more > 0, |this| {
                    this.border_b_1().border_color(colors.border_variant)
                })
                .child(
                    div()
                        .flex_none()
                        .pt(u(5.0))
                        .child(StatusDot::new(tone_color(item.tone, &colors))),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .text_size(u(12.5))
                        .child(
                            h_flex()
                                .min_w_0()
                                .gap(u(5.0))
                                .child(
                                    div()
                                        .flex_none()
                                        .text_color(colors.text_faint)
                                        .child(item.kind),
                                )
                                .child(
                                    div()
                                        .id(("attention-name", i))
                                        .min_w_0()
                                        .cursor_pointer()
                                        .font_family(fonts::MONO)
                                        .hover(|this| this.underline())
                                        // Generated names differ at the end: cut in the middle.
                                        .child(event_ui::middle_truncated(&item.path()))
                                        .on_click(move |_, window, cx| {
                                            open_view(
                                                ViewKind::Details,
                                                open_name.clone(),
                                                window,
                                                cx,
                                            )
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .mt(u(2.0))
                                .text_size(u(12.0))
                                .line_height(u(17.0))
                                .text_color(colors.text_faint)
                                .child(item.message.clone()),
                        ),
                )
                // Open / Logs / Why? share one width.
                .child(
                    div().flex_none().w(u(ROW_ACTION_WIDTH)).child(
                        Button::new(("attention-step", i))
                            .small()
                            .full_width()
                            .label(step.label())
                            .on_click(move |_, window, cx| {
                                let kind = match step {
                                    NextStep::Logs => ViewKind::Logs,
                                    NextStep::Why | NextStep::Open => ViewKind::Details,
                                };
                                open_view(kind, target.clone(), window, cx)
                            }),
                    ),
                )
        });
        let card = panel(&colors).children(rows).when(more > 0, |this| {
            this.child(
                div()
                    .px(u(14.0))
                    .py(u(9.0))
                    .text_size(u(12.0))
                    .text_color(colors.text_faint)
                    .child(format!("{more} more")),
            )
        });
        // An inline empty note: one quiet line, never inside a card.
        let body = if items.is_empty() {
            div()
                .text_size(u(12.0))
                .text_color(colors.text_faint)
                .child("Nothing needs attention.")
                .into_any_element()
        } else {
            card.into_any_element()
        };
        div().flex_1().min_w_0().child(
            Section::new("overview-attention", "Needs attention")
                .trailing(section_trailing(note("sorted by severity", &colors)))
                .child(body),
        )
    }

    fn charts(&self, source: &Source, cx: &App) -> AnyElement {
        let colors = cx.colors().clone();
        if !source.has_history() && !matches!(source, Source::Unknown | Source::Detecting) {
            return self.connect_hint(source, &colors).into_any_element();
        }
        let service = MetricsService::global(cx);
        let visible: Vec<&(&'static ChartSpec, Entity<LineChart>)> = self
            .charts
            .iter()
            .filter(|(spec, _)| {
                // Until the metric names are known, show the core charts.
                matches!(
                    spec.query,
                    "namespace_cpu" | "namespace_memory" | "pod_cpu" | "pod_memory"
                ) || service
                    .as_ref()
                    .is_some_and(|s| s.read(cx).has_metric(&self.cluster, spec.needs))
            })
            .collect();
        v_flex()
            .gap(u(12.0))
            .children(visible.chunks(2).map(|pair| {
                h_flex()
                    .items_stretch()
                    .gap(u(12.0))
                    .children(pair.iter().map(|(spec, chart)| {
                        chart_card(spec.title, spec.subtitle.into(), chart.clone(), &colors)
                    }))
                    // A lone last chart keeps half the width.
                    .when(pair.len() == 1, |this| this.child(div().flex_1()))
            }))
            .into_any_element()
    }

    /// Replaces the charts without Prometheus.
    fn connect_hint(&self, source: &Source, colors: &Colors) -> impl IntoElement {
        let reason = match source {
            Source::MetricsServer { note } => format!(
                "{note} Current usage comes from metrics-server; charts and time ranges need Prometheus."
            ),
            Source::None { reason } => reason.to_string(),
            _ => String::new(),
        };
        let cluster = self.cluster.clone();
        // An explainer card: the standard padded card and the same buttons as the other
        // "not found" states (Alerts' "Look again").
        let card = kubyl_ui::padded_card(colors)
            .child(
                div()
                    .text_size(u(12.0))
                    .text_color(colors.text_muted)
                    .child(reason),
            )
            .child(
                div()
                    .text_size(u(12.0))
                    .text_color(colors.text_faint)
                    .child(
                        "Kubyl looks for kube-prometheus-stack, prometheus-operated, prometheus-server, \
                         OpenShift's thanos-querier and VictoriaMetrics through the API server's service \
                         proxy. Point it at another one with metrics.prometheus in settings.json.",
                    ),
            )
            .child(
                h_flex()
                    .gap(u(8.0))
                    .pt(u(4.0))
                    .child(
                        Button::new("prometheus-redetect")
                            .icon(IconName::RefreshCw)
                            .label("Look again")
                            .on_click(move |_, _, cx| {
                                if let Some(service) = MetricsService::global(cx) {
                                    service.update(cx, |s, cx| s.redetect(&cluster, cx));
                                }
                            }),
                    )
                    .child(
                        Button::new("prometheus-settings")
                            .icon(IconName::Settings)
                            .label("Open settings.json")
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(OpenSettings), cx)
                            }),
                    ),
            );
        Section::new("overview-connect", "Connect Prometheus for charts").child(card)
    }

    fn nodes_card(&self, pods: &[Arc<Value>], cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let Some(store) = &self.nodes else {
            return div().into_any_element();
        };
        let usage = MetricsService::global(cx)
            .and_then(|s| s.read(cx).nodes(&self.cluster).cloned())
            .unwrap_or_default();
        // Without metrics the CPU and Memory columns would only show dashes.
        let metrics = !usage.is_empty();
        let mut per_node: HashMap<&str, usize> = HashMap::new();
        for pod in pods.iter().filter(|p| active(p)) {
            *per_node.entry(str_at(pod, "/spec/nodeName")).or_default() += 1;
        }
        let mut nodes: Vec<Arc<Value>> = store.read(cx).objects().values().cloned().collect();
        nodes.sort_by(|a, b| {
            kubyl_explorer::list::natural_cmp(
                str_at(a, "/metadata/name"),
                str_at(b, "/metadata/name"),
            )
        });
        let selected = self
            .selected_node
            .as_ref()
            .and_then(|name| nodes.iter().find(|n| str_at(n, "/metadata/name") == name));
        let cordoned = selected.is_some_and(|n| {
            n.pointer("/spec/unschedulable")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        });
        let has_selection = selected.is_some();
        // The header note: `3 Ready · v1.37.0` (the kubelet version when all nodes share it).
        let ready = nodes
            .iter()
            .filter(|n| node_status(n).starts_with("Ready"))
            .count();
        let mut kubelets: Vec<&str> = nodes
            .iter()
            .map(|n| str_at(n, "/status/nodeInfo/kubeletVersion"))
            .filter(|v| !v.is_empty())
            .collect();
        kubelets.sort_unstable();
        kubelets.dedup();
        let header_note = match kubelets.as_slice() {
            [] => format!("{ready} ready"),
            [one] => format!("{ready} ready · {one}"),
            many => format!("{ready} ready · {} kubelet versions", many.len()),
        };
        // Name flexes; CPU, Memory, Pods, Condition share the rest like the mockup's columns.
        const W: [f32; 4] = [0.21, 0.21, 0.10, 0.23];
        let header = h_flex()
            .flex_none()
            .h(u(sizes::TABLE_HEADER))
            .px(u(14.0))
            .border_b_1()
            .border_color(colors.border_variant)
            .text_size(u(11.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(colors.text_faint)
            .whitespace_nowrap()
            .child(div().flex_1().min_w_0().child("Name"))
            // Right-aligned over their percentages.
            .when(metrics, |this| {
                this.child(
                    div()
                        .flex_none()
                        .w(relative(W[0]))
                        .pr(u(10.0))
                        .text_right()
                        .child("CPU"),
                )
                .child(
                    div()
                        .flex_none()
                        .w(relative(W[1]))
                        .pr(u(10.0))
                        .text_right()
                        .child("Memory"),
                )
            })
            .child(
                div()
                    .flex_none()
                    .w(relative(W[2]))
                    .pr(u(12.0))
                    .text_right()
                    .child("Pods"),
            )
            .child(
                div()
                    .flex_none()
                    .w(relative(W[3]))
                    .pl(u(12.0))
                    .child("Condition"),
            );
        let bar_cell = |value: Option<f64>, w: f32| {
            h_flex()
                .flex_none()
                .w(relative(w))
                .gap(u(6.0))
                .pr(u(10.0))
                .child(div().flex_1().map(|this| match value {
                    Some(v) => this.child(ProgressBar::new(v as f32).color(if v >= 80.0 {
                        colors.yellow
                    } else {
                        colors.accent
                    })),
                    None => this,
                }))
                .child(
                    div()
                        .flex_none()
                        .w(u(30.0))
                        .text_right()
                        .text_size(u(11.0))
                        .text_color(colors.text_muted)
                        .child(value.map(|v| format!("{v:.0}%")).unwrap_or("—".into())),
                )
        };
        let rows = nodes.iter().take(200).enumerate().map(|(i, node)| {
            let name = str_at(node, "/metadata/name").to_string();
            let status = node_status(node);
            let (condition, dot, text) = if !status.starts_with("Ready") {
                (
                    status.split(',').next().unwrap_or_default().to_string(),
                    colors.red,
                    colors.red,
                )
            } else if let Some(pressure) = attention::node_pressure(node) {
                (pressure.to_string(), colors.yellow, colors.yellow)
            } else if status.ends_with("SchedulingDisabled") {
                ("Cordoned".to_string(), colors.grey, colors.text_muted)
            } else {
                ("Ready".to_string(), colors.green, colors.text_muted)
            };
            let allocatable =
                |key: &str| parse_quantity(str_at(node, &format!("/status/allocatable/{key}")));
            let used = usage.get(&name);
            let cpu = used.and_then(|u| percent(u.cpu, allocatable("cpu")?));
            let memory = used.and_then(|u| percent(u.memory, allocatable("memory")?));
            let labels = &node["metadata"]["labels"];
            let instance = labels["node.kubernetes.io/instance-type"]
                .as_str()
                .or(labels["beta.kubernetes.io/instance-type"].as_str())
                .map(str::to_string);
            let is_selected = self.selected_node.as_deref() == Some(name.as_str());
            let select = name.clone();
            let cluster = self.cluster.clone();
            h_flex()
                .id(("node", i))
                .relative()
                .h(u(38.0))
                .px(u(14.0))
                .border_b_1()
                .border_color(colors.border_variant)
                .text_size(u(12.5))
                .cursor_pointer()
                .when(is_selected, |this| {
                    this.bg(colors.accent_soft).child(
                        div()
                            .absolute()
                            .left_0()
                            .top_0()
                            .bottom_0()
                            .w(u(2.0))
                            .bg(colors.accent),
                    )
                })
                .when(!is_selected, |this| {
                    this.hover(|this| this.bg(colors.hover))
                })
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(u(8.0))
                        .pr(u(8.0))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_family(fonts::MONO)
                                // Node names differ at the end (`…-worker2`): cut in the
                                // middle; the end ellipsis only when even that doesn't fit.
                                .child(kubyl_ui::truncate_middle(&name, NODE_NAME_CHARS)),
                        )
                        .when_some(instance, |this, instance| {
                            // The instance type gives way first.
                            this.child(
                                div()
                                    .flex_shrink(8.0)
                                    .min_w_0()
                                    .truncate()
                                    .text_size(u(11.0))
                                    .text_color(colors.text_faint)
                                    .child(instance),
                            )
                        }),
                )
                .when(metrics, |this| {
                    this.child(bar_cell(cpu, W[0]))
                        .child(bar_cell(memory, W[1]))
                })
                .child(
                    div()
                        .flex_none()
                        .w(relative(W[2]))
                        .pr(u(12.0))
                        .text_right()
                        .font_family(fonts::MONO)
                        .child(
                            per_node
                                .get(name.as_str())
                                .copied()
                                .unwrap_or(0)
                                .to_string(),
                        ),
                )
                .child(
                    h_flex()
                        .flex_none()
                        .w(relative(W[3]))
                        .pl(u(12.0))
                        .gap(u(6.0))
                        .min_w_0()
                        .child(StatusDot::new(dot))
                        .child(div().min_w_0().truncate().text_color(text).child(condition)),
                )
                .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                    this.select_node(&select, cx);
                    if event.click_count() > 1 {
                        this.open_details(
                            ResourceRef::object(
                                cluster.clone(),
                                Gvr::new("", "v1", "nodes"),
                                None,
                                select.clone(),
                            ),
                            window,
                            cx,
                        );
                    }
                }))
        });
        let action_button =
            |id: &'static str, label: &'static str, action: fn() -> Box<dyn gpui::Action>| {
                Button::new(id)
                    .small()
                    .label(label)
                    .disabled(!has_selection)
                    .when(!has_selection, |this| this.tooltip("Select a node first"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if this.publish_node(cx) {
                            window.dispatch_action(action(), cx);
                        }
                    }))
            };
        let actions = h_flex()
            .gap(u(6.0))
            .child(if cordoned {
                action_button("node-uncordon", "Uncordon", || {
                    Box::new(kubyl_explorer::actions::Uncordon)
                })
            } else {
                action_button("node-cordon", "Cordon", || {
                    Box::new(kubyl_explorer::actions::Cordon)
                })
            })
            .child(action_button("node-drain", "Drain…", || {
                Box::new(kubyl_explorer::actions::Drain)
            }));
        div()
            .flex_1()
            .min_w_0()
            .child(
                Section::new("overview-nodes", "Nodes")
                    .count(header_note)
                    .trailing(section_trailing(actions))
                    .child(panel(&colors).child(header).children(rows)),
            )
            .into_any_element()
    }

    fn workloads_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let mut rows: Vec<(&'static str, Arc<Value>)> = self
            .workloads
            .iter()
            .flat_map(|(kind, store)| {
                store
                    .read(cx)
                    .objects()
                    .values()
                    .map(|w| (*kind, w.clone()))
                    .collect::<Vec<_>>()
            })
            .collect();
        // Problems first, then by name.
        rows.sort_by(|(ka, a), (kb, b)| {
            let rank = |kind: &str, w: &Value| match workload_health(kind, w).3 {
                Tone::Bad => 0,
                Tone::Warning => 1,
                _ => 2,
            };
            rank(ka, a).cmp(&rank(kb, b)).then_with(|| {
                kubyl_explorer::list::natural_cmp(
                    str_at(a, "/metadata/name"),
                    str_at(b, "/metadata/name"),
                )
            })
        });
        let total = rows.len();
        let cluster = self.cluster.clone();
        let namespace = self.namespace.clone();
        let list = rows.into_iter().take(12).enumerate().map(|(i, (kind, w))| {
            let (ready, desired, label, tone) = workload_health(kind, &w);
            let name = str_at(&w, "/metadata/name").to_string();
            let resource = match kind {
                "Deployment" => "deployments",
                "StatefulSet" => "statefulsets",
                _ => "daemonsets",
            };
            let target = ResourceRef::object(
                cluster.clone(),
                Gvr::new("apps", "v1", resource),
                namespace.clone(),
                name.clone(),
            );
            table_row(("workload", i), &colors)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(fonts::MONO)
                        .child(name),
                )
                .child(
                    div()
                        .flex_none()
                        .w(u(84.0))
                        .text_color(colors.text_muted)
                        .child(kind),
                )
                .child(
                    div()
                        .flex_none()
                        .w(u(48.0))
                        .font_family(fonts::MONO)
                        .text_color(if ready < desired {
                            colors.red
                        } else {
                            colors.text
                        })
                        .child(format!("{ready}/{desired}")),
                )
                .child(
                    div()
                        .flex_none()
                        .w(u(96.0))
                        .child(StatusPill::new(label, tone)),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_details(target.clone(), window, cx)
                }))
        });
        let card = panel(&colors)
            .child(table_header(
                &[
                    ("Name", None),
                    ("Kind", Some(84.0)),
                    ("Ready", Some(48.0)),
                    ("Status", Some(96.0)),
                ],
                &colors,
            ))
            .children(list);
        div().flex_1().min_w_0().child(
            Section::new("overview-workloads", "Workloads")
                .count(total)
                .trailing(note("problems first", &colors))
                .child(card),
        )
    }

    fn top_pods_card(&self, pods: &[Arc<Value>], cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let usage = MetricsService::global(cx)
            .and_then(|s| {
                s.read(cx)
                    .pods_in(&self.cluster, self.namespace.as_deref())
                    .cloned()
            })
            .unwrap_or_default();
        let mut ranked: Vec<(Arc<Value>, Usage)> = pods
            .iter()
            .filter(|p| active(p))
            .filter_map(|p| {
                let key = kubyl_resources::key_of(p);
                usage.get(&key).map(|u| (p.clone(), *u))
            })
            .collect();
        ranked.sort_by(|a, b| {
            b.1.cpu
                .partial_cmp(&a.1.cpu)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let cluster = self.cluster.clone();
        let namespace = self.namespace.clone();
        let empty = ranked.is_empty();
        let meter = |value: f64, pod: &Value, resource: &str, format: fn(f64) -> String| {
            let limit = pod_limit(pod, resource);
            let request = pod_resource(pod, "requests", resource);
            let scale = limit.or(request);
            h_flex()
                .flex_none()
                .w(u(96.0))
                .gap(u(6.0))
                .child(
                    div()
                        .flex_none()
                        .w(u(44.0))
                        .font_family(fonts::MONO)
                        .text_size(u(12.0))
                        .child(format(value)),
                )
                .when_some(scale.filter(|s| *s > 0.0), |this, scale| {
                    this.child(
                        Meter::new((value / scale * 100.0) as f32)
                            .marker(
                                request
                                    .filter(|_| limit.is_some())
                                    .map(|r| (r / scale * 100.0) as f32),
                            )
                            .width(44.0),
                    )
                })
        };
        let rows = ranked
            .into_iter()
            .take(8)
            .enumerate()
            .map(|(i, (pod, u_))| {
                let name = str_at(&pod, "/metadata/name").to_string();
                let restarts = pod_status(&pod).restarts;
                let target = ResourceRef::object(
                    cluster.clone(),
                    Gvr::new("", "v1", "pods"),
                    namespace.clone(),
                    name.clone(),
                );
                table_row(("top-pod", i), &colors)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(fonts::MONO)
                            .child(name),
                    )
                    .child(meter(u_.cpu, &pod, "cpu", format_cpu))
                    .child(meter(u_.memory, &pod, "memory", format_bytes))
                    .child(
                        div()
                            .flex_none()
                            .w(u(52.0))
                            .text_right()
                            .font_family(fonts::MONO)
                            .text_color(if restarts >= 3 {
                                colors.red
                            } else {
                                colors.text
                            })
                            .child(restarts.to_string()),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_details(target.clone(), window, cx)
                    }))
            });
        let card = panel(&colors)
            .when(!empty, |this| {
                this.child(table_header(
                    &[
                        ("Name", None),
                        ("CPU", Some(96.0)),
                        ("Memory", Some(96.0)),
                        ("Restarts", Some(52.0)),
                    ],
                    &colors,
                ))
            })
            .children(rows)
            .when(empty, |this| this.child(EmptyState::new("No usage yet")));
        div().flex_1().min_w_0().child(
            Section::new("overview-top-pods", "Top pods")
                .trailing(note("by CPU, bars against the limit", &colors))
                .child(card),
        )
    }

    fn warnings_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let Some(feed) = &self.feed else {
            return div().into_any_element();
        };
        let now = jiff::Timestamp::now();
        let rows: Vec<_> = feed
            .read(cx)
            .rows()
            .iter()
            .filter(|r| r.warning)
            .take(5)
            .cloned()
            .collect();
        let empty = rows.is_empty();
        let card = panel(&colors)
            .child(
                v_flex().py(u(4.0)).children(
                    rows.iter()
                        .enumerate()
                        .map(|(i, row)| event_ui::event_item(i, row, feed, now, &colors)),
                ),
            )
            .when(empty, |this| this.child(EmptyState::new("No warnings")));
        div()
            .flex_1()
            .min_w_0()
            .child(Section::new("overview-warnings", "Recent warnings").child(card))
            .into_any_element()
    }
}

/// The object an attention row is about.
fn attention_target(cluster: &ClusterId, item: &Attention) -> ResourceRef {
    let resource = match item.kind {
        "Node" => "nodes",
        _ => "pods",
    };
    ResourceRef::object(
        cluster.clone(),
        Gvr::new("", "v1", resource),
        item.namespace.clone(),
        item.name.clone(),
    )
}

fn open_view(kind: ViewKind, target: ResourceRef, window: &mut Window, cx: &mut App) {
    window.dispatch_action(
        Box::new(OpenView(ViewRequest::for_resource(kind, target))),
        cx,
    );
}

/// A panel (`.panel`): surface, subtle border, 12px corners.
fn panel(colors: &Colors) -> gpui::Div {
    v_flex()
        .bg(colors.panel)
        .border_1()
        .border_color(colors.border_variant)
        .rounded(u(sizes::RADIUS_PANEL))
        .overflow_hidden()
}

/// A panel header (`.ph`): 38px, the title in 12.5px semibold; children go to the right.
fn panel_header(title: impl Into<SharedString>, colors: &Colors) -> gpui::Div {
    h_flex()
        .flex_none()
        .h(u(38.0))
        .px(u(14.0))
        .gap(u(8.0))
        .border_b_1()
        .border_color(colors.border_variant)
        .child(
            div()
                .flex_none()
                .text_size(u(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title.into()),
        )
        .child(div().flex_1())
}

/// A section header's trailing element in a fixed 24 pt row, so headers with buttons and
/// headers with a note line up side by side.
fn section_trailing(element: impl IntoElement) -> impl IntoElement {
    h_flex().h(u(SECTION_HEADER)).items_center().child(element)
}

/// The quiet note on the right of a panel header (`.ph .r`).
fn note(text: impl Into<SharedString>, colors: &Colors) -> impl IntoElement {
    div()
        .min_w_0()
        .truncate()
        .text_size(u(11.5))
        .text_color(colors.text_faint)
        .child(text.into())
}

/// A table header inside a panel: sentence case, 11px medium, tertiary text. `None` flexes.
fn table_header(columns: &[(&'static str, Option<f32>)], colors: &Colors) -> impl IntoElement {
    h_flex()
        .flex_none()
        .h(u(sizes::TABLE_HEADER))
        .px(u(14.0))
        .gap(u(8.0))
        .border_b_1()
        .border_color(colors.border_variant)
        .text_size(u(11.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(colors.text_faint)
        .children(columns.iter().map(|(title, width)| match width {
            Some(w) => div().flex_none().w(u(*w)).child(*title),
            None => div().flex_1().min_w_0().child(*title),
        }))
}

/// A clickable 32px table row inside a panel.
fn table_row(id: (&'static str, usize), colors: &Colors) -> gpui::Stateful<gpui::Div> {
    h_flex()
        .id(id)
        .h(u(sizes::TABLE_ROW))
        .px(u(14.0))
        .gap(u(8.0))
        .border_b_1()
        .border_color(colors.border_variant)
        .text_size(u(12.5))
        .cursor_pointer()
        .hover(|this| this.bg(colors.hover))
}

/// A KPI card (`.kpi`): icon and label, a big number with its unit, a line of context, and a
/// sparkline along the bottom edge.
#[allow(clippy::too_many_arguments)]
fn kpi(
    icon: IconName,
    label: &'static str,
    big: String,
    unit: String,
    sub: Vec<(String, Hsla)>,
    spark: Vec<f64>,
    color: Hsla,
    colors: &Colors,
) -> gpui::Div {
    panel(colors)
        .flex_1()
        .min_w_0()
        .child(
            v_flex()
                .flex_1()
                .px(u(14.0))
                .pt(u(12.0))
                .child(
                    h_flex()
                        .gap(u(6.0))
                        .text_size(u(12.0))
                        .text_color(colors.text_faint)
                        .child(Icon::new(icon).size(13.0).color(colors.text_faint))
                        .child(label),
                )
                .child(
                    h_flex()
                        .mt(u(6.0))
                        .items_baseline()
                        .gap(u(6.0))
                        .min_w_0()
                        .child(
                            div()
                                .flex_none()
                                .text_size(u(26.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(big),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(u(12.0))
                                .text_color(colors.text_faint)
                                .child(unit),
                        ),
                )
                // Separate facts with a gap: a wrap never leaves a dangling `·`.
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_x(u(10.0))
                        .mt(u(2.0))
                        .mb(u(if spark.is_empty() { 12.0 } else { 8.0 }))
                        .text_size(u(11.5))
                        .text_color(colors.text_muted)
                        .children(sub.into_iter().map(|(text, color)| {
                            div()
                                .flex_none()
                                .whitespace_nowrap()
                                .text_color(color)
                                .child(text)
                        })),
                ),
        )
        .when(!spark.is_empty(), |this| {
            this.child(Sparkline::new(spark, color).height(38.0))
        })
}

fn chart_card(
    title: &'static str,
    sub: String,
    chart: Entity<LineChart>,
    colors: &Colors,
) -> impl IntoElement {
    panel(colors)
        .flex_1()
        .min_w_0()
        .child(panel_header(title, colors).child(note(sub, colors)))
        .child(div().px(u(14.0)).py(u(12.0)).child(chart))
}

impl Focusable for OverviewView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TabView for OverviewView {
    fn tab_title(&self, _: &App) -> SharedString {
        match &self.namespace {
            Some(ns) => format!("{ns} · Overview").into(),
            None => "Overview".into(),
        }
    }

    fn tab_icon(&self, _: &App) -> Option<SharedString> {
        Some(IconName::Gauge.path())
    }

    fn view_request(&self, _: &App) -> Option<ViewRequest> {
        Some(ViewRequest::for_resource(
            ViewKind::Overview,
            ResourceRef::list(
                self.cluster.clone(),
                Gvr::new("", "", ""),
                self.namespace.clone(),
            ),
        ))
    }
}

impl Render for OverviewView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let service = MetricsService::global(cx);
        let source = service
            .as_ref()
            .map(|s| s.read(cx).source(&self.cluster))
            .unwrap_or(Source::Unknown);
        let mut totals = totals(self.nodes.as_ref(), &self.pods, cx);
        let pods: Vec<Arc<Value>> = self.pods.read(cx).objects().values().cloned().collect();
        // Current usage: node totals (cluster), or the namespace's pods.
        let usage = service.as_ref().and_then(|s| {
            let s = s.read(cx);
            match &self.namespace {
                None => s
                    .nodes(&self.cluster)
                    .filter(|n| !n.is_empty())
                    .map(|nodes| {
                        nodes.values().fold(Usage::default(), |a, b| Usage {
                            cpu: a.cpu + b.cpu,
                            memory: a.memory + b.memory,
                        })
                    }),
                Some(ns) => {
                    let prefix = format!("{ns}/");
                    s.pods_in(&self.cluster, Some(ns)).map(|pods| {
                        pods.iter().filter(|(k, _)| k.starts_with(&prefix)).fold(
                            Usage::default(),
                            |a, (_, b)| Usage {
                                cpu: a.cpu + b.cpu,
                                memory: a.memory + b.memory,
                            },
                        )
                    })
                }
            }
        });
        let nodes: Vec<Arc<Value>> = self
            .nodes
            .as_ref()
            .map(|n| n.read(cx).objects().values().cloned().collect())
            .unwrap_or_default();
        let items = attention::collect(
            pods.iter().map(|p| p.as_ref()),
            nodes.iter().map(|n| n.as_ref()),
            jiff::Timestamp::now(),
        );
        // The banner and the Pods card count failing and pending pods from the same list (it
        // leaves out pods that are still starting).
        let count = |problem: Problem| items.iter().filter(|a| a.problem == problem).count();
        totals.crashing = count(Problem::PodCrashing);
        totals.pending = count(Problem::PodPending);
        let body = v_flex()
            .px(u(18.0))
            .pt(u(10.0))
            .pb(u(16.0))
            .gap(u(14.0))
            .child(self.view_bar(&source, cx))
            .child(self.health_line(&items, &totals, cx))
            .child(self.kpis(&totals, usage, &source, cx))
            .child(
                h_flex()
                    .items_start()
                    .gap(u(12.0))
                    .child(self.attention_panel(&items, cx))
                    .map(|this| match self.namespace {
                        None => this.child(self.nodes_card(&pods, cx)),
                        Some(_) => this.child(self.workloads_card(cx)),
                    }),
            )
            .when(self.namespace.is_some(), |this| {
                this.child(
                    h_flex()
                        .items_start()
                        .gap(u(12.0))
                        .child(self.top_pods_card(&pods, cx))
                        .child(self.warnings_card(cx)),
                )
            })
            .children(self.sections.iter().cloned())
            .child(self.charts(&source, cx));
        div()
            .id("overview")
            .track_focus(&self.focus)
            .size_full()
            .overflow_y_scroll()
            .bg(colors.background)
            .text_color(colors.text)
            .child(body)
    }
}

#[cfg(test)]
mod pods_check_tests {
    use super::{Tone, Totals, pods_check};

    #[test]
    fn pods_chip_is_green_only_when_all_run() {
        let totals = |pods, running, crashing| Totals {
            pods,
            running,
            crashing,
            ..Totals::default()
        };
        assert_eq!(pods_check(&totals(524, 524, 0)), Tone::Good);
        assert_eq!(pods_check(&totals(524, 520, 0)), Tone::Warning);
        assert_eq!(pods_check(&totals(524, 520, 1)), Tone::Bad);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn chart_specs_use_known_queries_and_shared_color_scopes() {
        for spec in CLUSTER_CHARTS.iter().chain(NAMESPACE_CHARTS) {
            assert!(
                kubyl_metrics::queries::LIBRARY
                    .iter()
                    .any(|q| q.id == spec.query),
                "unknown query {}",
                spec.query
            );
        }
        let cluster = ClusterId::new("kind");
        // Every chart of namespaces shares one scope, so a namespace has one color.
        assert_eq!(color_scope(&cluster, "namespace"), "kind/namespace");
        assert_eq!(
            color_scope(&cluster, "nodename"),
            color_scope(&cluster, "node")
        );
    }

    #[test]
    fn workload_health_states() {
        let deployment = |replicas: i64, ready: i64, updated: i64| json!({"spec": {"replicas": replicas}, "status": {"readyReplicas": ready, "updatedReplicas": updated}});
        assert_eq!(
            workload_health("Deployment", &deployment(3, 3, 3)).2,
            "Healthy"
        );
        assert_eq!(
            workload_health("Deployment", &deployment(3, 2, 3)).2,
            "Progressing"
        );
        assert_eq!(
            workload_health("Deployment", &deployment(3, 0, 3)).2,
            "Unavailable"
        );
        assert_eq!(
            workload_health("Deployment", &deployment(0, 0, 0)).2,
            "Scaled down"
        );
        let ds = json!({"status": {"desiredNumberScheduled": 2, "numberReady": 2, "updatedNumberScheduled": 2}});
        assert_eq!(workload_health("DaemonSet", &ds).2, "Healthy");
    }

    #[test]
    fn numbers() {
        assert_eq!(format_count(1320), "1,320");
        assert_eq!(format_count(842), "842");
        assert_eq!(format_count(1_234_567), "1,234,567");
        assert_eq!(percent(1.0, 0.0), None);
        assert_eq!(percent(1.0, 4.0), Some(25.0));
        assert_eq!(distribution_name(Distribution::Eks), "Amazon EKS");
        assert_eq!(distribution_name(Distribution::Kind), "kind");
    }
}
