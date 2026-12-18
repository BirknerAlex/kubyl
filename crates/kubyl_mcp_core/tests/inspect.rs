//! The diagnosing tools against a fake API server: what they find in a crashing Pod, a stuck
//! rollout, a Service without endpoints and a cordoned node.

mod common;

use std::sync::Arc;

use common::*;
use kubyl_mcp_core::tools::{self, ToolContext};
use serde_json::{Value, json};

fn crashing_pod() -> Value {
    json!({
        "apiVersion": "v1", "kind": "Pod",
        "metadata": {"name": "web-abc-1", "namespace": "shop", "uid": "pod-uid", "labels": {"app": "web"},
            "ownerReferences": [{"apiVersion": "apps/v1", "kind": "ReplicaSet", "name": "web-abc", "uid": "rs-uid", "controller": true}]},
        "spec": {"nodeName": "node-1", "containers": [{"name": "web", "image": "web:2",
            "resources": {"limits": {"memory": "128Mi"}},
            "livenessProbe": {"httpGet": {"path": "/healthz", "port": 8080}}}]},
        "status": {"phase": "Running", "qosClass": "Burstable", "podIP": "10.0.0.7",
            "conditions": [{"type": "Ready", "status": "False", "reason": "ContainersNotReady", "message": "containers with unready status: [web]"}],
            "containerStatuses": [{"name": "web", "ready": false, "restartCount": 7,
                "state": {"waiting": {"reason": "CrashLoopBackOff", "message": "back-off 5m0s restarting failed container"}},
                "lastState": {"terminated": {"reason": "OOMKilled", "exitCode": 137, "finishedAt": "2026-12-18T07:00:00Z"}}}]},
    })
}

fn pulling_pod() -> Value {
    json!({
        "apiVersion": "v1", "kind": "Pod",
        "metadata": {"name": "api-1", "namespace": "shop", "uid": "api-uid"},
        "spec": {"containers": [{"name": "api", "image": "registry.example/api:nope"}]},
        "status": {"phase": "Pending", "containerStatuses": [{"name": "api", "ready": false, "restartCount": 0,
            "state": {"waiting": {"reason": "ImagePullBackOff", "message": "Back-off pulling image \"registry.example/api:nope\""}}}]},
    })
}

fn healthy_pod() -> Value {
    json!({
        "apiVersion": "v1", "kind": "Pod",
        "metadata": {"name": "ok-1", "namespace": "shop", "uid": "ok-uid"},
        "spec": {"containers": [{"name": "ok", "image": "ok:1"}]},
        "status": {"phase": "Running", "conditions": [{"type": "Ready", "status": "True"}], "containerStatuses": [{"name": "ok", "ready": true, "restartCount": 0,
            "state": {"running": {"startedAt": "2026-12-18T06:00:00Z"}}}]},
    })
}

fn replicaset() -> Value {
    json!({
        "apiVersion": "apps/v1", "kind": "ReplicaSet",
        "metadata": {"name": "web-abc", "namespace": "shop", "uid": "rs-uid",
            "annotations": {"deployment.kubernetes.io/revision": "3"},
            "ownerReferences": [{"apiVersion": "apps/v1", "kind": "Deployment", "name": "web", "uid": "dep-uid", "controller": true}]},
        "spec": {"replicas": 2, "template": {"spec": {"containers": [{"name": "web", "image": "web:2"}]}}},
        "status": {"readyReplicas": 0},
    })
}

fn old_replicaset() -> Value {
    json!({
        "apiVersion": "apps/v1", "kind": "ReplicaSet",
        "metadata": {"name": "web-old", "namespace": "shop", "uid": "rs-old",
            "annotations": {"deployment.kubernetes.io/revision": "2", "kubernetes.io/change-cause": "bump to 1"},
            "ownerReferences": [{"apiVersion": "apps/v1", "kind": "Deployment", "name": "web", "uid": "dep-uid", "controller": true}]},
        "spec": {"replicas": 0, "template": {"spec": {"containers": [{"name": "web", "image": "web:1"}]}}},
    })
}

fn deployment(stuck: bool) -> Value {
    let conditions = if stuck {
        json!([{"type": "Progressing", "status": "False", "reason": "ProgressDeadlineExceeded", "message": "ReplicaSet \"web-abc\" has timed out progressing."}])
    } else {
        json!([{"type": "Available", "status": "True", "reason": "MinimumReplicasAvailable", "message": "ok"}])
    };
    json!({
        "apiVersion": "apps/v1", "kind": "Deployment",
        "metadata": {"name": "web", "namespace": "shop", "uid": "dep-uid", "generation": 4},
        "spec": {"replicas": 2, "selector": {"matchLabels": {"app": "web"}},
            "template": {"metadata": {"labels": {"app": "web"}}, "spec": {"containers": [{"name": "web", "image": "web:2"}]}}},
        "status": {"observedGeneration": 4, "replicas": if stuck { 3 } else { 2 }, "updatedReplicas": 2,
            "readyReplicas": if stuck { 1 } else { 2 }, "availableReplicas": if stuck { 1 } else { 2 }, "conditions": conditions},
    })
}

fn service() -> Value {
    json!({
        "apiVersion": "v1", "kind": "Service",
        "metadata": {"name": "web", "namespace": "shop"},
        "spec": {"type": "ClusterIP", "clusterIP": "10.1.1.1", "selector": {"app": "web"}, "ports": [{"port": 80, "targetPort": 8080}]},
    })
}

fn orphan_service() -> Value {
    json!({
        "apiVersion": "v1", "kind": "Service",
        "metadata": {"name": "lost", "namespace": "shop"},
        "spec": {"type": "ClusterIP", "selector": {"app": "gone"}, "ports": [{"port": 80}]},
    })
}

fn ingress() -> Value {
    json!({
        "apiVersion": "networking.k8s.io/v1", "kind": "Ingress",
        "metadata": {"name": "web", "namespace": "shop"},
        "spec": {"tls": [{"secretName": "web-tls"}],
            "rules": [{"host": "shop.example", "http": {"paths": [{"path": "/", "backend": {"service": {"name": "web", "port": {"number": 80}}}}]}}]},
    })
}

fn node(cordoned: bool) -> Value {
    json!({
        "apiVersion": "v1", "kind": "Node",
        "metadata": {"name": "node-1", "labels": {"node-role.kubernetes.io/worker": ""}},
        "spec": {"unschedulable": cordoned, "taints": [{"key": "dedicated", "value": "gpu", "effect": "NoSchedule"}]},
        "status": {
            "capacity": {"cpu": "4", "memory": "8Gi", "pods": "110"},
            "allocatable": {"cpu": "4", "memory": "8Gi", "pods": "110"},
            "nodeInfo": {"kubeletVersion": "v1.33.0", "osImage": "Debian", "kernelVersion": "6.1", "containerRuntimeVersion": "containerd://2"},
            "conditions": [
                {"type": "Ready", "status": "True", "reason": "KubeletReady", "message": "ok"},
                {"type": "MemoryPressure", "status": "True", "reason": "KubeletHasInsufficientMemory", "message": "low memory"},
            ],
        },
    })
}

fn heavy_pod() -> Value {
    json!({
        "apiVersion": "v1", "kind": "Pod",
        "metadata": {"name": "big-1", "namespace": "shop"},
        "spec": {"nodeName": "node-1", "containers": [{"name": "big", "image": "big:1",
            "resources": {"requests": {"cpu": "3800m", "memory": "7680Mi"}}}]},
        "status": {"phase": "Running", "containerStatuses": [{"name": "big", "ready": true, "restartCount": 0, "state": {"running": {}}}]},
    })
}

fn event(object: &str, kind: &str, reason: &str, message: &str) -> Value {
    json!({
        "apiVersion": "v1", "kind": "Event",
        "metadata": {"name": format!("{object}.{reason}"), "namespace": "shop"},
        "type": "Warning", "reason": reason, "message": message, "count": 3,
        "involvedObject": {"kind": kind, "name": object},
        "lastTimestamp": "2026-12-18T07:30:00Z",
    })
}

fn router() -> Router {
    Arc::new(|method, path, query, _| {
        if method != "GET" {
            return (405, status(405, "read-only test"));
        }
        let answer = |v: Value| (200, v);
        match path {
            "/api/v1/namespaces/shop/pods/web-abc-1" => answer(crashing_pod()),
            "/api/v1/namespaces/shop/pods/api-1" => answer(pulling_pod()),
            "/api/v1/namespaces/shop/pods/ok-1" => answer(healthy_pod()),
            "/api/v1/namespaces/shop/pods/web-abc-1/log" => (
                200,
                Value::String("starting\nfatal: out of memory\n".into()),
            ),
            "/apis/apps/v1/namespaces/shop/replicasets/web-abc" => answer(replicaset()),
            "/apis/apps/v1/namespaces/shop/replicasets" => {
                answer(list_of("ReplicaSet", vec![replicaset(), old_replicaset()]))
            }
            "/apis/apps/v1/namespaces/shop/deployments/web" => answer(deployment(true)),
            "/apis/apps/v1/namespaces/shop/deployments/fine" => {
                let mut d = deployment(false);
                d["metadata"]["name"] = json!("fine");
                answer(d)
            }
            "/api/v1/namespaces/shop/pods" if query.contains("app%3Dgone") => {
                answer(list_of("Pod", vec![]))
            }
            "/api/v1/namespaces/shop/pods" if query.contains("app%3Dweb") => {
                answer(list_of("Pod", vec![crashing_pod()]))
            }
            "/api/v1/namespaces/shop/pods" => {
                answer(list_of("Pod", vec![crashing_pod(), healthy_pod()]))
            }
            "/api/v1/pods" => answer(list_of("Pod", vec![heavy_pod(), crashing_pod()])),
            "/api/v1/namespaces/shop/services/web" => answer(service()),
            "/api/v1/namespaces/shop/services/lost" => answer(orphan_service()),
            "/api/v1/namespaces/shop/services" => {
                answer(list_of("Service", vec![service(), orphan_service()]))
            }
            "/apis/networking.k8s.io/v1/namespaces/shop/ingresses/web" => answer(ingress()),
            "/apis/networking.k8s.io/v1/namespaces/shop/ingresses" => {
                answer(list_of("Ingress", vec![ingress()]))
            }
            "/apis/discovery.k8s.io/v1/namespaces/shop/endpointslices" => answer(list_of(
                "EndpointSlice",
                vec![json!({
                "apiVersion": "discovery.k8s.io/v1", "kind": "EndpointSlice", "metadata": {"name": "web-x", "namespace": "shop"},
                "endpoints": [{"conditions": {"ready": true}}, {"conditions": {"ready": false}, "targetRef": {"kind": "Pod", "name": "web-abc-1"}}]})],
            )),
            "/api/v1/namespaces/shop/events" if !query.contains("pod-uid") => {
                answer(list_of("Event", vec![]))
            }
            "/api/v1/namespaces/shop/events" => answer(list_of(
                "Event",
                vec![
                    event(
                        "web-abc-1",
                        "Pod",
                        "BackOff",
                        "Back-off restarting failed container web",
                    ),
                    event(
                        "web-abc-1",
                        "Pod",
                        "Unhealthy",
                        "Liveness probe failed: HTTP probe failed with statuscode: 500",
                    ),
                ],
            )),
            "/api/v1/events" => answer(list_of(
                "Event",
                vec![event(
                    "node-1",
                    "Node",
                    "NodeHasInsufficientMemory",
                    "memory is low",
                )],
            )),
            "/api/v1/nodes/node-1" => answer(node(true)),
            "/apis/apps/v1/namespaces/shop/controllerrevisions" => {
                answer(list_of("ControllerRevision", vec![]))
            }
            _ => (404, status(404, "not found")),
        }
    })
}

async fn setup() -> ToolContext {
    let (client, _log) = fake_api(router()).await;
    context(client)
}

async fn call(context: &ToolContext, tool: &str, args: Value) -> String {
    let out = tools::call(context, tool, &args).await;
    assert!(!out.is_error, "{tool}: {}", out.text);
    out.text
}

#[tokio::test]
async fn a_crashing_pod_is_explained_with_its_owner_events_and_previous_logs() {
    let context = setup().await;
    let text = call(
        &context,
        "diagnose_pod",
        json!({"name": "web-abc-1", "namespace": "shop"}),
    )
    .await;
    assert!(text.contains("CrashLoopBackOff"), "{text}");
    assert!(text.contains("Owned by: replicaset shop/web-abc"), "{text}");
    assert!(text.contains("restarts: 7"), "{text}");
    assert!(
        text.contains("last termination: OOMKilled exit code 137"),
        "{text}"
    );
    assert!(text.contains("livenessProbe: http get /healthz"), "{text}");
    assert!(
        text.contains("Back-off restarting failed container web"),
        "{text}"
    );
    assert!(text.contains("Previous logs of web"), "{text}");
    assert!(text.contains("fatal: out of memory"), "{text}");
    // The findings say it in words.
    assert!(
        text.contains("killed for running out of memory (limit 128Mi)"),
        "{text}"
    );
    assert!(text.contains("keeps crashing"), "{text}");
    assert!(
        text.contains("A probe failed: Liveness probe failed"),
        "{text}"
    );
}

#[tokio::test]
async fn an_image_pull_failure_and_a_healthy_pod_each_get_their_finding() {
    let context = setup().await;
    let text = call(
        &context,
        "diagnose_pod",
        json!({"name": "api-1", "namespace": "shop"}),
    )
    .await;
    assert!(
        text.contains("can't pull registry.example/api:nope"),
        "{text}"
    );
    assert!(text.contains("Note: The Pod has no controller"), "{text}");
    let text = call(
        &context,
        "diagnose_pod",
        json!({"name": "ok-1", "namespace": "shop"}),
    )
    .await;
    assert!(text.contains("nothing wrong found"), "{text}");
    let missing = tools::call(
        &context,
        "diagnose_pod",
        &json!({"name": "nope", "namespace": "shop"}),
    )
    .await;
    assert!(missing.is_error && missing.text.contains("doesn't exist"));
}

#[tokio::test]
async fn related_resources_follow_services_endpoints_and_ingresses() {
    let context = setup().await;
    let text = call(
        &context,
        "related_resources",
        json!({"kind": "svc", "name": "web", "namespace": "shop"}),
    )
    .await;
    assert!(text.contains("Selector app=web matches"), "{text}");
    assert!(text.contains("pod web-abc-1 CrashLoopBackOff"), "{text}");
    assert!(text.contains("Endpoints: 1 ready of 2"), "{text}");
    assert!(text.contains("Exposed by: ingress web"), "{text}");

    let text = call(
        &context,
        "related_resources",
        json!({"kind": "svc", "name": "lost", "namespace": "shop"}),
    )
    .await;
    assert!(text.contains("matches no Pod"), "{text}");

    let text = call(
        &context,
        "related_resources",
        json!({"kind": "ingress", "name": "web", "namespace": "shop"}),
    )
    .await;
    assert!(text.contains("shop.example/ → service web"), "{text}");
    assert!(
        text.contains("Backend service web: 0 of 1 pod(s) ready"),
        "{text}"
    );
    assert!(
        text.contains("TLS certificate from Secret web-tls"),
        "{text}"
    );

    let text = call(
        &context,
        "related_resources",
        json!({"kind": "pod", "name": "web-abc-1", "namespace": "shop"}),
    )
    .await;
    assert!(
        text.contains("Owners: replicaset shop/web-abc → deployment shop/web"),
        "{text}"
    );
    assert!(
        text.contains("Services selecting it: service web (ClusterIP), ingress web"),
        "{text}"
    );
    // Membership comes from the EndpointSlices, whatever the Pod's own status says.
    assert!(
        text.contains("Endpoint membership: web: endpoint, not ready"),
        "{text}"
    );

    let text = call(
        &context,
        "related_resources",
        json!({"kind": "deploy", "name": "web", "namespace": "shop"}),
    )
    .await;
    assert!(
        text.contains("ReplicaSet web-abc: 0 ready of 2 desired, revision 3"),
        "{text}"
    );
}

#[tokio::test]
async fn rollouts_say_complete_or_stuck_and_why() {
    let context = setup().await;
    let text = call(
        &context,
        "rollout_status",
        json!({"kind": "deploy", "name": "web", "namespace": "shop"}),
    )
    .await;
    assert!(
        text.contains("Rollout: stuck: ReplicaSet \"web-abc\" has timed out progressing."),
        "{text}"
    );
    assert!(text.contains("Pods with problems"), "{text}");
    assert!(text.contains("web-abc-1"), "{text}");
    let text = call(
        &context,
        "rollout_status",
        json!({"kind": "deploy", "name": "fine", "namespace": "shop"}),
    )
    .await;
    assert!(text.contains("Rollout: complete"), "{text}");
    let wrong = tools::call(
        &context,
        "rollout_status",
        &json!({"kind": "svc", "name": "web", "namespace": "shop"}),
    )
    .await;
    assert!(wrong.is_error);

    let text = call(
        &context,
        "rollout_history",
        json!({"kind": "deploy", "name": "web", "namespace": "shop"}),
    )
    .await;
    let newest = text.find("revision 3").expect(&text);
    let oldest = text.find("revision 2").expect(&text);
    assert!(newest < oldest, "newest first: {text}");
    assert!(
        text.contains("web=web:1") && text.contains("cause: bump to 1"),
        "{text}"
    );
}

#[tokio::test]
async fn a_node_shows_pressure_cordon_taints_and_what_its_pods_request() {
    let context = setup().await;
    let text = call(&context, "node_status", json!({"name": "node-1"})).await;
    assert!(text.contains("Ready,SchedulingDisabled"), "{text}");
    assert!(text.contains("MemoryPressure=True  <-- problem"), "{text}");
    assert!(text.contains("dedicated=gpu:NoSchedule"), "{text}");
    assert!(text.contains("requested by Pods 3.8 (95%)"), "{text}");
    assert!(text.contains("The node is cordoned"), "{text}");
    assert!(text.contains("CPU requests are above 90%"), "{text}");
    assert!(text.contains("Memory requests are above 90%"), "{text}");
    assert!(text.contains("NodeHasInsufficientMemory"), "{text}");
}

#[tokio::test]
async fn a_denied_list_is_reported_instead_of_shown_as_empty() {
    let inner = router();
    let denied: Router = Arc::new(move |method, path, query, body| {
        if path.ends_with("/events") {
            (403, status(403, "events is forbidden"))
        } else {
            inner(method, path, query, body)
        }
    });
    let (client, _log) = fake_api(denied).await;
    let context = context(client);
    let text = call(
        &context,
        "diagnose_pod",
        json!({"name": "web-abc-1", "namespace": "shop"}),
    )
    .await;
    assert!(text.contains("Couldn't read everything"), "{text}");
    assert!(text.contains("events couldn't be listed"), "{text}");
}
