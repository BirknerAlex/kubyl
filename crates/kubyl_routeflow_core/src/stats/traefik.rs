//! Traefik: `traefik_service_*`, labelled with the service Traefik built from a Kubernetes
//! Service (`<namespace>-<name>-<port>@kubernetes` for an Ingress, checked against a live
//! Traefik; `…-svc-<namespace>-<name>-<index>@kubernetesgateway` for a Gateway API route;
//! `@kubernetescrd` is taken as the Ingress form and not checked). The numbers are per
//! Service, whichever Ingress or IngressRoute they came by. Names are mapped back to Service
//! nodes of the graph; the longest Service name that fits wins (`web` and `web-canary`).
//!
//! Metric names from Traefik's metrics docs (`traefik_service_requests_total`,
//! `traefik_service_request_duration_seconds`, `traefik_service_requests_bytes_total`,
//! `traefik_service_responses_bytes_total`); the series and names are as a live Traefik
//! exposes them.

use std::collections::BTreeMap;

use super::{
    Accumulator, Query, Results, RouteStats, Scope, StatsAdapter, class_of, finite, label, own,
};
use crate::model::{Graph, Kind, NodeId};

pub struct Traefik;

impl StatsAdapter for Traefik {
    fn name(&self) -> &'static str {
        "traefik"
    }

    fn detect(&self, controller: &str) -> bool {
        controller.contains("traefik")
    }

    fn queries(&self, w: &str) -> Vec<Query> {
        let quantile = |q: &str| {
            format!(
                "histogram_quantile({q}, sum by (exported_service, service, le) (rate(traefik_service_request_duration_seconds_bucket[{w}])))"
            )
        };
        vec![
            Query::new(
                "requests",
                format!(
                    "sum by (exported_service, service, code) (rate(traefik_service_requests_total[{w}]))"
                ),
            ),
            Query::new("p50", quantile("0.5")),
            Query::new("p95", quantile("0.95")),
            Query::new("p99", quantile("0.99")),
            Query::new(
                "bytes_in",
                format!(
                    "sum by (exported_service, service) (rate(traefik_service_requests_bytes_total[{w}]))"
                ),
            ),
            Query::new(
                "bytes_out",
                format!(
                    "sum by (exported_service, service) (rate(traefik_service_responses_bytes_total[{w}]))"
                ),
            ),
        ]
    }

    fn map(&self, graph: &Graph, results: &Results) -> BTreeMap<NodeId, RouteStats> {
        let services: Vec<(&str, &str, &NodeId)> = graph
            .nodes
            .values()
            .filter(|n| n.kind == Kind::Service)
            .filter_map(|n| Some((n.namespace.as_deref()?, n.name.as_str(), &n.id)))
            .collect();
        let resolve = |name: &str| node_of(name, &services);
        let mut acc: BTreeMap<NodeId, Accumulator> = BTreeMap::new();
        for s in results.get("requests").into_iter().flatten() {
            if let Some(id) = resolve(own(s, "service")) {
                acc.entry(id)
                    .or_default()
                    .request(class_of(label(s, "code")), s.value);
            }
        }
        let mut out = BTreeMap::new();
        for (id, a) in acc {
            let mut stats = a.finish();
            stats.scope = Scope::Service;
            let find = |name: &str| -> Option<f64> {
                let mut found = results
                    .get(name)?
                    .iter()
                    .filter(|s| resolve(own(s, "service")).as_ref() == Some(&id));
                let first = found.next()?;
                found
                    .next()
                    .is_none()
                    .then(|| finite(first.value))
                    .flatten()
            };
            stats.p50 = find("p50");
            stats.p95 = find("p95");
            stats.p99 = find("p99");
            stats.bytes_in = find("bytes_in");
            stats.bytes_out = find("bytes_out");
            out.insert(id, stats);
        }
        out
    }
}

/// The Service node a Traefik service name (`shop-web-80@kubernetes`) belongs to.
fn node_of(name: &str, services: &[(&str, &str, &NodeId)]) -> Option<NodeId> {
    let (name, provider) = name.rsplit_once('@')?;
    if provider == "kubernetesgateway" {
        return gateway_service(name, services);
    }
    if !matches!(provider, "kubernetes" | "kubernetescrd") {
        return None;
    }
    let candidates: Vec<(bool, NodeId)> = services
        .iter()
        .filter_map(|(ns, svc, id)| {
            let rest = name.strip_prefix(&format!("{ns}-{svc}-"))?;
            // What follows is the port: a number, or a port name.
            let numeric = !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit());
            let named = rest.len() <= 15
                && rest.chars().any(|c| c.is_ascii_lowercase())
                && rest
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                && !rest.starts_with('-')
                && !rest.ends_with('-');
            (numeric || named).then_some((numeric, (*id).clone()))
        })
        .collect();
    // `shop-web-api-80` could be `shop-web`/`api-80` or `shop`/`web-api-80`: a numeric port
    // decides; what stays ambiguous is dropped.
    let numeric: Vec<&(bool, NodeId)> = candidates.iter().filter(|(n, _)| *n).collect();
    let pool: Vec<&(bool, NodeId)> = if numeric.is_empty() {
        candidates.iter().collect()
    } else {
        numeric
    };
    match pool.as_slice() {
        [(_, id)] => Some(id.clone()),
        _ => None,
    }
}

/// A Gateway API backend: `httproute-<ns>-<route>-gw-…-svc-<ns>-<service>-<index>`. What follows
/// `-svc-`, without the backend index, is the Service; two Services that read alike are dropped.
fn gateway_service(name: &str, services: &[(&str, &str, &NodeId)]) -> Option<NodeId> {
    // A Service name can hold `-svc-` itself, so every `-svc-` is a possible start of
    // `<ns>-<service>`; only a complete match counts. The real marker follows the rule's
    // 20-digit hex hash (`…-ep-websecure-0-b2118f0958145814ca4b-svc-…`, read from a k3s
    // cluster running Traefik): a `-svc-` in a route or Service name doesn't.
    let mut found: Vec<&NodeId> = Vec::new();
    for (at, marker) in name
        .match_indices("-svc-")
        .filter(|(at, _)| follows_hash(&name[..*at]))
    {
        let tail = &name[at + marker.len()..];
        let Some((service, index)) = tail.rsplit_once('-') else {
            continue;
        };
        if index.is_empty() || !index.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        for (ns, svc, id) in services {
            if format!("{ns}-{svc}") == service && !found.contains(id) {
                found.push(id);
            }
        }
    }
    match found.as_slice() {
        [id] => Some((*id).clone()),
        _ => None,
    }
}

/// Whether `head` ends in `-<20 hex digits>`: the hash Traefik puts before a backend's Service.
fn follows_hash(head: &str) -> bool {
    head.rsplit_once('-')
        .is_some_and(|(_, h)| h.len() == 20 && h.chars().all(|c| c.is_ascii_hexdigit()))
}

#[cfg(test)]
mod tests {
    use super::super::testing::sample;
    use super::*;
    use crate::model::Node;

    fn graph() -> Graph {
        let mut g = Graph::default();
        for name in ["web", "web-canary"] {
            let id = format!("svc/shop/{name}");
            g.nodes.insert(
                id.clone(),
                Node::new(&id, Kind::Service, "Service", Some("shop"), name),
            );
        }
        g
    }

    #[test]
    fn gateway_api_backends_resolve_through_their_svc_suffix() {
        // As Traefik names it on a live cluster.
        let name = "httproute-fpsmeter-fpsmeter-gw-fpsmeter-fpsmeter-ep-websecure-0-b2118f0958145814ca4b-svc-fpsmeter-fpsmeter-0@kubernetesgateway";
        let id: NodeId = "svc/fpsmeter/fpsmeter".into();
        let other: NodeId = "svc/fpsmeter/fpsmeter-pg-rw".into();
        let services = vec![
            ("fpsmeter", "fpsmeter", &id),
            ("fpsmeter", "fpsmeter-pg-rw", &other),
        ];
        assert_eq!(node_of(name, &services), Some(id.clone()));
        // Two Services that read alike: no guess.
        let (a, b): (NodeId, NodeId) = ("svc/a/b-c".into(), "svc/a-b/c".into());
        let alike = vec![("a", "b-c", &a), ("a-b", "c", &b)];
        assert_eq!(
            node_of("httproute-x-y-gw-z-svc-a-b-c-0@kubernetesgateway", &alike),
            None
        );
    }

    #[test]
    fn named_ports_resolve_and_ambiguous_names_are_dropped() {
        let ids: Vec<NodeId> = ["svc/shop/web", "svc/shop-web/api", "svc/shop/web-api"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let services = vec![
            ("shop", "web", &ids[0]),
            ("shop-web", "api", &ids[1]),
            ("shop", "web-api", &ids[2]),
        ];
        // A named port with a dash.
        let only = vec![("shop", "web", &ids[0])];
        assert_eq!(
            node_of("shop-web-http-api@kubernetes", &only),
            Some(ids[0].clone())
        );
        // Two Services fit equally well: no guess.
        assert_eq!(node_of("shop-web-api-80@kubernetes", &services), None);
    }

    #[test]
    fn the_longest_service_name_wins() {
        let g = graph();
        let mut results = Results::new();
        results.insert(
            "requests",
            vec![
                sample(
                    &[("service", "shop-web-80@kubernetes"), ("code", "200")],
                    8.0,
                ),
                sample(
                    &[
                        ("service", "shop-web-canary-80@kubernetescrd"),
                        ("code", "200"),
                    ],
                    2.0,
                ),
                sample(
                    &[
                        ("service", "shop-web-canary-80@kubernetescrd"),
                        ("code", "500"),
                    ],
                    1.0,
                ),
                sample(&[("service", "api@internal"), ("code", "200")], 99.0),
            ],
        );
        let stats = Traefik.map(&g, &results);
        assert_eq!(stats["svc/shop/web"].rps, 8.0);
        assert_eq!(stats["svc/shop/web-canary"].rps, 3.0);
        assert_eq!(stats.len(), 2);
        assert_eq!(stats["svc/shop/web"].scope, Scope::Service);
    }

    #[test]
    fn a_service_name_with_svc_in_it_is_matched_whole() {
        let web = "svc/shop/web-svc-other-api".to_string();
        let other = "svc/other/api".to_string();
        let name = "httproute-shop-r-gw-shop-edge-ep-web-0-b2118f0958145814ca4b-svc-shop-web-svc-other-api-0";
        // Only the long reading exists: that Service.
        let one = [("shop", "web-svc-other-api", &web)];
        assert_eq!(gateway_service(name, &one), Some(web.clone()));
        // The hash marks where the Service starts, so a Service `other/api` doesn't compete.
        let both = [
            ("shop", "web-svc-other-api", &web),
            ("other", "api", &other),
        ];
        assert_eq!(gateway_service(name, &both), Some(web.clone()));
        // Only the short one exists, and the backend isn't for it.
        let short = [("other", "api", &other)];
        assert_eq!(
            gateway_service(
                "httproute-shop-r-gw-shop-edge-ep-web-0-b2118f0958145814ca4b-svc-other-api-0",
                &short
            ),
            Some(other.clone())
        );
    }

    #[test]
    fn the_name_read_from_a_real_traefik_is_matched() {
        let id = "svc/fpsmeter/fpsmeter".to_string();
        let services = [("fpsmeter", "fpsmeter", &id)];
        let real = "httproute-fpsmeter-fpsmeter-gw-fpsmeter-fpsmeter-ep-websecure-0-b2118f0958145814ca4b-svc-fpsmeter-fpsmeter-0";
        assert_eq!(gateway_service(real, &services), Some(id.clone()));
        // A route named like a backend marker doesn't count.
        let tricky = "httproute-a-x-svc-fpsmeter-fpsmeter-0-gw-a-b-ep-web-0-b2118f0958145814ca4b-svc-other-thing-0";
        assert_eq!(gateway_service(tricky, &services), None);
    }
}
