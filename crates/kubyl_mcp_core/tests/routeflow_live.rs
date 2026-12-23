//! `route_flow` against the kind cluster of `script/routeflow-dev.sh`: ingress-nginx, Envoy
//! Gateway, cert-manager, Prometheus and the `shop` namespace. Ignored by default. Then:
//!
//! ```sh
//! script/routeflow-dev.sh
//! kind get kubeconfig --name kubyl-routeflow > /tmp/routeflow.kubeconfig
//! KUBYL_TEST_KUBECONFIG=/tmp/routeflow.kubeconfig KUBYL_TEST_CONTEXT=kind-kubyl-routeflow \
//!   cargo test -p kubyl_mcp_core --test routeflow_live -- --ignored --nocapture
//! ```
#![cfg(unix)]

use std::sync::Arc;

use kube::config::{KubeConfigOptions, Kubeconfig};
use kube::{Client, Config};
use kubyl_mcp_core::tools::{self, ToolContext};
use kubyl_metrics_core::prometheus::{PromClient, Target};
use serde_json::json;

async fn context(prometheus: bool) -> ToolContext {
    let path = std::env::var("KUBYL_TEST_KUBECONFIG").expect("set KUBYL_TEST_KUBECONFIG");
    let name = std::env::var("KUBYL_TEST_CONTEXT").unwrap_or("kind-kubyl-routeflow".into());
    let config = Config::from_custom_kubeconfig(
        Kubeconfig::read_from(path).unwrap(),
        &KubeConfigOptions {
            context: Some(name.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let client = Client::try_from(config).unwrap();
    let discovery = kubyl_kube_core::discovery::discover(&client).await.unwrap();
    ToolContext {
        cluster: Some(kubyl_base::ClusterId::new(name.as_str())),
        cluster_name: name,
        prometheus: prometheus.then(|| {
            PromClient::new(
                client.clone(),
                Target::service("monitoring", "kube-prometheus-stack-prometheus", "9090"),
            )
        }),
        client: Some(client),
        discovery: Some(Arc::new(discovery)),
        namespace: Some("shop".into()),
        max_output: 256 * 1024,
        log_lines: 50,
        ..ToolContext::default()
    }
}

async fn flow(context: &ToolContext, args: serde_json::Value) -> String {
    let out = tools::call(context, "route_flow", &args).await;
    assert!(!out.is_error, "{}", out.text);
    println!("{}", out.text);
    out.text
}

#[tokio::test]
#[ignore = "needs the cluster of script/routeflow-dev.sh"]
async fn the_shop_flows_from_the_ingresses_to_the_pods() {
    let context = context(false).await;
    let text = flow(&context, json!({})).await;

    // The healthy Ingress goes all the way to the Pods and its certificate is read.
    assert!(text.contains("Ingress shop/web"), "{text}");
    assert!(text.contains("shop/web -> shop/web"), "{text}");
    assert!(text.contains("Secret shop/shop-tls"), "{text}");
    assert!(text.contains("Certificate shop/shop-tls"), "{text}");
    assert!(text.contains("Issuer selfsigned"), "{text}");
    assert!(text.contains("Pod shop/web-"), "{text}");

    // What is broken is named: no endpoints, a missing Service, a missing port.
    assert!(text.contains("Service shop/stuck"), "{text}");
    assert!(text.contains("doesn't exist"), "{text}");
    assert!(text.contains("has no port 9999"), "{text}");

    // The expiring certificate that misses a host.
    assert!(text.contains("Secret shop/soon-tls"), "{text}");
    assert!(text.contains("expires on"), "{text}");
    assert!(text.contains("doesn't cover other.example.test"), "{text}");

    // The Gateway, its listeners and every route kind.
    assert!(text.contains("Gateway shop/edge"), "{text}");
    assert!(text.contains("Listener shop/https"), "{text}");
    assert!(text.contains("HTTPRoute shop/web"), "{text}");
    assert!(text.contains("GRPCRoute shop/grpc"), "{text}");
    assert!(text.contains("TCPRoute shop/tcp"), "{text}");
    assert!(text.contains("weight 90 = 90%"), "{text}");
    assert!(text.contains("weight 10 = 10%"), "{text}");

    // The cross-namespace backend has no ReferenceGrant.
    assert!(text.contains("ReferenceGrant"), "{text}");

    // OpenShift Routes (the CRD only; the status is patched in by the script): a canary split
    // with a certificate from a Secret, one the router refused, one with an inline certificate
    // and a named target port nothing forwards to.
    assert!(text.contains("Route shop/os-web"), "{text}");
    assert!(text.contains("weight 80 = 80%"), "{text}");
    assert!(text.contains("didn't admit this route"), "{text}");
    assert!(
        text.contains("already exposes taken.apps.example.test"),
        "{text}"
    );
    assert!(text.contains("has no port that targets nope"), "{text}");
    assert!(
        text.contains("in the Route (spec.tls.certificate)"),
        "{text}"
    );

    // The NetworkPolicies: default deny blocks the canary, api only takes ingress-nginx (so the
    // Envoy proxy of the Gateway is blocked), a CIDR rule can't be judged.
    assert!(
        text.contains("NetworkPolicy shop/canary-default-deny"),
        "{text}"
    );
    assert!(
        text.contains("Network policy blocks traffic from Envoy proxy of shop/edge"),
        "{text}"
    );
    assert!(text.contains("allows ingress-nginx"), "{text}");
    assert!(
        text.contains("blocked from Envoy proxy of shop/edge"),
        "{text}"
    );
    assert!(text.contains("unsure for"), "{text}");

    // No key material, ever.
    assert!(!text.contains("PRIVATE KEY"), "{text}");
    assert!(!text.contains("BEGIN CERTIFICATE"), "{text}");
}

#[tokio::test]
#[ignore = "needs the cluster of script/routeflow-dev.sh"]
async fn a_flow_starts_from_one_object() {
    let context = context(false).await;
    let text = flow(&context, json!({"kind": "svc", "name": "web"})).await;
    assert!(text.contains("Service shop/web"), "{text}");
    // Both the Ingress and the HTTPRoute point at it.
    assert!(text.contains("Ingress shop/web"), "{text}");
    assert!(text.contains("HTTPRoute shop/web"), "{text}");
    // Another Service's Ingress isn't part of it.
    assert!(!text.contains("Ingress shop/broken") || text.contains("shop/broken -> shop/web"));
}

#[tokio::test]
#[ignore = "needs the cluster of script/routeflow-dev.sh (a couple of minutes of traffic)"]
async fn traffic_numbers_come_from_the_controllers() {
    let context = context(true).await;
    let text = flow(&context, json!({})).await;
    // The numbers sit under the node they belong to: find the block of a node by its header.
    let traffic_of = |header: &str| -> Option<String> {
        let block = text.split_once(header)?.1;
        let block = block.split("\n\n").next().unwrap_or(block);
        block
            .lines()
            .skip(1)
            .take_while(|l| l.starts_with("    "))
            .find(|l| l.contains("traffic:"))
            .map(str::to_string)
    };
    // ingress-nginx: per Ingress (the load generator hits it with 308s and 503s).
    let nginx = traffic_of("Ingress shop/broken").expect("ingress-nginx numbers on shop/broken");
    assert!(nginx.contains("req/s"), "{nginx}");
    assert!(nginx.contains("5xx"), "{nginx}");
    // Envoy Gateway: per route.
    let envoy = traffic_of("HTTPRoute shop/web").expect("Envoy numbers on the HTTPRoute");
    assert!(
        envoy.contains("req/s") && !envoy.contains("service-wide"),
        "{envoy}"
    );
    // Traefik: per Service, so the Service says so.
    let traefik = traffic_of("Service shop/web [").expect("numbers on Service shop/web");
    assert!(traefik.contains("service-wide"), "{traefik}");
}

#[tokio::test]
#[ignore = "needs the cluster of script/routeflow-dev.sh"]
async fn a_url_is_followed_to_the_pods() {
    let context = context(false).await;
    // `/api` of the `web` Ingress goes to the `api` Service, and its policy lets nginx in.
    let text = flow(&context, json!({"url": "https://shop.example.test/api/v1"})).await;
    assert!(text.contains("Served by Ingress shop/web"), "{text}");
    assert!(text.contains("-> Service shop/api"), "{text}");
    assert!(
        text.contains("Pod shop/api-") || text.contains("Pods shop/api"),
        "{text}"
    );
    assert!(!text.contains("BLOCKED"), "{text}");
    // The root goes to `web`, and `/api` of the Gateway's host doesn't exist.
    let text = flow(&context, json!({"url": "shop.example.test/"})).await;
    assert!(text.contains("-> Service shop/web"), "{text}");
    // The OpenShift Route.
    let text = flow(&context, json!({"url": "os.apps.example.test/anything"})).await;
    assert!(text.contains("Served by Route shop/os-web"), "{text}");
    // Through the Gateway 10% go to the canary, whose Pods a default-deny policy shuts.
    let text = flow(&context, json!({"url": "http://gw.example.test/"})).await;
    assert!(text.contains("Served by HTTPRoute shop/web"), "{text}");
    assert!(text.contains("BLOCKED by a network policy"), "{text}");
    // Other protocols: gRPC by service and method, TCP by listener port.
    let text = flow(
        &context,
        json!({"url": "grpcs://grpc.example.test/shop.Checkout/Pay"}),
    )
    .await;
    assert!(text.contains("Served by GRPCRoute shop/grpc"), "{text}");
    let text = flow(
        &context,
        json!({"url": "grpc.example.test/shop.Checkout/Pay", "protocol": "grpc"}),
    )
    .await;
    assert!(text.contains("Served by GRPCRoute shop/grpc"), "{text}");
    let text = flow(&context, json!({"url": "tcp://any.example.test:9000"})).await;
    assert!(text.contains("Served by TCPRoute shop/tcp"), "{text}");
    assert!(text.contains("-> Service shop/db"), "{text}");
    let text = flow(
        &context,
        json!({"url": "db.example.test", "protocol": "tcp", "port": 9001}),
    )
    .await;
    assert!(text.contains("listener tcp is on port 9000"), "{text}");
    let out = tools::call(
        &context,
        "route_flow",
        &json!({"url": "x.example.test", "protocol": "ftp"}),
    )
    .await;
    assert!(
        out.is_error && out.text.contains("isn't a protocol"),
        "{}",
        out.text
    );
    // Nothing claims this host.
    let text = flow(&context, json!({"url": "nobody.example.org"})).await;
    assert!(text.contains("Nothing claims the host"), "{text}");
}
