use std::sync::Arc;

use serde_json::{Value, json};

use super::*;

/// A self-signed certificate for `shop.example.com` and `*.example.org`, valid from 2026-12-18
/// to 2036-12-15 (its key is not kept anywhere).
const CERT_B64: &str = "LS0tLS1CRUdJTiBDRVJUSUZJQ0FURS0tLS0tCk1JSUJsakNDQVR5Z0F3SUJBZ0lVQ1ZPY0N3VkFiNzliVjBlUzFhNFRWaENSQnpVd0NnWUlLb1pJemowRUF3SXcKR3pFWk1CY0dBMVVFQXd3UWMyaHZjQzVsZUdGdGNHeGxMbU52YlRBZUZ3MHlOakV5TVRneU16RTVORFZhRncwegpOakV5TVRVeU16RTVORFZhTUJzeEdUQVhCZ05WQkFNTUVITm9iM0F1WlhoaGJYQnNaUzVqYjIwd1dUQVRCZ2NxCmhrak9QUUlCQmdncWhrak9QUU1CQndOQ0FBVGNsaGoyWkludXNvRjN2OEZDZUVGNG9SRE5CTExVSFhOcHNhMm4KRWJRV3E3OUY0QkZtenI0SU5jMGhCT0VOYkFlNGFzOWpkUjlUUnlJaXp4Ni95V003bzE0d1hEQWRCZ05WSFE0RQpGZ1FVbnRzWUxjYWhpNTRIV1NuUXZ5czZoN1RxWFVjd0R3WURWUjBUQVFIL0JBVXdBd0VCL3pBcUJnTlZIUkVFCkl6QWhnaEJ6YUc5d0xtVjRZVzF3YkdVdVkyOXRnZzBxTG1WNFlXMXdiR1V1YjNKbk1Bb0dDQ3FHU000OUJBTUMKQTBnQU1FVUNJUUR1b1AzbVZlTXhWbGlTUHRsNmNRdUxscERuTTBpZjAweEFSTDBqeTJxaFl3SWdNR1QyNmlaawpBUW9JM0xid2NlOTVYMyttRzI3OXdyandKSzFpcE5LTkRwMD0KLS0tLS1FTkQgQ0VSVElGSUNBVEUtLS0tLQo=";

fn now() -> i64 {
    "2027-01-01T00:00:00Z"
        .parse::<jiff::Timestamp>()
        .unwrap()
        .as_second()
}

fn options() -> Options {
    Options {
        cert_warn_days: 14,
        now: now(),
    }
}

fn arc(v: Value) -> Arc<Value> {
    Arc::new(v)
}

fn service(ns: &str, name: &str, port: i64, selector: Value) -> Arc<Value> {
    arc(json!({
        "metadata": {"namespace": ns, "name": name},
        "spec": {"type": "ClusterIP", "clusterIP": "10.0.0.1",
                 "selector": selector, "ports": [{"name": "http", "port": port, "targetPort": 8080}]}
    }))
}

fn pod(ns: &str, name: &str, app: &str, owner_rs: &str, ready: bool) -> Arc<Value> {
    arc(json!({
        "metadata": {"namespace": ns, "name": name, "labels": {"app": app},
                     "ownerReferences": [{"kind": "ReplicaSet", "name": owner_rs, "controller": true}]},
        "status": {"phase": "Running",
                   "conditions": [{"type": "Ready", "status": if ready {"True"} else {"False"}}],
                   "containerStatuses": if ready { json!([]) } else {
                       json!([{"state": {"waiting": {"reason": "CrashLoopBackOff"}}}]) }}
    }))
}

fn workloads(ns: &str, app: &str, ready: usize, total: usize) -> Inputs {
    let rs = format!("{app}-7d9");
    Inputs {
        deployments: vec![arc(json!({
            "metadata": {"namespace": ns, "name": app},
            "spec": {"replicas": total},
            "status": {"readyReplicas": ready}
        }))],
        replica_sets: vec![arc(json!({
            "metadata": {"namespace": ns, "name": rs,
                         "ownerReferences": [{"kind": "Deployment", "name": app, "controller": true}]},
            "spec": {"replicas": total}, "status": {"readyReplicas": ready}
        }))],
        pods: (0..total)
            .map(|i| pod(ns, &format!("{app}-{i}"), app, &rs, i < ready))
            .collect(),
        services: vec![service(ns, app, 80, json!({"app": app}))],
        ..Inputs::default()
    }
}

fn ingress(ns: &str, name: &str, host: &str, service: &str, port: i64) -> Arc<Value> {
    arc(json!({
        "metadata": {"namespace": ns, "name": name},
        "spec": {"ingressClassName": "nginx",
                 "rules": [{"host": host, "http": {"paths": [
                     {"path": "/", "pathType": "Prefix",
                      "backend": {"service": {"name": service, "port": {"number": port}}}}]}}]},
        "status": {"loadBalancer": {"ingress": [{"ip": "203.0.113.5"}]}}
    }))
}

fn nginx_class() -> Arc<Value> {
    arc(json!({"metadata": {"name": "nginx"}, "spec": {"controller": "k8s.io/ingress-nginx"}}))
}

fn tls_secret_meta(ns: &str, name: &str) -> Arc<Value> {
    arc(json!({"metadata": {"namespace": ns, "name": name}, "type": "kubernetes.io/tls"}))
}

fn found(g: &Graph, id: &str) -> Node {
    g.node(id)
        .unwrap_or_else(|| panic!("no node {id} in {:?}", g.nodes.keys().collect::<Vec<_>>()))
        .clone()
}

fn has_edge(g: &Graph, from: &str, to: &str) -> bool {
    g.edges.iter().any(|e| e.from == from && e.to == to)
}

#[test]
fn ingress_flows_to_the_pods() {
    let mut inputs = workloads("shop", "web", 3, 3);
    inputs.ingresses = vec![ingress("shop", "web", "shop.example.com", "web", 80)];
    inputs.ingress_classes = vec![nginx_class()];
    let g = build(&inputs, &Start::Namespace(Some("shop".into())), &options());

    assert!(has_edge(&g, "entry/shop.example.com", "ing/shop/web"));
    assert!(has_edge(&g, "ing/shop/web", "svc/shop/web"));
    assert!(has_edge(&g, "svc/shop/web", "wl/shop/Deployment/web"));
    assert!(has_edge(&g, "wl/shop/Deployment/web", "rs/shop/web-7d9"));
    assert!(has_edge(&g, "rs/shop/web-7d9", "pods/shop/web-7d9"));
    let pods = found(&g, "pods/shop/web-7d9");
    assert_eq!(pods.info, "3/3 ready");
    assert_eq!(pods.pods.len(), 3);
    assert_eq!(g.health(), Health::Ok, "{}", to_text(&g));
    assert_eq!(
        found(&g, "ing/shop/web").controller.as_deref(),
        Some("k8s.io/ingress-nginx")
    );
}

#[test]
fn a_service_without_ready_pods_is_broken() {
    let mut inputs = workloads("shop", "web", 0, 2);
    inputs.ingresses = vec![ingress("shop", "web", "shop.example.com", "web", 80)];
    inputs.ingress_classes = vec![nginx_class()];
    let g = build(&inputs, &Start::Namespace(None), &options());
    let svc = found(&g, "svc/shop/web");
    assert_eq!(svc.health(), Health::Broken);
    assert!(svc.issues[0].message.contains("No ready endpoints"));
    let pods = found(&g, "pods/shop/web-7d9");
    assert!(
        pods.issues[0].message.contains("CrashLoopBackOff"),
        "{pods:?}"
    );
    assert_eq!(found(&g, "wl/shop/Deployment/web").health(), Health::Broken);
    assert!(g.problems().len() >= 3);
}

#[test]
fn a_missing_service_and_a_wrong_port() {
    let mut inputs = workloads("shop", "web", 1, 1);
    inputs.ingresses = vec![
        ingress("shop", "gone", "a.example.com", "nope", 80),
        ingress("shop", "web", "b.example.com", "web", 9999),
    ];
    inputs.ingress_classes = vec![nginx_class()];
    let g = build(&inputs, &Start::Namespace(None), &options());
    assert_eq!(found(&g, "svc/shop/nope").health(), Health::Broken);
    let edge = g
        .edges
        .iter()
        .find(|e| e.from == "ing/shop/web" && e.to == "svc/shop/web")
        .unwrap();
    assert_eq!(edge.health, Health::Broken);
    assert!(edge.problem.as_deref().unwrap().contains("9999"));
}

#[test]
fn an_unknown_class_is_a_warning() {
    let mut inputs = workloads("shop", "web", 1, 1);
    let mut ing = ingress("shop", "web", "shop.example.com", "web", 80);
    Arc::make_mut(&mut ing)["spec"]["ingressClassName"] = json!("missing");
    inputs.ingresses = vec![ing];
    let g = build(&inputs, &Start::Namespace(None), &options());
    let node = found(&g, "ing/shop/web");
    assert_eq!(node.health(), Health::Warn);
    assert!(node.issues.iter().any(|i| i.message.contains("missing")));
}

fn gateway(ns: &str, name: &str, listeners: Value) -> Arc<Value> {
    let statuses: Vec<Value> = listeners
        .as_array()
        .unwrap()
        .iter()
        .map(|l| {
            json!({"name": l["name"], "attachedRoutes": 1,
                   "conditions": [{"type": "Accepted", "status": "True"}, {"type": "Programmed", "status": "True"}]})
        })
        .collect();
    arc(json!({
        "metadata": {"namespace": ns, "name": name},
        "spec": {"gatewayClassName": "envoy", "listeners": listeners},
        "status": {"addresses": [{"value": "198.51.100.7"}], "listeners": statuses,
                   "conditions": [{"type": "Accepted", "status": "True"}, {"type": "Programmed", "status": "True"}]}
    }))
}

fn envoy_class() -> Arc<Value> {
    arc(json!({"metadata": {"name": "envoy"},
               "spec": {"controllerName": "gateway.envoyproxy.io/gatewayclass-controller"},
               "status": {"conditions": [{"type": "Accepted", "status": "True"}]}}))
}

fn http_route(ns: &str, name: &str, gw: &str, gw_ns: &str, backends: Value) -> Arc<Value> {
    arc(json!({
        "metadata": {"namespace": ns, "name": name},
        "spec": {"parentRefs": [{"name": gw, "namespace": gw_ns}],
                 "hostnames": ["shop.example.com"],
                 "rules": [{"matches": [{"path": {"type": "PathPrefix", "value": "/api"}}],
                            "backendRefs": backends}]},
        "status": {"parents": [{"parentRef": {"name": gw, "namespace": gw_ns},
                                "conditions": [{"type": "Accepted", "status": "True"},
                                               {"type": "ResolvedRefs", "status": "True"}]}]}
    }))
}

#[test]
fn gateway_route_splits_traffic() {
    let mut inputs = workloads("shop", "web", 2, 2);
    let canary = workloads("shop", "web-canary", 1, 1);
    inputs.services.extend(canary.services);
    inputs.pods.extend(canary.pods);
    inputs.deployments.extend(canary.deployments);
    inputs.replica_sets.extend(canary.replica_sets);
    inputs.gateway_classes = vec![envoy_class()];
    inputs.gateways = vec![gateway(
        "infra",
        "edge",
        json!([{"name": "http", "protocol": "HTTP", "port": 80, "allowedRoutes": {"namespaces": {"from": "All"}}}]),
    )];
    inputs.routes = vec![(
        "HTTPRoute".into(),
        http_route(
            "shop",
            "web",
            "edge",
            "infra",
            json!([{"name": "web", "port": 80, "weight": 90}, {"name": "web-canary", "port": 80, "weight": 10}]),
        ),
    )];
    let g = build(&inputs, &Start::Namespace(Some("shop".into())), &options());
    assert!(has_edge(&g, "entry/198.51.100.7", "gw/infra/edge"));
    assert!(has_edge(&g, "gw/infra/edge", "lis/infra/edge/http"));
    assert!(has_edge(
        &g,
        "lis/infra/edge/http",
        "route/HTTPRoute/shop/web"
    ));
    let weights: Vec<u8> = g
        .edges
        .iter()
        .filter(|e| e.from == "route/HTTPRoute/shop/web" && e.to.starts_with("svc/"))
        .map(|e| e.weight.unwrap().share)
        .collect();
    assert_eq!(weights.len(), 2);
    assert!(weights.contains(&90) && weights.contains(&10));
    assert_eq!(
        found(&g, "gw/infra/edge").controller.as_deref(),
        Some("gateway.envoyproxy.io/gatewayclass-controller")
    );
    assert_eq!(g.health(), Health::Ok, "{}", to_text(&g));
}

#[test]
fn a_backend_in_another_namespace_needs_a_reference_grant() {
    let mut inputs = workloads("backend", "api", 1, 1);
    inputs.gateway_classes = vec![envoy_class()];
    inputs.gateways = vec![gateway(
        "shop",
        "edge",
        json!([{"name": "http", "protocol": "HTTP", "port": 80}]),
    )];
    let mut route = http_route(
        "shop",
        "api",
        "edge",
        "shop",
        json!([{"name": "api", "namespace": "backend", "port": 80}]),
    );
    inputs.routes = vec![("HTTPRoute".into(), route.clone())];
    let g = build(&inputs, &Start::Namespace(None), &options());
    let edge = g.edges.iter().find(|e| e.to == "svc/backend/api").unwrap();
    assert_eq!(edge.health, Health::Broken);
    assert!(edge.problem.as_deref().unwrap().contains("ReferenceGrant"));

    inputs.reference_grants = vec![arc(json!({
        "metadata": {"namespace": "backend", "name": "from-shop"},
        "spec": {"from": [{"group": "gateway.networking.k8s.io", "kind": "HTTPRoute", "namespace": "shop"}],
                 "to": [{"group": "", "kind": "Service"}]}
    }))];
    let g = build(&inputs, &Start::Namespace(None), &options());
    let edge = g.edges.iter().find(|e| e.to == "svc/backend/api").unwrap();
    assert_eq!(edge.health, Health::Ok);
    let _ = Arc::make_mut(&mut route);
}

#[test]
fn a_route_with_a_missing_gateway_or_listener_is_broken() {
    let mut inputs = workloads("shop", "web", 1, 1);
    inputs.routes = vec![(
        "HTTPRoute".into(),
        http_route(
            "shop",
            "web",
            "nowhere",
            "shop",
            json!([{"name": "web", "port": 80}]),
        ),
    )];
    let g = build(&inputs, &Start::Namespace(None), &options());
    assert_eq!(found(&g, "gw/shop/nowhere").health(), Health::Broken);

    inputs.gateways = vec![gateway(
        "shop",
        "nowhere",
        json!([{"name": "http", "protocol": "HTTP", "port": 80}]),
    )];
    // A TCP-only gateway takes no HTTPRoute.
    inputs.gateways = vec![gateway(
        "shop",
        "nowhere",
        json!([{"name": "tcp", "protocol": "TCP", "port": 9000}]),
    )];
    let g = build(&inputs, &Start::Namespace(None), &options());
    assert!(
        found(&g, "route/HTTPRoute/shop/web")
            .issues
            .iter()
            .any(|i| i.message.contains("No listener"))
    );
}

#[test]
fn every_route_kind_finds_its_listener() {
    let listeners = json!([
        {"name": "http", "protocol": "HTTP", "port": 80},
        {"name": "https", "protocol": "HTTPS", "port": 443, "hostname": "shop.example.com",
         "tls": {"mode": "Terminate", "certificateRefs": [{"name": "shop-tls"}]}},
        {"name": "pass", "protocol": "TLS", "port": 8443, "tls": {"mode": "Passthrough"}},
        {"name": "tcp", "protocol": "TCP", "port": 5432},
        {"name": "udp", "protocol": "UDP", "port": 53},
    ]);
    let mut inputs = workloads("shop", "web", 1, 1);
    inputs.gateway_classes = vec![envoy_class()];
    inputs.gateways = vec![gateway("shop", "edge", listeners)];
    inputs.secrets = vec![tls_secret_meta("shop", "shop-tls")];
    inputs.secrets_loaded = true;
    let mut routes = Vec::new();
    for kind in ["HTTPRoute", "GRPCRoute", "TLSRoute", "TCPRoute", "UDPRoute"] {
        routes.push((
            kind.to_string(),
            arc(json!({
                "metadata": {"namespace": "shop", "name": kind.to_lowercase()},
                "spec": {"parentRefs": [{"name": "edge"}],
                         "rules": [{"backendRefs": [{"name": "web", "port": 80}]}]},
            })),
        ));
    }
    inputs.routes = routes;
    let g = build(&inputs, &Start::Namespace(Some("shop".into())), &options());
    // HTTP and GRPC on both HTTP listeners; TLS only on the passthrough listener; TCP on TCP.
    for (route, listener) in [
        ("httproute", "http"),
        ("httproute", "https"),
        ("grpcroute", "http"),
        ("tlsroute", "pass"),
        ("tcproute", "tcp"),
        ("udproute", "udp"),
    ] {
        let kind = match route {
            "httproute" => "HTTPRoute".to_string(),
            "grpcroute" => "GRPCRoute".to_string(),
            "tlsroute" => "TLSRoute".to_string(),
            "tcproute" => "TCPRoute".to_string(),
            _ => "UDPRoute".to_string(),
        };
        assert!(
            has_edge(
                &g,
                &format!("lis/shop/edge/{listener}"),
                &format!("route/{kind}/shop/{route}")
            ),
            "{route} on {listener}\n{}",
            to_text(&g)
        );
    }
    assert!(!has_edge(
        &g,
        "lis/shop/edge/tcp",
        "route/HTTPRoute/shop/httproute"
    ));
    // The terminating listener has a Secret, the passthrough listener has none.
    assert!(has_edge(&g, "lis/shop/edge/https", "secret/shop/shop-tls"));
    assert!(
        g.edges
            .iter()
            .all(|e| !(e.from == "lis/shop/edge/pass" && e.kind == EdgeKind::TerminatesTls))
    );
    assert!(
        found(&g, "lis/shop/edge/pass")
            .facts
            .iter()
            .any(|(k, v)| k == "TLS" && v.contains("passthrough"))
    );
}

#[test]
fn a_listener_certificate_in_another_namespace_needs_a_grant() {
    let mut inputs = Inputs {
        gateway_classes: vec![envoy_class()],
        gateways: vec![gateway(
            "infra",
            "edge",
            json!([{"name": "https", "protocol": "HTTPS", "port": 443,
                    "tls": {"certificateRefs": [{"name": "wild", "namespace": "certs"}]}}]),
        )],
        secrets: vec![tls_secret_meta("certs", "wild")],
        secrets_loaded: true,
        ..Inputs::default()
    };
    let g = build(&inputs, &Start::Namespace(None), &options());
    let edge = g
        .edges
        .iter()
        .find(|e| e.kind == EdgeKind::TerminatesTls)
        .unwrap();
    assert_eq!(edge.health, Health::Broken);

    inputs.reference_grants = vec![arc(json!({
        "metadata": {"namespace": "certs", "name": "gw"},
        "spec": {"from": [{"group": "gateway.networking.k8s.io", "kind": "Gateway", "namespace": "infra"}],
                 "to": [{"group": "", "kind": "Secret", "name": "wild"}]}
    }))];
    let g = build(&inputs, &Start::Namespace(None), &options());
    let edge = g
        .edges
        .iter()
        .find(|e| e.kind == EdgeKind::TerminatesTls)
        .unwrap();
    assert_eq!(edge.health, Health::Ok);
}

fn tls_ingress_inputs() -> Inputs {
    let mut inputs = workloads("shop", "web", 1, 1);
    let mut ing = ingress("shop", "web", "shop.example.com", "web", 80);
    Arc::make_mut(&mut ing)["spec"]["tls"] =
        json!([{"hosts": ["shop.example.com", "api.example.com"], "secretName": "shop-tls"}]);
    inputs.ingresses = vec![ing];
    inputs.ingress_classes = vec![nginx_class()];
    inputs.secrets = vec![tls_secret_meta("shop", "shop-tls")];
    inputs.secrets_loaded = true;
    inputs
}

fn found_cert() -> CertLookup {
    let secret = json!({"data": {"tls.crt": CERT_B64, "tls.key": "U0VDUkVULUtFWS1NQVRFUklBTA=="}});
    certs::lookup(&secret)
}

#[test]
fn a_certificate_shows_derived_fields_and_host_coverage() {
    let mut inputs = tls_ingress_inputs();
    inputs
        .certs
        .insert(("shop".into(), "shop-tls".into()), found_cert());
    let g = build(&inputs, &Start::Namespace(None), &options());
    let secret = found(&g, "secret/shop/shop-tls");
    let cert = secret.cert.clone().expect("certificate");
    assert_eq!(cert.subject, "shop.example.com");
    assert!(cert.names.contains(&"*.example.org".to_string()));
    assert!(secret.info.starts_with("expires in"));
    // api.example.com isn't in the certificate.
    assert_eq!(secret.health(), Health::Warn);
    assert!(
        secret.issues[0].message.contains("api.example.com"),
        "{secret:?}"
    );
    assert!(!secret.issues[0].message.contains("shop.example.com,"));
    assert!(has_edge(&g, "ing/shop/web", "secret/shop/shop-tls"));
}

#[test]
fn no_key_material_enters_the_graph() {
    let mut inputs = tls_ingress_inputs();
    inputs
        .certs
        .insert(("shop".into(), "shop-tls".into()), found_cert());
    let g = build(&inputs, &Start::Namespace(None), &options());
    let text = format!("{g:?}{}", to_text(&g));
    assert!(!text.contains("U0VDUkVULUtFWS1NQVRFUklBTA"));
    assert!(!text.contains("SECRET-KEY-MATERIAL"));
    assert!(!text.contains("BEGIN CERTIFICATE"));
    assert!(!text.contains(&CERT_B64[..40]));
}

#[test]
fn expired_and_expiring_certificates() {
    let not_after = "2036-12-15T23:19:45Z"
        .parse::<jiff::Timestamp>()
        .unwrap()
        .as_second();
    let mut inputs = tls_ingress_inputs();
    inputs
        .certs
        .insert(("shop".into(), "shop-tls".into()), found_cert());
    let mut o = options();
    o.now = not_after - 5 * 86_400;
    let g = build(&inputs, &Start::Namespace(None), &o);
    let secret = found(&g, "secret/shop/shop-tls");
    assert!(
        secret
            .issues
            .iter()
            .any(|i| i.message.contains("expires on"))
    );
    o.now = not_after + 3 * 86_400;
    let g = build(&inputs, &Start::Namespace(None), &o);
    let secret = found(&g, "secret/shop/shop-tls");
    assert_eq!(secret.health(), Health::Broken);
    assert!(secret.info.contains("expired"));
}

#[test]
fn an_unreadable_secret_is_grey_and_a_missing_one_is_broken() {
    let mut inputs = tls_ingress_inputs();
    inputs
        .certs
        .insert(("shop".into(), "shop-tls".into()), CertLookup::Unreadable);
    let g = build(&inputs, &Start::Namespace(None), &options());
    assert_eq!(
        found(&g, "secret/shop/shop-tls").health(),
        Health::Unreadable
    );
    // The rest of the graph is untouched.
    assert_eq!(found(&g, "svc/shop/web").health(), Health::Ok);

    inputs.certs.clear();
    inputs.secrets.clear();
    let g = build(&inputs, &Start::Namespace(None), &options());
    assert_eq!(found(&g, "secret/shop/shop-tls").health(), Health::Broken);

    // Secrets not listed (no permission): we can't say it is missing.
    inputs.secrets_loaded = false;
    let g = build(&inputs, &Start::Namespace(None), &options());
    assert_eq!(found(&g, "secret/shop/shop-tls").health(), Health::Ok);
}

#[test]
fn cert_manager_certificate_and_issuer_hang_off_the_secret() {
    let mut inputs = tls_ingress_inputs();
    inputs.secrets.clear();
    inputs.certificates = vec![arc(json!({
        "metadata": {"namespace": "shop", "name": "shop-tls"},
        "spec": {"secretName": "shop-tls", "dnsNames": ["shop.example.com"],
                 "issuerRef": {"name": "letsencrypt", "kind": "ClusterIssuer", "group": "cert-manager.io"}},
        "status": {"conditions": [{"type": "Ready", "status": "False", "message": "Issuing certificate as Secret does not exist"}]}
    }))];
    inputs.issuers = vec![arc(json!({
        "metadata": {"name": "letsencrypt"}, "spec": {"acme": {}},
        "status": {"conditions": [{"type": "Ready", "status": "True"}]}
    }))];
    inputs.challenges = vec![arc(json!({
        "metadata": {"namespace": "shop", "name": "shop-tls-1-0"},
        "spec": {"dnsName": "shop.example.com", "type": "HTTP-01"},
        "status": {"state": "pending", "reason": "Waiting for HTTP-01 challenge propagation"}
    }))];
    let g = build(&inputs, &Start::Namespace(None), &options());
    assert!(has_edge(&g, "secret/shop/shop-tls", "cert/shop/shop-tls"));
    assert!(has_edge(
        &g,
        "cert/shop/shop-tls",
        "issuer//ClusterIssuer/letsencrypt"
    ));
    assert!(has_edge(
        &g,
        "cert/shop/shop-tls",
        "challenge/shop/shop-tls-1-0"
    ));
    let secret = found(&g, "secret/shop/shop-tls");
    assert_eq!(secret.health(), Health::Broken);
    assert!(secret.issues[0].message.contains("Issuing certificate"));
    assert_eq!(found(&g, "cert/shop/shop-tls").health(), Health::Broken);
    assert_eq!(
        found(&g, "issuer//ClusterIssuer/letsencrypt").health(),
        Health::Ok
    );
}

#[test]
fn starting_from_a_service_shows_what_points_at_it() {
    let mut inputs = workloads("shop", "web", 1, 1);
    inputs.ingresses = vec![ingress("shop", "web", "shop.example.com", "web", 80)];
    inputs
        .ingresses
        .push(ingress("shop", "other", "o.example.com", "elsewhere", 80));
    inputs.ingress_classes = vec![nginx_class()];
    let g = build(
        &inputs,
        &Start::Object {
            kind: "Service".into(),
            namespace: Some("shop".into()),
            name: "web".into(),
        },
        &options(),
    );
    assert!(g.node("ing/shop/web").is_some());
    assert!(g.node("ing/shop/other").is_none());
    // A Service nobody routes to still shows its Pods.
    let lonely = build(
        &workloads("x", "solo", 1, 1),
        &Start::Object {
            kind: "Deployment".into(),
            namespace: Some("x".into()),
            name: "solo".into(),
        },
        &options(),
    );
    assert!(lonely.node("svc/x/solo").is_some());
    assert!(lonely.node("pods/x/solo-7d9").is_some());
    // And a Pod finds its group.
    let by_pod = build(
        &inputs,
        &Start::Object {
            kind: "Pod".into(),
            namespace: Some("shop".into()),
            name: "web-0".into(),
        },
        &options(),
    );
    assert!(by_pod.node("ing/shop/web").is_some());
}

fn no_overlaps(l: &Layout) {
    let nodes: Vec<_> = l.positions.values().collect();
    for (i, a) in nodes.iter().enumerate() {
        for b in &nodes[i + 1..] {
            let apart =
                (a[0] - b[0]).abs() >= layout::NODE_W || (a[1] - b[1]).abs() >= layout::NODE_H;
            assert!(apart, "{a:?} overlaps {b:?}");
        }
    }
}

#[test]
fn layout_flows_down_and_centres_a_parent_over_its_children() {
    let mut inputs = tls_ingress_inputs();
    inputs
        .certs
        .insert(("shop".into(), "shop-tls".into()), found_cert());
    let g = build(&inputs, &Start::Namespace(None), &options());
    let l = layout(&g);
    let y = |id: &str| l.positions[id][1];
    assert_eq!(l.direction, Direction::Down);
    assert!(y("entry/shop.example.com") < y("ing/shop/web"));
    assert!(y("ing/shop/web") < y("svc/shop/web"));
    assert!(y("svc/shop/web") < y("wl/shop/Deployment/web"));
    assert!(y("wl/shop/Deployment/web") < y("pods/shop/web-7d9"));
    // The certificates are folded away unless asked for.
    assert!(!l.positions.contains_key("secret/shop/shop-tls"));
    no_overlaps(&l);
    let with = layout_with(
        &g,
        &LayoutOptions {
            certificates: true,
            ..LayoutOptions::default()
        },
    );
    assert!(with.positions.contains_key("secret/shop/shop-tls"));
    no_overlaps(&with);
}

#[test]
fn layout_can_flow_to_the_right() {
    let mut inputs = workloads("shop", "web", 2, 2);
    inputs.ingresses = vec![ingress("shop", "web", "shop.example.com", "web", 80)];
    inputs.ingress_classes = vec![nginx_class()];
    let g = build(&inputs, &Start::Namespace(None), &options());
    let l = layout_with(
        &g,
        &LayoutOptions {
            direction: Direction::Right,
            ..LayoutOptions::default()
        },
    );
    let x = |id: &str| l.positions[id][0];
    assert!(x("entry/shop.example.com") < x("ing/shop/web"));
    assert!(x("ing/shop/web") < x("svc/shop/web"));
    no_overlaps(&l);
}

#[test]
fn many_routes_become_strands_side_by_side() {
    let mut inputs = Inputs::default();
    for name in ["a", "b", "c"] {
        let w = workloads("shop", name, 1, 1);
        inputs.services.extend(w.services);
        inputs.pods.extend(w.pods);
        inputs.deployments.extend(w.deployments);
        inputs.replica_sets.extend(w.replica_sets);
        inputs.ingresses.push(ingress(
            "shop",
            name,
            &format!("{name}.example.com"),
            name,
            80,
        ));
    }
    inputs.ingress_classes = vec![nginx_class()];
    let g = build(&inputs, &Start::Namespace(None), &options());
    let l = layout(&g);
    let x = |id: &str| l.positions[id][0];
    // Each Ingress is right above its own Service, and the strands don't mix.
    for name in ["a", "b", "c"] {
        assert_eq!(
            x(&format!("ing/shop/{name}")),
            x(&format!("svc/shop/{name}")),
            "{}",
            to_text(&g)
        );
    }
    assert!(x("svc/shop/a") < x("svc/shop/b") && x("svc/shop/b") < x("svc/shop/c"));
    no_overlaps(&l);
}

#[test]
fn text_lists_nodes_flow_and_problems() {
    let mut inputs = workloads("shop", "web", 0, 1);
    inputs.ingresses = vec![ingress("shop", "web", "shop.example.com", "web", 80)];
    inputs.ingress_classes = vec![nginx_class()];
    let text = to_text(&build(&inputs, &Start::Namespace(None), &options()));
    assert!(text.contains("Ingress shop/web"));
    assert!(text.contains("shop/web -> shop/web"));
    assert!(text.contains("Problems:"));
}

#[test]
fn a_namespace_keeps_its_paths_and_not_the_siblings_behind_a_shared_gateway() {
    let mut inputs = workloads("shop", "web", 1, 1);
    let other = workloads("blog", "site", 1, 1);
    inputs.services.extend(other.services);
    inputs.pods.extend(other.pods);
    inputs.deployments.extend(other.deployments);
    inputs.replica_sets.extend(other.replica_sets);
    inputs.gateway_classes = vec![envoy_class()];
    inputs.gateways = vec![gateway(
        "infra",
        "edge",
        json!([{"name": "http", "protocol": "HTTP", "port": 80, "allowedRoutes": {"namespaces": {"from": "All"}}}]),
    )];
    inputs.routes = vec![
        (
            "HTTPRoute".into(),
            http_route(
                "shop",
                "web",
                "edge",
                "infra",
                json!([{"name": "web", "port": 80}]),
            ),
        ),
        (
            "HTTPRoute".into(),
            http_route(
                "blog",
                "site",
                "edge",
                "infra",
                json!([{"name": "site", "port": 80}]),
            ),
        ),
    ];
    let g = build(&inputs, &Start::Namespace(Some("shop".into())), &options());
    // The way in is there, and so is the path down to the Pods.
    assert!(g.node("gw/infra/edge").is_some());
    assert!(g.node("route/HTTPRoute/shop/web").is_some());
    assert!(g.node("pods/shop/web-7d9").is_some());
    // The other namespace's route shares the listener, but is not part of this path.
    assert!(g.node("route/HTTPRoute/blog/site").is_none());
    assert!(g.node("svc/blog/site").is_none());
    // All namespaces still shows both.
    let all = build(&inputs, &Start::Namespace(None), &options());
    assert!(all.node("route/HTTPRoute/blog/site").is_some());
}

#[test]
fn a_shared_issuer_does_not_join_the_certificates_of_other_namespaces() {
    let mut inputs = tls_ingress_inputs();
    let ns = inputs.ingresses[0]["metadata"]["namespace"]
        .as_str()
        .unwrap()
        .to_string();
    let g = build(&inputs, &Start::Namespace(Some(ns.clone())), &options());
    let before = g.nodes.len();
    // A second namespace with its own Secret behind the same host class adds nothing here.
    let other = workloads("blog", "site", 1, 1);
    inputs.services.extend(other.services);
    inputs
        .ingresses
        .push(ingress("blog", "site", "blog.example.com", "site", 80));
    let g = build(&inputs, &Start::Namespace(Some(ns)), &options());
    assert_eq!(g.nodes.len(), before);
}

#[test]
fn a_hop_shows_the_state_of_its_certificate_when_the_lane_is_folded() {
    let mut inputs = tls_ingress_inputs();
    inputs
        .certs
        .insert(("shop".into(), "shop-tls".into()), found_cert());
    let g = build(&inputs, &Start::Namespace(None), &options());
    let badge = g.cert_badge("ing/shop/web").expect("a badge");
    assert!(badge.text.starts_with("expires in"), "{}", badge.text);
    assert_eq!(badge.secrets, 1);
    assert!(g.cert_badge("svc/shop/web").is_none());
}

// ---- network policies ----------------------------------------------------------------------

fn controller_pod() -> Arc<Value> {
    arc(
        json!({"metadata": {"namespace": "ingress-nginx", "name": "ingress-nginx-controller-abc",
        "labels": {"app.kubernetes.io/name": "ingress-nginx", "app.kubernetes.io/component": "controller"}}}),
    )
}

fn namespace_object(name: &str) -> Arc<Value> {
    arc(json!({"metadata": {"name": name, "labels": {"kubernetes.io/metadata.name": name}}}))
}

fn shop_with_nginx() -> Inputs {
    let mut inputs = workloads("shop", "web", 1, 1);
    inputs.ingresses = vec![ingress("shop", "web", "shop.example.com", "web", 80)];
    inputs.ingress_classes = vec![nginx_class()];
    inputs.pods.push(controller_pod());
    inputs.namespaces = vec![namespace_object("shop"), namespace_object("ingress-nginx")];
    inputs
}

fn network_policy(name: &str, ingress: Value) -> Arc<Value> {
    arc(json!({
        "metadata": {"namespace": "shop", "name": name},
        "spec": {"podSelector": {"matchLabels": {"app": "web"}}, "policyTypes": ["Ingress"],
                 "ingress": ingress}
    }))
}

fn badge(g: &Graph) -> PolicyBadge {
    found(g, "pods/shop/web-7d9")
        .policy
        .expect("a policy badge")
}

#[test]
fn pods_no_policy_selects_have_no_badge() {
    let inputs = shop_with_nginx();
    let g = build(&inputs, &Start::Namespace(None), &options());
    assert!(found(&g, "pods/shop/web-7d9").policy.is_none());
}

#[test]
fn a_policy_that_lets_the_controller_through_allows() {
    let mut inputs = shop_with_nginx();
    inputs.network_policies = vec![network_policy(
        "allow-ingress",
        json!([{"from": [{"namespaceSelector": {"matchLabels": {"kubernetes.io/metadata.name": "ingress-nginx"}}}],
                "ports": [{"port": 8080}]}]),
    )];
    let g = build(&inputs, &Start::Namespace(None), &options());
    assert_eq!(badge(&g).verdict, PolicyVerdict::Allows, "{}", to_text(&g));
    assert_eq!(g.health(), Health::Ok, "{}", to_text(&g));
    assert!(has_edge(&g, "pods/shop/web-7d9", "np/shop/allow-ingress"));
}

#[test]
fn default_deny_blocks_the_controller() {
    let mut inputs = shop_with_nginx();
    inputs.network_policies = vec![network_policy("default-deny", json!([]))];
    let g = build(&inputs, &Start::Namespace(None), &options());
    assert_eq!(badge(&g).verdict, PolicyVerdict::Blocks);
    assert_eq!(g.health(), Health::Broken);
    assert!(
        g.problems()
            .iter()
            .any(|(_, i)| i.message.contains("blocks traffic from ingress-nginx"))
    );
}

#[test]
fn a_rule_for_another_namespace_or_port_does_not_let_the_controller_through() {
    let mut inputs = shop_with_nginx();
    inputs.network_policies = vec![network_policy(
        "elsewhere",
        json!([{"from": [{"namespaceSelector": {"matchLabels": {"kubernetes.io/metadata.name": "monitoring"}}}]}]),
    )];
    let g = build(&inputs, &Start::Namespace(None), &options());
    assert_eq!(badge(&g).verdict, PolicyVerdict::Blocks);

    // Right source, wrong port (the Service targets 8080).
    inputs.network_policies = vec![network_policy(
        "wrong-port",
        json!([{"from": [{"namespaceSelector": {"matchLabels": {"kubernetes.io/metadata.name": "ingress-nginx"}}}],
                "ports": [{"port": 9000}]}]),
    )];
    let g = build(&inputs, &Start::Namespace(None), &options());
    assert_eq!(badge(&g).verdict, PolicyVerdict::Blocks);
}

#[test]
fn a_pod_selector_alone_means_the_policys_own_namespace() {
    let mut inputs = shop_with_nginx();
    inputs.network_policies = vec![network_policy(
        "same-ns",
        json!([{"from": [{"podSelector": {"matchLabels": {"app.kubernetes.io/name": "ingress-nginx"}}}]}]),
    )];
    // The controller is in another namespace: a bare podSelector doesn't reach it.
    let g = build(&inputs, &Start::Namespace(None), &options());
    assert_eq!(badge(&g).verdict, PolicyVerdict::Blocks);
}

#[test]
fn cidr_rules_are_unsure_not_blocked() {
    let mut inputs = shop_with_nginx();
    inputs.network_policies = vec![network_policy(
        "cidr",
        json!([{"from": [{"ipBlock": {"cidr": "10.0.0.0/8"}}]}]),
    )];
    let g = build(&inputs, &Start::Namespace(None), &options());
    assert_eq!(badge(&g).verdict, PolicyVerdict::Unsure);
    assert_ne!(g.health(), Health::Broken);
}

#[test]
fn an_unknown_controller_is_unsure() {
    let mut inputs = shop_with_nginx();
    inputs.pods.pop();
    inputs.network_policies = vec![network_policy(
        "from-somewhere",
        json!([{"from": [{"namespaceSelector": {"matchLabels": {"kubernetes.io/metadata.name": "ingress-nginx"}}}]}]),
    )];
    let g = build(&inputs, &Start::Namespace(None), &options());
    assert_eq!(badge(&g).verdict, PolicyVerdict::Unsure);
    assert_ne!(g.health(), Health::Broken);
    // A default deny without any allow rule blocks whoever sends.
    inputs.network_policies = vec![network_policy("default-deny", json!([]))];
    let g = build(&inputs, &Start::Namespace(None), &options());
    assert_eq!(badge(&g).verdict, PolicyVerdict::Blocks);
}

fn cilium_policy(name: &str, spec: Value) -> Arc<Value> {
    arc(json!({"metadata": {"namespace": "shop", "name": name}, "spec": spec}))
}

#[test]
fn cilium_policies_select_and_allow_by_endpoints() {
    let mut inputs = shop_with_nginx();
    inputs.cilium_policies = vec![cilium_policy(
        "from-ingress-nginx",
        json!({"endpointSelector": {"matchLabels": {"app": "web"}},
               "ingress": [{"fromEndpoints": [{"matchLabels": {
                   "k8s:io.kubernetes.pod.namespace": "ingress-nginx",
                   "app.kubernetes.io/name": "ingress-nginx"}}],
                   "toPorts": [{"ports": [{"port": "8080", "protocol": "TCP"}]}]}]}),
    )];
    let g = build(&inputs, &Start::Namespace(None), &options());
    assert_eq!(badge(&g).verdict, PolicyVerdict::Allows, "{}", to_text(&g));
    assert!(has_edge(
        &g,
        "pods/shop/web-7d9",
        "cnp/shop/from-ingress-nginx"
    ));

    // The same without the namespace stays in the policy's own namespace: blocked.
    inputs.cilium_policies = vec![cilium_policy(
        "own-namespace",
        json!({"endpointSelector": {"matchLabels": {"app": "web"}},
               "ingress": [{"fromEndpoints": [{"matchLabels": {"app.kubernetes.io/name": "ingress-nginx"}}]}]}),
    )];
    let g = build(&inputs, &Start::Namespace(None), &options());
    assert_eq!(badge(&g).verdict, PolicyVerdict::Blocks);
}

#[test]
fn cilium_deny_rules_win() {
    let mut inputs = shop_with_nginx();
    inputs.cilium_policies = vec![
        cilium_policy(
            "allow-all",
            json!({"endpointSelector": {}, "ingress": [{"fromEntities": ["all"]}]}),
        ),
        arc(json!({"metadata": {"name": "no-nginx"},
            "spec": {"endpointSelector": {"matchLabels": {"app": "web"}},
                     "ingressDeny": [{"fromEndpoints": [{"matchLabels": {
                         "k8s:io.kubernetes.pod.namespace": "ingress-nginx"}}]}]}})),
    ];
    let g = build(&inputs, &Start::Namespace(None), &options());
    assert_eq!(badge(&g).verdict, PolicyVerdict::Blocks);
    assert!(g.node("ccnp/no-nginx").is_some());
}

#[test]
fn cilium_uncertainty_is_never_reported_as_allowed_or_blocked() {
    let nginx = json!({"fromEndpoints": [{"matchLabels": {
        "k8s:io.kubernetes.pod.namespace": "ingress-nginx",
        "app.kubernetes.io/name": "ingress-nginx"}}]});
    let selector = json!({"matchLabels": {"app": "web"}});
    // Only GET /health gets through: not an unconditional allow.
    let mut l7 = nginx.clone();
    l7["toPorts"] = json!([{"ports": [{"port": "8080"}],
        "rules": {"http": [{"method": "GET", "path": "/health"}]}}]);
    let mut inputs = shop_with_nginx();
    inputs.cilium_policies = vec![cilium_policy(
        "l7",
        json!({"endpointSelector": selector, "ingress": [l7]}),
    )];
    let g = build(&inputs, &Start::Namespace(None), &options());
    assert_eq!(badge(&g).verdict, PolicyVerdict::Unsure, "{}", to_text(&g));
    // A deny that might match (a CIDR) beats the allow.
    inputs.cilium_policies = vec![
        cilium_policy(
            "allow",
            json!({"endpointSelector": selector, "ingress": [nginx.clone()]}),
        ),
        cilium_policy(
            "deny-cidr",
            json!({"endpointSelector": selector,
                   "ingressDeny": [{"fromCIDR": ["10.0.0.0/8"]}]}),
        ),
    ];
    let g = build(&inputs, &Start::Namespace(None), &options());
    assert_eq!(badge(&g).verdict, PolicyVerdict::Unsure, "{}", to_text(&g));
    // `enableDefaultDeny.ingress: false`: rules that don't match don't isolate the Pods.
    inputs.cilium_policies = vec![cilium_policy(
        "open",
        json!({"endpointSelector": selector,
               "enableDefaultDeny": {"ingress": false},
               "ingress": [{"fromEndpoints": [{"matchLabels": {"app": "other"}}]}]}),
    )];
    let g = build(&inputs, &Start::Namespace(None), &options());
    let open = g
        .node("pods/shop/web-7d9")
        .and_then(|n| n.policy.as_ref())
        .is_none_or(|p| p.verdict == PolicyVerdict::Open);
    assert!(open, "{}", to_text(&g));
}

#[test]
fn cilium_gateway_traffic_is_the_ingress_entity() {
    let mut inputs = workloads("shop", "web", 1, 1);
    inputs.gateway_classes = vec![arc(json!({"metadata": {"name": "cilium"},
        "spec": {"controllerName": "io.cilium/gateway-controller"},
        "status": {"conditions": [{"type": "Accepted", "status": "True"}]}}))];
    let mut gw = (*gateway(
        "infra",
        "edge",
        json!([{"name": "http", "protocol": "HTTP", "port": 80, "allowedRoutes": {"namespaces": {"from": "All"}}}]),
    ))
    .clone();
    gw["spec"]["gatewayClassName"] = json!("cilium");
    inputs.gateways = vec![arc(gw)];
    inputs.routes = vec![(
        "HTTPRoute".into(),
        http_route(
            "shop",
            "web",
            "edge",
            "infra",
            json!([{"name": "web", "port": 80}]),
        ),
    )];
    inputs.cilium_policies = vec![cilium_policy(
        "from-gateway",
        json!({"endpointSelector": {"matchLabels": {"app": "web"}},
               "ingress": [{"fromEntities": ["ingress"]}]}),
    )];
    let g = build(&inputs, &Start::Namespace(None), &options());
    assert_eq!(badge(&g).verdict, PolicyVerdict::Allows, "{}", to_text(&g));
    inputs.cilium_policies = vec![cilium_policy(
        "only-world",
        json!({"endpointSelector": {"matchLabels": {"app": "web"}},
               "ingress": [{"fromEntities": ["world"]}]}),
    )];
    let g = build(&inputs, &Start::Namespace(None), &options());
    assert_eq!(badge(&g).verdict, PolicyVerdict::Blocks, "{}", to_text(&g));
}

#[test]
fn policies_are_drawn_only_when_asked_for() {
    let mut inputs = shop_with_nginx();
    inputs.network_policies = vec![network_policy("default-deny", json!([]))];
    let g = build(&inputs, &Start::Namespace(None), &options());
    let folded = layout(&g);
    assert!(!folded.positions.contains_key("np/shop/default-deny"));
    let open = layout_with(
        &g,
        &LayoutOptions {
            policies: true,
            ..LayoutOptions::default()
        },
    );
    assert!(open.positions.contains_key("np/shop/default-deny"));
}

// ---- OpenShift routes ----------------------------------------------------------------------

fn os_route(ns: &str, name: &str, host: &str, spec_extra: Value) -> Arc<Value> {
    let mut spec = json!({"host": host, "to": {"kind": "Service", "name": "web", "weight": 100}});
    for (k, v) in spec_extra.as_object().unwrap() {
        spec[k] = v.clone();
    }
    arc(json!({
        "metadata": {"namespace": ns, "name": name},
        "spec": spec,
        "status": {"ingress": [{"host": host, "routerName": "default",
                                "conditions": [{"type": "Admitted", "status": "True"}]}]}
    }))
}

fn pem_of_test_cert() -> String {
    kubyl_kubeconfig_core::certs::pem_from_data(CERT_B64).unwrap()
}

#[test]
fn an_openshift_route_flows_to_the_pods_with_weights() {
    let mut inputs = workloads("shop", "web", 2, 2);
    let canary = workloads("shop", "web-canary", 1, 1);
    inputs.services.extend(canary.services);
    inputs.pods.extend(canary.pods);
    inputs.deployments.extend(canary.deployments);
    inputs.replica_sets.extend(canary.replica_sets);
    inputs.openshift_routes = vec![os_route(
        "shop",
        "web",
        "shop.apps.example.com",
        json!({"path": "/app",
               "alternateBackends": [{"kind": "Service", "name": "web-canary", "weight": 25}],
               "to": {"kind": "Service", "name": "web", "weight": 75}}),
    )];
    let g = build(&inputs, &Start::Namespace(Some("shop".into())), &options());
    assert!(has_edge(
        &g,
        "entry/shop.apps.example.com",
        "osroute/shop/web"
    ));
    assert!(has_edge(&g, "osroute/shop/web", "svc/shop/web"));
    assert!(has_edge(&g, "svc/shop/web", "wl/shop/Deployment/web"));
    let shares: Vec<u8> = g
        .edges
        .iter()
        .filter(|e| e.from == "osroute/shop/web" && e.to.starts_with("svc/"))
        .map(|e| e.weight.unwrap().share)
        .collect();
    assert!(shares.contains(&75) && shares.contains(&25), "{shares:?}");
    let route = found(&g, "osroute/shop/web");
    assert_eq!(route.api_kind, "Route");
    assert_eq!(
        route.controller.as_deref(),
        Some("openshift.io/ingress-to-route")
    );
    assert_eq!(g.health(), Health::Ok, "{}", to_text(&g));
}

#[test]
fn a_route_the_router_refused_or_nobody_admitted_is_flagged() {
    let mut inputs = workloads("shop", "web", 1, 1);
    let refused = arc(json!({
        "metadata": {"namespace": "shop", "name": "taken"},
        "spec": {"host": "a.example.com", "to": {"kind": "Service", "name": "web"}},
        "status": {"ingress": [{"routerName": "default", "conditions": [
            {"type": "Admitted", "status": "False", "reason": "HostAlreadyClaimed",
             "message": "route shop/other already exposes a.example.com"}]}]}
    }));
    let silent = arc(json!({
        "metadata": {"namespace": "shop", "name": "silent"},
        "spec": {"host": "b.example.com", "to": {"kind": "Service", "name": "web"}}
    }));
    inputs.openshift_routes = vec![refused, silent];
    let g = build(&inputs, &Start::Namespace(None), &options());
    let taken = found(&g, "osroute/shop/taken");
    assert_eq!(taken.health(), Health::Broken);
    assert!(
        taken.issues[0]
            .message
            .contains("already exposes a.example.com"),
        "{:?}",
        taken.issues
    );
    assert_eq!(found(&g, "osroute/shop/silent").health(), Health::Warn);
}

#[test]
fn a_target_port_nothing_forwards_to_breaks_the_edge() {
    let mut inputs = workloads("shop", "web", 1, 1);
    inputs.openshift_routes = vec![
        os_route(
            "shop",
            "good",
            "a.example.com",
            json!({"port": {"targetPort": 8080}}),
        ),
        os_route(
            "shop",
            "bad",
            "b.example.com",
            json!({"port": {"targetPort": 9999}}),
        ),
        os_route(
            "shop",
            "named",
            "c.example.com",
            json!({"port": {"targetPort": "http"}}),
        ),
    ];
    let g = build(&inputs, &Start::Namespace(None), &options());
    let broken = |route: &str| {
        g.edges
            .iter()
            .find(|e| e.from == format!("osroute/shop/{route}") && e.to == "svc/shop/web")
            .unwrap()
            .health
            == Health::Broken
    };
    assert!(!broken("good"));
    assert!(broken("bad"));
    assert!(!broken("named"));
}

#[test]
fn an_inline_route_certificate_is_read_without_its_key() {
    let mut inputs = workloads("shop", "web", 1, 1);
    inputs.openshift_routes = vec![
        os_route(
            "shop",
            "secure",
            "shop.example.com",
            json!({"tls": {"termination": "edge",
                           "certificate": pem_of_test_cert(),
                           "key": "-----BEGIN PRIVATE KEY-----\nTOPSECRETKEYMATERIAL\n-----END PRIVATE KEY-----"}}),
        ),
        os_route(
            "shop",
            "elsewhere",
            "other.example.test",
            json!({"tls": {"termination": "reencrypt", "certificate": pem_of_test_cert()}}),
        ),
        os_route(
            "shop",
            "passthrough",
            "pt.example.com",
            json!({"tls": {"termination": "passthrough"}}),
        ),
    ];
    let g = build(&inputs, &Start::Namespace(None), &options());
    let cert = found(&g, "rcert/shop/secure");
    assert_eq!(cert.kind, Kind::Certificate);
    assert!(cert.info.starts_with("expires in"), "{}", cert.info);
    assert_eq!(cert.health(), Health::Ok);
    assert!(has_edge(&g, "osroute/shop/secure", "rcert/shop/secure"));
    // A host the certificate doesn't cover.
    assert!(
        found(&g, "rcert/shop/elsewhere")
            .issues
            .iter()
            .any(|i| i.message.contains("doesn't cover other.example.test"))
    );
    // Passthrough has no certificate at the router.
    assert!(g.node("rcert/shop/passthrough").is_none());
    assert!(g.cert_badge("osroute/shop/secure").is_some());
    let text = to_text(&g);
    assert!(
        !text.contains("TOPSECRETKEYMATERIAL") && !text.contains("PRIVATE KEY"),
        "{text}"
    );
    assert!(!format!("{g:?}").contains("TOPSECRETKEYMATERIAL"));
}

#[test]
fn a_route_can_take_its_certificate_from_a_secret() {
    let mut inputs = workloads("shop", "web", 1, 1);
    inputs.secrets = vec![tls_secret_meta("shop", "route-tls")];
    inputs.secrets_loaded = true;
    inputs
        .certs
        .insert(("shop".into(), "route-tls".into()), found_cert());
    inputs.openshift_routes = vec![os_route(
        "shop",
        "web",
        "shop.example.com",
        json!({"tls": {"termination": "edge", "externalCertificate": {"name": "route-tls"}}}),
    )];
    let g = build(&inputs, &Start::Namespace(None), &options());
    assert!(has_edge(&g, "osroute/shop/web", "secret/shop/route-tls"));
    assert!(found(&g, "secret/shop/route-tls").cert.is_some());
}

#[test]
fn the_openshift_router_pods_are_the_source_for_network_policies() {
    let mut inputs = workloads("shop", "web", 1, 1);
    inputs.openshift_routes = vec![os_route("shop", "web", "shop.example.com", json!({}))];
    inputs.pods.push(arc(json!({"metadata": {
        "namespace": "openshift-ingress", "name": "router-default-abc",
        "labels": {"ingresscontroller.operator.openshift.io/deployment-ingresscontroller": "default"}}})));
    inputs.namespaces = vec![
        namespace_object("shop"),
        arc(json!({"metadata": {"name": "openshift-ingress",
            "labels": {"kubernetes.io/metadata.name": "openshift-ingress",
                       "policy-group.network.openshift.io/ingress": ""}}})),
    ];
    // The policy OpenShift documents for letting the router in.
    inputs.network_policies = vec![network_policy(
        "allow-from-openshift-ingress",
        json!([{"from": [{"namespaceSelector": {"matchLabels": {"policy-group.network.openshift.io/ingress": ""}}}]}]),
    )];
    let g = build(&inputs, &Start::Namespace(None), &options());
    let b = badge(&g);
    assert_eq!(b.verdict, PolicyVerdict::Allows, "{}", to_text(&g));
    assert!(b.text.contains("OpenShift router"), "{}", b.text);

    inputs.network_policies = vec![network_policy("default-deny", json!([]))];
    let g = build(&inputs, &Start::Namespace(None), &options());
    assert_eq!(badge(&g).verdict, PolicyVerdict::Blocks);
}

#[test]
fn a_flow_can_start_from_an_openshift_route() {
    let mut inputs = workloads("shop", "web", 1, 1);
    inputs.openshift_routes = vec![
        os_route("shop", "web", "shop.example.com", json!({})),
        os_route("shop", "other", "other.example.com", json!({})),
    ];
    let start = Start::Object {
        kind: "Route".into(),
        namespace: Some("shop".into()),
        name: "web".into(),
    };
    let g = build(&inputs, &start, &options());
    assert!(g.node("osroute/shop/web").is_some());
    assert!(g.node("osroute/shop/other").is_none());
    assert_eq!(
        found(&g, "osroute/shop/web")
            .target()
            .map(|t| (t.group, t.resource)),
        Some(("route.openshift.io", "routes"))
    );
}

// ---- the URL test --------------------------------------------------------------------------

fn two_ingresses() -> Inputs {
    let mut inputs = workloads("shop", "web", 1, 1);
    let api = workloads("shop", "api", 1, 1);
    inputs.services.extend(api.services);
    inputs.pods.extend(api.pods);
    inputs.deployments.extend(api.deployments);
    inputs.replica_sets.extend(api.replica_sets);
    inputs.ingress_classes = vec![nginx_class()];
    inputs.ingresses = vec![arc(json!({
        "metadata": {"namespace": "shop", "name": "site"},
        "spec": {"ingressClassName": "nginx", "rules": [{"host": "shop.example.com", "http": {"paths": [
            {"path": "/", "pathType": "Prefix",
             "backend": {"service": {"name": "web", "port": {"number": 80}}}},
            {"path": "/api", "pathType": "Prefix",
             "backend": {"service": {"name": "api", "port": {"number": 80}}}},
            {"path": "/api/health", "pathType": "Exact",
             "backend": {"service": {"name": "web", "port": {"number": 80}}}}]}}]}
    }))];
    inputs
}

fn served(t: &Trace) -> Vec<String> {
    t.serving().map(|m| m.target.clone()).collect()
}

#[test]
fn the_longest_path_of_the_host_serves_the_request() {
    let g = build(&two_ingresses(), &Start::Namespace(None), &options());
    let t = trace(&g, "https://shop.example.com/api/v1/items?x=1");
    assert_eq!(served(&t), ["svc/shop/api"], "{t:?}");
    // The `/` rule matches too, but loses.
    assert!(
        t.matches
            .iter()
            .any(|m| !m.serves && m.target == "svc/shop/web")
    );
    let serving = t.serving().next().unwrap();
    assert!(
        serving
            .nodes
            .contains(&"entry/shop.example.com".to_string())
    );
    assert!(serving.nodes.contains(&"pods/shop/api-7d9".to_string()));
    assert!(!serving.nodes.contains(&"svc/shop/web".to_string()));

    assert_eq!(
        served(&trace(&g, "shop.example.com/about")),
        ["svc/shop/web"]
    );
    // An exact path beats the prefix, and `/api/health/x` is not it.
    assert_eq!(
        served(&trace(&g, "shop.example.com/api/health")),
        ["svc/shop/web"]
    );
    assert_eq!(
        served(&trace(&g, "shop.example.com/api/health/x")),
        ["svc/shop/api"]
    );
}

#[test]
fn a_request_nobody_claims_says_why() {
    let g = build(&two_ingresses(), &Start::Namespace(None), &options());
    let t = trace(&g, "nobody.example.org/x");
    assert!(t.matches.is_empty());
    assert!(
        t.notes[0].contains("Nothing claims the host nobody.example.org"),
        "{:?}",
        t.notes
    );
    assert!(!trace(&g, "").notes.is_empty());
}

#[test]
fn a_blocking_policy_on_the_path_is_reported() {
    let mut inputs = two_ingresses();
    inputs.pods.push(controller_pod());
    inputs.namespaces = vec![namespace_object("shop"), namespace_object("ingress-nginx")];
    inputs.network_policies = vec![arc(json!({
        "metadata": {"namespace": "shop", "name": "deny-api"},
        "spec": {"podSelector": {"matchLabels": {"app": "api"}}, "policyTypes": ["Ingress"]}
    }))];
    let g = build(&inputs, &Start::Namespace(None), &options());
    let blocked = trace(&g, "shop.example.com/api");
    let m = blocked.serving().next().unwrap();
    assert!(m.blocked, "{m:?}");
    assert!(
        m.problems
            .iter()
            .any(|(h, p)| *h == Health::Broken && p.contains("Network policy blocks"))
    );
    let fine = trace(&g, "shop.example.com/");
    assert!(!fine.serving().next().unwrap().blocked);
}

#[test]
fn gateway_routes_match_by_hostname_and_path() {
    let mut inputs = workloads("shop", "web", 1, 1);
    inputs.gateway_classes = vec![envoy_class()];
    inputs.gateways = vec![gateway(
        "infra",
        "edge",
        json!([{"name": "http", "protocol": "HTTP", "port": 80, "allowedRoutes": {"namespaces": {"from": "All"}}}]),
    )];
    inputs.routes = vec![(
        "HTTPRoute".into(),
        http_route(
            "shop",
            "web",
            "edge",
            "infra",
            json!([{"name": "web", "port": 80}]),
        ),
    )];
    let g = build(&inputs, &Start::Namespace(None), &options());
    // The route takes `/api` on shop.example.com.
    let t = trace(&g, "http://shop.example.com/api/orders");
    let m = t.serving().next().unwrap_or_else(|| panic!("{t:?}"));
    assert_eq!(m.route, "route/HTTPRoute/shop/web");
    assert!(m.nodes.contains(&"lis/infra/edge/http".to_string()));
    assert!(m.nodes.contains(&"gw/infra/edge".to_string()));
    // Another host or another path doesn't reach it.
    assert!(trace(&g, "other.example.com/api").matches.is_empty());
    let t = trace(&g, "shop.example.com/elsewhere");
    assert!(t.matches.is_empty());
    assert!(
        t.notes[0].contains("no rule takes the path /elsewhere"),
        "{:?}",
        t.notes
    );
}

#[test]
fn rules_that_need_more_than_the_path_are_alternatives() {
    let mut inputs = workloads("shop", "web", 1, 1);
    inputs.gateway_classes = vec![envoy_class()];
    inputs.gateways = vec![gateway(
        "infra",
        "edge",
        json!([{"name": "http", "protocol": "HTTP", "port": 80, "allowedRoutes": {"namespaces": {"from": "All"}}}]),
    )];
    let mut route = (*http_route(
        "shop",
        "web",
        "edge",
        "infra",
        json!([{"name": "web", "port": 80}]),
    ))
    .clone();
    route["spec"]["rules"][0]["matches"] = json!([
        {"path": {"type": "PathPrefix", "value": "/api"}, "headers": [{"name": "x-canary", "value": "1"}]}
    ]);
    inputs.routes = vec![("HTTPRoute".into(), arc(route))];
    let g = build(&inputs, &Start::Namespace(None), &options());
    let t = trace(&g, "shop.example.com/api");
    assert_eq!(t.serving().count(), 0);
    assert!(t.matches[0].note.contains("x-canary=1"), "{:?}", t.matches);
}

#[test]
fn an_openshift_route_takes_its_host_and_path_prefix() {
    let mut inputs = workloads("shop", "web", 1, 1);
    inputs.openshift_routes = vec![os_route(
        "shop",
        "web",
        "shop.apps.example.com",
        json!({"path": "/app"}),
    )];
    let g = build(&inputs, &Start::Namespace(None), &options());
    assert_eq!(
        served(&trace(&g, "https://shop.apps.example.com/app/x")),
        ["svc/shop/web"]
    );
    assert!(trace(&g, "shop.apps.example.com/other").matches.is_empty());
}

#[test]
fn a_block_for_one_way_in_does_not_color_another() {
    // `web` is served by ingress-nginx (allowed) and by a Gateway's Envoy proxy (blocked).
    let mut inputs = two_ingresses();
    inputs.pods.push(controller_pod());
    inputs.pods.push(arc(json!({"metadata": {
        "namespace": "infra", "name": "envoy-edge-1",
        "labels": {"gateway.envoyproxy.io/owning-gateway-name": "edge",
                   "gateway.envoyproxy.io/owning-gateway-namespace": "infra"}}})));
    inputs.namespaces = vec![
        namespace_object("shop"),
        namespace_object("ingress-nginx"),
        namespace_object("infra"),
    ];
    inputs.gateway_classes = vec![envoy_class()];
    inputs.gateways = vec![gateway(
        "infra",
        "edge",
        json!([{"name": "http", "protocol": "HTTP", "port": 80, "allowedRoutes": {"namespaces": {"from": "All"}}}]),
    )];
    inputs.routes = vec![(
        "HTTPRoute".into(),
        http_route(
            "shop",
            "web",
            "edge",
            "infra",
            json!([{"name": "web", "port": 80}]),
        ),
    )];
    inputs.network_policies = vec![network_policy(
        "only-nginx",
        json!([{"from": [{"namespaceSelector": {"matchLabels": {"kubernetes.io/metadata.name": "ingress-nginx"}}}]}]),
    )];
    let g = build(&inputs, &Start::Namespace(None), &options());
    // Through the Ingress the Pods are reachable; through the Gateway they are not.
    let via_ingress = trace(&g, "shop.example.com/about");
    assert!(
        !via_ingress.serving().next().unwrap().blocked,
        "{via_ingress:?}"
    );
    let via_gateway = trace(&g, "http://shop.example.com/api/x");
    let m = via_gateway
        .serving()
        .find(|m| m.route.starts_with("route/HTTPRoute"))
        .expect("the gateway route serves it");
    assert!(m.blocked, "{m:?}");
    assert!(
        m.problems
            .iter()
            .any(|(_, p)| p.contains("Envoy proxy of") && p.contains("/edge"))
    );
    assert_eq!(m.blocked_at, ["pods/shop/web-7d9"]);
}

#[test]
fn tcp_routes_do_not_answer_an_http_request() {
    let mut inputs = workloads("shop", "db", 1, 1);
    inputs.gateway_classes = vec![envoy_class()];
    inputs.gateways = vec![gateway(
        "shop",
        "edge",
        json!([{"name": "tcp", "protocol": "TCP", "port": 9000, "allowedRoutes": {"kinds": [{"kind": "TCPRoute"}]}}]),
    )];
    inputs.routes = vec![(
        "TCPRoute".into(),
        arc(json!({
            "metadata": {"namespace": "shop", "name": "tcp"},
            "spec": {"parentRefs": [{"name": "edge", "sectionName": "tcp"}],
                     "rules": [{"backendRefs": [{"name": "db", "port": 80}]}]}
        })),
    )];
    let g = build(&inputs, &Start::Namespace(None), &options());
    assert!(trace(&g, "anything.example.com/").matches.is_empty());
}

// ---- protocols and ports in the URL test ---------------------------------------------------

/// A Gateway with an HTTP, an HTTPS, a gRPC-capable, a TCP, a UDP and a TLS listener, and a
/// route of every kind to one Service.
fn every_protocol() -> Inputs {
    let mut inputs = workloads("shop", "web", 1, 1);
    inputs.gateway_classes = vec![envoy_class()];
    inputs.gateways = vec![gateway(
        "shop",
        "edge",
        json!([
            {"name": "http", "protocol": "HTTP", "port": 80, "allowedRoutes": {"namespaces": {"from": "All"}}},
            {"name": "https", "protocol": "HTTPS", "port": 443, "hostname": "*.example.com",
             "tls": {"mode": "Terminate", "certificateRefs": [{"name": "edge-tls"}]},
             "allowedRoutes": {"namespaces": {"from": "All"}}},
            {"name": "tcp", "protocol": "TCP", "port": 9000,
             "allowedRoutes": {"kinds": [{"kind": "TCPRoute"}]}},
            {"name": "udp", "protocol": "UDP", "port": 5353,
             "allowedRoutes": {"kinds": [{"kind": "UDPRoute"}]}},
            {"name": "tls", "protocol": "TLS", "port": 8443, "hostname": "sni.example.com",
             "tls": {"mode": "Passthrough"},
             "allowedRoutes": {"kinds": [{"kind": "TLSRoute"}]}}
        ]),
    )];
    let parent = |section: &str| json!([{"name": "edge", "sectionName": section}]);
    let status = |section: &str| {
        json!({"parents": [{"parentRef": {"name": "edge", "sectionName": section},
            "conditions": [{"type": "Accepted", "status": "True"}, {"type": "ResolvedRefs", "status": "True"}]}]})
    };
    let route = |kind: &str, name: &str, section: &str, spec: Value| {
        let mut spec = spec;
        spec["parentRefs"] = parent(section);
        (
            kind.to_string(),
            arc(
                json!({"metadata": {"namespace": "shop", "name": name}, "spec": spec,
                       "status": status(section)}),
            ),
        )
    };
    inputs.routes = vec![
        route(
            "HTTPRoute",
            "web",
            "https",
            json!({"hostnames": ["shop.example.com"],
                   "rules": [{"matches": [{"path": {"type": "PathPrefix", "value": "/"}}],
                              "backendRefs": [{"name": "web", "port": 80}]}]}),
        ),
        route(
            "GRPCRoute",
            "rpc",
            "https",
            json!({"hostnames": ["rpc.example.com"],
                   "rules": [
                       {"matches": [{"method": {"service": "pkg.Orders", "method": "Create"}}],
                        "backendRefs": [{"name": "web", "port": 80}]},
                       {"matches": [{"method": {"service": "pkg.Orders"}}],
                        "backendRefs": [{"name": "web", "port": 80}]}]}),
        ),
        route(
            "TCPRoute",
            "db",
            "tcp",
            json!({"rules": [{"backendRefs": [{"name": "web", "port": 80}]}]}),
        ),
        route(
            "UDPRoute",
            "dns",
            "udp",
            json!({"rules": [{"backendRefs": [{"name": "web", "port": 80}]}]}),
        ),
        route(
            "TLSRoute",
            "sni",
            "tls",
            json!({"hostnames": ["sni.example.com"],
                   "rules": [{"backendRefs": [{"name": "web", "port": 80}]}]}),
        ),
    ];
    inputs
}

fn route_of(t: &Trace) -> Vec<String> {
    t.serving().map(|m| m.route.clone()).collect()
}

fn with(protocol: Protocol, port: Option<u16>) -> TraceOptions {
    TraceOptions { protocol, port }
}

#[test]
fn the_scheme_picks_the_protocol() {
    let r = trace::parse("grpcs://rpc.example.com:8443/pkg.Orders/Create").unwrap();
    assert_eq!(
        (r.protocol, r.secure, r.port),
        (Protocol::Grpc, Some(true), Some(8443))
    );
    let r = trace::parse("tcp://db.example.com:5432").unwrap();
    assert_eq!((r.protocol, r.port), (Protocol::Tcp, Some(5432)));
    assert!(trace::parse("ftp://x.example.com").is_err());
    assert_eq!(trace::parse("[::1]:8080/x").unwrap().port, Some(8080));
}

#[test]
fn http_and_grpc_requests_find_their_routes() {
    let g = build(&every_protocol(), &Start::Namespace(None), &options());
    assert_eq!(
        route_of(&trace(&g, "https://shop.example.com/cart")),
        ["route/HTTPRoute/shop/web"]
    );
    // A plain host asks for web traffic: HTTP and gRPC.
    assert_eq!(
        route_of(&trace(&g, "shop.example.com/cart")),
        ["route/HTTPRoute/shop/web"]
    );
    // gRPC: the exact method beats the service prefix.
    let t = trace_with(
        &g,
        "rpc.example.com/pkg.Orders/Create",
        &with(Protocol::Grpc, None),
    );
    assert_eq!(route_of(&t), ["route/GRPCRoute/shop/rpc"], "{t:?}");
    assert_eq!(t.serving().next().unwrap().rule, "= /pkg.Orders/Create");
    let t = trace_with(
        &g,
        "rpc.example.com/pkg.Orders/List",
        &with(Protocol::Grpc, None),
    );
    assert_eq!(t.serving().next().unwrap().rule, "/pkg.Orders");
    // gRPC asked of an HTTP-only host finds nothing, and says why.
    let t = trace_with(&g, "shop.example.com/x", &with(Protocol::Grpc, None));
    assert!(t.matches.is_empty());
    assert!(t.notes[0].contains("but not for gRPC"), "{:?}", t.notes);
}

#[test]
fn tcp_and_udp_are_found_by_port() {
    let g = build(&every_protocol(), &Start::Namespace(None), &options());
    let t = trace(&g, "tcp://anything.example.com:9000");
    assert_eq!(route_of(&t), ["route/TCPRoute/shop/db"], "{t:?}");
    assert!(
        t.serving()
            .next()
            .unwrap()
            .nodes
            .contains(&"lis/shop/edge/tcp".to_string())
    );
    // Without a port every TCP listener's route answers; the wrong port finds none.
    assert_eq!(
        route_of(&trace_with(&g, "db", &with(Protocol::Tcp, None))),
        ["route/TCPRoute/shop/db"]
    );
    let t = trace_with(&g, "db", &with(Protocol::Tcp, Some(9999)));
    assert!(t.matches.is_empty());
    assert!(
        t.notes[0].contains("listener tcp is on port 9000"),
        "{:?}",
        t.notes
    );
    // UDP never lands on a TCP route, nor TCP on a UDP one.
    assert_eq!(
        route_of(&trace_with(&g, "dns", &with(Protocol::Udp, Some(5353)))),
        ["route/UDPRoute/shop/dns"]
    );
    assert!(
        trace_with(&g, "dns", &with(Protocol::Udp, Some(9000)))
            .matches
            .is_empty()
    );
    assert!(
        trace_with(&g, "dns", &with(Protocol::Tcp, Some(5353)))
            .matches
            .is_empty()
    );
}

#[test]
fn tls_is_matched_by_server_name_and_a_port_must_fit_the_listener() {
    let g = build(&every_protocol(), &Start::Namespace(None), &options());
    let t = trace(&g, "tls://sni.example.com:8443");
    assert_eq!(route_of(&t), ["route/TLSRoute/shop/sni"], "{t:?}");
    assert!(trace(&g, "tls://other.example.com:8443").matches.is_empty());
    // The HTTPS listener is on 443; 8443 is the TLS one.
    assert_eq!(
        route_of(&trace(&g, "https://shop.example.com:443/")),
        ["route/HTTPRoute/shop/web"]
    );
    let t = trace(&g, "https://shop.example.com:8443/");
    assert!(t.matches.is_empty(), "{t:?}");
}

#[test]
fn http_to_an_https_only_listener_is_not_answered() {
    let g = build(&every_protocol(), &Start::Namespace(None), &options());
    // The route sits on the HTTPS listener: plain http doesn't reach it.
    let t = trace(&g, "http://shop.example.com/");
    assert!(t.matches.is_empty(), "{t:?}");
    assert!(t.notes[0].contains("takes HTTPS only"), "{:?}", t.notes);
}

#[test]
fn ingresses_and_routes_are_served_on_80_and_443() {
    let g = build(&two_ingresses(), &Start::Namespace(None), &options());
    assert!(
        !trace(&g, "https://shop.example.com:443/")
            .matches
            .is_empty()
    );
    assert!(!trace(&g, "http://shop.example.com:80/").matches.is_empty());
    assert!(trace(&g, "https://shop.example.com:80/").matches.is_empty());
    let t = trace(&g, "shop.example.com:8080/");
    assert!(t.matches.is_empty());
    assert!(
        t.notes[0].contains("ports 80 and 443, not 8080"),
        "{:?}",
        t.notes
    );
    // TCP isn't something an Ingress does.
    assert!(
        trace_with(&g, "shop.example.com", &with(Protocol::Tcp, None))
            .matches
            .is_empty()
    );
}

#[test]
fn a_namespace_that_is_not_visible_is_unknown_not_empty() {
    let mut inputs = shop_with_nginx();
    // The controller's Namespace object isn't among the inputs.
    inputs.namespaces = vec![namespace_object("shop")];
    inputs.network_policies = vec![network_policy(
        "by-label",
        json!([{"from": [{"namespaceSelector": {"matchExpressions": [
            {"key": "team", "operator": "NotIn", "values": ["restricted"]}]}}]}]),
    )];
    let g = build(&inputs, &Start::Namespace(None), &options());
    assert_eq!(badge(&g).verdict, PolicyVerdict::Unsure, "{}", to_text(&g));
}

#[test]
fn cilium_l7_and_denies_stay_visible_without_default_deny() {
    let selector = json!({"matchLabels": {"app": "web"}});
    let mut inputs = shop_with_nginx();
    // A deny that might match is the only policy.
    inputs.cilium_policies = vec![cilium_policy(
        "deny-cidr",
        json!({"endpointSelector": selector, "ingressDeny": [{"fromCIDR": ["10.0.0.0/8"]}]}),
    )];
    let g = build(&inputs, &Start::Namespace(None), &options());
    assert_eq!(badge(&g).verdict, PolicyVerdict::Unsure, "{}", to_text(&g));
    // L7 rules on the port of the Service, with default deny turned off.
    inputs.cilium_policies = vec![cilium_policy(
        "l7",
        json!({"endpointSelector": selector, "enableDefaultDeny": {"ingress": false},
               "ingress": [{"toPorts": [{"ports": [{"port": "8080"}],
                   "rules": {"http": [{"method": "GET", "path": "/health"}]}}]}]}),
    )];
    let g = build(&inputs, &Start::Namespace(None), &options());
    assert_eq!(badge(&g).verdict, PolicyVerdict::Unsure, "{}", to_text(&g));
}

#[test]
fn cilium_l7_belongs_to_the_clause_of_its_port() {
    let selector = json!({"matchLabels": {"app": "web"}});
    let mut inputs = shop_with_nginx();
    // 8080 is open; only 9090 is limited to GET /health.
    inputs.cilium_policies = vec![cilium_policy(
        "ports",
        json!({"endpointSelector": selector, "ingress": [{"toPorts": [
            {"ports": [{"port": "8080"}]},
            {"ports": [{"port": "9090"}],
             "rules": {"http": [{"method": "GET", "path": "/health"}]}}]}]}),
    )];
    let g = build(&inputs, &Start::Namespace(None), &options());
    assert_eq!(badge(&g).verdict, PolicyVerdict::Allows, "{}", to_text(&g));
}

fn host_route(name: &str, host: &str, service: &str) -> (String, Arc<Value>) {
    (
        "HTTPRoute".into(),
        arc(json!({
            "metadata": {"namespace": "shop", "name": name},
            "spec": {"parentRefs": [{"name": "edge", "namespace": "shop"}],
                     "hostnames": [host],
                     "rules": [{"matches": [{"path": {"type": "PathPrefix", "value": "/"}}],
                                "backendRefs": [{"name": service, "port": 80}]}]},
            "status": {"parents": [{"parentRef": {"name": "edge", "namespace": "shop"},
                                    "conditions": [{"type": "Accepted", "status": "True"},
                                                   {"type": "ResolvedRefs", "status": "True"}]}]}
        })),
    )
}

#[test]
fn an_exact_route_host_beats_a_wildcard_one_behind_the_same_listener() {
    let mut inputs = two_ingresses();
    inputs.ingresses.clear();
    inputs.gateway_classes = vec![envoy_class()];
    inputs.gateways = vec![gateway(
        "shop",
        "edge",
        json!([{"name": "http", "protocol": "HTTP", "port": 80, "hostname": "shop.example.com"}]),
    )];
    inputs.routes = vec![
        host_route("any", "*.example.com", "web"),
        host_route("exact", "shop.example.com", "api"),
    ];
    let g = build(&inputs, &Start::Namespace(None), &options());
    let t = trace(&g, "http://shop.example.com/x");
    assert_eq!(served(&t), ["svc/shop/api"], "{t:?}");
    // The listener doesn't take other names of the wildcard.
    let t = trace(&g, "http://blog.example.com/x");
    assert!(served(&t).is_empty(), "{t:?}");
}
