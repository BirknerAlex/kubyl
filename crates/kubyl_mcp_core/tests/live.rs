//! Every agent tool against a real cluster (kind), through Kubyl's MCP server over HTTP, with the
//! real `helm`. Ignored by default. Then:
//!
//! ```sh
//! eval "$(script/agent-tools-dev.sh --env)"
//! cargo test -p kubyl_mcp_core --test live -- --ignored --nocapture --test-threads=1
//! ```
//!
//! `script/agent-tools-dev.sh` sets up the namespace `agenttest` it expects: Deployments `web`
//! (two revisions, a PodDisruptionBudget) and `crashy`, Pod `admin-demo` (httpd on 9090),
//! CronJob `report` and the Helm release `demo`. Port-forwards are real (through the API
//! server); the approval is automatic and recorded. The changing test really changes the
//! cluster (rolls back, drains, evicts), so run it on a throwaway cluster only.
#![cfg(unix)]

mod common;

use std::sync::Arc;

use common::Recording;
use http_body_util::{BodyExt as _, Full};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use k8s_openapi::api::core::v1::Pod;
use kube::config::{KubeConfigOptions, Kubeconfig};
use kube::{Api, Client, Config};
use kubyl_helm_core::cli::{self, Probe};
use kubyl_kube_core::cli::CliTarget;
use kubyl_mcp_core::approval::{Decision, Proposal};
use kubyl_mcp_core::handler::{Scope, ToolsHandler, Writes};
use kubyl_mcp_core::helm::HelmAccess;
use kubyl_mcp_core::server::{McpServer, ServeOptions, serve};
use kubyl_mcp_core::tools::ToolContext;
use kubyl_portforward_core::reach::{Reach, ReachTarget, Reached};
use kubyl_portforward_core::resolve;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::watch;

/// A real port-forward through the API server to the Pod the target resolves to.
struct LiveReach;

impl Reach for LiveReach {
    fn reach(
        &self,
        _: kubyl_portforward_core::reach::ReachRequest,
    ) -> futures::future::BoxFuture<'static, Result<Reached, String>> {
        Box::pin(async { Err("not used".into()) })
    }

    fn reach_target(
        &self,
        request: ReachTarget,
    ) -> futures::future::BoxFuture<'static, Result<Reached, String>> {
        Box::pin(async move {
            let resolved = resolve::resolve(
                request.client.clone(),
                &request.namespace,
                &request.kind,
                request.port.clone(),
            )
            .await
            .map_err(|e| e.to_string())?;
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .map_err(|e| e.to_string())?;
            let local = listener.local_addr().map_err(|e| e.to_string())?.port();
            let pods: Api<Pod> = Api::namespaced(request.client.clone(), &request.namespace);
            println!(
                "  [forward 127.0.0.1:{local} -> pod {}:{}]",
                resolved.pod, resolved.port
            );
            tokio::spawn(async move {
                while let Ok((mut socket, _)) = listener.accept().await {
                    let (pods, pod, port) = (pods.clone(), resolved.pod.clone(), resolved.port);
                    tokio::spawn(async move {
                        let Ok(mut forwarder) = pods.portforward(&pod, &[port]).await else {
                            return;
                        };
                        let Some(mut upstream) = forwarder.take_stream(port) else {
                            return;
                        };
                        tokio::io::copy_bidirectional(&mut socket, &mut upstream)
                            .await
                            .ok();
                    });
                }
            });
            Ok(Reached::fake(local).0)
        })
    }
}

fn target() -> (std::path::PathBuf, String) {
    (
        std::env::var("KUBYL_TEST_KUBECONFIG")
            .expect("set KUBYL_TEST_KUBECONFIG")
            .into(),
        std::env::var("KUBYL_TEST_CONTEXT").unwrap_or("kind-kubyl-dev".into()),
    )
}

async fn client() -> Client {
    let (path, context) = target();
    let config = Config::from_custom_kubeconfig(
        Kubeconfig::read_from(path).unwrap(),
        &KubeConfigOptions {
            context: Some(context),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    Client::try_from(config).unwrap()
}

struct Live {
    server: McpServer,
    proposals: Arc<Mutex<Vec<Proposal>>>,
    client: Client,
}

async fn live() -> Live {
    let client = client().await;
    let discovery = kubyl_kube_core::discovery::discover(&client).await.unwrap();
    let (path, name) = target();
    let Probe::Ready(info) = cli::probe(None, None).await else {
        panic!("helm isn't usable")
    };
    let context = ToolContext {
        cluster: Some(kubyl_base::ClusterId::new(name.as_str())),
        cluster_name: name.clone(),
        client: Some(client.clone()),
        discovery: Some(Arc::new(discovery)),
        namespace: Some("agenttest".into()),
        max_output: 64 * 1024,
        log_lines: 50,
        reach: Some(Arc::new(LiveReach)),
        helm: Some(Arc::new(HelmAccess {
            info,
            target: Some(CliTarget::new(path, name)),
        })),
        ..ToolContext::default()
    };
    settle(&client).await;
    let proposals: Arc<Mutex<Vec<Proposal>>> = Arc::default();
    let approver = Arc::new(Recording {
        decision: Decision::Approved,
        seen: proposals.clone(),
    });
    let (_tx, enabled) = watch::channel(true);
    let (_ctx_tx, ctx_rx) = watch::channel(context);
    std::mem::forget(_tx);
    std::mem::forget(_ctx_tx);
    let handler = ToolsHandler::new(
        Scope::Cluster(ctx_rx),
        Some(Writes {
            enabled,
            approver,
            off_message: "off".into(),
        }),
    );
    let server = serve(Arc::new(handler), ServeOptions::default())
        .await
        .unwrap();
    Live {
        server,
        proposals,
        client,
    }
}

/// Waits until `web` has all its replicas again (an earlier run may have evicted its Pods).
async fn settle(client: &Client) {
    let deployments: Api<k8s_openapi::api::apps::v1::Deployment> =
        Api::namespaced(client.clone(), "agenttest");
    for _ in 0..90 {
        if let Ok(web) = deployments.get("web").await {
            let status = web.status.unwrap_or_default();
            let wanted = web.spec.and_then(|s| s.replicas).unwrap_or(1);
            if status.ready_replicas == Some(wanted) && status.replicas == Some(wanted) {
                return;
            }
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
}

async fn call(live: &Live, name: &str, arguments: Value) -> (String, bool) {
    let stream = tokio::net::TcpStream::connect(live.server.addr)
        .await
        .unwrap();
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .unwrap();
    tokio::spawn(connection);
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": arguments}});
    let request = http::Request::post("/mcp")
        .header("host", live.server.addr.to_string())
        .header("authorization", format!("Bearer {}", live.server.token()))
        .body(Full::new(Bytes::from(body.to_string())))
        .unwrap();
    let response = sender.send_request(request).await.unwrap();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    let text = value["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let is_error = value["result"]["isError"].as_bool().unwrap_or(true);
    println!(
        "\n=== {name} {arguments}\n{}{text}",
        if is_error { "[ERROR] " } else { "" }
    );
    (text, is_error)
}

fn ok(result: (String, bool)) -> String {
    assert!(!result.1, "unexpected error: {}", result.0);
    result.0
}

#[tokio::test]
#[ignore]
async fn reading_tools_find_what_is_wrong() {
    let live = live().await;
    // HTTP through real port-forwards: a Pod, a Service and a Deployment.
    let ports = ok(call(
        &live,
        "list_ports",
        json!({"kind": "pod", "name": "admin-demo"}),
    )
    .await);
    assert!(ports.contains("9090 (admin)"), "{ports}");
    let health = ok(call(
        &live,
        "http_request",
        json!({"kind": "pod", "name": "admin-demo", "port": "admin", "path": "/health"}),
    )
    .await);
    assert!(
        health.starts_with("HTTP 200 OK") && health.contains("{\"status\":\"ok\"}"),
        "{health}"
    );
    let welcome = ok(call(
        &live,
        "http_request",
        json!({"kind": "svc", "name": "web", "path": "/"}),
    )
    .await);
    assert!(welcome.contains("Welcome to nginx"), "{welcome}");
    let by_workload = ok(call(
        &live,
        "http_request",
        json!({"kind": "deploy", "name": "web", "method": "options"}),
    )
    .await);
    // nginx answers OPTIONS with 405: what matters is that the request reached it, unasked.
    assert!(
        by_workload.starts_with("HTTP 405") && by_workload.contains("nginx"),
        "{by_workload}"
    );
    assert!(live.proposals.lock().is_empty(), "reads need no approval");

    // Diagnosing.
    let crashy = {
        let pods: Api<Pod> = Api::namespaced(live.client.clone(), "agenttest");
        let list = pods.list(&Default::default()).await.unwrap();
        list.items
            .iter()
            .filter_map(|p| p.metadata.name.clone())
            .find(|n| n.starts_with("crashy-"))
            .expect("crashy pod")
    };
    let diagnosis = ok(call(&live, "diagnose_pod", json!({"name": crashy})).await);
    assert!(
        diagnosis.contains("exit code 3") || diagnosis.contains("exit code"),
        "{diagnosis}"
    );
    assert!(
        diagnosis.contains("fatal: cannot open config"),
        "previous logs: {diagnosis}"
    );
    assert!(
        diagnosis.contains("Owned by: replicaset agenttest/crashy-"),
        "{diagnosis}"
    );
    let related = ok(call(
        &live,
        "related_resources",
        json!({"kind": "svc", "name": "web"}),
    )
    .await);
    // Pods the churn of the changing test left finished still match the selector; what counts
    // is that two of them are ready endpoints.
    assert!(
        related.contains("Selector app=web matches") && related.contains("Endpoints: 2 ready of"),
        "{related}"
    );
    let rollout = ok(call(
        &live,
        "rollout_status",
        json!({"kind": "deploy", "name": "web"}),
    )
    .await);
    assert!(rollout.contains("Rollout: complete"), "{rollout}");
    let history = ok(call(
        &live,
        "rollout_history",
        json!({"kind": "deploy", "name": "web"}),
    )
    .await);
    // Two revisions at least (the numbers move on with every run of the changing test).
    assert!(
        history.matches("- revision ").count() >= 2
            && history.contains("nginx:1.28-alpine")
            && history.contains("nginx:1.27-alpine"),
        "{history}"
    );
    let node = ok(call(&live, "node_status", json!({"name": worker(1)})).await);
    assert!(
        node.contains("Ready") && node.contains("requested by Pods"),
        "{node}"
    );

    // Helm.
    let list = ok(call(&live, "helm_list", json!({})).await);
    assert!(
        list.contains("agenttest  demo  ") && list.contains("  deployed  demo-0.1.0"),
        "{list}"
    );
    let values = ok(call(&live, "helm_values", json!({"name": "demo"})).await);
    assert!(!values.contains("hunter2"), "{values}");
    let diff = ok(call(&live, "helm_diff", json!({"name": "demo"})).await);
    assert!(
        diff.contains("Values:") && diff.contains("Objects:") && !diff.contains("hunter2"),
        "{diff}"
    );

    // GitOps: answers whether or not Flux and Argo CD are installed (the other test needs them).
    let gitops = ok(call(&live, "gitops_status", json!({})).await);
    assert!(
        gitops.contains("No Flux or Argo CD objects")
            || gitops.contains("Kustomization")
            || gitops.contains("Application")
            || gitops.contains("HelmRelease"),
        "{gitops}"
    );
}

#[tokio::test]
#[ignore]
async fn changing_tools_act_only_through_approval() {
    let live = live().await;
    let approved = || live.proposals.lock().len();

    // A write method through the forward.
    let before = approved();
    let post = ok(call(&live, "http_request", json!({"kind": "pod", "name": "admin-demo", "port": 9090, "method": "POST", "path": "/health", "body": "x=1"})).await);
    assert!(post.starts_with("HTTP "), "{post}");
    assert_eq!(approved(), before + 1);
    assert_eq!(
        live.proposals.lock().last().unwrap().title,
        "POST pod agenttest/admin-demo:9090/health"
    );

    // exec: an environment dump is masked, and the card warned.
    let exec = ok(call(
        &live,
        "exec_in_pod",
        json!({"name": pod_of(&live, "web-").await, "container": "web", "shell": "env | sort"}),
    )
    .await);
    assert!(
        exec.contains("DB_PASSWORD=••••••••")
            && exec.contains("REGION=eu")
            && !exec.contains("hunter2"),
        "{exec}"
    );
    assert!(
        live.proposals
            .lock()
            .last()
            .unwrap()
            .warnings
            .iter()
            .any(|w| w.contains("environment"))
    );

    // Checks from a short-lived Pod.
    let dns = ok(call(
        &live,
        "dns_check",
        json!({"host": "kubernetes.default.svc.cluster.local"}),
    )
    .await);
    assert!(dns.contains("succeeded") && dns.contains("10."), "{dns}");
    let conn = ok(call(
        &live,
        "connectivity_check",
        json!({"host": "web", "port": 80}),
    )
    .await);
    assert!(conn.contains("succeeded"), "{conn}");
    let leftover = Api::<Pod>::namespaced(live.client.clone(), "agenttest")
        .list(&kube::api::ListParams::default().labels("kubyl.dev/check=true"))
        .await
        .unwrap();
    assert!(leftover.items.is_empty(), "check Pods are deleted");

    // CronJob.
    let job = ok(call(&live, "trigger_cronjob", json!({"name": "report"})).await);
    assert!(job.contains("Created job report-manual-"), "{job}");
    ok(call(&live, "suspend_cronjob", json!({"name": "report"})).await);
    let again = ok(call(&live, "suspend_cronjob", json!({"name": "report"})).await);
    assert!(again.contains("already suspended"), "{again}");
    ok(call(&live, "resume_cronjob", json!({"name": "report"})).await);

    // Roll the Deployment back to revision 1, then check it.
    let rollback = ok(call(
        &live,
        "rollback_resource",
        json!({"kind": "deploy", "name": "web"}),
    )
    .await);
    assert!(rollback.contains("Patched web"), "{rollback}");
    let card = live.proposals.lock().last().unwrap().clone();
    assert!(
        card.title
            .starts_with("Roll back deployment agenttest/web from revision "),
        "{}",
        card.title
    );

    // Remove a Pod of it, by deletion and by eviction.
    ok(call(
        &live,
        "delete_pod",
        json!({"name": pod_of(&live, "web-").await}),
    )
    .await);
    // The budget needs the replacement to be ready before the next Pod goes.
    settle(&live.client).await;
    ok(call(
        &live,
        "evict_pod",
        json!({"name": pod_of(&live, "web-").await}),
    )
    .await);
    let bare = call(&live, "delete_pod", json!({"name": "admin-demo"})).await;
    assert!(
        bare.1 && bare.0.contains("nothing would recreate it"),
        "{}",
        bare.0
    );

    // Cordon, drain (the budget is honoured), uncordon.
    ok(call(&live, "cordon_node", json!({"name": worker(2)})).await);
    let drain = call(&live, "drain_node", json!({"name": worker(2)})).await;
    println!("drain finished: error={}", drain.1);
    ok(call(&live, "uncordon_node", json!({"name": worker(2)})).await);

    // Helm rollback.
    let rolled = ok(call(&live, "helm_rollback", json!({"name": "demo"})).await);
    assert!(rolled.contains("Rolled demo back to revision "), "{rolled}");
    let history = ok(call(&live, "helm_history", json!({"name": "demo"})).await);
    assert!(history.contains("Rollback to "), "{history}");
    // And an upgrade with the same chart, adding a value.
    let chart = std::env::var("KUBYL_TEST_CHART").unwrap_or_default();
    if !chart.is_empty() {
        let upgraded = ok(call(
            &live,
            "helm_upgrade",
            json!({"name": "demo", "chart": chart, "values": "replicaCount: 3\n"}),
        )
        .await);
        println!("{upgraded}");
    }
}

/// A worker node of the dev cluster (`script/dev-cluster.sh` creates two: `-worker`, `-worker2`).
fn worker(n: usize) -> String {
    let cluster = std::env::var("KUBYL_DEV_CLUSTER").unwrap_or_else(|_| "kubyl-dev".into());
    if n <= 1 {
        format!("{cluster}-worker")
    } else {
        format!("{cluster}-worker{n}")
    }
}

async fn pod_of(live: &Live, prefix: &str) -> String {
    let pods: Api<Pod> = Api::namespaced(live.client.clone(), "agenttest");
    pods.list(&Default::default())
        .await
        .unwrap()
        .items
        .iter()
        .filter(|p| p.metadata.deletion_timestamp.is_none())
        .filter_map(|p| p.metadata.name.clone())
        .find(|n| n.starts_with(prefix))
        .unwrap()
}

/// Needs Flux and Argo CD from `script/flux-dev.sh` and `script/argocd-dev.sh` on the cluster.
#[tokio::test]
#[ignore]
async fn gitops_tools_read_and_ask_flux_and_argo_cd() {
    let live = live().await;
    let status = ok(call(&live, "gitops_status", json!({})).await);
    assert!(
        status.contains("Kustomization  flux-demo/broken"),
        "{status}"
    );
    assert!(status.contains("Application  argocd/guestbook"), "{status}");
    let (broken, podinfo) = (
        status.find("flux-demo/broken").unwrap(),
        status
            .find("Kustomization  flux-demo/podinfo ")
            .unwrap_or(usize::MAX),
    );
    assert!(broken < podinfo, "problems come first: {status}");

    let detail = ok(call(
        &live,
        "gitops_status",
        json!({"kind": "kustomization", "name": "broken", "namespace": "flux-demo"}),
    )
    .await);
    assert!(detail.contains("Ready=False"), "{detail}");
    let app = ok(call(
        &live,
        "gitops_status",
        json!({"kind": "application", "name": "guestbook", "namespace": "argocd"}),
    )
    .await);
    assert!(
        app.contains("Sync: ")
            && app.contains("Source: https://github.com/argoproj/argocd-example-apps"),
        "{app}"
    );
    let helm_release = ok(call(
        &live,
        "gitops_status",
        json!({"kind": "helmrelease", "name": "podinfo-helm", "namespace": "flux-demo"}),
    )
    .await);
    assert!(helm_release.contains("Chart: "), "{helm_release}");

    // Flux: reconcile, with its source first (this waits for the source controller).
    let before = live.proposals.lock().len();
    let reconciled = ok(call(&live, "reconcile", json!({"kind": "kustomization", "name": "podinfo", "namespace": "flux-demo", "with_source": true})).await);
    assert!(
        reconciled.contains("Requested a reconcile of"),
        "{reconciled}"
    );
    assert_eq!(live.proposals.lock().len(), before + 1);
    let paused = call(
        &live,
        "reconcile",
        json!({"kind": "kustomization", "name": "paused", "namespace": "flux-demo"}),
    )
    .await;
    assert!(paused.1 && paused.0.contains("suspended"), "{}", paused.0);

    // Argo CD: a hard refresh, then a manual sync, then its result.
    ok(call(
        &live,
        "reconcile",
        json!({"kind": "application", "name": "guestbook", "namespace": "argocd", "hard": true}),
    )
    .await);
    let started = ok(call(
        &live,
        "sync",
        json!({"name": "guestbook", "namespace": "argocd"}),
    )
    .await);
    assert!(started.contains("Started a sync of guestbook"), "{started}");
    let mut last = String::new();
    for _ in 0..60 {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        last = ok(call(
            &live,
            "gitops_status",
            json!({"kind": "application", "name": "guestbook", "namespace": "argocd"}),
        )
        .await);
        if last.contains("Last operation: Succeeded") {
            break;
        }
    }
    assert!(last.contains("Last operation: Succeeded"), "{last}");
}
