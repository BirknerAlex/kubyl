//! ingress-nginx: `nginx_ingress_controller_*`, labelled with the Ingress, its namespace and
//! the Service. Numbers are per Ingress (and, summed over the Ingresses that use it, per
//! Service).
//!
//! Metric names from the ingress-nginx monitoring docs (`requests`, `request_duration_seconds`,
//! `request_size`, `response_size`); not yet checked against a live controller.

use std::collections::BTreeMap;

use kubyl_metrics_core::prometheus::Sample;

use super::{
    Accumulator, Query, Results, RouteStats, Scope, StatsAdapter, class_of, finite, label, own,
};
use crate::model::{Graph, NodeId};

pub struct IngressNginx;

const REQUESTS: &str = "nginx_ingress_controller_requests";
const DURATION: &str = "nginx_ingress_controller_request_duration_seconds_bucket";
const REQUEST_SIZE: &str = "nginx_ingress_controller_request_size_sum";
const RESPONSE_SIZE: &str = "nginx_ingress_controller_response_size_sum";

impl StatsAdapter for IngressNginx {
    fn name(&self) -> &'static str {
        "ingress-nginx"
    }

    fn detect(&self, controller: &str) -> bool {
        // `k8s.io/ingress-nginx`; the F5 controller is `nginx.org/ingress-controller`.
        controller.contains("ingress-nginx")
    }

    fn queries(&self, w: &str) -> Vec<Query> {
        let quantile = |q: &str| {
            format!(
                "histogram_quantile({q}, sum by (exported_namespace, namespace, ingress, le) (rate({DURATION}[{w}])))"
            )
        };
        vec![
            Query::new(
                "requests",
                format!(
                    "sum by (exported_namespace, namespace, ingress, exported_service, service, status) (rate({REQUESTS}[{w}]))"
                ),
            ),
            Query::new("p50", quantile("0.5")),
            Query::new("p95", quantile("0.95")),
            Query::new("p99", quantile("0.99")),
            Query::new(
                "bytes_in",
                format!(
                    "sum by (exported_namespace, namespace, ingress) (rate({REQUEST_SIZE}[{w}]))"
                ),
            ),
            Query::new(
                "bytes_out",
                format!(
                    "sum by (exported_namespace, namespace, ingress) (rate({RESPONSE_SIZE}[{w}]))"
                ),
            ),
        ]
    }

    fn map(&self, graph: &Graph, results: &Results) -> BTreeMap<NodeId, RouteStats> {
        let mut ingresses: BTreeMap<NodeId, Accumulator> = BTreeMap::new();
        let mut services: BTreeMap<NodeId, Accumulator> = BTreeMap::new();
        for s in results.get("requests").into_iter().flatten() {
            let (ns, ingress, service) =
                (own(s, "namespace"), label(s, "ingress"), own(s, "service"));
            let class = class_of(label(s, "status"));
            let ing_id = format!("ing/{ns}/{ingress}");
            if graph.nodes.contains_key(&ing_id) {
                ingresses.entry(ing_id).or_default().request(class, s.value);
            }
            let svc_id = format!("svc/{ns}/{service}");
            if graph.nodes.contains_key(&svc_id) {
                services.entry(svc_id).or_default().request(class, s.value);
            }
        }
        let mut out = BTreeMap::new();
        for (id, acc) in ingresses {
            let mut stats = acc.finish();
            let (ns, name) = split(&id);
            let pick = |name: &str| by_ingress(results.get(name), ns, name_of(&id, name));
            let _ = name;
            stats.p50 = pick("p50");
            stats.p95 = pick("p95");
            stats.p99 = pick("p99");
            stats.bytes_in = pick("bytes_in");
            stats.bytes_out = pick("bytes_out");
            stats.scope = Scope::Route;
            out.insert(id, stats);
        }
        for (id, acc) in services {
            let mut stats = acc.finish();
            // Service numbers are summed over the Ingresses; quantiles don't add up.
            stats.scope = Scope::Service;
            out.insert(id, stats);
        }
        out
    }
}

/// `ing/shop/web` → `("shop", "web")`.
fn split(id: &str) -> (&str, &str) {
    let mut parts = id.splitn(3, '/').skip(1);
    (
        parts.next().unwrap_or_default(),
        parts.next().unwrap_or_default(),
    )
}

fn name_of<'a>(id: &'a str, _: &str) -> &'a str {
    split(id).1
}

fn by_ingress(samples: Option<&Vec<Sample>>, namespace: &str, ingress: &str) -> Option<f64> {
    samples?
        .iter()
        .find(|s| own(s, "namespace") == namespace && label(s, "ingress") == ingress)
        .and_then(|s| finite(s.value))
}

#[cfg(test)]
mod tests {
    use super::super::testing::sample;
    use super::*;
    use crate::model::{Kind, Node};

    fn graph() -> Graph {
        let mut g = Graph::default();
        for (id, kind, api, name) in [
            ("ing/shop/web", Kind::Ingress, "Ingress", "web"),
            ("svc/shop/web", Kind::Service, "Service", "web"),
        ] {
            g.nodes
                .insert(id.into(), Node::new(id, kind, api, Some("shop"), name));
        }
        g
    }

    #[test]
    fn numbers_per_ingress_and_service() {
        let mut results = Results::new();
        results.insert(
            "requests",
            vec![
                sample(
                    &[
                        ("namespace", "shop"),
                        ("ingress", "web"),
                        ("service", "web"),
                        ("status", "200"),
                    ],
                    90.0,
                ),
                sample(
                    &[
                        ("namespace", "shop"),
                        ("ingress", "web"),
                        ("service", "web"),
                        ("status", "503"),
                    ],
                    10.0,
                ),
                // An Ingress that isn't in the graph.
                sample(
                    &[
                        ("namespace", "x"),
                        ("ingress", "other"),
                        ("service", "o"),
                        ("status", "200"),
                    ],
                    5.0,
                ),
            ],
        );
        results.insert(
            "p95",
            vec![sample(&[("namespace", "shop"), ("ingress", "web")], 0.25)],
        );
        let stats = IngressNginx.map(&graph(), &results);
        let ing = &stats["ing/shop/web"];
        assert_eq!(ing.rps, 100.0);
        assert!((ing.error_rate - 0.1).abs() < 1e-9);
        assert_eq!(ing.classes[1], 90.0);
        assert_eq!(ing.p95, Some(0.25));
        assert_eq!(ing.scope, Scope::Route);
        assert_eq!(stats["svc/shop/web"].scope, Scope::Service);
        assert_eq!(stats.len(), 2);
    }

    #[test]
    fn detects_only_its_controller() {
        assert!(IngressNginx.detect("k8s.io/ingress-nginx"));
        assert!(!IngressNginx.detect("traefik.io/ingress-controller"));
        assert!(!IngressNginx.detect("nginx.org/ingress-controller"));
    }

    #[test]
    fn queries_use_the_window() {
        let q = IngressNginx.queries("1h");
        assert!(q.iter().all(|q| q.promql.contains("[1h]")));
        assert!(q[0].promql.contains("nginx_ingress_controller_requests"));
    }
}

#[cfg(test)]
mod scrape_tests {
    use super::super::testing::sample;
    use super::*;
    use crate::model::{Kind, Node};

    #[test]
    fn labels_renamed_by_a_service_monitor_are_read_back() {
        let mut g = Graph::default();
        g.nodes.insert(
            "ing/shop/web".into(),
            Node::new(
                "ing/shop/web",
                Kind::Ingress,
                "Ingress",
                Some("shop"),
                "web",
            ),
        );
        let mut results = Results::new();
        // Prometheus put its own scrape target in `namespace` and `service` and kept the
        // controller's values as `exported_*`.
        results.insert(
            "requests",
            vec![sample(
                &[
                    ("namespace", "ingress-nginx"),
                    ("service", "ingress-nginx-controller-metrics"),
                    ("exported_namespace", "shop"),
                    ("exported_service", "web"),
                    ("ingress", "web"),
                    ("status", "200"),
                ],
                4.0,
            )],
        );
        let stats = IngressNginx.map(&g, &results);
        assert_eq!(stats["ing/shop/web"].rps, 4.0);
    }
}
