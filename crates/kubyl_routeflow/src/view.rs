//! The Route flow tab: the graph as cards and curves, left to right, with a panel for the
//! selected node.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AnyElement, App, Bounds, ClickEvent, Context, Entity, FocusHandle, Focusable, FontWeight, Hsla,
    IntoElement, KeyBinding, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    PathBuilder, Pixels, Render, ScrollEvent, SharedString, Subscription, Task, Window, actions,
    canvas, div, point, prelude::*, px,
};
use gpui_component::input::{Input, InputEvent, InputState};
use kubyl_core::actions::OpenView;
use kubyl_core::{
    ActionRegistry, ActionSpec, ActiveContext, ClusterId, Gvr, ResourceRef, Tone, ViewKind,
    ViewRegistry, ViewRequest,
};
use kubyl_kube::ConnectionManager;
use kubyl_resources::store::find_resource;
use kubyl_resources::{ResourceStores, StoreHandle, StoreKey};
use kubyl_resources_core::ops::get_json;
use kubyl_resources_core::store::api_resource;
use kubyl_routeflow_core::settings::{RouteflowSettings, StatsMode, StatsWindow};
use kubyl_routeflow_core::stats::{self, Collected, RouteStats, Scope};
use kubyl_routeflow_core::{
    CertLookup, Direction, Edge, EdgeKind, Graph, Health, Inputs, Kind, Layout, LayoutOptions,
    Node, Options, PolicyVerdict, Protocol, Start, Trace, TraceOptions, TraceQuery, build, certs,
    layout, layout_with,
};
use kubyl_ui::{
    ActiveColors, Button, Colors, Icon, IconName, Modal, Segment, Segmented, StatusPill, fonts,
    h_flex, u, v_flex, view_bar, vsep,
};
use serde_json::Value;

actions!(
    routeflow_view,
    [
        /// Fits the graph into the window.
        FitGraph,
        /// Opens the page of the selected object.
        OpenSelected,
        /// Clears the selection.
        ClearSelection,
    ]
);

/// Key context of the tab.
pub const CONTEXT: &str = "RouteflowView";

pub(crate) fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("f", FitGraph, Some(CONTEXT)),
        KeyBinding::new("o", OpenSelected, Some(CONTEXT)),
        KeyBinding::new("enter", OpenSelected, Some(CONTEXT)),
        KeyBinding::new("escape", ClearSelection, Some(CONTEXT)),
    ]);
    ActionRegistry::register(
        cx,
        ActionSpec::new("Route flow: Fit", FitGraph)
            .hint("Fit")
            .in_context(CONTEXT),
    );
    ActionRegistry::register(
        cx,
        ActionSpec::new("Route flow: Open Object", OpenSelected)
            .hint("Open")
            .in_context(CONTEXT),
    );
}

/// What the graph is built from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Slot {
    Ingresses,
    IngressClasses,
    Gateways,
    GatewayClasses,
    HttpRoutes,
    GrpcRoutes,
    TlsRoutes,
    TcpRoutes,
    UdpRoutes,
    ReferenceGrants,
    OpenshiftRoutes,
    Services,
    EndpointSlices,
    Pods,
    Deployments,
    ReplicaSets,
    StatefulSets,
    DaemonSets,
    Secrets,
    Certificates,
    Issuers,
    ClusterIssuers,
    Challenges,
    Namespaces,
    NetworkPolicies,
    CiliumPolicies,
    CiliumClusterwidePolicies,
}

impl Slot {
    const ALL: [Slot; 27] = [
        Slot::Ingresses,
        Slot::IngressClasses,
        Slot::Gateways,
        Slot::GatewayClasses,
        Slot::HttpRoutes,
        Slot::GrpcRoutes,
        Slot::TlsRoutes,
        Slot::TcpRoutes,
        Slot::UdpRoutes,
        Slot::ReferenceGrants,
        Slot::OpenshiftRoutes,
        Slot::Services,
        Slot::EndpointSlices,
        Slot::Pods,
        Slot::Deployments,
        Slot::ReplicaSets,
        Slot::StatefulSets,
        Slot::DaemonSets,
        Slot::Secrets,
        Slot::Certificates,
        Slot::Issuers,
        Slot::ClusterIssuers,
        Slot::Challenges,
        Slot::Namespaces,
        Slot::NetworkPolicies,
        Slot::CiliumPolicies,
        Slot::CiliumClusterwidePolicies,
    ];

    /// Group, plural, and whether metadata is enough.
    fn resource(self) -> (&'static str, &'static str, bool) {
        const GW: &str = "gateway.networking.k8s.io";
        match self {
            Slot::Ingresses => ("networking.k8s.io", "ingresses", false),
            Slot::IngressClasses => ("networking.k8s.io", "ingressclasses", false),
            Slot::Gateways => (GW, "gateways", false),
            Slot::GatewayClasses => (GW, "gatewayclasses", false),
            Slot::HttpRoutes => (GW, "httproutes", false),
            Slot::GrpcRoutes => (GW, "grpcroutes", false),
            Slot::TlsRoutes => (GW, "tlsroutes", false),
            Slot::TcpRoutes => (GW, "tcproutes", false),
            Slot::UdpRoutes => (GW, "udproutes", false),
            Slot::ReferenceGrants => (GW, "referencegrants", false),
            Slot::OpenshiftRoutes => ("route.openshift.io", "routes", false),
            Slot::Services => ("", "services", false),
            Slot::EndpointSlices => ("discovery.k8s.io", "endpointslices", false),
            Slot::Pods => ("", "pods", false),
            Slot::Deployments => ("apps", "deployments", false),
            Slot::ReplicaSets => ("apps", "replicasets", false),
            Slot::StatefulSets => ("apps", "statefulsets", false),
            Slot::DaemonSets => ("apps", "daemonsets", false),
            // Only names and versions matter; Secret data is never listed.
            Slot::Secrets => ("", "secrets", true),
            Slot::Certificates => ("cert-manager.io", "certificates", false),
            Slot::Issuers => ("cert-manager.io", "issuers", false),
            Slot::ClusterIssuers => ("cert-manager.io", "clusterissuers", false),
            Slot::Challenges => ("acme.cert-manager.io", "challenges", false),
            // Only the labels of a Namespace matter.
            Slot::Namespaces => ("", "namespaces", true),
            Slot::NetworkPolicies => ("networking.k8s.io", "networkpolicies", false),
            Slot::CiliumPolicies => ("cilium.io", "ciliumnetworkpolicies", false),
            Slot::CiliumClusterwidePolicies => {
                ("cilium.io", "ciliumclusterwidenetworkpolicies", false)
            }
        }
    }

    fn route_kind(self) -> Option<&'static str> {
        Some(match self {
            Slot::HttpRoutes => "HTTPRoute",
            Slot::GrpcRoutes => "GRPCRoute",
            Slot::TlsRoutes => "TLSRoute",
            Slot::TcpRoutes => "TCPRoute",
            Slot::UdpRoutes => "UDPRoute",
            _ => return None,
        })
    }
}

struct Drag {
    start: gpui::Point<Pixels>,
    pan: [f32; 2],
    moved: bool,
}

/// The graph and its layout, computed in the background.
struct Computed {
    graph: Arc<Graph>,
    layout: Arc<Layout>,
    /// The path a tested URL takes, as a graph of its own.
    trace: Option<TraceView>,
}

/// About how tall the result card is (a line per path, problem, loser and note, and its head).
fn banner_height(trace: &Trace) -> f32 {
    let serving = trace.serving().count();
    let problems: usize = trace
        .serving()
        .map(|m| m.problems.len())
        .sum::<usize>()
        .min(6);
    let others = trace.matches.iter().filter(|m| !m.serves).count().min(3);
    // The longer lines wrap in the card's width: count each as one and a half.
    let lines = (serving + problems + others + trace.notes.len()) as f32 * 1.5;
    96.0 + lines * 17.0
}

/// A Pod group blocked for one way in is not blocked for another: in a trace each Pod group
/// shows what the policies say about the traffic of the paths that serve the request.
fn narrow_policies(graph: &mut Graph, trace: &Trace) {
    let senders: HashSet<&str> = trace
        .serving()
        .flat_map(|m| m.senders.iter().map(String::as_str))
        .collect();
    for node in graph.nodes.values_mut() {
        let Some(policy) = node.policy.clone() else {
            continue;
        };
        node.issues
            .retain(|i| !i.message.starts_with(kubyl_routeflow_core::POLICY_BLOCKS));
        let own: Vec<_> = policy
            .sources
            .iter()
            .filter(|s| s.nodes.iter().any(|n| senders.contains(n.as_str())))
            .collect();
        let verdict = own.iter().fold(None, |worst: Option<PolicyVerdict>, s| {
            let rank = |v: PolicyVerdict| match v {
                PolicyVerdict::Blocks => 3,
                PolicyVerdict::Unsure => 2,
                PolicyVerdict::Allows => 1,
                PolicyVerdict::Open => 0,
            };
            match worst {
                Some(w) if rank(w) >= rank(s.verdict) => Some(w),
                _ => Some(s.verdict),
            }
        });
        match verdict {
            Some(verdict) => {
                if verdict == PolicyVerdict::Blocks {
                    let who: Vec<&str> = own
                        .iter()
                        .filter(|s| s.verdict == PolicyVerdict::Blocks)
                        .map(|s| s.name.as_str())
                        .collect();
                    node.issue(
                        Health::Broken,
                        format!(
                            "{} {} to these Pods",
                            kubyl_routeflow_core::POLICY_BLOCKS,
                            who.join(", ")
                        ),
                    );
                }
                // The panel lists what the policies say about the senders of this trace only.
                let mut says: Vec<String> = own
                    .iter()
                    .filter_map(|s| match s.verdict {
                        PolicyVerdict::Blocks => Some(format!("blocked from {}", s.name)),
                        PolicyVerdict::Unsure => Some(format!("unsure for {}", s.name)),
                        PolicyVerdict::Allows => Some(format!("allows {}", s.name)),
                        PolicyVerdict::Open => None,
                    })
                    .collect();
                says.sort();
                says.dedup();
                let sources: Vec<_> = own.into_iter().cloned().collect();
                if let Some(p) = &mut node.policy {
                    p.verdict = verdict;
                    p.sources = sources;
                    if !says.is_empty() {
                        p.text = format!(
                            "{} {}: {}",
                            p.policies,
                            if p.policies == 1 {
                                "policy"
                            } else {
                                "policies"
                            },
                            says.join(", ")
                        );
                    }
                    let text = p.text.clone();
                    if let Some(fact) = node.facts.iter_mut().find(|(k, _)| k == "Network policy") {
                        fact.1 = text;
                    }
                }
            }
            None => node.policy = None,
        }
    }
}

/// What testing a URL shows: only the nodes of the matching paths, laid out by themselves.
struct TraceView {
    trace: Trace,
    graph: Arc<Graph>,
    layout: Arc<Layout>,
}

impl Computed {
    /// The graph and layout on screen: the traced paths, or everything.
    fn shown(&self) -> (Arc<Graph>, Arc<Layout>) {
        match &self.trace {
            Some(t) => (t.graph.clone(), t.layout.clone()),
            None => (self.graph.clone(), self.layout.clone()),
        }
    }

    /// Traces `query` through the graph (or drops the trace when there is none).
    fn retrace(&mut self, query: Option<&TraceQuery>, options: &LayoutOptions) {
        self.trace = query.map(|query| {
            let trace = kubyl_routeflow_core::trace_with(&self.graph, &query.text, &query.options);
            let keep = trace.nodes();
            let graph = Graph {
                nodes: self
                    .graph
                    .nodes
                    .iter()
                    .filter(|(id, _)| keep.contains(id.as_str()))
                    .map(|(id, n)| (id.clone(), n.clone()))
                    .collect(),
                edges: self
                    .graph
                    .edges
                    .iter()
                    .filter(|e| {
                        trace
                            .matches
                            .iter()
                            .any(|m| m.edges.iter().any(|(a, b)| *a == e.from && *b == e.to))
                    })
                    .cloned()
                    .collect(),
            };
            let mut graph = graph;
            // The traffic comes from the address that was asked for, not from the address the
            // route lists (a wildcard, a load balancer IP).
            if let Some(request) = &trace.request {
                let asked = match request.port {
                    Some(port) => format!("{}:{port}", request.host),
                    None => request.host.clone(),
                };
                for node in graph.nodes.values_mut().filter(|n| n.kind == Kind::Entry) {
                    if node.name != asked {
                        node.facts.push(("Listed as".into(), node.name.clone()));
                        node.name = asked.clone();
                    }
                }
            }
            narrow_policies(&mut graph, &trace);
            let layout = Arc::new(layout_with(&graph, options));
            TraceView {
                trace,
                graph: Arc::new(graph),
                layout,
            }
        });
    }
}

pub struct RouteflowView {
    cluster: ClusterId,
    start: Start,
    stores: HashMap<Slot, StoreHandle>,
    observers: Vec<Subscription>,
    computed: Option<Computed>,
    selected: Option<String>,
    problems_only: bool,
    /// Which way the flow runs, and whether the certificate nodes are drawn (otherwise a lock
    /// on the hop that terminates TLS says how the certificate is doing).
    direction: Direction,
    certificates: bool,
    /// Whether the policies under the Pods are drawn (otherwise a shield on the Pods says what
    /// they decide).
    policies: bool,
    /// Whether the legend (line weights, dashes, shields) is shown.
    legend: bool,
    /// The last URLs tested, newest first.
    recent: Vec<TraceQuery>,
    /// What the tab showed before a test took it to every namespace.
    before_trace: Option<Start>,
    /// The URL being tested (the graph then shows every namespace and only its paths), the
    /// dialog that asks for it, and its text field.
    trace_query: Option<TraceQuery>,
    test_open: bool,
    test_input: Entity<InputState>,
    /// The protocol and the optional port the dialog asks for next to the text.
    test_protocol: Protocol,
    test_port: Entity<InputState>,
    test_error: Option<String>,
    /// The room the result card takes at the top of the canvas (0 when there is none).
    top_inset: Cell<f32>,
    /// The namespace the tab was opened for; `start` is that, or the whole cluster.
    namespace: Option<String>,
    /// `None`: fitted to the window.
    scale: Option<f32>,
    pan: [f32; 2],
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    drag: Option<Drag>,
    /// What reading each TLS Secret gave, with the resource version it was read at.
    certs: HashMap<(String, String), (String, CertLookup)>,
    reading: HashSet<(String, String)>,
    pending: Option<Task<()>>,
    computing: Option<Task<()>>,
    again: bool,
    /// The window of the traffic numbers, and what the last read of them gave.
    window: StatsWindow,
    collected: Option<Collected>,
    stats_task: Option<Task<()>>,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl RouteflowView {
    pub fn new(
        cluster: ClusterId,
        start: Start,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut subscriptions = Vec::new();
        let test_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("shop.example.com or https://shop.example.com/api/v1")
        });
        let test_port =
            cx.new(|cx| InputState::new(window, cx).placeholder("any (443, 9000, 5353…)"));
        subscriptions.push(cx.subscribe_in(
            &test_port,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.submit_test(window, cx);
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &test_input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.submit_test(window, cx);
                }
            },
        ));
        // Discovery arrives after the connection: watch what's served as soon as it is.
        if let Some(manager) = ConnectionManager::try_global(cx) {
            subscriptions.push(cx.observe(&manager, |this, _, cx| this.sync(cx)));
        }
        let namespace = match &start {
            Start::Namespace(Some(ns)) => Some(ns.clone()),
            _ => None,
        };
        let mut this = Self {
            cluster,
            start,
            stores: HashMap::new(),
            observers: Vec::new(),
            computed: None,
            selected: None,
            problems_only: false,
            direction: Direction::Down,
            certificates: false,
            policies: false,
            legend: true,
            recent: Vec::new(),
            before_trace: None,
            trace_query: None,
            test_open: false,
            test_input,
            test_protocol: Protocol::Auto,
            test_port,
            test_error: None,
            top_inset: Cell::new(0.0),
            namespace,
            scale: None,
            pan: [0.0, 0.0],
            bounds: Rc::new(Cell::new(None)),
            drag: None,
            certs: HashMap::new(),
            reading: HashSet::new(),
            pending: None,
            computing: None,
            again: false,
            window: if cx.has_global::<kubyl_settings::Settings>() {
                kubyl_settings::Settings::get::<RouteflowSettings>(cx).stats_window
            } else {
                StatsWindow::default()
            },
            collected: None,
            stats_task: None,
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        };
        this.sync(cx);
        this
    }

    fn resolve(&self, group: &str, resource: &str, cx: &App) -> Option<Gvr> {
        let discovery = ConnectionManager::try_global(cx)?
            .read(cx)
            .discovery(&self.cluster)?;
        find_resource(&discovery.resources, &Gvr::new(group, "", resource))
            .map(|info| info.gvr.clone())
    }

    /// Watches what the cluster serves; only changes start or stop watches.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        for slot in Slot::ALL {
            if self.stores.contains_key(&slot) {
                continue;
            }
            let (group, resource, metadata) = slot.resource();
            let Some(gvr) = self.resolve(group, resource, cx) else {
                continue;
            };
            let mut key = StoreKey::new(self.cluster.clone(), gvr, None);
            if metadata {
                key = key.metadata();
            }
            self.stores.insert(slot, ResourceStores::acquire(cx, key));
            changed = true;
        }
        if changed {
            self.observers = self
                .stores
                .values()
                .map(|s| cx.observe(s.entity(), |this, _, cx| this.schedule(cx)))
                .collect();
            self.schedule(cx);
        }
    }

    /// Rebuilds the graph shortly after the stores change (a busy cluster changes them
    /// constantly).
    fn schedule(&mut self, cx: &mut Context<Self>) {
        if self.pending.is_some() {
            return;
        }
        self.pending = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(300))
                .await;
            this.update(cx, |this, cx| {
                this.pending = None;
                this.rebuild(cx);
            })
            .ok();
        }));
    }

    fn objects(&self, slot: Slot, cx: &App) -> Vec<Arc<Value>> {
        self.stores
            .get(&slot)
            .map(|s| s.read(cx).objects().values().cloned().collect())
            .unwrap_or_default()
    }

    fn inputs(&self, cx: &App) -> Inputs {
        let mut routes = Vec::new();
        for slot in Slot::ALL {
            if let Some(kind) = slot.route_kind() {
                for object in self.objects(slot, cx) {
                    routes.push((kind.to_string(), object));
                }
            }
        }
        let mut issuers = self.objects(Slot::Issuers, cx);
        issuers.extend(self.objects(Slot::ClusterIssuers, cx));
        Inputs {
            ingresses: self.objects(Slot::Ingresses, cx),
            ingress_classes: self.objects(Slot::IngressClasses, cx),
            gateways: self.objects(Slot::Gateways, cx),
            gateway_classes: self.objects(Slot::GatewayClasses, cx),
            routes,
            reference_grants: self.objects(Slot::ReferenceGrants, cx),
            openshift_routes: self.objects(Slot::OpenshiftRoutes, cx),
            services: self.objects(Slot::Services, cx),
            endpoint_slices: self.objects(Slot::EndpointSlices, cx),
            pods: self.objects(Slot::Pods, cx),
            deployments: self.objects(Slot::Deployments, cx),
            replica_sets: self.objects(Slot::ReplicaSets, cx),
            stateful_sets: self.objects(Slot::StatefulSets, cx),
            daemon_sets: self.objects(Slot::DaemonSets, cx),
            secrets: self.objects(Slot::Secrets, cx),
            secrets_loaded: self
                .stores
                .get(&Slot::Secrets)
                .is_some_and(|s| s.read(cx).status().is_ready()),
            certificates: self.objects(Slot::Certificates, cx),
            issuers,
            challenges: self.objects(Slot::Challenges, cx),
            namespaces: self.objects(Slot::Namespaces, cx),
            network_policies: self.objects(Slot::NetworkPolicies, cx),
            cilium_policies: {
                let mut all = self.objects(Slot::CiliumPolicies, cx);
                all.extend(self.objects(Slot::CiliumClusterwidePolicies, cx));
                all
            },
            certs: self
                .certs
                .iter()
                .map(|(k, (_, lookup))| (k.clone(), lookup.clone()))
                .collect(),
        }
    }

    /// Builds the graph and its layout off the main thread.
    fn rebuild(&mut self, cx: &mut Context<Self>) {
        if self.computing.is_some() {
            self.again = true;
            return;
        }
        let inputs = self.inputs(cx);
        let start = self.start.clone();
        let layout_options = self.layout_options();
        let warn = if cx.has_global::<kubyl_settings::Settings>() {
            kubyl_settings::Settings::get::<RouteflowSettings>(cx).cert_warn_days
        } else {
            RouteflowSettings::default().cert_warn_days
        };
        let options = Options {
            cert_warn_days: i64::from(warn),
            ..Options::default()
        };
        let asked_start = start.clone();
        let work = cx.background_executor().spawn(async move {
            let graph = build(&inputs, &start, &options);
            let positions = layout_with(&graph, &layout_options);
            Computed {
                graph: Arc::new(graph),
                layout: Arc::new(positions),
                trace: None,
            }
        });
        self.computing = Some(cx.spawn(async move |this, cx| {
            let computed = work.await;
            this.update(cx, |this, cx| {
                this.computing = None;
                // The scope or the direction changed while this was building: what it made is
                // for something else, so build again instead of showing it.
                if this.start != asked_start || this.layout_options() != layout_options {
                    this.rebuild(cx);
                    return;
                }
                if this
                    .selected
                    .as_ref()
                    .is_some_and(|id| !computed.graph.nodes.contains_key(id))
                {
                    this.selected = None;
                }
                let mut computed = computed;
                if let Some(collected) = &this.collected {
                    stats::apply(Arc::make_mut(&mut computed.graph), collected);
                }
                computed.retrace(this.trace_query.as_ref(), &this.layout_options());
                this.computed = Some(computed);
                this.read_certs(cx);
                this.start_stats(cx);
                if std::mem::take(&mut this.again) {
                    this.schedule(cx);
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Reads `tls.crt` of the TLS Secrets in the graph, once per resource version. Only the
    /// derived fields of the certificate are kept; the Secret itself is dropped right there.
    fn read_certs(&mut self, cx: &mut Context<Self>) {
        let Some(computed) = &self.computed else {
            return;
        };
        let Some(info) = self.resolve("", "secrets", cx) else {
            return;
        };
        let Some(manager) = ConnectionManager::try_global(cx) else {
            return;
        };
        let Some(client) = manager.read(cx).client(&self.cluster) else {
            return;
        };
        let Some(discovery) = manager.read(cx).discovery(&self.cluster) else {
            return;
        };
        let Some(resource) =
            find_resource(&discovery.resources, &Gvr::new("", "", "secrets")).map(api_resource)
        else {
            return;
        };
        let _ = info;
        let versions: HashMap<(String, String), String> = self
            .objects(Slot::Secrets, cx)
            .iter()
            .map(|s| {
                (
                    (
                        s.pointer("/metadata/namespace")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        s.pointer("/metadata/name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                    ),
                    s.pointer("/metadata/resourceVersion")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                )
            })
            .collect();
        let wanted: Vec<(String, String)> = computed
            .graph
            .nodes
            .values()
            .filter(|n| n.kind == Kind::Secret)
            .map(|n| (n.namespace.clone().unwrap_or_default(), n.name.clone()))
            .collect();
        for key in wanted {
            let Some(version) = versions.get(&key).cloned() else {
                continue;
            };
            if self.reading.contains(&key)
                || self.certs.get(&key).is_some_and(|(v, _)| *v == version)
            {
                continue;
            }
            self.reading.insert(key.clone());
            let client = client.clone();
            let resource = resource.clone();
            let (namespace, name) = key.clone();
            let task = kubyl_core::spawn_kube(cx, async move {
                // The Secret is read here and only the certificate summary leaves this block.
                match get_json(client, resource, Some(namespace), name).await {
                    Ok(secret) => certs::lookup(&secret),
                    Err(error) => {
                        let error = error.to_lowercase();
                        if error.contains("not found") || error.contains("notfound") {
                            CertLookup::Missing
                        } else if error.contains("forbidden") || error.contains("403") {
                            CertLookup::Unreadable
                        } else {
                            CertLookup::Failed(error.chars().take(120).collect())
                        }
                    }
                }
            });
            cx.spawn(async move |this, cx| {
                let lookup = task.await;
                this.update(cx, |this, cx| {
                    this.reading.remove(&key);
                    let failed = matches!(lookup, CertLookup::Failed(_));
                    let failed_version = version.clone();
                    this.certs.insert(key.clone(), (version, lookup));
                    this.schedule(cx);
                    if failed {
                        // A broken connection shouldn't stick: read it again a bit later.
                        cx.spawn(async move |this, cx| {
                            cx.background_executor()
                                .timer(Duration::from_secs(20))
                                .await;
                            this.update(cx, |this, cx| {
                                // Only the failure this timer was started for: a newer
                                // version's read may have succeeded since.
                                let same = this.certs.get(&key).is_some_and(|(v, l)| {
                                    *v == failed_version && matches!(l, CertLookup::Failed(_))
                                });
                                if same {
                                    this.certs.remove(&key);
                                    this.schedule(cx);
                                }
                            })
                            .ok();
                        })
                        .detach();
                    }
                })
                .ok();
            })
            .detach();
        }
    }

    /// Whether numbers are wanted and the cluster's Prometheus can be asked.
    fn prometheus(&self, cx: &App) -> Option<kubyl_metrics::prometheus::PromClient> {
        if cx.has_global::<kubyl_settings::Settings>()
            && kubyl_settings::Settings::get::<RouteflowSettings>(cx).stats == StatsMode::Off
        {
            return None;
        }
        kubyl_metrics::MetricsService::global(cx).and_then(|m| m.read(cx).prometheus(&self.cluster))
    }

    /// Reads the traffic numbers now and then again every 15 seconds, while the tab is open.
    /// Nothing runs for a graph without a controller that has an adapter.
    fn start_stats(&mut self, cx: &mut Context<Self>) {
        if self.stats_task.is_some() {
            return;
        }
        self.stats_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let step = this.update(cx, |this, cx| {
                    let graph = this.graph()?.clone();
                    if stats::adapters_for(&graph).is_empty() {
                        return None;
                    }
                    let client = this.prometheus(cx)?;
                    let window = this.window;
                    Some(kubyl_core::spawn_kube(cx, async move {
                        stats::collect(&client, &graph, window).await
                    }))
                });
                let Ok(step) = step else { break };
                if let Some(task) = step {
                    let collected = task.await;
                    let alive = this
                        .update(cx, |this, cx| {
                            this.collected = Some(collected);
                            let (query, options) =
                                (this.trace_query.clone(), this.layout_options());
                            if let (Some(computed), Some(collected)) =
                                (&mut this.computed, &this.collected)
                            {
                                stats::apply(Arc::make_mut(&mut computed.graph), collected);
                                computed.retrace(query.as_ref(), &options);
                            }
                            cx.notify();
                        })
                        .is_ok();
                    if !alive {
                        break;
                    }
                }
                cx.background_executor()
                    .timer(Duration::from_secs(15))
                    .await;
            }
        }));
    }

    fn set_window(&mut self, window: StatsWindow, cx: &mut Context<Self>) {
        if self.window != window {
            self.window = window;
            // The figures on screen are for the old window.
            self.collected = None;
            let options = self.layout_options();
            if let Some(computed) = &mut self.computed {
                stats::apply(
                    Arc::make_mut(&mut computed.graph),
                    &stats::Collected::default(),
                );
                computed.retrace(self.trace_query.as_ref(), &options);
            }
            // Restarts the loop so the new window is read at once.
            self.stats_task = None;
            self.start_stats(cx);
            cx.notify();
        }
    }

    fn layout_options(&self) -> LayoutOptions {
        LayoutOptions {
            direction: self.direction,
            certificates: self.certificates,
            policies: self.policies,
        }
    }

    /// Lays the graph out again (the direction or the certificates changed) and refits.
    fn relayout(&mut self, cx: &mut Context<Self>) {
        let options = self.layout_options();
        if let Some(computed) = &mut self.computed {
            computed.layout = Arc::new(layout_with(&computed.graph, &options));
            computed.retrace(self.trace_query.as_ref(), &options);
        }
        self.fit(cx);
    }

    /// Asks which way a host name or URL goes: every namespace, only the paths that take it.
    fn run_trace(&mut self, query: TraceQuery, cx: &mut Context<Self>) {
        self.recent.retain(|q| *q != query);
        self.recent.insert(0, query.clone());
        self.recent.truncate(6);
        if self.trace_query.is_none() {
            self.before_trace = Some(self.start.clone());
        }
        self.trace_query = Some(query);
        self.test_open = false;
        self.selected = None;
        self.problems_only = false;
        if self.start == Start::Namespace(None) {
            let options = self.layout_options();
            if let Some(computed) = &mut self.computed {
                computed.retrace(self.trace_query.as_ref(), &options);
            }
            self.fit(cx);
        } else {
            self.start = Start::Namespace(None);
            self.fit(cx);
            self.rebuild(cx);
        }
    }

    /// Back to the graph as it was.
    fn clear_trace(&mut self, cx: &mut Context<Self>) {
        if self.trace_query.take().is_none() {
            return;
        }
        let start = match self.before_trace.take() {
            Some(start) => start,
            None => match &self.namespace {
                Some(ns) => Start::Namespace(Some(ns.clone())),
                None => Start::Namespace(None),
            },
        };
        let options = self.layout_options();
        if let Some(computed) = &mut self.computed {
            computed.retrace(None, &options);
        }
        self.selected = None;
        self.fit(cx);
        if start != self.start {
            self.start = start;
            self.rebuild(cx);
        }
    }

    fn submit_test(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let text = self.test_input.read(cx).value().trim().to_string();
        if text.is_empty() {
            return;
        }
        let port_text = self.test_port.read(cx).value().trim().to_string();
        let port = if port_text.is_empty() {
            None
        } else {
            match port_text.parse::<u16>() {
                Ok(port) if port > 0 => Some(port),
                _ => {
                    self.test_error = Some(format!("{port_text} isn't a port (1 to 65535)."));
                    cx.notify();
                    return;
                }
            }
        };
        self.test_error = None;
        self.run_trace(
            TraceQuery {
                text,
                options: TraceOptions {
                    protocol: self.test_protocol,
                    port,
                },
            },
            cx,
        );
    }

    /// The route flow of the namespace, or of every namespace.
    fn set_all_namespaces(&mut self, all: bool, cx: &mut Context<Self>) {
        let start = match (&self.namespace, all) {
            (Some(ns), false) => Start::Namespace(Some(ns.clone())),
            _ => Start::Namespace(None),
        };
        if start == self.start && self.trace_query.is_none() {
            return;
        }
        self.trace_query = None;
        self.before_trace = None;
        self.start = start;
        self.selected = None;
        self.fit(cx);
        self.rebuild(cx);
    }

    fn graph(&self) -> Option<&Arc<Graph>> {
        self.computed.as_ref().map(|c| &c.graph)
    }

    fn select(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        // A certificate or policy node picked in the panel needs its branch drawn.
        let kind = id
            .as_deref()
            .and_then(|id| self.graph()?.node(id))
            .map(|n| n.kind);
        let (tls, policy) = (
            kind.is_some_and(Kind::is_tls),
            kind.is_some_and(Kind::is_policy),
        );
        if (tls && !self.certificates) || (policy && !self.policies) {
            self.certificates |= tls;
            self.policies |= policy;
            self.selected = id;
            self.relayout(cx);
            return;
        }
        let was_open = self.selected.is_some();
        self.selected = id;
        self.reveal_selected(was_open);
        cx.notify();
    }

    /// Pans so the selected card isn't under the panel that opens next to the canvas (or off its
    /// edge).
    fn reveal_selected(&mut self, panel_was_open: bool) {
        let (Some(id), Some(bounds), Some(computed)) =
            (self.selected.clone(), self.bounds.get(), &self.computed)
        else {
            return;
        };
        let layout = computed.shown().1;
        let Some(pos) = layout.positions.get(&id).copied() else {
            return;
        };
        let size = [f32::from(bounds.size.width), f32::from(bounds.size.height)];
        let (scale, offset) = self.transform(size, &layout);
        let panel = if panel_was_open { 0.0 } else { 320.0 };
        let visible = size[0] - panel;
        let left = offset[0] + pos[0] * scale;
        let right = left + layout::NODE_W * scale;
        let shift = if right > visible - 24.0 {
            visible - 24.0 - right
        } else if left < 24.0 {
            24.0 - left
        } else {
            return;
        };
        // Moving pins the zoom, so the graph doesn't refit under the user.
        self.scale = Some(scale);
        self.pan[0] += shift;
    }

    fn fit(&mut self, cx: &mut Context<Self>) {
        self.scale = None;
        self.pan = [0.0, 0.0];
        cx.notify();
    }

    fn fit_action(&mut self, _: &FitGraph, _: &mut Window, cx: &mut Context<Self>) {
        self.fit(cx);
    }

    fn clear_selection(&mut self, _: &ClearSelection, _: &mut Window, cx: &mut Context<Self>) {
        if self.test_open {
            self.test_open = false;
            cx.notify();
            return;
        }
        if self.selected.is_none() && self.trace_query.is_some() {
            self.clear_trace(cx);
            return;
        }
        self.select(None, cx);
    }

    fn open_selected(&mut self, _: &OpenSelected, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.selected.clone() {
            self.open_node(&id, cx);
        }
    }

    /// Opens the page of the object behind a node.
    fn open_node(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(target) = self.graph().and_then(|g| g.node(id)).and_then(Node::target) else {
            return;
        };
        let Some(gvr) = self.resolve(target.group, target.resource, cx) else {
            return;
        };
        let kind = ViewRegistry::object_view(cx, &gvr);
        let request = ViewRequest::for_resource(
            kind,
            ResourceRef::object(self.cluster.clone(), gvr, target.namespace, target.name),
        );
        cx.defer(move |cx| {
            if let Some(window) = cx.active_window().or_else(|| cx.windows().first().copied()) {
                window
                    .update(cx, |_, window, cx| {
                        window.dispatch_action(Box::new(OpenView(request)), cx)
                    })
                    .ok();
            }
        });
    }

    fn loading(&self, cx: &App) -> bool {
        self.stores.is_empty()
            || self
                .stores
                .values()
                .any(|s| !s.read(cx).status().is_settled())
            || (self.computed.is_none() && self.computing.is_some())
    }

    /// Scale and offset (layout units → canvas pixels).
    fn transform(&self, size: [f32; 2], layout: &Layout) -> (f32, [f32; 2]) {
        let margin = 32.0;
        let inset = self.top_inset.get();
        let fit = ((size[0] - 2.0 * margin) / layout.width.max(1.0))
            .min((size[1] - inset - 2.0 * margin) / layout.height.max(1.0))
            .clamp(0.4, 1.0);
        let scale = self.scale.unwrap_or(fit);
        (scale, self.offset(size, layout, scale))
    }

    fn offset(&self, size: [f32; 2], layout: &Layout, scale: f32) -> [f32; 2] {
        let (w, h) = (layout.width * scale, layout.height * scale);
        // What the result card covers at the top is not part of the canvas.
        let inset = self.top_inset.get();
        [
            if w < size[0] {
                (size[0] - w) / 2.0
            } else {
                32.0
            } + self.pan[0],
            // Centred when it is small; near the top (not in the middle of a big gap) when not.
            if h < size[1] - inset {
                inset + ((size[1] - inset - h) / 2.0).min(64.0)
            } else {
                inset + 32.0
            } + self.pan[1],
        ]
    }

    fn zoom_by(&mut self, factor: f32, around: Option<[f32; 2]>, cx: &mut Context<Self>) {
        let (Some(bounds), Some(computed)) = (self.bounds.get(), &self.computed) else {
            return;
        };
        let size = [f32::from(bounds.size.width), f32::from(bounds.size.height)];
        let layout = computed.shown().1;
        let (old, offset) = self.transform(size, &layout);
        let new = (old * factor).clamp(0.25, 2.5);
        let cursor = around.unwrap_or([size[0] / 2.0, size[1] / 2.0]);
        // Keep the point under the cursor where it is.
        let wanted = [
            cursor[0] - (cursor[0] - offset[0]) * new / old,
            cursor[1] - (cursor[1] - offset[1]) * new / old,
        ];
        self.scale = Some(new);
        let natural = self.offset(size, &layout, new);
        self.pan = [
            self.pan[0] + wanted[0] - natural[0],
            self.pan[1] + wanted[1] - natural[1],
        ];
        cx.notify();
    }

    fn visible(&self, graph: &Graph) -> HashSet<String> {
        let shown = |n: &Node| {
            (self.certificates || !n.kind.is_tls()) && (self.policies || !n.kind.is_policy())
        };
        if !self.problems_only {
            return graph
                .nodes
                .values()
                .filter(|n| shown(n))
                .map(|n| n.id.clone())
                .collect();
        }
        // The nodes with a problem and the path from the entry to them.
        let bad: HashSet<&str> = graph
            .nodes
            .values()
            .filter(|n| matches!(n.health(), Health::Broken | Health::Warn))
            .map(|n| n.id.as_str())
            .chain(
                graph
                    .edges
                    .iter()
                    .filter(|e| e.health == Health::Broken)
                    .flat_map(|e| [e.from.as_str(), e.to.as_str()]),
            )
            .collect();
        let mut keep: HashSet<String> = bad
            .iter()
            .filter(|id| graph.node(id).is_some_and(shown))
            .map(|s| s.to_string())
            .collect();
        let mut grew = true;
        while grew {
            grew = false;
            for edge in &graph.edges {
                // Upstream of a problem (traffic comes this way) stays; so do certificates
                // of a problem route.
                if keep.contains(&edge.to)
                    && !keep.contains(&edge.from)
                    && graph.node(&edge.from).is_some_and(shown)
                {
                    keep.insert(edge.from.clone());
                    grew = true;
                }
            }
        }
        keep
    }
}

impl Focusable for RouteflowView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl kubyl_core::TabView for RouteflowView {
    fn tab_title(&self, _: &App) -> SharedString {
        match &self.start {
            Start::Object { name, .. } => format!("Flow {name}").into(),
            Start::Namespace(Some(ns)) => format!("Route flow {ns}").into(),
            Start::Namespace(None) => "Route flow".into(),
        }
    }

    fn tab_icon(&self, _: &App) -> Option<SharedString> {
        Some(IconName::Route.path())
    }

    fn tab_dot(&self, cx: &App) -> Option<Hsla> {
        let active = ActiveContext::global(cx)
            .cluster
            .as_ref()
            .map(|c| c.id.clone());
        (active.as_ref() != Some(&self.cluster))
            .then(|| ConnectionManager::try_global(cx).map(|m| m.read(cx).color(&self.cluster, cx)))
            .flatten()
    }

    fn view_request(&self, _: &App) -> Option<ViewRequest> {
        Some(ViewRequest::for_resource(
            ViewKind::Custom(crate::VIEW_KIND.into()),
            crate::target_of(&self.cluster, &self.start),
        ))
    }
}

// ---- drawing -------------------------------------------------------------------------------

fn health_color(health: Health, colors: &Colors) -> Hsla {
    match health {
        Health::Ok => colors.green,
        Health::Warn => colors.yellow,
        Health::Broken => colors.red,
        Health::Unknown | Health::Unreadable => colors.text_faint,
    }
}

fn health_tone(health: Health) -> Tone {
    match health {
        Health::Ok => Tone::Good,
        Health::Warn => Tone::Warning,
        Health::Broken => Tone::Bad,
        Health::Unknown | Health::Unreadable => Tone::Muted,
    }
}

fn icon_of(kind: Kind) -> IconName {
    match kind {
        Kind::Entry => IconName::Globe,
        Kind::Ingress => IconName::Route,
        Kind::Gateway => IconName::Network,
        Kind::Listener => IconName::Waypoints,
        Kind::Route => IconName::GitBranch,
        Kind::Service => IconName::Server,
        Kind::Backend => IconName::Link,
        Kind::Workload | Kind::ReplicaSet => IconName::Layers,
        Kind::Pods => IconName::Box,
        Kind::Secret => IconName::Lock,
        Kind::Certificate => IconName::Key,
        Kind::Issuer => IconName::Shield,
        Kind::Challenge => IconName::TriangleAlert,
        Kind::Policy => IconName::Shield,
    }
}

fn health_word(health: Health) -> &'static str {
    match health {
        Health::Ok => "Healthy",
        Health::Warn => "Warning",
        Health::Broken => "Broken",
        Health::Unknown => "Unknown",
        Health::Unreadable => "Can't read",
    }
}

fn edge_color(edge: &Edge, colors: &Colors, selected: bool) -> Hsla {
    if selected && edge.health != Health::Broken {
        return colors.accent;
    }
    match (edge.health, edge.kind) {
        (Health::Broken, _) => colors.red,
        (_, EdgeKind::TerminatesTls | EdgeKind::ManagedBy | EdgeKind::IssuedBy) => {
            colors.text_faint.opacity(0.55)
        }
        (_, EdgeKind::Blocks) => colors.yellow,
        _ => colors.text_faint.opacity(0.8),
    }
}

/// `expires in 40 days` → `40 d`; anything else as is.
fn badge_text(text: &str) -> String {
    if let Some(days) = text.strip_prefix("expires in ") {
        return days.replace(" days", " d");
    }
    if let Some(days) = text.strip_prefix("expired ") {
        return format!("expired {}", days.replace(" days ago", " d"));
    }
    text.to_string()
}

/// How many characters of a name fit a card of this width at this zoom (the dot and icon take
/// the rest).
fn name_room(card_w: f32, scale: f32) -> usize {
    let font = (12.0 * scale).clamp(9.0, 12.0);
    (((card_w - 40.0) / (font * 0.62)).floor() as usize).max(8)
}

/// `shop.example.test` → `shop.exam…e.test`: the start and the end of a long name.
fn middle_cut(text: &str, max: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max {
        return text.to_string();
    }
    let tail = max / 3;
    let head = max - tail - 1;
    let start: String = chars[..head].iter().collect();
    let end: String = chars[chars.len() - tail..].iter().collect();
    format!("{start}…{end}")
}

fn short(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        let head: String = text.chars().take(max.saturating_sub(1)).collect();
        format!("{head}…")
    }
}

/// `12.3 req/s · 2.1% errors` (and `service-wide` when it isn't the route's own).
fn stats_line(stats: &RouteStats) -> String {
    let mut text = format!("{} req/s", rate(stats.rps));
    if stats.error_rate >= 0.0005 {
        text.push_str(&format!(" · {:.1}% 5xx", stats.error_rate * 100.0));
    }
    if stats.scope == Scope::Service {
        text.push_str(" · service-wide");
    }
    text
}

fn rate(value: f64) -> String {
    if value >= 100.0 {
        format!("{value:.0}")
    } else if value >= 10.0 {
        format!("{value:.1}")
    } else {
        format!("{value:.2}")
    }
}

fn bytes_rate(value: f64) -> String {
    const UNITS: [&str; 4] = ["B/s", "KiB/s", "MiB/s", "GiB/s"];
    let mut v = value;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    format!("{v:.1} {}", UNITS[unit])
}

fn seconds(value: f64) -> String {
    if value < 1.0 {
        format!("{:.0} ms", value * 1000.0)
    } else {
        format!("{value:.2} s")
    }
}

/// The 2xx / 3xx / 4xx / 5xx bar along the foot of a card.
fn status_bar(stats: &RouteStats, colors: &Colors) -> AnyElement {
    let parts = [
        (stats.share(1), colors.green),
        (stats.share(2), colors.accent),
        (stats.share(3), colors.yellow),
        (stats.share(4), colors.red),
    ];
    h_flex()
        .absolute()
        .left_0()
        .right_0()
        .bottom_0()
        .h(px(3.0))
        .bg(colors.border_variant)
        .children(
            parts
                .into_iter()
                .filter(|(share, _)| *share > 0.0)
                .map(|(share, color)| div().h_full().bg(color).w(gpui::relative(share as f32))),
        )
        .into_any_element()
}

impl RouteflowView {
    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let colors = cx.colors().clone();
        let summary = match self.graph() {
            Some(g) => {
                let routes = g
                    .nodes
                    .values()
                    .filter(|n| matches!(n.kind, Kind::Ingress | Kind::Route))
                    .count();
                let problems = g.problems().len();
                let mut text = format!("{routes} {}", if routes == 1 { "route" } else { "routes" });
                if problems > 0 {
                    text.push_str(&format!(
                        " · {problems} {}",
                        if problems == 1 { "problem" } else { "problems" }
                    ));
                }
                text
            }
            None => String::new(),
        };
        let scope = match &self.start {
            Start::Object { kind, name, .. } => format!("{kind} {name}"),
            Start::Namespace(Some(ns)) => ns.clone(),
            Start::Namespace(None) => "cluster".into(),
        };
        view_bar()
            .border_b_1()
            .border_color(colors.border_variant)
            .child(
                h_flex()
                    .flex_none()
                    .gap(u(6.0))
                    .text_color(colors.text_dim)
                    .child(Icon::new(IconName::Route).color(colors.accent))
                    .child(scope)
                    .when(!summary.is_empty(), |this| {
                        this.child("·").child(summary.clone())
                    }),
            )
            .child(vsep(&colors))
            .child(
                Segmented::new()
                    .child(
                        Segment::new("rf-all", "All")
                            .selected(!self.problems_only)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.problems_only = false;
                                this.fit(cx);
                            })),
                    )
                    .child(
                        Segment::new("rf-problems", "Problems")
                            .selected(self.problems_only)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.problems_only = true;
                                this.fit(cx);
                            })),
                    ),
            )
            .when(self.namespace.is_some(), |this| {
                let all = self.start == Start::Namespace(None);
                this.child(
                    Segmented::new()
                        .child(
                            Segment::new("rf-this-ns", "Namespace")
                                .selected(!all)
                                .on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.set_all_namespaces(false, cx)
                                    }),
                                ),
                        )
                        .child(Segment::new("rf-all-ns", "Cluster").selected(all).on_click(
                            cx.listener(|this, _, _, cx| this.set_all_namespaces(true, cx)),
                        )),
                )
            })
            .child(
                Segmented::new()
                    .child(
                        Segment::new("rf-down", "↓")
                            .selected(self.direction == Direction::Down)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.direction = Direction::Down;
                                this.relayout(cx);
                            })),
                    )
                    .child(
                        Segment::new("rf-right", "→")
                            .selected(self.direction == Direction::Right)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.direction = Direction::Right;
                                this.relayout(cx);
                            })),
                    ),
            )
            .child(
                Segmented::new().child(
                    Segment::new("rf-certs", "Certs")
                        .selected(self.certificates)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.certificates = !this.certificates;
                            if !this.certificates
                                && this
                                    .selected
                                    .as_deref()
                                    .and_then(|id| this.graph()?.node(id))
                                    .is_some_and(|n| n.kind.is_tls())
                            {
                                this.selected = None;
                            }
                            this.relayout(cx);
                        })),
                ),
            )
            .child(
                Segmented::new().child(
                    Segment::new("rf-policies", "Policies")
                        .selected(self.policies)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.policies = !this.policies;
                            if !this.policies
                                && this
                                    .selected
                                    .as_deref()
                                    .and_then(|id| this.graph()?.node(id))
                                    .is_some_and(|n| n.kind.is_policy())
                            {
                                this.selected = None;
                            }
                            this.relayout(cx);
                        })),
                ),
            )
            .child(
                Segmented::new().child(
                    Segment::new("rf-legend", "Legend")
                        .selected(self.legend)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.legend = !this.legend;
                            cx.notify();
                        })),
                ),
            )
            .child(
                Button::new("rf-test")
                    .small()
                    .icon(IconName::Search)
                    .label("Test URL")
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.test_open = true;
                        this.test_input
                            .update(cx, |input, cx| input.focus(window, cx));
                        cx.notify();
                    })),
            )
            .child(div().flex_1())
            .when(self.has_stats(), |this| {
                this.child(Segmented::new().children(StatsWindow::ALL.map(|w| {
                    Segment::new(
                        SharedString::from(format!("rf-window-{}", w.range())),
                        w.range(),
                    )
                    .selected(self.window == w)
                    .on_click(cx.listener(move |this, _, _, cx| this.set_window(w, cx)))
                })))
            })
    }

    /// Whether the graph has traffic numbers, or a controller whose numbers are being read:
    /// the window picker stays while a new window is collected (every node's figures are
    /// cleared meanwhile).
    fn has_stats(&self) -> bool {
        self.graph().is_some_and(|g| {
            g.nodes.values().any(|n| n.stats.is_some()) || !stats::adapters_for(g).is_empty()
        })
    }

    /// What the lines and shields mean, bottom left.
    fn legend_panel(&self, colors: &Colors) -> AnyElement {
        let row = |swatch: AnyElement, text: &'static str| {
            h_flex()
                .gap(u(8.0))
                .items_center()
                .child(div().w(px(26.0)).flex().justify_center().child(swatch))
                .child(text)
        };
        let line = |color: Hsla, height: f32, dashed: bool| -> AnyElement {
            if dashed {
                h_flex()
                    .gap(px(2.0))
                    .children((0..3).map(|_| div().w(px(6.0)).h(px(height)).bg(color)))
                    .into_any_element()
            } else {
                div().w(px(26.0)).h(px(height)).bg(color).into_any_element()
            }
        };
        let shield = |color: Hsla| Icon::new(IconName::Shield).color(color).into_any_element();
        let faint = colors.text_faint.opacity(0.8);
        v_flex()
            .id("rf-legend")
            .absolute()
            .left(u(10.0))
            .bottom(u(10.0))
            .gap(u(4.0))
            .px(u(10.0))
            .py(u(8.0))
            .rounded(u(8.0))
            .bg(colors.elevated)
            .border_1()
            .border_color(colors.border_variant)
            .text_size(u(10.5))
            .text_color(colors.text_dim)
            .child(row(line(faint, 1.5, false), "Sends traffic"))
            .child(row(
                line(faint, 4.0, false),
                "Thicker: more traffic or weight",
            ))
            .child(row(line(faint, 1.5, true), "Certificate, policy"))
            .child(row(line(colors.red, 1.5, true), "Broken or blocked"))
            .child(row(shield(colors.red), "A network policy blocks"))
            .child(row(shield(colors.yellow), "A policy can't be judged"))
            .into_any_element()
    }

    fn graph_layer(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.colors().clone();
        let bounds_cell = self.bounds.clone();
        let mut layer = div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .bg(colors.panel);

        let Some(computed) = &self.computed else {
            return layer
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(colors.text_dim)
                        .child("Loading…"),
                )
                .into_any_element();
        };
        let (graph, positions) = computed.shown();
        let tracing = computed.trace.is_some();
        // What serves the tested URL; what else matches is drawn dimmer.
        let (serving_nodes, serving_edges, blocked_to): (
            HashSet<String>,
            HashSet<(String, String)>,
            HashSet<String>,
        ) = match &computed.trace {
            Some(t) => {
                let mut nodes = HashSet::new();
                let mut edges = HashSet::new();
                let mut blocked = HashSet::new();
                for m in t.trace.serving() {
                    nodes.extend(m.nodes.iter().cloned());
                    edges.extend(m.edges.iter().cloned());
                    blocked.extend(m.blocked_at.iter().cloned());
                }
                (nodes, edges, blocked)
            }
            None => Default::default(),
        };
        let banner = computed
            .trace
            .as_ref()
            .map(|t| self.trace_banner(t, &colors, cx));
        self.top_inset.set(
            computed
                .trace
                .as_ref()
                .map_or(0.0, |t| banner_height(&t.trace).min(self.banner_cap())),
        );
        let visible = if tracing {
            graph.nodes.keys().cloned().collect()
        } else {
            self.visible(&graph)
        };
        let size = self
            .bounds
            .get()
            .map(|b| [f32::from(b.size.width), f32::from(b.size.height)])
            .unwrap_or([900.0, 600.0]);
        let (scale, offset) = self.transform(size, &positions);
        let at = move |p: [f32; 2]| [offset[0] + p[0] * scale, offset[1] + p[1] * scale];
        let selected = self.selected.clone();

        // The dot grid and the curves.
        let edges: Vec<(Edge, [f32; 2], [f32; 2], bool)> = graph
            .edges
            .iter()
            .filter(|e| visible.contains(&e.from) && visible.contains(&e.to))
            .filter_map(|e| {
                let (a, b) = positions.edge_ends(&e.from, &e.to)?;
                let touches = selected
                    .as_ref()
                    .is_some_and(|s| *s == e.from || *s == e.to)
                    || serving_edges.contains(&(e.from.clone(), e.to.clone()));
                let mut edge = e.clone();
                // The hop into Pods a policy blocks is red.
                if blocked_to.contains(&e.to) {
                    edge.health = Health::Broken;
                }
                Some((edge, at(a), at(b), touches))
            })
            .collect();
        let paint_colors = colors.clone();
        let max_rps = graph
            .edges
            .iter()
            .filter_map(|e| e.rps)
            .fold(0.0_f64, f64::max);
        let direction = positions.direction;
        layer = layer.child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let changed = bounds_cell.get().map(|b| b.size) != Some(bounds.size);
                    bounds_cell.set(Some(bounds));
                    if changed {
                        window.refresh();
                    }
                    let origin = bounds.origin;
                    let to = |p: [f32; 2]| point(origin.x + px(p[0]), origin.y + px(p[1]));
                    let dot = paint_colors.border_variant;
                    let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                    let mut y = 9.0;
                    while y < h {
                        let mut x = 9.0;
                        while x < w {
                            window.paint_quad(gpui::fill(
                                Bounds::new(to([x, y]), gpui::size(px(1.5), px(1.5))),
                                dot,
                            ));
                            x += 18.0;
                        }
                        y += 18.0;
                    }
                    for (edge, from, target, touches) in &edges {
                        let color = edge_color(edge, &paint_colors, *touches);
                        let share = edge.weight.map(|w| f32::from(w.share) / 100.0);
                        // Thicker with traffic (log scale), or with the configured weight.
                        let traffic = match edge.rps {
                            Some(rps) if max_rps > 0.0 => {
                                (((1.0 + rps).ln() / (1.0 + max_rps).ln()) as f32).clamp(0.0, 1.0)
                            }
                            _ => 0.0,
                        };
                        let width = 1.5 + share.unwrap_or(0.0).max(traffic) * 3.0;
                        let (c1, c2) = match direction {
                            Direction::Right => {
                                let dx = ((target[0] - from[0]) / 2.0).max(24.0);
                                ([from[0] + dx, from[1]], [target[0] - dx, target[1]])
                            }
                            Direction::Down => {
                                let dy = ((target[1] - from[1]) / 2.0).max(24.0);
                                ([from[0], from[1] + dy], [target[0], target[1] - dy])
                            }
                        };
                        let mut path = PathBuilder::stroke(px(width));
                        let dashed = edge.health == Health::Broken
                            || matches!(
                                edge.kind,
                                EdgeKind::TerminatesTls
                                    | EdgeKind::ManagedBy
                                    | EdgeKind::IssuedBy
                                    | EdgeKind::Blocks
                                    | EdgeKind::Guards
                            );
                        if dashed {
                            path = path.dash_array(&[px(5.0), px(4.0)]);
                        }
                        path.move_to(to(*from));
                        path.cubic_bezier_to(to(*target), to(c1), to(c2));
                        if let Ok(path) = path.build() {
                            window.paint_path(path, color);
                        }
                        // The arrow head.
                        let head = 6.0 + width;
                        let mut arrow = PathBuilder::fill();
                        arrow.move_to(to(*target));
                        let (p1, p2) = match direction {
                            Direction::Right => (
                                [target[0] - head, target[1] - head * 0.5],
                                [target[0] - head, target[1] + head * 0.5],
                            ),
                            Direction::Down => (
                                [target[0] - head * 0.5, target[1] - head],
                                [target[0] + head * 0.5, target[1] - head],
                            ),
                        };
                        arrow.line_to(to(p1));
                        arrow.line_to(to(p2));
                        arrow.close();
                        if let Ok(path) = arrow.build() {
                            window.paint_path(path, color);
                        }
                    }
                },
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        );

        // Edge labels: what matches, and the weight.
        if scale >= 0.55 {
            for (n, edge) in graph
                .edges
                .iter()
                .filter(|e| visible.contains(&e.from) && visible.contains(&e.to))
                .enumerate()
            {
                let Some((a, b)) = positions.edge_ends(&edge.from, &edge.to) else {
                    continue;
                };
                let (a, b) = (at(a), at(b));
                let mut text = String::new();
                if let Some(w) = edge.weight {
                    text.push_str(&format!("{}%", w.share));
                }
                if edge.weight.is_none() && !edge.label.is_empty() && edge.kind == EdgeKind::Routes
                {
                    if !text.is_empty() {
                        text.push_str(" · ");
                    }
                    text.push_str(&short(&edge.label, 30));
                }
                if text.is_empty() {
                    continue;
                }
                let broken = edge.health == Health::Broken;
                layer = layer.child(
                    div()
                        .id(SharedString::from(format!("rf-edge-{n}")))
                        .absolute()
                        // Nearer the target than the source: edges that leave one card for two
                        // neighbours then don't put their labels on top of each other.
                        .left(px(a[0] + (b[0] - a[0]) * 0.72 - 110.0))
                        .top(px(a[1] + (b[1] - a[1]) * 0.72 - 9.0))
                        .w(px(220.0))
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .px(u(5.0))
                                .rounded(u(4.0))
                                .bg(colors.panel)
                                .text_size(u(10.5))
                                .whitespace_nowrap()
                                .text_color(if broken { colors.red } else { colors.text_dim })
                                .child(text),
                        ),
                );
            }
        }

        // The kind of each tier, above its first card: four cards called `web` are then told
        // apart by their column.
        if scale >= 0.35 {
            let mut tiers: BTreeMap<i32, (f32, f32, Vec<Kind>)> = BTreeMap::new();
            for node in graph.nodes.values().filter(|n| visible.contains(&n.id)) {
                let Some(pos) = positions.positions.get(&node.id) else {
                    continue;
                };
                let [x, y] = at(*pos);
                let rank = match direction {
                    Direction::Down => y,
                    Direction::Right => x,
                };
                let tier = tiers
                    .entry((rank / 4.0).round() as i32)
                    .or_insert((x, y, Vec::new()));
                tier.0 = tier.0.min(x);
                tier.1 = tier.1.min(y);
                if !tier.2.contains(&node.kind) {
                    tier.2.push(node.kind);
                }
            }
            for (n, (x, y, mut kinds)) in tiers.into_values().enumerate() {
                kinds.sort();
                let label = kinds
                    .iter()
                    .map(|k| k.label())
                    .collect::<Vec<_>>()
                    .join(" / ")
                    .to_uppercase();
                layer = layer.child(
                    div()
                        .id(SharedString::from(format!("rf-tier-{n}")))
                        .absolute()
                        .left(px(x))
                        .top(px((y - 16.0).max(2.0)))
                        .px(px(3.0))
                        .rounded(u(3.0))
                        .bg(colors.panel)
                        .text_size(u(9.5))
                        .whitespace_nowrap()
                        .text_color(colors.text_faint)
                        .child(label),
                );
            }
        }

        // Nodes as cards.
        let card_w = layout::NODE_W * scale;
        let card_h = layout::NODE_H * scale;
        let compact = scale < 0.6;
        // Three lines don't fit a card this small: the name and what it is stay.
        let tight = scale < 0.85;
        // In a namespace, what belongs to another one (a shared Gateway, a backend across a
        // ReferenceGrant) is toned down and says where it lives.
        let scoped = match &self.start {
            Start::Namespace(Some(ns)) => Some(ns.clone()),
            _ => None,
        };
        for node in graph.nodes.values().filter(|n| visible.contains(&n.id)) {
            let Some(pos) = positions.positions.get(&node.id) else {
                continue;
            };
            let [x, y] = at(*pos);
            let health = node.health();
            let is_selected = selected.as_deref() == Some(node.id.as_str());
            let id = node.id.clone();
            let open_id = node.id.clone();
            let border = match health {
                Health::Broken => colors.red.opacity(0.7),
                Health::Warn => colors.yellow.opacity(0.7),
                _ => colors.border,
            };
            let foreign = scoped.is_some()
                && node.namespace.is_some()
                && node.namespace != scoped
                && !node.kind.is_tls();
            let dim = matches!(health, Health::Unreadable | Health::Unknown);
            let badge = if self.certificates || node.kind.is_tls() {
                None
            } else {
                graph.cert_badge(&node.id)
            };
            layer = layer.child(
                h_flex()
                    .id(SharedString::from(format!("rf-node-{id}")))
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(card_w))
                    .h(px(card_h))
                    .px(px((10.0 * scale).max(5.0)))
                    .gap(px((8.0 * scale).max(4.0)))
                    .rounded(u(10.0))
                    .bg(colors.elevated)
                    .border_1()
                    .overflow_hidden()
                    .cursor_pointer()
                    .when(dim, |this| this.opacity(0.75))
                    .when(foreign && !is_selected, |this| this.opacity(0.65))
                    .when(tracing && !serving_nodes.contains(&node.id), |this| {
                        this.opacity(0.6)
                    })
                    .map(|this| {
                        if is_selected {
                            this.border_color(colors.accent)
                                .shadow(vec![gpui::BoxShadow {
                                    color: colors.accent_soft,
                                    offset: point(px(0.), px(0.)),
                                    blur_radius: px(0.),
                                    spread_radius: px(3.),
                                    inset: false,
                                }])
                        } else {
                            this.border_color(border).shadow_sm()
                        }
                    })
                    .child(
                        div()
                            .flex_none()
                            .size(px((7.0 * scale).max(5.0)))
                            .rounded_full()
                            .bg(health_color(health, &colors)),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                h_flex()
                                    .gap(u(5.0))
                                    .min_w_0()
                                    .child(
                                        Icon::new(icon_of(node.kind))
                                            .size(12.0)
                                            .color(colors.text_faint),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .font_family(fonts::MONO)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_size(px((12.0 * scale).clamp(9.0, 12.0)))
                                            .text_color(colors.text)
                                            // A host or a hash name keeps its end when it is
                                            // cut: `shop.exam…e.test`, `web-77d…ddcb89`.
                                            .child(
                                                if scale < 0.95
                                                    && matches!(
                                                        node.kind,
                                                        Kind::Entry | Kind::Pods | Kind::ReplicaSet
                                                    )
                                                {
                                                    middle_cut(&node.name, name_room(card_w, scale))
                                                } else {
                                                    node.name.clone()
                                                },
                                            ),
                                    ),
                            )
                            .when(!compact, |this| {
                                this.child(
                                    h_flex()
                                        .gap(u(6.0))
                                        .min_w_0()
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(u(10.5))
                                                .text_color(colors.text_faint)
                                                .child(format!(
                                                    "{}{}{}",
                                                    node.kind.label(),
                                                    if node.info.is_empty() {
                                                        String::new()
                                                    } else {
                                                        format!(" · {}", node.info)
                                                    },
                                                    match (&node.namespace, foreign) {
                                                        (Some(ns), true) => format!(" · {ns}"),
                                                        _ => String::new(),
                                                    }
                                                )),
                                        )
                                        .children(
                                            node.policy
                                                .as_ref()
                                                .filter(|p| {
                                                    tracing || p.verdict != PolicyVerdict::Allows
                                                })
                                                .map(|policy| {
                                                    let (color, word) = match policy.verdict {
                                                        PolicyVerdict::Blocks => {
                                                            (colors.red, "blocked")
                                                        }
                                                        PolicyVerdict::Allows => {
                                                            (colors.green, "allowed")
                                                        }
                                                        PolicyVerdict::Unsure => {
                                                            (colors.yellow, "unsure")
                                                        }
                                                        PolicyVerdict::Open => {
                                                            (colors.text_faint, "open")
                                                        }
                                                    };
                                                    h_flex()
                                                        .flex_none()
                                                        .gap(u(3.0))
                                                        .child(
                                                            Icon::new(IconName::Shield)
                                                                .size(10.0)
                                                                .color(color),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(u(10.5))
                                                                .text_color(color)
                                                                .child(word),
                                                        )
                                                }),
                                        )
                                        .children(badge.as_ref().map(|badge| {
                                            let color = match badge.health {
                                                Health::Broken => colors.red,
                                                Health::Warn => colors.yellow,
                                                Health::Ok => colors.green,
                                                _ => colors.text_faint,
                                            };
                                            h_flex()
                                                .flex_none()
                                                .gap(u(3.0))
                                                .child(
                                                    Icon::new(IconName::Lock)
                                                        .size(10.0)
                                                        .color(color),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(u(10.5))
                                                        .text_color(color)
                                                        .child(short(&badge_text(&badge.text), 12)),
                                                )
                                        })),
                                )
                            })
                            .when(!compact && !tight && !node.issues.is_empty(), |this| {
                                let first = &node.issues[0];
                                this.child(
                                    div()
                                        .truncate()
                                        .text_size(u(10.5))
                                        .text_color(health_color(first.health, &colors))
                                        .child(first.message.clone()),
                                )
                            })
                            .when(
                                !compact && !tight && node.issues.is_empty(),
                                |this| match &node.stats {
                                    Some(stats) => this.child(
                                        div()
                                            .truncate()
                                            .text_size(u(10.5))
                                            .text_color(colors.text_dim)
                                            .child(stats_line(stats)),
                                    ),
                                    None => this,
                                },
                            ),
                    )
                    .children(node.stats.as_ref().map(|stats| status_bar(stats, &colors)))
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        this.focus.focus(window, cx);
                        this.select(Some(id.clone()), cx);
                        if event.click_count() == 2 {
                            this.open_node(&open_id, cx);
                        }
                    })),
            );
        }

        if visible.is_empty() {
            let scoped = matches!(self.start, Start::Namespace(Some(_)));
            layer = layer.child(
                v_flex()
                    .absolute()
                    .inset_0()
                    .items_center()
                    .justify_center()
                    .gap(u(10.0))
                    .text_color(colors.text_dim)
                    .child(if self.problems_only {
                        "Nothing is wrong here."
                    } else if scoped {
                        "No Ingresses or routes in this namespace."
                    } else {
                        "No Ingresses, Routes or Gateway API routes found."
                    })
                    .when(self.problems_only, |this| {
                        this.child(
                            Button::new("rf-empty-all")
                                .small()
                                .label("Show everything")
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.problems_only = false;
                                    this.fit(cx);
                                })),
                        )
                    })
                    .when(scoped && !self.problems_only, |this| {
                        this.child(
                            Button::new("rf-empty-cluster")
                                .small()
                                .label("Look in every namespace")
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.set_all_namespaces(true, cx);
                                })),
                        )
                    }),
            );
        }
        layer = layer.child(self.controls(cx));
        if self.legend {
            layer = layer.child(self.legend_panel(&colors));
        }
        layer = layer.children(banner);
        layer
            .id("rf-layer")
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.focus.focus(window, cx);
                    this.drag = Some(Drag {
                        start: event.position,
                        pan: this.pan,
                        moved: false,
                    });
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                let Some(drag) = &mut this.drag else {
                    return;
                };
                if event.pressed_button != Some(MouseButton::Left) {
                    this.drag = None;
                    return;
                }
                let dx = f32::from(event.position.x - drag.start.x);
                let dy = f32::from(event.position.y - drag.start.y);
                if dx.abs() + dy.abs() > 3.0 {
                    drag.moved = true;
                }
                if drag.moved {
                    let (base, size) = (drag.pan, this.bounds.get());
                    if let (Some(size), Some(computed)) = (size, &this.computed) {
                        // Panning pins the zoom so the graph doesn't refit under the cursor.
                        if this.scale.is_none() {
                            let s = [f32::from(size.size.width), f32::from(size.size.height)];
                            this.scale = Some(this.transform(s, &computed.shown().1).0);
                        }
                    }
                    this.pan = [base[0] + dx, base[1] + dy];
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    let Some(drag) = this.drag.take() else {
                        return;
                    };
                    // A click on the background clears the selection.
                    if !drag.moved {
                        this.select(None, cx);
                    }
                }),
            )
            .on_scroll(cx.listener(|this, event: &ScrollEvent, window, cx| {
                let Some(bounds) = this.bounds.get() else {
                    return;
                };
                let delta = f32::from(event.delta.pixel_delta(window.line_height()).y);
                let factor = (1.0 + delta / 400.0).clamp(0.8, 1.25);
                let cursor = [
                    f32::from(event.position.x - bounds.origin.x),
                    f32::from(event.position.y - bounds.origin.y),
                ];
                this.zoom_by(factor, Some(cursor), cx);
            }))
            .into_any_element()
    }

    /// What a tested URL found, on top of the graph.
    /// The most height the result card takes: under half of the canvas.
    fn banner_cap(&self) -> f32 {
        self.bounds
            .get()
            .map_or(360.0, |b| (f32::from(b.size.height) * 0.45).max(160.0))
    }

    fn trace_banner(&self, t: &TraceView, colors: &Colors, cx: &mut Context<Self>) -> AnyElement {
        let trace = &t.trace;
        let full = self.graph();
        let label = |id: &str| {
            full.and_then(|g| g.node(id))
                .map(|n| match &n.namespace {
                    Some(ns) => format!("{} {ns}/{}", n.api_kind_or_label(), n.name),
                    None => format!("{} {}", n.api_kind_or_label(), n.name),
                })
                .unwrap_or_else(|| id.to_string())
        };
        let request = trace
            .request
            .as_ref()
            .map(|r| r.describe())
            .unwrap_or_default();
        let serving: Vec<_> = trace.serving().collect();
        let worst = serving
            .iter()
            .flat_map(|m| m.problems.iter().map(|(h, _)| *h))
            .fold(Health::Ok, Health::worst);
        let blocked = serving.iter().filter(|m| m.blocked).count();
        // A path whose policies can't be judged from the objects.
        let unsure = serving
            .iter()
            .filter(|m| {
                !m.blocked
                    && m.nodes.iter().any(|id| {
                        t.graph
                            .node(id)
                            .and_then(|n| n.policy.as_ref())
                            .is_some_and(|p| p.verdict == PolicyVerdict::Unsure)
                    })
            })
            .count();
        let (status, color): (String, Hsla) = if serving.is_empty() {
            ("Nothing serves this request".into(), colors.red)
        } else if blocked == serving.len() {
            ("Blocked by a network policy".into(), colors.red)
        } else if blocked > 0 {
            (
                format!(
                    "{blocked} of {} backends blocked by a network policy",
                    serving.len()
                ),
                colors.red,
            )
        } else if worst == Health::Broken {
            ("Broken on the way".into(), colors.red)
        } else if unsure > 0 {
            (
                "Reachable, but a network policy can't be judged".into(),
                colors.yellow,
            )
        } else if worst == Health::Warn {
            ("Reachable, with warnings".into(), colors.yellow)
        } else {
            ("Reachable".into(), colors.green)
        };
        let line = |text: String, color: Hsla| {
            div()
                .text_size(u(11.5))
                .text_color(color)
                .child(text)
                .into_any_element()
        };
        let mut lines: Vec<AnyElement> = Vec::new();
        for m in &serving {
            // The share this backend gets, when the route splits traffic.
            let share = full
                .and_then(|g| {
                    g.edges
                        .iter()
                        .find(|e| e.from == m.route && e.to == m.target)
                })
                .and_then(|e| e.weight)
                .map(|w| format!(" · {}%", w.share))
                .unwrap_or_default();
            lines.push(line(
                format!(
                    "{} ({}) → {}{share}",
                    label(&m.route),
                    m.rule,
                    label(&m.target)
                ),
                colors.text,
            ));
        }
        if self.namespace.is_some() {
            lines.push(line(
                "Searched in every namespace.".into(),
                colors.text_faint,
            ));
        }
        for m in serving.iter().flat_map(|m| m.problems.iter()).take(6) {
            let tone = if m.0 == Health::Broken {
                colors.red
            } else {
                colors.yellow
            };
            lines.push(line(short(&m.1, 150), tone));
        }
        for m in trace.matches.iter().filter(|m| !m.serves).take(3) {
            lines.push(line(
                format!(
                    "Also matches: {} ({}) — {}",
                    label(&m.route),
                    m.rule,
                    m.note
                ),
                colors.text_faint,
            ));
        }
        for note in &trace.notes {
            lines.push(line(short(note, 200), colors.text_dim));
        }
        v_flex()
            .id("rf-trace-banner")
            .absolute()
            .left(u(12.0))
            .top(u(12.0))
            .w(px(440.0))
            .max_w_full()
            // Many backends scroll inside the card instead of running off the canvas.
            .max_h(px(self.banner_cap()))
            .overflow_y_scroll()
            .p(u(10.0))
            .gap(u(5.0))
            .rounded(u(10.0))
            .bg(colors.elevated)
            .border_1()
            .border_color(color.opacity(0.7))
            .shadow_sm()
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                h_flex()
                    .gap(u(8.0))
                    .child(
                        Icon::new(IconName::Search)
                            .size(13.0)
                            .color(colors.text_dim),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(fonts::MONO)
                            .text_size(u(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors.text)
                            .child(request),
                    )
                    .child(
                        Button::new("rf-trace-clear")
                            .small()
                            .label("Clear")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                this.clear_trace(cx);
                            })),
                    ),
            )
            .child(
                div()
                    .text_size(u(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(color)
                    .child(status),
            )
            .children(lines)
            .into_any_element()
    }

    /// The dialog that asks for the URL to test.
    fn test_dialog(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let colors = cx.colors().clone();
        let view = cx.entity();
        Modal::new("Test a URL")
            .width(520.0)
            .on_dismiss({
                let view = view.clone();
                move |_, cx| {
                    view.update(cx, |this, cx| {
                        this.test_open = false;
                        cx.notify();
                    })
                }
            })
            .child(div().text_size(u(12.5)).text_color(colors.text_dim).child(
                "A host name or a URL, with a path if you like (a gRPC method is \
                         /package.Service/Method). It is looked up in every namespace: which \
                         Ingress, Route or Gateway API route takes it, and where the traffic \
                         goes from there.",
            ))
            .child(
                div()
                    .h(u(30.0))
                    .px(u(8.0))
                    .flex()
                    .items_center()
                    .rounded(u(7.0))
                    .bg(colors.input_background)
                    .border_1()
                    .border_color(colors.border)
                    .font_family(fonts::MONO)
                    .child(Input::new(&self.test_input).appearance(false)),
            )
            .child(
                h_flex()
                    .gap(u(10.0))
                    .child(
                        div()
                            .w(u(70.0))
                            .text_size(u(12.0))
                            .text_color(colors.text_dim)
                            .child("Protocol"),
                    )
                    .child(Segmented::new().children(Protocol::ALL.map(|protocol| {
                        Segment::new(
                            SharedString::from(format!("rf-proto-{}", protocol.label())),
                            protocol.label(),
                        )
                        .selected(self.test_protocol == protocol)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.test_protocol = protocol;
                            cx.notify();
                        }))
                    }))),
            )
            .child(
                h_flex()
                    .gap(u(10.0))
                    .child(
                        div()
                            .w(u(70.0))
                            .text_size(u(12.0))
                            .text_color(colors.text_dim)
                            .child("Port"),
                    )
                    .child(
                        div()
                            .flex_1()
                            .h(u(30.0))
                            .px(u(8.0))
                            .flex()
                            .items_center()
                            .rounded(u(7.0))
                            .bg(colors.input_background)
                            .border_1()
                            .border_color(colors.border)
                            .font_family(fonts::MONO)
                            .child(Input::new(&self.test_port).appearance(false)),
                    ),
            )
            .when(!self.recent.is_empty(), |this| {
                this.child(
                    v_flex()
                        .gap(u(4.0))
                        .child(
                            div()
                                .text_size(u(11.0))
                                .text_color(colors.text_faint)
                                .child("RECENT"),
                        )
                        .children(self.recent.iter().enumerate().map(|(n, query)| {
                            let run = query.clone();
                            let mut text = query.text.clone();
                            if query.options.protocol != Protocol::Auto {
                                text = format!("{} {text}", query.options.protocol.label());
                            }
                            if let Some(port) = query.options.port {
                                text.push_str(&format!(" :{port}"));
                            }
                            div()
                                .id(SharedString::from(format!("rf-recent-{n}")))
                                .px(u(8.0))
                                .py(u(3.0))
                                .rounded(u(6.0))
                                .cursor_pointer()
                                .truncate()
                                .font_family(fonts::MONO)
                                .text_size(u(12.0))
                                .text_color(colors.text_muted)
                                .hover(|this| this.bg(colors.hover))
                                .child(text)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.run_trace(run.clone(), cx);
                                }))
                        })),
                )
            })
            .child(
                div().children(
                    self.test_error
                        .clone()
                        .map(|error| div().text_size(u(12.0)).text_color(colors.red).child(error)),
                ),
            )
            .footer(
                Button::new("rf-test-cancel")
                    .label("Cancel")
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.test_open = false;
                        cx.notify();
                    })),
            )
            .footer(
                Button::new("rf-test-run")
                    .primary()
                    .label("Test")
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.submit_test(window, cx);
                    })),
            )
    }

    fn controls(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.colors().clone();
        h_flex()
            .absolute()
            .right(u(12.0))
            .bottom(u(12.0))
            .gap(u(6.0))
            .child(
                Button::new("rf-zoom-out")
                    .small()
                    .icon(IconName::Minus)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.zoom_by(0.8, None, cx);
                    })),
            )
            .child(
                Button::new("rf-zoom-in")
                    .small()
                    .icon(IconName::Plus)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.zoom_by(1.25, None, cx);
                    })),
            )
            .child(
                Button::new("rf-fit")
                    .small()
                    .icon(IconName::Maximize)
                    .label("Fit")
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.fit(cx);
                    })),
            )
            .text_color(colors.text_dim)
            .into_any_element()
    }

    fn side_panel(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let colors = cx.colors().clone();
        // While testing, the panel tells what the test found (a policy that blocks another way
        // in doesn't count against this one).
        let shown = self.computed.as_ref()?.shown().0;
        let id = self.selected.as_deref()?;
        let graph = if shown.node(id).is_some() {
            &*shown
        } else {
            &**self.graph()?
        };
        let node = graph.node(id)?;
        let health = node.health();
        let incoming: Vec<(&Edge, &Node)> = graph
            .edges
            .iter()
            .filter(|e| e.to == node.id)
            .filter_map(|e| Some((e, graph.node(&e.from)?)))
            .collect();
        // Policies guard the Pods; they aren't somewhere traffic goes.
        let outgoing: Vec<(&Edge, &Node)> = graph
            .edges
            .iter()
            .filter(|e| e.from == node.id && e.kind != EdgeKind::Guards)
            .filter_map(|e| Some((e, graph.node(&e.to)?)))
            .collect();
        let policies: Vec<&Node> = graph
            .edges
            .iter()
            .filter(|e| e.from == node.id && e.kind == EdgeKind::Guards)
            .filter_map(|e| graph.node(&e.to))
            .collect();
        let id = node.id.clone();
        let heading = |text: &str| {
            div()
                .mt(u(12.0))
                .mb(u(4.0))
                .text_size(u(11.0))
                .text_color(colors.text_faint)
                .child(text.to_uppercase())
        };
        let line = |edge: &Edge, other: &Node, arrow: &str| {
            let mut text = format!("{arrow} {} {}", other.kind.label(), other.name);
            if let Some(w) = edge.weight {
                text.push_str(&format!(" · {}%", w.share));
            }
            if !edge.label.is_empty() {
                text.push_str(&format!(" · {}", short(&edge.label, 40)));
            }
            div()
                .truncate()
                .font_family(fonts::MONO)
                .text_size(u(11.5))
                .text_color(if edge.health == Health::Broken {
                    colors.red
                } else {
                    colors.text_muted
                })
                .child(text)
        };
        let mut panel = v_flex()
            .id("rf-panel")
            .flex_none()
            .w(u(320.0))
            .h_full()
            .overflow_y_scroll()
            .p(u(14.0))
            .border_l_1()
            .border_color(colors.border_variant)
            .bg(colors.surface)
            .child(
                h_flex()
                    .gap(u(8.0))
                    .child(Icon::new(icon_of(node.kind)).color(colors.accent))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(fonts::MONO)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors.text)
                            .child(node.name.clone()),
                    ),
            )
            .child(
                h_flex()
                    .mt(u(4.0))
                    .gap(u(8.0))
                    .text_size(u(11.5))
                    .text_color(colors.text_faint)
                    .child(if node.kind == Kind::Pods {
                        format!("Pods ({})", node.pods.len())
                    } else if node.api_kind.is_empty() {
                        node.kind.label().to_string()
                    } else {
                        node.api_kind.clone()
                    })
                    .when_some(node.namespace.clone(), |this, ns| this.child(ns)),
            )
            .child(
                div()
                    .mt(u(8.0))
                    .child(StatusPill::new(health_word(health), health_tone(health))),
            );
        if !node.info.is_empty() {
            panel = panel.child(
                div()
                    .mt(u(4.0))
                    .text_size(u(12.0))
                    .text_color(colors.text_muted)
                    .child(node.info.clone()),
            );
        }
        if !node.issues.is_empty() {
            panel = panel.child(heading("Problems"));
            for issue in &node.issues {
                panel = panel.child(
                    h_flex()
                        .items_start()
                        .gap(u(6.0))
                        .mb(u(4.0))
                        .child(
                            div()
                                .flex_none()
                                .mt(u(5.0))
                                .size(u(6.0))
                                .rounded_full()
                                .bg(health_color(issue.health, &colors)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(u(12.0))
                                .text_color(colors.text)
                                .child(issue.message.clone()),
                        ),
                );
            }
        }
        for (edge, _) in incoming.iter().chain(outgoing.iter()) {
            if let Some(problem) = &edge.problem {
                panel = panel.child(
                    div()
                        .mb(u(4.0))
                        .text_size(u(12.0))
                        .text_color(colors.red)
                        .child(problem.clone()),
                );
            }
        }
        if let Some(stats) = &node.stats {
            panel = panel.child(heading("Traffic"));
            let mut rows: Vec<(&str, String)> = vec![
                ("Requests", format!("{} req/s", rate(stats.rps))),
                ("Errors (5xx)", format!("{:.2}%", stats.error_rate * 100.0)),
            ];
            let classes = ["1xx", "2xx", "3xx", "4xx", "5xx"];
            let by_class: Vec<String> = stats
                .classes
                .iter()
                .enumerate()
                .filter(|(_, v)| **v > 0.0)
                .map(|(i, v)| format!("{} {}", classes[i], rate(*v)))
                .collect();
            if !by_class.is_empty() {
                rows.push(("By status", by_class.join(" · ")));
            }
            for (name, value) in [("p50", stats.p50), ("p95", stats.p95), ("p99", stats.p99)] {
                if let Some(v) = value {
                    rows.push((name, seconds(v)));
                }
            }
            if let Some(v) = stats.bytes_in {
                rows.push(("In", bytes_rate(v)));
            }
            if let Some(v) = stats.bytes_out {
                rows.push(("Out", bytes_rate(v)));
            }
            if stats.scope == Scope::Service {
                rows.push((
                    "Scope",
                    "service-wide: the controller counts per Service, not per route".into(),
                ));
            }
            for (key, value) in rows {
                panel = panel.child(
                    h_flex()
                        .items_start()
                        .gap(u(8.0))
                        .mb(u(3.0))
                        .text_size(u(12.0))
                        .child(
                            div()
                                .flex_none()
                                .w(u(96.0))
                                .text_color(colors.text_faint)
                                .child(key),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_family(fonts::MONO)
                                .text_color(colors.text)
                                .child(value),
                        ),
                );
            }
        }
        if !node.facts.is_empty() {
            panel = panel.child(heading("Details"));
            for (key, value) in &node.facts {
                panel = panel.child(
                    h_flex()
                        .items_start()
                        .gap(u(8.0))
                        .mb(u(3.0))
                        .text_size(u(12.0))
                        .child(
                            div()
                                .flex_none()
                                .w(u(96.0))
                                .text_color(colors.text_faint)
                                .child(key.clone()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_family(fonts::MONO)
                                .text_color(colors.text)
                                .child(value.clone()),
                        ),
                );
            }
        }
        if !node.pods.is_empty() {
            panel = panel.child(heading(&format!("Pods ({})", node.pods.len())));
            for pod in &node.pods {
                panel = panel.child(
                    h_flex()
                        .justify_between()
                        .gap(u(8.0))
                        .mb(u(3.0))
                        .text_size(u(11.5))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(fonts::MONO)
                                .text_color(colors.text_muted)
                                .child(pod.name.clone()),
                        )
                        .child(StatusPill::new(pod.state.clone(), health_tone(pod.health))),
                );
            }
        }
        if !incoming.is_empty() {
            panel = panel.child(heading("Receives from"));
            for (edge, other) in &incoming {
                panel = panel.child(line(edge, other, "←"));
            }
        }
        if let Some(badge) = node.policy.as_ref().filter(|b| !b.sources.is_empty()) {
            panel = panel.child(heading("Traffic from"));
            for source in &badge.sources {
                let (word, color) = match source.verdict {
                    PolicyVerdict::Open => ("open", colors.green),
                    PolicyVerdict::Allows => ("allowed", colors.green),
                    PolicyVerdict::Blocks => ("blocked", colors.red),
                    PolicyVerdict::Unsure => ("can't be judged", colors.yellow),
                };
                panel = panel.child(
                    h_flex()
                        .gap(u(6.0))
                        .mb(u(3.0))
                        .child(div().flex_none().size(u(6.0)).rounded_full().bg(color))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(u(12.0))
                                .text_color(colors.text)
                                .child(source.name.clone()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_size(u(12.0))
                                .text_color(color)
                                .child(word),
                        ),
                );
            }
        }
        if !policies.is_empty() {
            panel = panel.child(heading("Network policies"));
            for policy in &policies {
                panel = panel.child(
                    div()
                        .truncate()
                        .font_family(fonts::MONO)
                        .text_size(u(11.5))
                        .text_color(colors.text_muted)
                        .child(format!("{} · {}", policy.name, policy.info)),
                );
            }
        }
        if !outgoing.is_empty() {
            panel = panel.child(heading("Sends to"));
            for (edge, other) in &outgoing {
                panel = panel.child(line(edge, other, "→"));
            }
        }
        if node.target().is_some() {
            panel = panel.child(
                div().mt(u(14.0)).child(
                    Button::new("rf-open")
                        .small()
                        .primary()
                        .icon(IconName::ExternalLink)
                        .label("Open")
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.open_node(&id, cx);
                        })),
                ),
            );
        }
        Some(panel.into_any_element())
    }
}

impl Render for RouteflowView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let toolbar = self.render_toolbar(cx);
        let body = if self.computed.is_none() || self.loading(cx) && self.graph().is_none() {
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .text_color(colors.text_dim)
                .child("Loading…")
                .into_any_element()
        } else {
            let layer = self.graph_layer(cx);
            let panel = self.side_panel(cx);
            h_flex()
                .flex_1()
                .min_h_0()
                .child(layer)
                .children(panel)
                .into_any_element()
        };
        let dialog = if self.test_open {
            Some(self.test_dialog(cx))
        } else {
            None
        };
        v_flex()
            .id("routeflow")
            .relative()
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::fit_action))
            .on_action(cx.listener(Self::open_selected))
            .on_action(cx.listener(Self::clear_selection))
            .size_full()
            .bg(colors.background)
            .child(toolbar)
            .child(body)
            .children(dialog)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_short_and_say_when_they_are_service_wide() {
        let stats = RouteStats {
            rps: 12.34,
            error_rate: 0.021,
            scope: Scope::Service,
            ..RouteStats::default()
        };
        assert_eq!(stats_line(&stats), "12.3 req/s · 2.1% 5xx · service-wide");
        let quiet = RouteStats {
            rps: 0.5,
            ..RouteStats::default()
        };
        assert_eq!(stats_line(&quiet), "0.50 req/s");
        assert_eq!(rate(250.4), "250");
        assert_eq!(bytes_rate(2048.0), "2.0 KiB/s");
        assert_eq!(seconds(0.25), "250 ms");
        assert_eq!(seconds(1.5), "1.50 s");
    }

    #[test]
    fn a_trace_keeps_only_the_nodes_of_the_matching_paths() {
        use kubyl_routeflow_core::{PathKind, PathRule};
        let mut graph = Graph::default();
        for (id, kind, api, name) in [
            ("entry/a.example.com", Kind::Entry, "", "a.example.com"),
            ("entry/b.example.com", Kind::Entry, "", "b.example.com"),
            ("ing/x/a", Kind::Ingress, "Ingress", "a"),
            ("ing/x/b", Kind::Ingress, "Ingress", "b"),
            ("svc/x/a", Kind::Service, "Service", "a"),
            ("svc/x/b", Kind::Service, "Service", "b"),
        ] {
            graph
                .nodes
                .insert(id.into(), Node::new(id, kind, api, Some("x"), name));
        }
        for (entry, ing, svc, host) in [
            ("entry/a.example.com", "ing/x/a", "svc/x/a", "a.example.com"),
            ("entry/b.example.com", "ing/x/b", "svc/x/b", "b.example.com"),
        ] {
            graph.edges.push(Edge::new(entry, ing, EdgeKind::Routes));
            graph.edges.push(
                Edge::new(ing, svc, EdgeKind::Routes)
                    .hosts(vec![host.into()])
                    .paths(vec![PathRule::new(PathKind::Prefix, "/")]),
            );
        }
        let mut computed = Computed {
            graph: Arc::new(graph),
            layout: Arc::new(Layout::default()),
            trace: None,
        };
        computed.retrace(
            Some(&TraceQuery {
                text: "https://a.example.com/x".into(),
                options: TraceOptions::default(),
            }),
            &LayoutOptions::default(),
        );
        let (shown, layout) = computed.shown();
        assert_eq!(shown.nodes.len(), 3, "{:?}", shown.nodes.keys());
        assert!(shown.nodes.contains_key("svc/x/a") && !shown.nodes.contains_key("svc/x/b"));
        assert_eq!(layout.positions.len(), 3);
        computed.retrace(None, &LayoutOptions::default());
        assert_eq!(computed.shown().0.nodes.len(), 6);
    }

    #[test]
    fn certificate_badges_are_short() {
        assert_eq!(badge_text("expires in 40 days"), "40 d");
        assert_eq!(badge_text("expired 3 days ago"), "expired 3 d");
        assert_eq!(badge_text("not found"), "not found");
    }

    #[test]
    fn long_names_keep_their_end() {
        assert_eq!(middle_cut("web", 20), "web");
        assert_eq!(middle_cut("shop.example.test", 20), "shop.example.test");
        let cut = middle_cut("web-canary-bd54f4f66-xk2lp-extra", 20);
        assert_eq!(cut.chars().count(), 20);
        assert!(
            cut.starts_with("web-canary-") && cut.ends_with("-extra"),
            "{cut}"
        );
    }

    #[test]
    fn long_text_is_cut_with_an_ellipsis() {
        assert_eq!(short("abcdef", 10), "abcdef");
        assert_eq!(short("abcdefghij", 5), "abcd…");
    }

    #[test]
    fn every_kind_has_an_icon_and_every_health_a_word() {
        for kind in [
            Kind::Entry,
            Kind::Ingress,
            Kind::Gateway,
            Kind::Listener,
            Kind::Route,
            Kind::Service,
            Kind::Backend,
            Kind::Workload,
            Kind::ReplicaSet,
            Kind::Pods,
            Kind::Secret,
            Kind::Certificate,
            Kind::Issuer,
            Kind::Challenge,
        ] {
            let _ = icon_of(kind);
        }
        assert_eq!(health_word(Health::Unreadable), "Can't read");
        assert_eq!(health_tone(Health::Broken), Tone::Bad);
    }
}
