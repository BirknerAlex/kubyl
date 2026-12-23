//! The graph: nodes (what traffic passes through), edges (how it gets from one to the next) and
//! how healthy each is.

use std::collections::BTreeMap;

/// Identifies a node: `svc/shop/web`, `ing/shop/web`, `entry/shop.example.com`.
pub type NodeId = String;

/// What a node is. The order is the left-to-right order of the flow.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    /// A client's way in: a host name, or the address of a Gateway or LoadBalancer.
    Entry,
    Ingress,
    Gateway,
    Listener,
    /// An HTTPRoute, GRPCRoute, TLSRoute, TCPRoute or UDPRoute.
    Route,
    Service,
    /// A backend that isn't a Service (an Ingress resource backend, a Gateway API `Backend`).
    Backend,
    /// Deployment, StatefulSet, DaemonSet, Job or bare ReplicaSet at the top of a pod group.
    Workload,
    ReplicaSet,
    /// The Pods one controller runs, as a group.
    Pods,
    Secret,
    Certificate,
    Issuer,
    /// An ACME challenge that holds a certificate back.
    Challenge,
    /// A NetworkPolicy or Cilium policy that selects the Pods of a group.
    Policy,
}

impl Kind {
    /// Nodes of the certificate lane under the main flow.
    pub fn is_tls(self) -> bool {
        matches!(
            self,
            Kind::Secret | Kind::Certificate | Kind::Issuer | Kind::Challenge
        )
    }

    /// Nodes of the policy branches under the Pods.
    pub fn is_policy(self) -> bool {
        self == Kind::Policy
    }

    pub fn label(self) -> &'static str {
        match self {
            Kind::Entry => "Entry",
            Kind::Ingress => "Ingress",
            Kind::Gateway => "Gateway",
            Kind::Listener => "Listener",
            Kind::Route => "Route",
            Kind::Service => "Service",
            Kind::Backend => "Backend",
            Kind::Workload => "Workload",
            Kind::ReplicaSet => "ReplicaSet",
            Kind::Pods => "Pods",
            Kind::Secret => "Secret",
            Kind::Certificate => "Certificate",
            Kind::Issuer => "Issuer",
            Kind::Challenge => "Challenge",
            Kind::Policy => "Policy",
        }
    }
}

/// How a node (or an edge) is doing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Health {
    #[default]
    Ok,
    Warn,
    Broken,
    /// Nothing to judge (not read yet, not installed).
    Unknown,
    /// Can't be read with the user's permissions: grey, not an error.
    Unreadable,
}

impl Health {
    /// For picking the worst of several.
    pub fn severity(self) -> u8 {
        match self {
            Health::Broken => 4,
            Health::Warn => 3,
            Health::Unreadable => 2,
            Health::Unknown => 1,
            Health::Ok => 0,
        }
    }

    pub fn worst(self, other: Health) -> Health {
        if other.severity() > self.severity() {
            other
        } else {
            self
        }
    }
}

/// One thing that is wrong (or worth a look) on a node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    pub health: Health,
    pub message: String,
}

/// A Pod of a pod group, for expanding it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PodInfo {
    pub name: String,
    pub ready: bool,
    /// `Running`, `CrashLoopBackOff`, `Pending`…
    pub state: String,
    pub health: Health,
}

/// What a certificate shows, derived from the public certificate only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CertSummary {
    pub subject: String,
    pub issuer: String,
    /// DNS names (SANs).
    pub names: Vec<String>,
    /// Unix seconds.
    pub not_before: i64,
    pub not_after: i64,
    /// `5C:9A:…` (SHA-256 of the certificate).
    pub fingerprint: String,
}

impl CertSummary {
    pub fn days_left(&self, now: i64) -> i64 {
        (self.not_after - now).div_euclid(86_400)
    }

    /// `2026-11-02`.
    pub fn not_after_date(&self) -> String {
        jiff::Timestamp::from_second(self.not_after)
            .map(|t| t.strftime("%Y-%m-%d").to_string())
            .unwrap_or_default()
    }
}

/// One node of the graph.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub id: NodeId,
    pub kind: Kind,
    /// The Kubernetes kind (`Ingress`, `HTTPRoute`, `Deployment`…); empty for entries.
    pub api_kind: String,
    pub namespace: Option<String>,
    pub name: String,
    /// What the node shows on its second line (`3/3 ready`, `Programmed`, `expires in 40 days`).
    pub info: String,
    /// More facts for the detail panel (host, class, ports, address…).
    pub facts: Vec<(String, String)>,
    pub issues: Vec<Issue>,
    /// The Pods of a pod group.
    pub pods: Vec<PodInfo>,
    /// The controller that serves it (`k8s.io/ingress-nginx`, `gateway.envoyproxy.io/…`).
    pub controller: Option<String>,
    pub cert: Option<CertSummary>,
    pub stats: Option<crate::stats::RouteStats>,
    /// What the policies that select a Pod group say about the traffic reaching it.
    pub policy: Option<PolicyBadge>,
}

impl Node {
    pub fn new(
        id: impl Into<NodeId>,
        kind: Kind,
        api_kind: &str,
        namespace: Option<&str>,
        name: &str,
    ) -> Self {
        Self {
            id: id.into(),
            kind,
            api_kind: api_kind.to_string(),
            namespace: namespace.map(str::to_string),
            name: name.to_string(),
            info: String::new(),
            facts: Vec::new(),
            issues: Vec::new(),
            pods: Vec::new(),
            controller: None,
            cert: None,
            stats: None,
            policy: None,
        }
    }

    pub fn health(&self) -> Health {
        self.issues
            .iter()
            .fold(Health::Ok, |worst, i| worst.worst(i.health))
    }

    pub fn issue(&mut self, health: Health, message: impl Into<String>) {
        let message = message.into();
        if !self.issues.iter().any(|i| i.message == message) {
            self.issues.push(Issue { health, message });
        }
    }

    pub fn fact(&mut self, key: &str, value: impl Into<String>) {
        let value = value.into();
        if !value.is_empty() {
            self.facts.push((key.to_string(), value));
        }
    }
}

/// What the policies say about traffic reaching a Pod group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PolicyVerdict {
    /// No policy selects the Pods: everything may reach them.
    Open,
    /// Policies select the Pods and let the controller through.
    Allows,
    /// Policies select the Pods and nothing lets the controller through.
    Blocks,
    /// Can't tell from the objects (L7 rules, CIDR rules, controller Pods not found).
    Unsure,
}

/// The start of the problem a blocking policy adds to a Pod group.
pub const POLICY_BLOCKS: &str = "Network policy blocks traffic from";

/// What the policies say about traffic from one controller (or Gateway proxy, or router).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PolicySource {
    /// `ingress-nginx`, `Envoy proxy of edge`.
    pub name: String,
    /// The Ingresses, Gateways or OpenShift Routes whose traffic it is.
    pub nodes: Vec<NodeId>,
    pub verdict: PolicyVerdict,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PolicyBadge {
    pub verdict: PolicyVerdict,
    /// `2 policies allow ingress-nginx`, `blocked from ingress-nginx`.
    pub text: String,
    /// How many policies select the Pods.
    pub policies: usize,
    /// The verdict per source of traffic (the badge's is the worst of them).
    pub sources: Vec<PolicySource>,
}

/// The folded certificate lane of a hop (see [`Graph::cert_badge`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CertBadge {
    pub text: String,
    pub health: Health,
    /// How many Secrets the hop terminates TLS with.
    pub secrets: usize,
}

/// How an edge connects two nodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EdgeKind {
    /// Traffic goes this way.
    Routes,
    /// A Gateway holds its Listeners, a Deployment its ReplicaSets.
    Contains,
    /// A Service picks Pods.
    Selects,
    /// TLS is terminated with this certificate.
    TerminatesTls,
    /// A cert-manager Certificate keeps this Secret.
    ManagedBy,
    IssuedBy,
    /// Holds it back (an ACME challenge).
    Blocks,
    /// A policy selects these Pods.
    Guards,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Edge {
    pub from: NodeId,
    pub to: NodeId,
    pub kind: EdgeKind,
    /// What the edge matches: `PathPrefix /api`, `shop.example.com /`, hosts of a TLS entry.
    pub label: String,
    /// The configured backend weight (Gateway API), with the share it gets of its rule.
    pub weight: Option<Weight>,
    pub health: Health,
    pub problem: Option<String>,
    /// Requests per second over the edge, when the controller's metrics say.
    pub rps: Option<f64>,
    /// The paths this edge takes (Ingress path, OpenShift path, Gateway API rule matches); empty
    /// for edges that aren't a choice between paths.
    pub paths: Vec<PathRule>,
    /// The hosts the edge is for: the host rule of an Ingress path, the host of an OpenShift
    /// Route. Empty when the host isn't decided here (a Gateway API route's hostnames sit on the
    /// edge from its Listener); `""` in the list means any host.
    pub hosts: Vec<String>,
    /// For a Gateway API route: the route's own hostname behind each of `hosts` (same order),
    /// which decides precedence between routes; `hosts` holds only the names the Listener also
    /// accepts. Empty when `hosts` is what ranks.
    pub rank_hosts: Vec<String>,
}

/// How a path rule compares with a request path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathKind {
    Exact,
    /// Whole path elements: `/api` takes `/api` and `/api/x`, not `/apix`.
    Prefix,
    /// A gRPC method of any service: `/<service>/<method>` with this method.
    Method,
    /// Can't be evaluated here.
    Regex,
    /// No path in the rule: every path.
    Any,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathRule {
    pub kind: PathKind,
    pub value: String,
    /// Something besides the path the request has to have (a header, a method…).
    pub condition: String,
}

impl PathRule {
    pub fn new(kind: PathKind, value: &str) -> Self {
        Self {
            kind,
            value: value.to_string(),
            condition: String::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Weight {
    pub weight: i64,
    /// 0 to 100.
    pub share: u8,
}

impl Edge {
    pub fn new(from: &str, to: &str, kind: EdgeKind) -> Self {
        Self {
            from: from.to_string(),
            to: to.to_string(),
            kind,
            label: String::new(),
            weight: None,
            health: Health::Ok,
            problem: None,
            rps: None,
            paths: Vec::new(),
            hosts: Vec::new(),
            rank_hosts: Vec::new(),
        }
    }

    pub fn paths(mut self, paths: Vec<PathRule>) -> Self {
        self.paths = paths;
        self
    }

    pub fn hosts(mut self, hosts: Vec<String>) -> Self {
        self.hosts = hosts;
        self
    }

    pub fn rank_hosts(mut self, hosts: Vec<String>) -> Self {
        self.rank_hosts = hosts;
        self
    }

    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = label.into();
        self
    }

    pub fn broken(mut self, problem: impl Into<String>) -> Self {
        self.health = Health::Broken;
        self.problem = Some(problem.into());
        self
    }
}

/// The graph. Nodes are in a stable order (by id) so a rebuild doesn't shuffle them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Graph {
    pub nodes: BTreeMap<NodeId, Node>,
    pub edges: Vec<Edge>,
}

impl Graph {
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn node(&self, id: &str) -> Option<&Node> {
        self.nodes.get(id)
    }

    pub fn node_mut(&mut self, id: &str) -> Option<&mut Node> {
        self.nodes.get_mut(id)
    }

    /// Adds an edge unless the same one is already there (a Service reached by two paths of
    /// one Ingress keeps both labels, so edges are told apart by label).
    pub fn connect(&mut self, edge: Edge) {
        if !self.edges.iter().any(|e| {
            e.from == edge.from
                && e.to == edge.to
                && e.kind == edge.kind
                && e.label == edge.label
                && e.hosts == edge.hosts
        }) {
            self.edges.push(edge);
        }
    }

    pub fn edges_from<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a Edge> + 'a {
        self.edges.iter().filter(move |e| e.from == id)
    }

    pub fn edges_to<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a Edge> + 'a {
        self.edges.iter().filter(move |e| e.to == id)
    }

    /// What a hop shows of the certificate it terminates TLS with, so the certificate lane can
    /// stay folded away: the Secret's state (`expires in 40 days`) and the worst health of the
    /// Secret and of everything that keeps and issues it. `None` when the hop has no TLS.
    pub fn cert_badge(&self, id: &str) -> Option<CertBadge> {
        let secrets: Vec<&Node> = self
            .edges_from(id)
            .filter(|e| e.kind == EdgeKind::TerminatesTls)
            .filter_map(|e| self.node(&e.to))
            .collect();
        let first = secrets.first()?;
        let mut health = Health::Ok;
        let mut text = first.info.clone();
        let mut seen: Vec<&str> = Vec::new();
        for secret in &secrets {
            let mut queue = vec![secret.id.as_str()];
            while let Some(next) = queue.pop() {
                if seen.contains(&next) {
                    continue;
                }
                seen.push(next);
                if let Some(node) = self.node(next) {
                    let worse = node.health().severity() > health.severity();
                    health = health.worst(node.health());
                    if worse && node.id == secret.id {
                        text = node.info.clone();
                    }
                }
                queue.extend(
                    self.edges_from(next)
                        .filter(|e| e.kind != EdgeKind::TerminatesTls)
                        .map(|e| e.to.as_str()),
                );
            }
        }
        Some(CertBadge {
            text,
            health,
            secrets: secrets.len(),
        })
    }

    /// The nodes of every kind that still have something wrong, worst first, in flow order.
    pub fn problems(&self) -> Vec<(&Node, &Issue)> {
        let mut out: Vec<(&Node, &Issue)> = self
            .nodes
            .values()
            .flat_map(|n| n.issues.iter().map(move |i| (n, i)))
            .filter(|(_, i)| matches!(i.health, Health::Broken | Health::Warn))
            .collect();
        out.sort_by(|a, b| {
            b.1.health
                .severity()
                .cmp(&a.1.health.severity())
                .then(a.0.kind.cmp(&b.0.kind))
                .then(a.0.id.cmp(&b.0.id))
        });
        out
    }

    /// The worst health in the graph.
    pub fn health(&self) -> Health {
        self.nodes
            .values()
            .map(Node::health)
            .chain(self.edges.iter().map(|e| e.health))
            .fold(Health::Ok, Health::worst)
    }
}

/// The object a node stands for, to open its page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub group: &'static str,
    pub resource: &'static str,
    pub namespace: Option<String>,
    pub name: String,
}

/// API group and plural of a kind the graph shows.
pub fn api_resource(kind: &str) -> Option<(&'static str, &'static str)> {
    Some(match kind {
        "Ingress" => ("networking.k8s.io", "ingresses"),
        "Gateway" => ("gateway.networking.k8s.io", "gateways"),
        "HTTPRoute" => ("gateway.networking.k8s.io", "httproutes"),
        "GRPCRoute" => ("gateway.networking.k8s.io", "grpcroutes"),
        "TLSRoute" => ("gateway.networking.k8s.io", "tlsroutes"),
        "TCPRoute" => ("gateway.networking.k8s.io", "tcproutes"),
        "UDPRoute" => ("gateway.networking.k8s.io", "udproutes"),
        "Service" => ("", "services"),
        "Pod" => ("", "pods"),
        "Secret" => ("", "secrets"),
        "Deployment" => ("apps", "deployments"),
        "ReplicaSet" => ("apps", "replicasets"),
        "StatefulSet" => ("apps", "statefulsets"),
        "DaemonSet" => ("apps", "daemonsets"),
        "Certificate" => ("cert-manager.io", "certificates"),
        // OpenShift's Route; the Gateway API routes are named by their own kinds.
        "Route" => ("route.openshift.io", "routes"),
        "Issuer" => ("cert-manager.io", "issuers"),
        "ClusterIssuer" => ("cert-manager.io", "clusterissuers"),
        "Challenge" => ("acme.cert-manager.io", "challenges"),
        "NetworkPolicy" => ("networking.k8s.io", "networkpolicies"),
        "CiliumNetworkPolicy" => ("cilium.io", "ciliumnetworkpolicies"),
        "CiliumClusterwideNetworkPolicy" => ("cilium.io", "ciliumclusterwidenetworkpolicies"),
        _ => return None,
    })
}

/// The kind a plural names (`httproutes` → `HTTPRoute`), for the kinds a graph can start from.
pub fn kind_of_resource(group: &str, plural: &str) -> Option<&'static str> {
    [
        "Ingress",
        "Gateway",
        "HTTPRoute",
        "GRPCRoute",
        "TLSRoute",
        "TCPRoute",
        "UDPRoute",
        "Service",
        "Pod",
        "Secret",
        "Deployment",
        "ReplicaSet",
        "StatefulSet",
        "DaemonSet",
        "Certificate",
        "Route",
    ]
    .into_iter()
    .find(|k| api_resource(k).is_some_and(|(g, p)| g == group && p == plural))
}

impl Node {
    /// The Kubernetes kind, or what the node is when it has none (an entry).
    pub fn api_kind_or_label(&self) -> &str {
        if self.api_kind.is_empty() {
            self.kind.label()
        } else {
            &self.api_kind
        }
    }

    /// The object behind the node: a Listener opens its Gateway, a Pod group its first Pod.
    /// Entries have no page.
    pub fn target(&self) -> Option<Target> {
        match self.kind {
            Kind::Entry => None,
            Kind::Listener => {
                // `lis/<namespace>/<gateway>/<listener>`
                let mut parts = self.id.splitn(4, '/').skip(1);
                let namespace = parts.next()?.to_string();
                let gateway = parts.next()?.to_string();
                let (group, resource) = api_resource("Gateway")?;
                Some(Target {
                    group,
                    resource,
                    namespace: Some(namespace),
                    name: gateway,
                })
            }
            Kind::Pods => {
                let pod = self.pods.first()?;
                let (group, resource) = api_resource("Pod")?;
                Some(Target {
                    group,
                    resource,
                    namespace: self.namespace.clone(),
                    name: pod.name.clone(),
                })
            }
            _ => {
                let (group, resource) = api_resource(&self.api_kind)?;
                Some(Target {
                    group,
                    resource,
                    namespace: self.namespace.clone(),
                    name: self.name.clone(),
                })
            }
        }
    }
}
