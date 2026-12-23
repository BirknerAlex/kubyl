//! "Where does this request go?": a host name or URL (with a path) matched against every
//! Ingress, OpenShift Route and Gateway API route of the graph, the way the controllers pick:
//! the most specific host, then the exact or longest path. The answer is the path through the
//! graph with what is wrong on it (a refused route, a missing Service, a NetworkPolicy that
//! blocks the controller).
//!
//! What can't be decided from the objects (a regular-expression path, a rule that also needs a
//! header or a method) is listed as an alternative, never as the winner.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::model::{
    EdgeKind, Graph, Health, Kind, Node, NodeId, POLICY_BLOCKS, PathKind, PathRule, PolicyVerdict,
};

/// What kind of traffic is being asked about.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Protocol {
    /// Whatever the URL says; a plain host is web traffic (HTTP and gRPC).
    #[default]
    Auto,
    Http,
    Grpc,
    Tcp,
    Udp,
    /// TLS by server name (a TLSRoute), without looking inside.
    Tls,
}

impl Protocol {
    pub const ALL: [Protocol; 6] = [
        Protocol::Auto,
        Protocol::Http,
        Protocol::Grpc,
        Protocol::Tcp,
        Protocol::Udp,
        Protocol::Tls,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Protocol::Auto => "Auto",
            Protocol::Http => "HTTP",
            Protocol::Grpc => "gRPC",
            Protocol::Tcp => "TCP",
            Protocol::Udp => "UDP",
            Protocol::Tls => "TLS",
        }
    }

    /// `http`, `grpc`, `tcp`… (case doesn't matter).
    pub fn from_word(word: &str) -> Option<Protocol> {
        Some(match word.to_ascii_lowercase().as_str() {
            "auto" | "" => Protocol::Auto,
            "http" | "https" | "web" => Protocol::Http,
            "grpc" | "grpcs" => Protocol::Grpc,
            "tcp" => Protocol::Tcp,
            "udp" => Protocol::Udp,
            "tls" => Protocol::Tls,
            _ => return None,
        })
    }
}

/// What the dialog (or the tool's arguments) adds to the text: both override what the URL says.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TraceOptions {
    pub protocol: Protocol,
    pub port: Option<u16>,
}

/// The question: the text, and what to assume besides it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TraceQuery {
    pub text: String,
    pub options: TraceOptions,
}

/// A request, taken apart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub scheme: String,
    pub protocol: Protocol,
    /// `Some(true)` for `https`, `grpcs`, `tls`; `Some(false)` for `http`, `grpc`; unknown
    /// otherwise.
    pub secure: Option<bool>,
    pub host: String,
    pub port: Option<u16>,
    pub path: String,
}

impl Request {
    /// `gRPC shop.example.com:8443/pkg.Service/Method`, as asked.
    pub fn describe(&self) -> String {
        let mut text = String::new();
        if self.protocol != Protocol::Auto {
            text.push_str(self.protocol.label());
            text.push(' ');
        }
        text.push_str(&self.host);
        if let Some(port) = self.port {
            text.push_str(&format!(":{port}"));
        }
        if !matches!(self.protocol, Protocol::Tcp | Protocol::Udp) {
            text.push_str(&self.path);
        }
        text
    }
}

/// A port of a URL: 1 to 65535.
fn parse_port(text: &str) -> Result<u16, String> {
    text.parse::<u16>()
        .ok()
        .filter(|p| *p > 0)
        .ok_or_else(|| format!("Invalid port {text:?} (use a number from 1 to 65535)."))
}

/// Reads `shop.example.com`, `https://shop.example.com:8443/api/v1?x=1`,
/// `grpc://shop.example.com/pkg.Service/Method`, `tcp://db.example.com:5432` and the like.
pub fn parse(input: &str) -> Result<Request, String> {
    let input = input.trim();
    if input.is_empty() {
        return Err("Enter a host name or a URL.".into());
    }
    // `://` only counts before the first path, query or fragment: `shop.example.com/x?next=https://…`
    // is a host and a path.
    let (scheme, rest) = match input.split_once("://") {
        Some((scheme, rest)) if !scheme.contains(['/', '?', '#']) => {
            (scheme.to_ascii_lowercase(), rest)
        }
        _ => (String::new(), input),
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    // An IPv6 literal keeps its brackets; otherwise the port is cut off.
    let (host, port) = if authority.starts_with('[') {
        match authority.rsplit_once("]:") {
            Some((host, port)) => (format!("{host}]"), Some(parse_port(port)?)),
            None if authority.ends_with(']') => (authority.to_string(), None),
            None => {
                return Err(format!("Invalid host {authority:?}."));
            }
        }
    } else {
        match authority.split_once(':') {
            Some((host, port)) => (host.to_string(), Some(parse_port(port)?)),
            None => (authority.to_string(), None),
        }
    };
    let host = host.to_ascii_lowercase();
    let (protocol, secure) = match scheme.as_str() {
        "" => (Protocol::Auto, None),
        "http" | "ws" => (Protocol::Http, Some(false)),
        "https" | "wss" => (Protocol::Http, Some(true)),
        "grpc" => (Protocol::Grpc, Some(false)),
        "grpcs" => (Protocol::Grpc, Some(true)),
        "tcp" => (Protocol::Tcp, None),
        "udp" => (Protocol::Udp, None),
        "tls" => (Protocol::Tls, Some(true)),
        other => {
            return Err(format!(
                "Unknown protocol {other}:// (use http, https, grpc, grpcs, tcp, udp or tls)."
            ));
        }
    };
    if host.is_empty() {
        return Err("The URL has no host name.".into());
    }
    let path = tail
        .split(['?', '#'])
        .next()
        .filter(|p| !p.is_empty())
        .unwrap_or("/")
        .to_string();
    Ok(Request {
        scheme,
        protocol,
        secure,
        host,
        port,
        path,
    })
}

/// What a request finds in the graph.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Trace {
    pub request: Option<Request>,
    /// Everything that matches, the ones that serve it first.
    pub matches: Vec<TraceMatch>,
    /// Why there is no answer, or what to keep in mind.
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TraceMatch {
    /// The Ingress, Route or Gateway API route.
    pub route: NodeId,
    /// What the matching rule sends the request to.
    pub target: NodeId,
    /// `/api` (prefix), `= /healthz`, `any path`.
    pub rule: String,
    /// The path through the graph, entry to Pods.
    pub nodes: Vec<NodeId>,
    pub edges: Vec<(NodeId, NodeId)>,
    /// This one serves the request; the others lose to it or need more than the path.
    pub serves: bool,
    /// Why it doesn't serve, or what it needs.
    pub note: String,
    /// What is wrong on the way.
    pub problems: Vec<(Health, String)>,
    /// A policy lets nothing through to the Pods on this path.
    pub blocked: bool,
    /// The Pod groups a policy blocks this request's traffic to.
    pub blocked_at: Vec<NodeId>,
    /// The Ingress, Route or Gateway whose traffic this is (what a policy verdict is about).
    pub senders: Vec<NodeId>,
}

impl Trace {
    /// The matches that serve the request.
    pub fn serving(&self) -> impl Iterator<Item = &TraceMatch> {
        self.matches.iter().filter(|m| m.serves)
    }

    /// The nodes and edges of every match that is shown.
    pub fn nodes(&self) -> BTreeSet<&str> {
        self.matches
            .iter()
            .flat_map(|m| m.nodes.iter().map(String::as_str))
            .collect()
    }
}

/// A candidate before it is ranked.
struct Candidate {
    route: NodeId,
    target: NodeId,
    /// The entry (host name) node, or the Listener, the request came in through.
    way_in: Option<NodeId>,
    group: String,
    score: (u8, u8, usize),
    rule: PathRule,
    /// The configured weight of the backend; zero gets no traffic.
    weight: Option<i64>,
}

pub fn trace(graph: &Graph, input: &str) -> Trace {
    trace_with(graph, input, &TraceOptions::default())
}

/// What the routes of the graph do with a request of this protocol (and port, when given).
pub fn trace_with(graph: &Graph, input: &str, options: &TraceOptions) -> Trace {
    let mut request = match parse(input) {
        Ok(r) => r,
        Err(e) => {
            return Trace {
                notes: vec![e],
                ..Trace::default()
            };
        }
    };
    if options.protocol != Protocol::Auto {
        request.protocol = options.protocol;
    }
    if options.port.is_some() {
        request.port = options.port;
    }
    // gRPC paths are `/<service>/<method>`.
    if request.protocol == Protocol::Grpc && !request.path.starts_with('/') {
        request.path.insert(0, '/');
    }
    let mut out = Trace {
        request: Some(request.clone()),
        ..Trace::default()
    };

    let mut candidates: Vec<Candidate> = Vec::new();
    // Rules whose host matches but whose path doesn't, for saying why nothing answers.
    let mut same_host: BTreeSet<String> = BTreeSet::new();
    let mut unsure: Vec<String> = Vec::new();
    // Routes that take the host but not this protocol or port.
    let mut other_protocol: BTreeSet<String> = BTreeSet::new();
    let addressed_by_host = !matches!(request.protocol, Protocol::Tcp | Protocol::Udp);
    for edge in &graph.edges {
        if edge.kind != EdgeKind::Routes || edge.paths.is_empty() {
            continue;
        }
        let Some(route) = graph.node(&edge.from) else {
            continue;
        };
        // How the request gets to this route: through a host name, or through Listeners.
        // (host pattern, way in, group, the pattern that ranks it)
        let mut ways: Vec<(String, Option<NodeId>, String, String)> = Vec::new();
        if !edge.hosts.is_empty() {
            let group = match route.kind {
                Kind::Ingress => {
                    format!("ingress:{}", route.controller.clone().unwrap_or_default())
                }
                _ => "openshift".to_string(),
            };
            for host in &edge.hosts {
                let entry = format!("entry/{}", if host.is_empty() { "any host" } else { host });
                ways.push((host.clone(), Some(entry), group.clone(), host.clone()));
            }
        } else {
            for into in graph
                .edges
                .iter()
                .filter(|e| e.to == route.id && e.kind == EdgeKind::Routes)
            {
                let Some(listener) = graph.node(&into.from).filter(|n| n.kind == Kind::Listener)
                else {
                    continue;
                };
                // A refused attachment takes no request, so it doesn't compete for it.
                if into
                    .problem
                    .as_deref()
                    .is_some_and(|p| p.starts_with("Not accepted"))
                {
                    continue;
                }
                let gateway = graph
                    .edges
                    .iter()
                    .find(|e| e.to == listener.id && e.kind == EdgeKind::Contains)
                    .map(|e| e.from.clone())
                    .unwrap_or_default();
                for (i, host) in into.hosts.iter().enumerate() {
                    let ranked = into.rank_hosts.get(i).unwrap_or(host);
                    ways.push((
                        host.clone(),
                        Some(listener.id.clone()),
                        format!("gateway:{gateway}/{}", listener.id),
                        ranked.clone(),
                    ));
                }
                if into.hosts.is_empty() {
                    ways.push((
                        String::new(),
                        Some(listener.id.clone()),
                        format!("gateway:{gateway}/{}", listener.id),
                        String::new(),
                    ));
                }
            }
        }
        for (pattern, way_in, group, ranked) in ways {
            // TCP and UDP routes have no host; the listener's port is what is asked.
            let single_label = route.kind == Kind::Ingress;
            let Some(admitted) = (if addressed_by_host {
                host_rank(&pattern, &request.host, single_label)
            } else {
                Some(1)
            }) else {
                continue;
            };
            // Precedence goes by the route's own host name, not the narrower one the Listener
            // leaves of it.
            let host_rank = if addressed_by_host {
                host_rank_of(&ranked, &request.host, single_label).unwrap_or(admitted)
            } else {
                admitted
            };
            if let Err(why) = way_ok(graph, route, way_in.as_deref(), &request) {
                // A rule for any host says nothing about this one; only a named host is a claim.
                if host_rank > 1 || !addressed_by_host {
                    other_protocol.insert(why);
                }
                continue;
            }
            // The best plain rule and the best rule that needs more than the path are kept
            // apart: a conditional rule must not hide the plain one that serves the request.
            let mut best_plain: Option<(u8, usize, &PathRule)> = None;
            let mut best_conditional: Option<(u8, usize, &PathRule)> = None;
            for rule in &edge.paths {
                match path_rank(rule, &request.path) {
                    Some(rank) => {
                        let slot = if rule.condition.is_empty() {
                            &mut best_plain
                        } else {
                            &mut best_conditional
                        };
                        if slot.is_none_or(|b| (rank.0, rank.1) > (b.0, b.1)) {
                            *slot = Some((rank.0, rank.1, rule));
                        }
                    }
                    None if rule.kind == PathKind::Regex => unsure.push(format!(
                        "{} has a regular-expression path ({}) that can't be evaluated here",
                        route.name, rule.value
                    )),
                    None => {
                        same_host.insert(describe(rule));
                    }
                }
            }
            for (kind_rank, len, rule) in best_plain.into_iter().chain(best_conditional) {
                candidates.push(Candidate {
                    route: route.id.clone(),
                    target: edge.to.clone(),
                    way_in: way_in.clone(),
                    group: group.clone(),
                    score: (host_rank, kind_rank, len),
                    rule: rule.clone(),
                    weight: edge.weight.map(|w| w.weight),
                });
            }
        }
    }

    // The best of each group serves the request (a Gateway's routes, the Ingresses of a
    // controller, the OpenShift Routes), unless it needs more than the path.
    let mut best_of: BTreeMap<&str, (u8, u8, usize)> = BTreeMap::new();
    for c in candidates.iter().filter(|c| c.rule.condition.is_empty()) {
        let slot = best_of.entry(c.group.as_str()).or_insert(c.score);
        if c.score > *slot {
            *slot = c.score;
        }
    }
    let mut matches: Vec<TraceMatch> = candidates
        .iter()
        .map(|c| {
            let serves =
                c.rule.condition.is_empty() && best_of.get(c.group.as_str()) == Some(&c.score);
            let note = if !c.rule.condition.is_empty() {
                format!("only when the request also has {}", c.rule.condition)
            } else if !serves {
                "another rule is more specific for this request".to_string()
            } else {
                String::new()
            };
            let mut m = follow(graph, c);
            // A backend with weight zero is eligible but gets nothing.
            m.serves = serves && c.weight != Some(0);
            m.note = note;
            m
        })
        .collect();
    matches.sort_by(|a, b| {
        b.serves
            .cmp(&a.serves)
            .then_with(|| a.route.cmp(&b.route))
            .then_with(|| a.target.cmp(&b.target))
    });
    matches.dedup_by(|a, b| {
        a.route == b.route && a.target == b.target && a.rule == b.rule && a.nodes == b.nodes
    });
    out.matches = matches;

    if out.matches.is_empty() && !other_protocol.is_empty() {
        out.notes.push(format!(
            "The host is claimed, but not for {}: {}.",
            request.describe(),
            other_protocol
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join("; ")
        ));
    } else if out.matches.is_empty() {
        // An Ingress host is one label per `*`; an OpenShift Route's isn't.
        let host_known = graph.nodes.values().any(|n| {
            let for_ingress = graph.edges.iter().any(|e| {
                e.from == n.id && graph.node(&e.to).is_some_and(|t| t.kind == Kind::Ingress)
            });
            n.kind == Kind::Entry
                && host_rank(&n.name, &request.host, for_ingress).is_some_and(|r| r > 1)
        });
        out.notes.push(if same_host.is_empty() && !host_known {
            format!("Nothing claims the host {}.", request.host)
        } else {
            format!(
                "The host {} is claimed, but no rule takes the path {} (rules: {}).",
                request.host,
                request.path,
                same_host.iter().cloned().collect::<Vec<_>>().join(", ")
            )
        });
    }
    unsure.sort();
    unsure.dedup();
    out.notes.extend(unsure);
    out
}

/// What a route is, for deciding which protocol it takes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Family {
    /// Ingress, OpenShift Route, HTTPRoute.
    Http,
    Grpc,
    Tls,
    Tcp,
    Udp,
}

fn family_of(node: &Node) -> Option<Family> {
    Some(match node.api_kind.as_str() {
        "Ingress" | "Route" | "HTTPRoute" => Family::Http,
        "GRPCRoute" => Family::Grpc,
        "TLSRoute" => Family::Tls,
        "TCPRoute" => Family::Tcp,
        "UDPRoute" => Family::Udp,
        _ => return None,
    })
}

fn family_word(family: Family) -> &'static str {
    match family {
        Family::Http => "HTTP",
        Family::Grpc => "gRPC",
        Family::Tls => "TLS",
        Family::Tcp => "TCP",
        Family::Udp => "UDP",
    }
}

/// Whether a route of this kind takes the request's protocol, and the way in (a Listener of the
/// right protocol and port, or port 80 and 443 for an Ingress or Route) fits. `Err` says why not.
fn way_ok(
    graph: &Graph,
    route: &Node,
    way_in: Option<&str>,
    request: &Request,
) -> Result<(), String> {
    let Some(family) = family_of(route) else {
        return Ok(());
    };
    let takes = match request.protocol {
        Protocol::Auto => {
            matches!(family, Family::Http | Family::Grpc)
                || (family == Family::Tls && request.secure == Some(true))
        }
        Protocol::Http => {
            family == Family::Http || (family == Family::Tls && request.secure == Some(true))
        }
        Protocol::Grpc => family == Family::Grpc,
        Protocol::Tcp => family == Family::Tcp,
        Protocol::Udp => family == Family::Udp,
        Protocol::Tls => family == Family::Tls,
    };
    if !takes {
        return Err(format!(
            "{} {} takes {} traffic",
            route.api_kind_or_label(),
            route.name,
            family_word(family)
        ));
    }
    match way_in.and_then(|id| graph.node(id)) {
        Some(listener) if listener.kind == Kind::Listener => {
            let fact = |key: &str| {
                listener
                    .facts
                    .iter()
                    .find(|(k, _)| k == key)
                    .map(|(_, v)| v.as_str())
                    .unwrap_or("")
            };
            let protocol = fact("Protocol").to_ascii_uppercase();
            let fits = match family {
                Family::Tcp => matches!(protocol.as_str(), "TCP" | "TLS" | ""),
                Family::Udp => matches!(protocol.as_str(), "UDP" | ""),
                Family::Tls => matches!(protocol.as_str(), "TLS" | ""),
                Family::Http | Family::Grpc => match request.secure {
                    Some(true) => matches!(protocol.as_str(), "HTTPS" | ""),
                    Some(false) => matches!(protocol.as_str(), "HTTP" | ""),
                    None => matches!(protocol.as_str(), "HTTP" | "HTTPS" | ""),
                },
            };
            if !fits {
                return Err(format!("listener {} takes {protocol} only", listener.name));
            }
            if let (Some(wanted), Ok(port)) = (request.port, fact("Port").parse::<u16>())
                && wanted != port
            {
                return Err(format!("listener {} is on port {port}", listener.name));
            }
            Ok(())
        }
        _ => match request.port {
            None => Ok(()),
            Some(80) if request.secure != Some(true) => Ok(()),
            Some(443) if request.secure != Some(false) => Ok(()),
            Some(port) => Err(format!(
                "{} {} is served on ports 80 and 443, not {port}",
                route.api_kind_or_label(),
                route.name
            )),
        },
    }
}

/// How well a host rule fits the request's host: 3 exact, 2 wildcard, 1 any host.
/// `single_label`: an Ingress wildcard stands for exactly one label (`*.example.com` is not
/// `a.b.example.com`); a Gateway API one for one or more.
fn host_rank_of(pattern: &str, host: &str, single_label: bool) -> Option<u8> {
    host_rank(pattern, host, single_label)
}

fn host_rank(pattern: &str, host: &str, single_label: bool) -> Option<u8> {
    let pattern = pattern.to_ascii_lowercase();
    if pattern.is_empty() || pattern == "any host" || pattern == "*" {
        return Some(1);
    }
    if pattern == host {
        return Some(3);
    }
    let suffix = pattern.strip_prefix('*')?;
    let label = host.strip_suffix(suffix).filter(|l| !l.is_empty())?;
    (!single_label || !label.contains('.')).then_some(2)
}

/// How well a path rule fits the request's path: `(kind, length)`, exact above prefix above any.
fn path_rank(rule: &PathRule, path: &str) -> Option<(u8, usize)> {
    match rule.kind {
        PathKind::Exact => (rule.value == path).then_some((3, rule.value.len())),
        PathKind::Prefix => {
            let prefix = rule.value.trim_end_matches('/');
            (prefix.is_empty() || path == prefix || path.starts_with(&format!("{prefix}/")))
                .then_some((2, prefix.len()))
        }
        PathKind::Any => Some((1, 0)),
        // `/pkg.Orders/Create`: the last of exactly two segments. Below any rule that names a
        // service (a prefix `/pkg.Orders` is longer than 1), above a catch-all.
        PathKind::Method => {
            let mut parts = path.trim_start_matches('/').split('/');
            let (_, method, rest) = (parts.next(), parts.next(), parts.next());
            (rest.is_none() && method == Some(rule.value.as_str())).then_some((2, 1))
        }
        PathKind::Regex => None,
    }
}

fn describe(rule: &PathRule) -> String {
    match rule.kind {
        PathKind::Exact => format!("= {}", rule.value),
        PathKind::Prefix => rule.value.clone(),
        PathKind::Method => format!("method {}", rule.value),
        PathKind::Regex => format!("~ {}", rule.value),
        PathKind::Any => "any path".into(),
    }
}

/// The path through the graph for one candidate, and what is wrong on it.
fn follow(graph: &Graph, c: &Candidate) -> TraceMatch {
    let mut nodes: BTreeSet<NodeId> = BTreeSet::new();
    // Upstream of the way in (a Listener: its Gateway and the Gateway's address).
    if let Some(way_in) = &c.way_in {
        let mut queue = VecDeque::from([way_in.clone()]);
        while let Some(id) = queue.pop_front() {
            if graph.node(&id).is_none() || !nodes.insert(id.clone()) {
                continue;
            }
            queue.extend(
                graph
                    .edges
                    .iter()
                    .filter(|e| e.to == id && e.kind != EdgeKind::Guards && !is_tls(e.kind))
                    // A Gateway's other Listeners aren't part of this request's way.
                    .map(|e| e.from.clone()),
            );
        }
    }
    nodes.insert(c.route.clone());
    // Downstream of the target: the Service, its workloads, the Pods.
    let mut queue = VecDeque::from([c.target.clone()]);
    while let Some(id) = queue.pop_front() {
        if graph.node(&id).is_none() || !nodes.insert(id.clone()) {
            continue;
        }
        queue.extend(
            graph
                .edges
                .iter()
                .filter(|e| e.from == id && e.kind != EdgeKind::Guards && !is_tls(e.kind))
                .map(|e| e.to.clone()),
        );
    }
    let edges: Vec<(NodeId, NodeId)> = graph
        .edges
        .iter()
        .filter(|e| e.kind != EdgeKind::Guards && !is_tls(e.kind))
        .filter(|e| nodes.contains(&e.from) && nodes.contains(&e.to))
        // Of a route's rules only the one that matched.
        .filter(|e| e.from != c.route || e.to == c.target)
        .map(|e| (e.from.clone(), e.to.clone()))
        .collect();

    let mut problems: Vec<(Health, String)> = Vec::new();
    let mut blocked_at: Vec<NodeId> = Vec::new();
    // The nodes this request's traffic comes from: the Ingress or Route, or the Gateway.
    let mut senders: Vec<&str> = vec![c.route.as_str()];
    senders.extend(
        nodes
            .iter()
            .filter(|id| graph.node(id).is_some_and(|n| n.kind == Kind::Gateway))
            .map(String::as_str),
    );
    for id in &nodes {
        let Some(node) = graph.node(id) else { continue };
        for issue in &node.issues {
            // A policy problem is about one source; only this request's own is reported.
            if issue.message.starts_with(POLICY_BLOCKS) {
                continue;
            }
            if matches!(issue.health, Health::Broken | Health::Warn) {
                problems.push((
                    issue.health,
                    format!("{} {}: {}", node.kind.label(), node.name, issue.message),
                ));
            }
        }
        for source in node.policy.iter().flat_map(|p| p.sources.iter()) {
            if source.verdict == PolicyVerdict::Blocks
                && source.nodes.iter().any(|n| senders.contains(&n.as_str()))
            {
                blocked_at.push(node.id.clone());
                problems.push((
                    Health::Broken,
                    format!("{POLICY_BLOCKS} {} to the Pods {}", source.name, node.name),
                ));
            }
        }
    }
    for (from, to) in &edges {
        for edge in graph
            .edges
            .iter()
            .filter(|e| &e.from == from && &e.to == to)
        {
            if let Some(problem) = &edge.problem {
                problems.push((Health::Broken, problem.clone()));
            }
        }
    }
    problems.sort_by(|a, b| {
        b.0.severity()
            .cmp(&a.0.severity())
            .then_with(|| a.1.cmp(&b.1))
    });
    problems.dedup();
    let senders_owned: Vec<NodeId> = senders.iter().map(|s| s.to_string()).collect();
    TraceMatch {
        route: c.route.clone(),
        target: c.target.clone(),
        rule: describe(&c.rule),
        nodes: nodes.into_iter().collect(),
        edges,
        serves: false,
        note: String::new(),
        problems,
        blocked: !blocked_at.is_empty(),
        blocked_at,
        senders: senders_owned,
    }
}

/// The answer as text, for the agent tool and the logs.
pub fn to_text(trace: &Trace, graph: &Graph) -> String {
    use std::fmt::Write as _;
    let label = |id: &str| {
        graph
            .node(id)
            .map(|n| match &n.namespace {
                Some(ns) => format!("{} {ns}/{}", n.api_kind_or_label(), n.name),
                None => format!("{} {}", n.api_kind_or_label(), n.name),
            })
            .unwrap_or_else(|| id.to_string())
    };
    let mut out = String::new();
    if let Some(r) = &trace.request {
        let _ = writeln!(out, "Request: {}", r.describe());
    }
    let serving: Vec<&TraceMatch> = trace.serving().collect();
    if serving.is_empty() {
        let _ = writeln!(out, "Nothing serves this request.");
    }
    for m in &serving {
        let _ = writeln!(
            out,
            "Served by {} (rule {}) -> {}",
            label(&m.route),
            m.rule,
            label(&m.target)
        );
        let path: Vec<String> = m.nodes.iter().map(|n| label(n)).collect();
        let _ = writeln!(out, "  Path: {}", path.join(", "));
        if m.blocked {
            let _ = writeln!(out, "  BLOCKED by a network policy.");
        }
        for (health, problem) in &m.problems {
            let mark = if *health == Health::Broken { "!" } else { "~" };
            let _ = writeln!(out, "  {mark} {problem}");
        }
    }
    for m in trace.matches.iter().filter(|m| !m.serves) {
        let _ = writeln!(
            out,
            "Also matches: {} (rule {}) -> {}: {}",
            label(&m.route),
            m.rule,
            label(&m.target),
            m.note
        );
    }
    for note in &trace.notes {
        let _ = writeln!(out, "{note}");
    }
    out
}

fn is_tls(kind: EdgeKind) -> bool {
    matches!(
        kind,
        EdgeKind::TerminatesTls | EdgeKind::ManagedBy | EdgeKind::IssuedBy | EdgeKind::Blocks
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bad_port_is_an_error_not_no_port() {
        for bad in [
            "host:80a",
            "host:99999",
            "tcp://db.example.com:543200",
            "host:0",
            "[::1]:x",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        assert_eq!(parse("[::1]").unwrap().port, None);
        assert_eq!(parse("host:8080").unwrap().port, Some(8080));
    }

    #[test]
    fn urls_are_taken_apart() {
        let r = parse("https://User:pw@Shop.Example.com:8443/api/v1?x=1#top").unwrap();
        assert_eq!(
            (r.scheme.as_str(), r.host.as_str(), r.path.as_str()),
            ("https", "shop.example.com", "/api/v1")
        );
        let r = parse("shop.example.com").unwrap();
        assert_eq!((r.scheme.as_str(), r.path.as_str()), ("", "/"));
        assert_eq!(parse("shop.example.com/x?y").unwrap().path, "/x");
        assert!(parse("").is_err());
        assert!(parse("https:///path").is_err());
    }

    #[test]
    fn a_scheme_is_only_read_before_the_path_and_a_bracketed_host_is_strict() {
        let r = parse("shop.example.com/api?next=https://other.example.com").unwrap();
        assert_eq!(
            (r.host.as_str(), r.path.as_str()),
            ("shop.example.com", "/api")
        );
        assert!(parse("tcp://[::1]junk:9000").is_err());
        assert_eq!(parse("tcp://[::1]:9000").unwrap().port, Some(9000));
        assert_eq!(parse("tcp://[::1]").unwrap().host, "[::1]");
    }

    #[test]
    fn hosts_rank_exact_over_wildcard_over_any() {
        assert_eq!(host_rank("a.example.com", "a.example.com", false), Some(3));
        assert_eq!(host_rank("*.example.com", "a.example.com", false), Some(2));
        assert_eq!(host_rank("*.example.com", "example.com", false), None);
        assert_eq!(
            host_rank("*.example.com", "a.b.example.com", false),
            Some(2)
        );
        assert_eq!(host_rank("*.example.com", "a.b.example.com", true), None);
        assert_eq!(host_rank("", "x.org", false), Some(1));
        assert_eq!(host_rank("a.example.com", "b.example.com", false), None);
    }

    #[test]
    fn prefixes_take_whole_path_elements() {
        let prefix = |v: &str| PathRule::new(PathKind::Prefix, v);
        assert!(path_rank(&prefix("/api"), "/api").is_some());
        assert!(path_rank(&prefix("/api"), "/api/v1").is_some());
        assert!(path_rank(&prefix("/api"), "/apix").is_none());
        assert!(path_rank(&prefix("/"), "/anything").is_some());
        assert!(path_rank(&PathRule::new(PathKind::Exact, "/a"), "/a/b").is_none());
        assert!(path_rank(&PathRule::new(PathKind::Regex, "/a.*"), "/a").is_none());
    }

    #[test]
    fn a_grpc_method_matches_for_any_service() {
        let method = PathRule::new(PathKind::Method, "Create");
        assert!(path_rank(&method, "/pkg.Orders/Create").is_some());
        assert!(path_rank(&method, "/pkg.Users/Create").is_some());
        assert!(path_rank(&method, "/pkg.Orders/Delete").is_none());
        assert!(path_rank(&method, "/Create").is_none());
        assert!(path_rank(&method, "/a/b/Create").is_none());
        // A rule that names the service is more specific; a catch-all is less.
        let service = PathRule::new(PathKind::Prefix, "/pkg.Orders");
        assert!(
            path_rank(&service, "/pkg.Orders/Create") > path_rank(&method, "/pkg.Orders/Create")
        );
        let all = PathRule::new(PathKind::Prefix, "/");
        assert!(path_rank(&method, "/pkg.Orders/Create") > path_rank(&all, "/pkg.Orders/Create"));
    }
}
