//! The OpenShift router (HAProxy): `haproxy_backend_*`, labelled with the Route and its
//! namespace. Numbers are per Route. A passthrough Route is TCP to HAProxy and has no HTTP
//! responses, so it has no numbers.
//!
//! Metric names from the router's metrics (`haproxy_backend_http_responses_total` by `code`,
//! `haproxy_backend_bytes_in_total`, `haproxy_backend_bytes_out_total`); **not checked against
//! a live router** (there is none in the dev cluster). The router has no latency histogram, so
//! there are no quantiles.

use std::collections::BTreeMap;

use super::{Accumulator, Query, Results, RouteStats, Scope, StatsAdapter, class_of, label, own};
use crate::build::OPENSHIFT_ROUTER;
use crate::model::{Graph, NodeId};

pub struct OpenshiftRouter;

const RESPONSES: &str = "haproxy_backend_http_responses_total";
const BYTES_IN: &str = "haproxy_backend_bytes_in_total";
const BYTES_OUT: &str = "haproxy_backend_bytes_out_total";

impl StatsAdapter for OpenshiftRouter {
    fn name(&self) -> &'static str {
        "openshift-router"
    }

    fn detect(&self, controller: &str) -> bool {
        controller == OPENSHIFT_ROUTER
    }

    fn queries(&self, w: &str) -> Vec<Query> {
        vec![
            Query::new(
                "requests",
                format!(
                    "sum by (exported_namespace, namespace, route, code) (rate({RESPONSES}{{route!=\"\"}}[{w}]))"
                ),
            ),
            Query::new(
                "bytes_in",
                format!(
                    "sum by (exported_namespace, namespace, route) (rate({BYTES_IN}{{route!=\"\"}}[{w}]))"
                ),
            ),
            Query::new(
                "bytes_out",
                format!(
                    "sum by (exported_namespace, namespace, route) (rate({BYTES_OUT}{{route!=\"\"}}[{w}]))"
                ),
            ),
        ]
    }

    fn map(&self, graph: &Graph, results: &Results) -> BTreeMap<NodeId, RouteStats> {
        let mut routes: BTreeMap<NodeId, Accumulator> = BTreeMap::new();
        for s in results.get("requests").into_iter().flatten() {
            let id = format!("osroute/{}/{}", own(s, "namespace"), label(s, "route"));
            if graph.nodes.contains_key(&id) {
                routes
                    .entry(id)
                    .or_default()
                    .request(class_of(label(s, "code")), s.value);
            }
        }
        let bytes = |name: &str, id: &str| {
            results.get(name)?.iter().find_map(|s| {
                let same = format!("osroute/{}/{}", own(s, "namespace"), label(s, "route")) == id;
                (same && s.value.is_finite()).then_some(s.value)
            })
        };
        routes
            .into_iter()
            .map(|(id, acc)| {
                let mut stats = acc.finish();
                stats.bytes_in = bytes("bytes_in", &id);
                stats.bytes_out = bytes("bytes_out", &id);
                stats.scope = Scope::Route;
                (id, stats)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::sample;
    use super::*;
    use crate::model::{Kind, Node};

    #[test]
    fn numbers_per_route_by_status_class() {
        let mut g = Graph::default();
        g.nodes.insert(
            "osroute/shop/web".into(),
            Node::new(
                "osroute/shop/web",
                Kind::Route,
                "Route",
                Some("shop"),
                "web",
            ),
        );
        let mut results = Results::new();
        results.insert(
            "requests",
            vec![
                sample(
                    &[("namespace", "shop"), ("route", "web"), ("code", "2xx")],
                    45.0,
                ),
                sample(
                    &[("namespace", "shop"), ("route", "web"), ("code", "5xx")],
                    5.0,
                ),
                // The router's own namespace label comes renamed when scraped via a monitor.
                sample(
                    &[
                        ("namespace", "openshift-ingress"),
                        ("exported_namespace", "shop"),
                        ("route", "web"),
                        ("code", "4xx"),
                    ],
                    10.0,
                ),
                sample(
                    &[("namespace", "x"), ("route", "other"), ("code", "2xx")],
                    9.0,
                ),
            ],
        );
        results.insert(
            "bytes_out",
            vec![sample(&[("namespace", "shop"), ("route", "web")], 2048.0)],
        );
        let stats = OpenshiftRouter.map(&g, &results);
        assert_eq!(stats.len(), 1);
        let web = &stats["osroute/shop/web"];
        assert_eq!(web.rps, 60.0);
        assert_eq!(web.classes[3], 10.0);
        assert!((web.error_rate - 5.0 / 60.0).abs() < 1e-9);
        assert_eq!(web.bytes_out, Some(2048.0));
        assert_eq!(web.bytes_in, None);
        assert_eq!(web.p95, None);
    }

    #[test]
    fn detects_only_the_openshift_router() {
        assert!(OpenshiftRouter.detect("openshift.io/ingress-to-route"));
        assert!(!OpenshiftRouter.detect("k8s.io/ingress-nginx"));
    }
}
