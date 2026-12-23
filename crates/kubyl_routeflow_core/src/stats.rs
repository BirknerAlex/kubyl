//! Traffic numbers on nodes, read from the controller's metrics in Prometheus.
//!
//! Controllers don't agree on metric names or labels, so each one has an adapter
//! ([`StatsAdapter`]): the PromQL it needs, and how its series map onto graph nodes. A
//! controller without an adapter has no numbers (the graph works without them). A series that
//! can't be pinned to exactly one node is dropped, never split or guessed.
//!
//! **The metric and label names below come from the controllers' documentation as remembered,
//! not from a live check; each adapter says what was verified.**

mod envoy;
mod nginx;
mod openshift;
mod traefik;

use std::collections::{BTreeMap, HashMap};

use kubyl_metrics_core::prometheus::{PromClient, Sample};

use crate::model::{Graph, Kind, NodeId};
use crate::settings::StatsWindow;

/// What a controller's metrics say about one node.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RouteStats {
    /// Requests per second.
    pub rps: f64,
    /// Requests per second by status class: 1xx..5xx at index 0..4.
    pub classes: [f64; 5],
    /// Share of 5xx among all requests, 0 to 1.
    pub error_rate: f64,
    /// Seconds.
    pub p50: Option<f64>,
    pub p95: Option<f64>,
    pub p99: Option<f64>,
    /// Bytes per second.
    pub bytes_in: Option<f64>,
    pub bytes_out: Option<f64>,
    pub scope: Scope,
}

/// What a controller can attribute the numbers to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scope {
    /// The route (or Ingress) itself.
    #[default]
    Route,
    /// Only the backend Service: the numbers are the Service's, whichever route they came by.
    Service,
}

impl RouteStats {
    /// Another controller's numbers for the same node. Two controllers in front of one Service
    /// add up (what reaches the Service); quantiles of different controllers don't, so they go.
    /// A route is one controller's, so a second claim on it is ignored.
    fn add_service_wide(&mut self, other: &RouteStats) {
        if self.scope != Scope::Service || other.scope != Scope::Service {
            return;
        }
        self.rps += other.rps;
        for (a, b) in self.classes.iter_mut().zip(other.classes) {
            *a += b;
        }
        self.error_rate = if self.rps > 0.0 {
            (self.classes[4] / self.rps).clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.p50 = None;
        self.p95 = None;
        self.p99 = None;
        self.bytes_in = self.bytes_in.zip(other.bytes_in).map(|(a, b)| a + b);
        self.bytes_out = self.bytes_out.zip(other.bytes_out).map(|(a, b)| a + b);
    }

    /// The share of requests with a status class (`0` 1xx … `4` 5xx), 0 to 1.
    pub fn share(&self, class: usize) -> f64 {
        if self.rps > 0.0 {
            (self.classes[class] / self.rps).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }
}

/// One PromQL query of an adapter; `name` says what its series are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    pub name: &'static str,
    pub promql: String,
}

impl Query {
    pub fn new(name: &'static str, promql: String) -> Self {
        Self { name, promql }
    }
}

/// The results of an adapter's queries by name.
pub type Results = HashMap<&'static str, Vec<Sample>>;

/// A controller's metrics.
pub trait StatsAdapter: Sync {
    fn name(&self) -> &'static str;
    /// Whether it serves this `IngressClass.spec.controller` or
    /// `GatewayClass.spec.controllerName`.
    fn detect(&self, controller: &str) -> bool;
    /// The queries for a window (`5m`).
    fn queries(&self, window: &str) -> Vec<Query>;
    /// The numbers per node.
    fn map(&self, graph: &Graph, results: &Results) -> BTreeMap<NodeId, RouteStats>;
}

/// The adapters, in the order they were written.
pub fn adapters() -> [&'static dyn StatsAdapter; 4] {
    [
        &nginx::IngressNginx,
        &envoy::Envoy,
        &traefik::Traefik,
        &openshift::OpenshiftRouter,
    ]
}

/// The adapters the graph's controllers need.
pub fn adapters_for(graph: &Graph) -> Vec<&'static dyn StatsAdapter> {
    let controllers: Vec<&str> = graph
        .nodes
        .values()
        .filter(|n| matches!(n.kind, Kind::Ingress | Kind::Gateway | Kind::Route))
        .filter_map(|n| n.controller.as_deref())
        .collect();
    adapters()
        .into_iter()
        .filter(|a| controllers.iter().any(|c| a.detect(c)))
        .collect()
}

/// What collecting numbers gave.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Collected {
    pub stats: BTreeMap<NodeId, RouteStats>,
    /// The adapters that ran.
    pub adapters: Vec<&'static str>,
    /// Why some numbers are missing (a query failed, no series).
    pub notes: Vec<String>,
}

/// Asks Prometheus for the numbers of every controller in the graph.
pub async fn collect(client: &PromClient, graph: &Graph, window: StatsWindow) -> Collected {
    let mut out = Collected::default();
    for adapter in adapters_for(graph) {
        let mut results = Results::new();
        let mut failed = 0;
        let queries = adapter.queries(window.range());
        let total = queries.len();
        for query in queries {
            match client.query(&query.promql).await {
                Ok(samples) => {
                    results.insert(query.name, samples);
                }
                Err(e) => {
                    failed += 1;
                    out.notes
                        .push(format!("{}: {} failed: {e}", adapter.name(), query.name));
                }
            }
        }
        if failed == total {
            continue;
        }
        out.adapters.push(adapter.name());
        for (id, stats) in adapter.map(graph, &results) {
            match out.stats.get_mut(&id) {
                Some(existing) => existing.add_service_wide(&stats),
                None => {
                    out.stats.insert(id, stats);
                }
            }
        }
    }
    out
}

/// Puts the numbers on the nodes, and a traffic figure on the edges that lead to them.
pub fn apply(graph: &mut Graph, collected: &Collected) {
    // What this collection doesn't have is cleared: an old figure isn't shown as current.
    for node in graph.nodes.values_mut() {
        node.stats = collected.stats.get(&node.id).cloned();
    }
    // A node's rate is for the node as a whole. With several ways in it doesn't say how much
    // each carries, so the edges stay unmarked then.
    let mut ways_in: std::collections::HashMap<NodeId, usize> = std::collections::HashMap::new();
    for edge in &graph.edges {
        if edge.kind == crate::model::EdgeKind::Routes {
            *ways_in.entry(edge.to.clone()).or_default() += 1;
        }
    }
    for edge in &mut graph.edges {
        if edge.kind == crate::model::EdgeKind::Routes {
            edge.rps = if ways_in.get(&edge.to) == Some(&1) {
                collected.stats.get(&edge.to).map(|s| s.rps)
            } else {
                None
            };
        }
    }
}

// ---- helpers the adapters share ------------------------------------------------------------

/// The value of a label, or `""`.
pub(crate) fn label<'a>(sample: &'a Sample, name: &str) -> &'a str {
    sample
        .labels
        .get(name)
        .map(String::as_str)
        .unwrap_or_default()
}

/// A label of the controller's own series. When Prometheus scrapes through a ServiceMonitor, a
/// label the target also carries (`namespace`, `service`) is renamed `exported_<name>` and the
/// scrape target's value takes its place; the controller's own value is the exported one.
pub(crate) fn own<'a>(sample: &'a Sample, name: &str) -> &'a str {
    sample
        .labels
        .get(&format!("exported_{name}"))
        .map(String::as_str)
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| label(sample, name))
}

/// A status class from a code (`"503"` → 4) or a class (`"5"`, `"5xx"`).
pub(crate) fn class_of(code: &str) -> Option<usize> {
    let digit = code.chars().next()?.to_digit(10)?;
    (1..=5).contains(&digit).then(|| (digit - 1) as usize)
}

/// Builds the stats of one node from its series: requests by class, quantiles, bytes.
#[derive(Default)]
pub(crate) struct Accumulator {
    pub stats: RouteStats,
}

impl Accumulator {
    pub fn request(&mut self, class: Option<usize>, rate: f64) {
        if !rate.is_finite() {
            return;
        }
        self.stats.rps += rate;
        if let Some(c) = class {
            self.stats.classes[c] += rate;
        }
    }

    pub fn finish(mut self) -> RouteStats {
        self.stats.error_rate = if self.stats.rps > 0.0 {
            (self.stats.classes[4] / self.stats.rps).clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.stats
    }
}

/// Quantiles by node from `histogram_quantile` results: `(node, value)` per quantile query.
pub(crate) fn finite(value: f64) -> Option<f64> {
    value.is_finite().then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service(rps: f64, errors: f64) -> RouteStats {
        let mut classes = [0.0; 5];
        classes[1] = rps - errors;
        classes[4] = errors;
        RouteStats {
            rps,
            classes,
            error_rate: errors / rps,
            p95: Some(0.1),
            scope: Scope::Service,
            ..RouteStats::default()
        }
    }

    #[test]
    fn two_controllers_in_front_of_one_service_add_up() {
        let mut a = service(8.0, 0.0);
        a.add_service_wide(&service(2.0, 2.0));
        assert_eq!(a.rps, 10.0);
        assert!((a.error_rate - 0.2).abs() < 1e-9);
        assert_eq!(a.p95, None);
    }

    #[test]
    fn a_route_belongs_to_one_controller() {
        let mut route = RouteStats {
            rps: 5.0,
            scope: Scope::Route,
            ..RouteStats::default()
        };
        route.add_service_wide(&service(9.0, 0.0));
        assert_eq!(route.rps, 5.0);
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use std::collections::BTreeMap;

    use kubyl_metrics_core::prometheus::Sample;

    pub fn sample(labels: &[(&str, &str)], value: f64) -> Sample {
        Sample {
            labels: labels
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<BTreeMap<_, _>>(),
            value,
        }
    }
}
