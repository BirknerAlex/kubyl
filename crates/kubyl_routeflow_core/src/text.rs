//! The graph as text, for the agent tool and for tests.

use std::fmt::Write as _;

use crate::model::{Edge, Graph, Health, Kind};

fn mark(health: Health) -> &'static str {
    match health {
        Health::Ok => "ok",
        Health::Warn => "warning",
        Health::Broken => "BROKEN",
        Health::Unknown => "unknown",
        Health::Unreadable => "unreadable",
    }
}

/// One line per node, then one per edge, then the problems. Certificates appear as derived
/// fields only.
pub fn to_text(graph: &Graph) -> String {
    let mut out = String::new();
    let mut nodes: Vec<_> = graph.nodes.values().collect();
    nodes.sort_by(|a, b| a.kind.cmp(&b.kind).then(a.id.cmp(&b.id)));
    for n in nodes {
        let _ = write!(out, "{} {}", type_of(n), qualified(n));
        if !n.info.is_empty() {
            let _ = write!(out, " [{}]", n.info);
        }
        let _ = writeln!(out, " {}", mark(n.health()));
        for (k, v) in &n.facts {
            let _ = writeln!(out, "    {k}: {v}");
        }
        if let Some(s) = &n.stats {
            let _ = write!(
                out,
                "    traffic: {:.2} req/s, {:.2}% 5xx",
                s.rps,
                s.error_rate * 100.0
            );
            for (name, v) in [("p50", s.p50), ("p95", s.p95), ("p99", s.p99)] {
                if let Some(v) = v {
                    let _ = write!(out, ", {name} {:.0} ms", v * 1000.0);
                }
            }
            if s.scope == crate::stats::Scope::Service {
                let _ = write!(out, " (service-wide)");
            }
            let _ = writeln!(out);
        }
        if n.kind == Kind::Pods {
            for p in &n.pods {
                let _ = writeln!(out, "    pod {} {} ({})", p.name, p.state, mark(p.health));
            }
        }
        for i in &n.issues {
            let _ = writeln!(out, "    ! {}", i.message);
        }
    }
    let _ = writeln!(out, "\nFlow:");
    for e in &graph.edges {
        let (Some(a), Some(b)) = (graph.node(&e.from), graph.node(&e.to)) else {
            continue;
        };
        let _ = write!(out, "  {} -> {}", qualified(a), qualified(b));
        if !e.label.is_empty() {
            let _ = write!(out, " ({})", e.label);
        }
        if let Some(w) = e.weight {
            let _ = write!(out, " weight {} = {}%", w.weight, w.share);
        }
        if let Some(p) = &e.problem {
            let _ = write!(out, " BROKEN: {p}");
        }
        let _ = writeln!(out);
    }
    let problems = graph.problems();
    let broken: Vec<&Edge> = graph.edges.iter().filter(|e| e.problem.is_some()).collect();
    if problems.is_empty() && broken.is_empty() {
        let _ = writeln!(out, "\nNo problems found.");
    } else {
        let _ = writeln!(out, "\nProblems:");
        for (n, i) in problems {
            let _ = writeln!(out, "  {} {}: {}", type_of(n), qualified(n), i.message);
        }
        for e in broken {
            let _ = writeln!(
                out,
                "  {} -> {}: {}",
                e.from,
                e.to,
                e.problem.as_deref().unwrap_or_default()
            );
        }
    }
    out
}

fn qualified(n: &crate::model::Node) -> String {
    match &n.namespace {
        Some(ns) => format!("{ns}/{}", n.name),
        None => n.name.clone(),
    }
}

/// The Kubernetes kind (`HTTPRoute`, `ClusterIssuer`), else what the node is (`Entry`).
fn type_of(n: &crate::model::Node) -> &str {
    if n.api_kind.is_empty() {
        n.kind.label()
    } else {
        &n.api_kind
    }
}
