//! Envoy-based controllers: Envoy Gateway, Contour, Cilium and Istio gateways export Envoy's
//! per-cluster metrics (`envoy_cluster_upstream_rq*`). What the cluster name says decides what
//! the numbers belong to:
//!
//! - Envoy Gateway: `httproute/<namespace>/<name>/rule/<n>` → the route (per rule, summed);
//! - Istio: `outbound|<port>||<service>.<namespace>.svc.cluster.local` → the Service;
//! - Contour: `<namespace>/<service>/<port>` (a hash may follow) → the Service.
//!
//! Metric names from Envoy's statistics reference (`upstream_rq_xx`, `upstream_rq_time`,
//! `upstream_cx_tx_bytes_total`); the cluster-name forms from the controllers' docs. Not yet
//! checked against live controllers.

use std::collections::BTreeMap;

use super::{
    Accumulator, Query, Results, RouteStats, Scope, StatsAdapter, class_of, finite, label,
};
use crate::model::{Graph, NodeId};

pub struct Envoy;

const CLUSTER: &str = "envoy_cluster_name";

impl StatsAdapter for Envoy {
    fn name(&self) -> &'static str {
        "envoy"
    }

    fn detect(&self, controller: &str) -> bool {
        ["envoyproxy.io", "projectcontour.io", "cilium", "istio.io"]
            .iter()
            .any(|c| controller.contains(c))
    }

    fn queries(&self, w: &str) -> Vec<Query> {
        let quantile = |q: &str| {
            format!(
                "histogram_quantile({q}, sum by ({CLUSTER}, le) (rate(envoy_cluster_upstream_rq_time_bucket[{w}]))) / 1000"
            )
        };
        vec![
            Query::new(
                "requests",
                format!(
                    "sum by ({CLUSTER}, envoy_response_code_class) (rate(envoy_cluster_upstream_rq_xx[{w}]))"
                ),
            ),
            Query::new("p50", quantile("0.5")),
            Query::new("p95", quantile("0.95")),
            Query::new("p99", quantile("0.99")),
            Query::new(
                "bytes_in",
                format!("sum by ({CLUSTER}) (rate(envoy_cluster_upstream_cx_tx_bytes_total[{w}]))"),
            ),
            Query::new(
                "bytes_out",
                format!("sum by ({CLUSTER}) (rate(envoy_cluster_upstream_cx_rx_bytes_total[{w}]))"),
            ),
        ]
    }

    fn map(&self, graph: &Graph, results: &Results) -> BTreeMap<NodeId, RouteStats> {
        let mut acc: BTreeMap<NodeId, (Accumulator, Scope)> = BTreeMap::new();
        for s in results.get("requests").into_iter().flatten() {
            let Some((id, scope)) = node_of(label(s, CLUSTER)) else {
                continue;
            };
            if !graph.nodes.contains_key(&id) {
                continue;
            }
            let entry = acc.entry(id).or_insert((Accumulator::default(), scope));
            entry
                .0
                .request(class_of(label(s, "envoy_response_code_class")), s.value);
        }
        // Quantiles, and bytes, of the clusters that map to one node each.
        let mut out = BTreeMap::new();
        for (id, (a, scope)) in acc {
            let mut stats = a.finish();
            stats.scope = scope;
            let only = |name: &str| -> Option<f64> {
                let mut found = results
                    .get(name)?
                    .iter()
                    .filter(|s| node_of(label(s, CLUSTER)).is_some_and(|(n, _)| n == id));
                let first = found.next()?;
                // Several clusters (rules) of one route: percentiles can't be merged.
                found
                    .next()
                    .is_none()
                    .then(|| finite(first.value))
                    .flatten()
            };
            let summed = |name: &str| -> Option<f64> {
                let values: Vec<f64> = results
                    .get(name)?
                    .iter()
                    .filter(|s| node_of(label(s, CLUSTER)).is_some_and(|(n, _)| n == id))
                    .filter_map(|s| finite(s.value))
                    .collect();
                (!values.is_empty()).then(|| values.iter().sum())
            };
            stats.p50 = only("p50");
            stats.p95 = only("p95");
            stats.p99 = only("p99");
            stats.bytes_in = summed("bytes_in");
            stats.bytes_out = summed("bytes_out");
            out.insert(id, stats);
        }
        out
    }
}

/// The node an Envoy cluster name belongs to, and what the numbers are about.
fn node_of(cluster: &str) -> Option<(NodeId, Scope)> {
    // Envoy Gateway: `httproute/shop/web/rule/0` (also grpcroute, tlsroute, …).
    let parts: Vec<&str> = cluster.split('/').collect();
    if parts.len() >= 3 {
        let kind = match parts[0] {
            "httproute" => Some("HTTPRoute"),
            "grpcroute" => Some("GRPCRoute"),
            "tlsroute" => Some("TLSRoute"),
            "tcproute" => Some("TCPRoute"),
            "udproute" => Some("UDPRoute"),
            _ => None,
        };
        if let Some(kind) = kind {
            return Some((
                format!("route/{kind}/{}/{}", parts[1], parts[2]),
                Scope::Route,
            ));
        }
    }
    // Istio: `outbound|80||web.shop.svc.cluster.local`.
    if let Some(host) = cluster
        .strip_prefix("outbound|")
        .and_then(|r| r.rsplit('|').next())
    {
        let mut names = host.split('.');
        let (service, namespace) = (names.next()?, names.next()?);
        return Some((format!("svc/{namespace}/{service}"), Scope::Service));
    }
    // Contour: `shop/web/80` or `shop/web/80/<hash>`.
    if parts.len() >= 3 && parts[2].chars().all(|c| c.is_ascii_digit()) && !parts[2].is_empty() {
        return Some((format!("svc/{}/{}", parts[0], parts[1]), Scope::Service));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::super::testing::sample;
    use super::*;
    use crate::model::{Kind, Node};

    #[test]
    fn cluster_names_map_to_nodes() {
        assert_eq!(
            node_of("httproute/shop/web/rule/0"),
            Some(("route/HTTPRoute/shop/web".into(), Scope::Route))
        );
        assert_eq!(
            node_of("grpcroute/shop/api/rule/2"),
            Some(("route/GRPCRoute/shop/api".into(), Scope::Route))
        );
        assert_eq!(
            node_of("outbound|80||web.shop.svc.cluster.local"),
            Some(("svc/shop/web".into(), Scope::Service))
        );
        assert_eq!(
            node_of("shop/web/80"),
            Some(("svc/shop/web".into(), Scope::Service))
        );
        assert_eq!(node_of("prometheus_stats"), None);
        assert_eq!(node_of("service_envoy_admin"), None);
    }

    #[test]
    fn rules_of_one_route_add_up_but_percentiles_dont() {
        let mut g = Graph::default();
        g.nodes.insert(
            "route/HTTPRoute/shop/web".into(),
            Node::new(
                "route/HTTPRoute/shop/web",
                Kind::Route,
                "HTTPRoute",
                Some("shop"),
                "web",
            ),
        );
        let mut results = Results::new();
        results.insert(
            "requests",
            vec![
                sample(
                    &[
                        (CLUSTER, "httproute/shop/web/rule/0"),
                        ("envoy_response_code_class", "2"),
                    ],
                    40.0,
                ),
                sample(
                    &[
                        (CLUSTER, "httproute/shop/web/rule/1"),
                        ("envoy_response_code_class", "2"),
                    ],
                    50.0,
                ),
                sample(
                    &[
                        (CLUSTER, "httproute/shop/web/rule/1"),
                        ("envoy_response_code_class", "5"),
                    ],
                    10.0,
                ),
            ],
        );
        results.insert(
            "p95",
            vec![
                sample(&[(CLUSTER, "httproute/shop/web/rule/0")], 0.1),
                sample(&[(CLUSTER, "httproute/shop/web/rule/1")], 0.3),
            ],
        );
        results.insert(
            "bytes_in",
            vec![
                sample(&[(CLUSTER, "httproute/shop/web/rule/0")], 100.0),
                sample(&[(CLUSTER, "httproute/shop/web/rule/1")], 50.0),
            ],
        );
        let stats = Envoy.map(&g, &results);
        let s = &stats["route/HTTPRoute/shop/web"];
        assert_eq!(s.rps, 100.0);
        assert!((s.error_rate - 0.1).abs() < 1e-9);
        assert_eq!(s.p95, None);
        assert_eq!(s.bytes_in, Some(150.0));
    }

    #[test]
    fn detects_envoy_based_controllers() {
        assert!(Envoy.detect("gateway.envoyproxy.io/gatewayclass-controller"));
        assert!(Envoy.detect("projectcontour.io/gateway-controller"));
        assert!(Envoy.detect("io.cilium/gateway-controller"));
        assert!(!Envoy.detect("k8s.io/ingress-nginx"));
    }
}
