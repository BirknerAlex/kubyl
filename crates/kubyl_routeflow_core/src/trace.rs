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
    EdgeKind, Graph, Health, Kind, NodeId, POLICY_BLOCKS, PathKind, PathRule, PolicyVerdict,
};

/// A request, taken apart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub scheme: String,
    pub host: String,
    pub path: String,
}

/// Reads `shop.example.com`, `https://shop.example.com:8443/api/v1?x=1` and the like.
pub fn parse(input: &str) -> Result<Request, String> {
    let input = input.trim();
    if input.is_empty() {
        return Err("Enter a host name or a URL.".into());
    }
    let (scheme, rest) = match input.split_once("://") {
        Some((scheme, rest)) => (scheme.to_ascii_lowercase(), rest),
        None => (String::new(), input),
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    // An IPv6 literal keeps its brackets; otherwise the port is cut off.
    let host = if authority.starts_with('[') {
        authority.to_string()
    } else {
        authority.split(':').next().unwrap_or("").to_string()
    }
    .to_ascii_lowercase();
    if host.is_empty() {
        return Err("The URL has no host name.".into());
    }
    let path = tail
        .split(['?', '#'])
        .next()
        .filter(|p| !p.is_empty())
        .unwrap_or("/")
        .to_string();
    Ok(Request { scheme, host, path })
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
}

pub fn trace(graph: &Graph, input: &str) -> Trace {
    let request = match parse(input) {
        Ok(r) => r,
        Err(e) => {
            return Trace {
                notes: vec![e],
                ..Trace::default()
            };
        }
    };
    let mut out = Trace {
        request: Some(request.clone()),
        ..Trace::default()
    };

    let mut candidates: Vec<Candidate> = Vec::new();
    // Rules whose host matches but whose path doesn't, for saying why nothing answers.
    let mut same_host: BTreeSet<String> = BTreeSet::new();
    let mut unsure: Vec<String> = Vec::new();
    for edge in &graph.edges {
        if edge.kind != EdgeKind::Routes || edge.paths.is_empty() {
            continue;
        }
        let Some(route) = graph.node(&edge.from) else {
            continue;
        };
        // How the request gets to this route: through a host name, or through Listeners.
        let mut ways: Vec<(String, Option<NodeId>, String)> = Vec::new();
        if !edge.hosts.is_empty() {
            let group = match route.kind {
                Kind::Ingress => {
                    format!("ingress:{}", route.controller.clone().unwrap_or_default())
                }
                _ => "openshift".to_string(),
            };
            for host in &edge.hosts {
                let entry = format!("entry/{}", if host.is_empty() { "any host" } else { host });
                ways.push((host.clone(), Some(entry), group.clone()));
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
                let gateway = graph
                    .edges
                    .iter()
                    .find(|e| e.to == listener.id && e.kind == EdgeKind::Contains)
                    .map(|e| e.from.clone())
                    .unwrap_or_default();
                for host in &into.hosts {
                    ways.push((
                        host.clone(),
                        Some(listener.id.clone()),
                        format!("gateway:{gateway}"),
                    ));
                }
                if into.hosts.is_empty() {
                    ways.push((
                        String::new(),
                        Some(listener.id.clone()),
                        format!("gateway:{gateway}"),
                    ));
                }
            }
        }
        for (pattern, way_in, group) in ways {
            let Some(host_rank) = host_rank(&pattern, &request.host) else {
                continue;
            };
            let mut best: Option<(u8, usize, &PathRule)> = None;
            for rule in &edge.paths {
                match path_rank(rule, &request.path) {
                    Some(rank) => {
                        if best.is_none_or(|b| (rank.0, rank.1) > (b.0, b.1)) {
                            best = Some((rank.0, rank.1, rule));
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
            if let Some((kind_rank, len, rule)) = best {
                candidates.push(Candidate {
                    route: route.id.clone(),
                    target: edge.to.clone(),
                    way_in,
                    group,
                    score: (host_rank, kind_rank, len),
                    rule: rule.clone(),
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
            m.serves = serves;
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
    matches.dedup_by(|a, b| a.route == b.route && a.target == b.target && a.rule == b.rule);
    out.matches = matches;

    if out.matches.is_empty() {
        let host_known = graph.nodes.values().any(|n| {
            n.kind == Kind::Entry && host_rank(&n.name, &request.host).is_some_and(|r| r > 1)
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

/// How well a host rule fits the request's host: 3 exact, 2 wildcard, 1 any host.
fn host_rank(pattern: &str, host: &str) -> Option<u8> {
    let pattern = pattern.to_ascii_lowercase();
    if pattern.is_empty() || pattern == "any host" || pattern == "*" {
        return Some(1);
    }
    if pattern == host {
        return Some(3);
    }
    let suffix = pattern.strip_prefix('*')?;
    (host.ends_with(suffix) && host.len() > suffix.len()).then_some(2)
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
        PathKind::Regex => None,
    }
}

fn describe(rule: &PathRule) -> String {
    match rule.kind {
        PathKind::Exact => format!("= {}", rule.value),
        PathKind::Prefix => rule.value.clone(),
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
        let _ = writeln!(out, "Request: {}{}", r.host, r.path);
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
    fn hosts_rank_exact_over_wildcard_over_any() {
        assert_eq!(host_rank("a.example.com", "a.example.com"), Some(3));
        assert_eq!(host_rank("*.example.com", "a.example.com"), Some(2));
        assert_eq!(host_rank("*.example.com", "example.com"), None);
        assert_eq!(host_rank("", "x.org"), Some(1));
        assert_eq!(host_rank("a.example.com", "b.example.com"), None);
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
}
