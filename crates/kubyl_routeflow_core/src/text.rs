//! The graph as text, for the agent tool and for tests.

use std::fmt::Write as _;

use crate::model::{Graph, Health, Kind};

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
        let _ = write!(out, "{} {}", n.kind.label(), qualified(n));
        if !n.info.is_empty() {
            let _ = write!(out, " [{}]", n.info);
        }
        let _ = writeln!(out, " {}", mark(n.health()));
        for (k, v) in &n.facts {
            let _ = writeln!(out, "    {k}: {v}");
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
    if problems.is_empty() {
        let _ = writeln!(out, "\nNo problems found.");
    } else {
        let _ = writeln!(out, "\nProblems:");
        for (n, i) in problems {
            let _ = writeln!(out, "  {} {}: {}", n.kind.label(), qualified(n), i.message);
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
