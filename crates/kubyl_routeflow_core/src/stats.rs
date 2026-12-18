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
pub fn adapters() -> [&'static dyn StatsAdapter; 3] {
    [&nginx::IngressNginx, &envoy::Envoy, &traefik::Traefik]
}

/// The adapters the graph's controllers need.
pub fn adapters_for(graph: &Graph) -> Vec<&'static dyn StatsAdapter> {
    let controllers: Vec<&str> = graph
        .nodes
        .values()
        .filter(|n| matches!(n.kind, Kind::Ingress | Kind::Gateway))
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
            // Two adapters naming one node (two controllers on one Service): keep the first.
            out.stats.entry(id).or_insert(stats);
        }
    }
    out
}

/// Puts the numbers on the nodes, and a traffic figure on the edges that lead to them.
pub fn apply(graph: &mut Graph, collected: &Collected) {
    for (id, stats) in &collected.stats {
        if let Some(node) = graph.node_mut(id) {
            node.stats = Some(stats.clone());
        }
    }
    for edge in &mut graph.edges {
        if edge.kind == crate::model::EdgeKind::Routes {
            edge.rps = collected.stats.get(&edge.to).map(|s| s.rps);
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
