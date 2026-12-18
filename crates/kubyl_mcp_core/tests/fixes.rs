//! The fixing tools against a fake API server: what they ask the user, and what they send only
//! once the user approved.

mod common;

use std::sync::Arc;

use common::*;
use kubyl_mcp_core::approval::Decision;
use kubyl_mcp_core::changes;
use kubyl_mcp_core::fixes;
use kubyl_mcp_core::handler::{Scope, ToolsHandler, Writes};
use kubyl_mcp_core::server::Handler;
use kubyl_mcp_core::tools::ToolContext;
use serde_json::{Value, json};
use tokio::sync::watch;

fn deployment() -> Value {
    json!({
        "apiVersion": "apps/v1", "kind": "Deployment",
        "metadata": {"name": "web", "namespace": "shop", "uid": "dep-uid", "resourceVersion": "42",
            "annotations": {"deployment.kubernetes.io/revision": "3"}},
        "spec": {"replicas": 2, "template": {"metadata": {"labels": {"app": "web"}},
            "spec": {"containers": [{"name": "web", "image": "web:3"}]}}},
    })
}

fn replicaset(revision: u32, image: &str) -> Value {
    json!({
        "apiVersion": "apps/v1", "kind": "ReplicaSet",
        "metadata": {"name": format!("web-{revision}"), "namespace": "shop", "uid": format!("rs-{revision}"),
            "annotations": {"deployment.kubernetes.io/revision": revision.to_string()},
            "ownerReferences": [{"apiVersion": "apps/v1", "kind": "Deployment", "name": "web", "uid": "dep-uid", "controller": true}]},
        "spec": {"replicas": 0, "template": {"metadata": {"labels": {"app": "web", "pod-template-hash": format!("h{revision}")}},
            "spec": {"containers": [{"name": "web", "image": image}]}}},
    })
}

fn statefulset() -> Value {
    json!({
        "apiVersion": "apps/v1", "kind": "StatefulSet",
        "metadata": {"name": "db", "namespace": "shop", "uid": "sts-uid", "resourceVersion": "7"},
        "spec": {"replicas": 1, "template": {"spec": {"containers": [{"name": "db", "image": "db:2"}]}}},
    })
}

fn revision(number: i64, image: &str) -> Value {
    json!({
        "apiVersion": "apps/v1", "kind": "ControllerRevision",
        "metadata": {"name": format!("db-{number}"), "namespace": "shop",
            "ownerReferences": [{"apiVersion": "apps/v1", "kind": "StatefulSet", "name": "db", "uid": "sts-uid", "controller": true}]},
        "revision": number,
        "data": {"spec": {"template": {"spec": {"containers": [{"name": "db", "image": image}]}}}},
    })
}

fn node(cordoned: bool) -> Value {
    json!({"apiVersion": "v1", "kind": "Node",
        "metadata": {"name": "n1", "resourceVersion": "5"}, "spec": {"unschedulable": cordoned}})
}

fn pod(name: &str, owner: Option<Value>, annotations: Value) -> Value {
    let mut metadata = json!({"name": name, "namespace": "shop", "uid": format!("{name}-uid"), "annotations": annotations});
    if let Some(owner) = owner {
        metadata["ownerReferences"] = json!([owner]);
    }
    json!({"apiVersion": "v1", "kind": "Pod", "metadata": metadata,
        "spec": {"nodeName": "n1", "containers": [{"name": "c", "image": "c:1"}]},
        "status": {"phase": "Running", "containerStatuses": [{"name": "c", "ready": true, "restartCount": 2, "state": {"running": {}}}]}})
}

fn cronjob(suspended: bool) -> Value {
    json!({"apiVersion": "batch/v1", "kind": "CronJob",
        "metadata": {"name": "report", "namespace": "shop", "uid": "cron-uid", "resourceVersion": "9"},
        "spec": {"schedule": "0 * * * *", "suspend": suspended, "concurrencyPolicy": "Forbid",
            "jobTemplate": {"metadata": {"labels": {"team": "data"}},
                "spec": {"template": {"spec": {"restartPolicy": "Never", "containers": [
                    {"name": "r", "image": "report:1", "env": [{"name": "API_PASSWORD", "value": "hunter2"}]}]}}}}}})
}

fn ok_status() -> Value {
    json!({"kind": "Status", "apiVersion": "v1", "status": "Success"})
}

fn router() -> Router {
    Arc::new(|method, path, _, body| {
        let answer = |v: Value| (200, v);
        match (method, path) {
            ("GET", "/apis/apps/v1/namespaces/shop/deployments/web") => answer(deployment()),
            ("GET", "/apis/apps/v1/namespaces/shop/replicasets") => answer(list_of(
                "ReplicaSet",
                vec![
                    replicaset(3, "web:3"),
                    replicaset(2, "web:2"),
                    replicaset(1, "web:1"),
                ],
            )),
            ("PATCH", "/apis/apps/v1/namespaces/shop/deployments/web") => answer(deployment()),
            ("GET", "/apis/apps/v1/namespaces/shop/statefulsets/db") => answer(statefulset()),
            ("GET", "/apis/apps/v1/namespaces/shop/controllerrevisions") => answer(list_of(
                "ControllerRevision",
                vec![revision(2, "db:2"), revision(1, "db:1")],
            )),
            ("PATCH", "/apis/apps/v1/namespaces/shop/statefulsets/db") => answer(statefulset()),
            ("GET", "/api/v1/nodes/n1") => answer(node(false)),
            ("GET", "/api/v1/nodes/cordoned") => answer(node(true)),
            ("PATCH", "/api/v1/nodes/n1") => answer(node(true)),
            ("GET", "/api/v1/namespaces/shop/pods/web-1") => answer(pod(
                "web-1",
                Some(
                    json!({"apiVersion": "apps/v1", "kind": "ReplicaSet", "name": "web-3", "uid": "rs-3", "controller": true}),
                ),
                json!({}),
            )),
            ("GET", "/api/v1/namespaces/shop/pods/db-0") => answer(pod(
                "db-0",
                Some(
                    json!({"apiVersion": "apps/v1", "kind": "StatefulSet", "name": "db", "uid": "sts-uid", "controller": true}),
                ),
                json!({}),
            )),
            ("GET", "/api/v1/namespaces/shop/pods/bare") => answer(pod("bare", None, json!({}))),
            ("GET", "/api/v1/namespaces/shop/pods/static-n1") => answer(pod(
                "static-n1",
                Some(
                    json!({"apiVersion": "v1", "kind": "Node", "name": "n1", "uid": "n1", "controller": true}),
                ),
                json!({"kubernetes.io/config.mirror": "abc"}),
            )),
            ("DELETE", "/api/v1/namespaces/shop/pods/web-1") => answer(ok_status()),
            ("POST", "/api/v1/namespaces/shop/pods/web-1/eviction") => answer(ok_status()),
            ("POST", "/api/v1/namespaces/shop/pods/db-0/eviction") => (
                429,
                status(
                    429,
                    "Cannot evict pod as it would violate the pod's disruption budget.",
                ),
            ),
            ("GET", "/apis/batch/v1/namespaces/shop/cronjobs/report") => answer(cronjob(false)),
            ("GET", "/apis/batch/v1/namespaces/shop/cronjobs/paused") => answer(cronjob(true)),
            ("PATCH", "/apis/batch/v1/namespaces/shop/cronjobs/report") => answer(cronjob(true)),
            ("POST", "/apis/batch/v1/namespaces/shop/jobs") => (201, body.clone()),
            _ => (404, status(404, "not found")),
        }
    })
}

async fn setup() -> (ToolContext, Log) {
    let (client, log) = fake_api(router()).await;
    (context(client), log)
}

async fn run(
    context: &ToolContext,
    decision: Decision,
    tool: &str,
    args: Value,
) -> (
    kubyl_mcp_core::tools::ToolOutput,
    Vec<kubyl_mcp_core::approval::Proposal>,
) {
    let (approver, seen) = approver(decision);
    let out = changes::run(context, &approver, tool, &args).await;
    let proposals = seen.lock().clone();
    (out, proposals)
}

#[tokio::test]
async fn a_rollback_goes_to_the_previous_revision_and_shows_the_template_change() {
    let (context, log) = setup().await;
    let (out, proposals) = run(
        &context,
        Decision::Approved,
        "rollback_resource",
        json!({"kind": "deploy", "name": "web", "namespace": "shop"}),
    )
    .await;
    assert!(!out.is_error, "{}", out.text);
    assert_eq!(
        proposals[0].title,
        "Roll back deployment shop/web from revision 3 to 2"
    );
    let doc = &proposals[0].docs[0];
    assert!(
        doc.old.as_deref().unwrap().contains("web:3") && doc.new.contains("web:2"),
        "{doc:?}"
    );
    assert!(
        !doc.new.contains("pod-template-hash"),
        "the ReplicaSet's own label isn't part of the template"
    );
    assert_eq!(
        writes(&log),
        ["PATCH /apis/apps/v1/namespaces/shop/deployments/web?&fieldManager=kubyl"]
    );
    let body = &bodies(&log)[0];
    assert_eq!(
        body[0],
        json!({"op": "test", "path": "/metadata/resourceVersion", "value": "42"})
    );
    assert_eq!(body[1]["path"], "/spec/template");
    assert_eq!(body[1]["value"]["spec"]["containers"][0]["image"], "web:2");
}

#[tokio::test]
async fn a_rollback_can_name_a_revision_and_refuses_unknown_ones() {
    let (context, log) = setup().await;
    let (out, proposals) = run(
        &context,
        Decision::Approved,
        "rollback_resource",
        json!({"kind": "deploy", "name": "web", "namespace": "shop", "revision": 1}),
    )
    .await;
    assert!(!out.is_error, "{}", out.text);
    assert!(proposals[0].title.ends_with("to 1"));
    assert_eq!(
        bodies(&log)[0][1]["value"]["spec"]["containers"][0]["image"],
        "web:1"
    );

    let (out, proposals) = run(
        &context,
        Decision::Approved,
        "rollback_resource",
        json!({"kind": "deploy", "name": "web", "namespace": "shop", "revision": 9}),
    )
    .await;
    assert!(
        out.is_error && out.text.contains("has no revision 9 (it has: 3, 2, 1)"),
        "{}",
        out.text
    );
    assert!(proposals.is_empty());
    let (out, _) = run(
        &context,
        Decision::Approved,
        "rollback_resource",
        json!({"kind": "deploy", "name": "web", "namespace": "shop", "revision": 3}),
    )
    .await;
    assert!(out.text.contains("already at revision 3"), "{}", out.text);
    let (out, _) = run(
        &context,
        Decision::Approved,
        "rollback_resource",
        json!({"kind": "svc", "name": "web", "namespace": "shop"}),
    )
    .await;
    assert!(out.is_error);
}

#[tokio::test]
async fn a_statefulset_rolls_back_through_its_controller_revisions() {
    let (context, log) = setup().await;
    let (out, proposals) = run(
        &context,
        Decision::Approved,
        "rollback_resource",
        json!({"kind": "statefulset", "name": "db", "namespace": "shop"}),
    )
    .await;
    assert!(!out.is_error, "{}", out.text);
    assert_eq!(
        proposals[0].title,
        "Roll back statefulset shop/db from revision 2 to 1"
    );
    assert_eq!(
        bodies(&log)[0][1]["value"]["spec"]["containers"][0]["image"],
        "db:1"
    );
}

#[tokio::test]
async fn a_rejected_fix_sends_nothing() {
    let (context, log) = setup().await;
    for (tool, args) in [
        (
            "rollback_resource",
            json!({"kind": "deploy", "name": "web", "namespace": "shop"}),
        ),
        ("cordon_node", json!({"name": "n1"})),
        ("delete_pod", json!({"name": "web-1", "namespace": "shop"})),
        ("evict_pod", json!({"name": "web-1", "namespace": "shop"})),
        (
            "trigger_cronjob",
            json!({"name": "report", "namespace": "shop"}),
        ),
        (
            "suspend_cronjob",
            json!({"name": "report", "namespace": "shop"}),
        ),
    ] {
        let (out, proposals) = run(&context, Decision::Rejected, tool, args).await;
        assert!(
            out.is_error && out.text.contains("did not approve"),
            "{tool}: {}",
            out.text
        );
        assert_eq!(proposals.len(), 1, "{tool}");
    }
    assert!(writes(&log).is_empty(), "{:?}", writes(&log));
}

#[tokio::test]
async fn cordon_and_uncordon_flip_one_field_and_skip_what_is_already_so() {
    let (context, log) = setup().await;
    let (out, proposals) = run(
        &context,
        Decision::Approved,
        "cordon_node",
        json!({"name": "n1"}),
    )
    .await;
    assert!(!out.is_error, "{}", out.text);
    assert_eq!(proposals[0].title, "Cordon node n1");
    assert_eq!(writes(&log), ["PATCH /api/v1/nodes/n1?&fieldManager=kubyl"]);
    assert_eq!(
        bodies(&log)[0],
        json!({"metadata": {"resourceVersion": "5"}, "spec": {"unschedulable": true}})
    );
    let (out, proposals) = run(
        &context,
        Decision::Approved,
        "cordon_node",
        json!({"name": "cordoned"}),
    )
    .await;
    assert!(
        out.text.contains("already cordoned") && proposals.is_empty(),
        "{}",
        out.text
    );
    let (out, _) = run(
        &context,
        Decision::Approved,
        "uncordon_node",
        json!({"name": "n1"}),
    )
    .await;
    assert!(out.text.contains("already schedulable"), "{}", out.text);
}

#[tokio::test]
async fn pods_without_a_controller_are_never_removed() {
    let (context, log) = setup().await;
    let (out, proposals) = run(
        &context,
        Decision::Approved,
        "delete_pod",
        json!({"name": "bare", "namespace": "shop"}),
    )
    .await;
    assert!(
        out.is_error && out.text.contains("nothing would recreate it"),
        "{}",
        out.text
    );
    let (out, _) = run(
        &context,
        Decision::Approved,
        "evict_pod",
        json!({"name": "static-n1", "namespace": "shop"}),
    )
    .await;
    assert!(
        out.is_error && out.text.contains("static Pod"),
        "{}",
        out.text
    );
    assert!(proposals.is_empty() && writes(&log).is_empty());
}

#[tokio::test]
async fn a_controlled_pod_is_deleted_with_its_uid_as_precondition() {
    let (context, log) = setup().await;
    let (out, proposals) = run(
        &context,
        Decision::Approved,
        "delete_pod",
        json!({"name": "web-1", "namespace": "shop"}),
    )
    .await;
    assert!(!out.is_error, "{}", out.text);
    assert_eq!(proposals[0].title, "Delete pod shop/web-1");
    assert!(
        proposals[0]
            .warnings
            .iter()
            .any(|w| w.contains("ReplicaSet web-3 will create a replacement"))
    );
    assert!(
        proposals[0].docs[0]
            .old
            .as_deref()
            .unwrap()
            .contains("restarts: 2")
    );
    assert_eq!(writes(&log), ["DELETE /api/v1/namespaces/shop/pods/web-1"]);
    assert_eq!(bodies(&log)[0]["preconditions"]["uid"], "web-1-uid");
}

#[tokio::test]
async fn an_eviction_goes_through_the_eviction_api() {
    let (context, log) = setup().await;
    let (out, _) = run(
        &context,
        Decision::Approved,
        "evict_pod",
        json!({"name": "web-1", "namespace": "shop"}),
    )
    .await;
    assert!(!out.is_error, "{}", out.text);
    assert!(writes(&log)[0].starts_with("POST /api/v1/namespaces/shop/pods/web-1/eviction"));
    assert_eq!(
        bodies(&log)[0]["deleteOptions"]["preconditions"]["uid"],
        "web-1-uid"
    );
    assert_eq!(bodies(&log)[0]["kind"], "Eviction");
    // A StatefulSet's Pod comes back under the same name: the card says so.
    let (_, proposals) = run(
        &context,
        Decision::Rejected,
        "evict_pod",
        json!({"name": "db-0", "namespace": "shop"}),
    )
    .await;
    assert!(
        proposals[0]
            .warnings
            .iter()
            .any(|w| w.contains("same name"))
    );
}

#[tokio::test]
async fn a_cronjob_runs_now_as_a_job_it_owns_and_masks_credentials_on_the_card() {
    let (context, log) = setup().await;
    let (out, proposals) = run(
        &context,
        Decision::Approved,
        "trigger_cronjob",
        json!({"name": "report", "namespace": "shop"}),
    )
    .await;
    assert!(!out.is_error, "{}", out.text);
    assert!(
        proposals[0]
            .title
            .starts_with("Run cronjob shop/report now as job report-manual-"),
        "{}",
        proposals[0].title
    );
    assert!(proposals[0].warnings.iter().any(|w| w.contains("Forbid")));
    assert!(
        !proposals[0].docs[0].new.contains("hunter2"),
        "{}",
        proposals[0].docs[0].new
    );
    let job = &bodies(&log)[0];
    assert_eq!(job["kind"], "Job");
    assert_eq!(
        job["metadata"]["annotations"]["cronjob.kubernetes.io/instantiate"],
        "manual"
    );
    assert_eq!(job["metadata"]["ownerReferences"][0]["uid"], "cron-uid");
    assert_eq!(job["metadata"]["labels"]["team"], "data");
    // What runs is the real template, credentials included: only the card is masked.
    assert_eq!(
        job["spec"]["template"]["spec"]["containers"][0]["env"][0]["value"],
        "hunter2"
    );
    assert!(
        proposals[0]
            .title
            .contains(job["metadata"]["name"].as_str().unwrap())
    );
}

#[tokio::test]
async fn a_cronjob_is_suspended_and_resumed_only_when_that_changes_something() {
    let (context, log) = setup().await;
    let (out, _) = run(
        &context,
        Decision::Approved,
        "suspend_cronjob",
        json!({"name": "report", "namespace": "shop"}),
    )
    .await;
    assert!(!out.is_error, "{}", out.text);
    assert_eq!(
        bodies(&log)[0],
        json!({"metadata": {"resourceVersion": "9"}, "spec": {"suspend": true}})
    );
    let (out, _) = run(
        &context,
        Decision::Approved,
        "suspend_cronjob",
        json!({"name": "paused", "namespace": "shop"}),
    )
    .await;
    assert!(out.text.contains("already suspended"), "{}", out.text);
    let (out, _) = run(
        &context,
        Decision::Approved,
        "resume_cronjob",
        json!({"name": "report", "namespace": "shop"}),
    )
    .await;
    assert!(
        out.text.contains("already running on its schedule"),
        "{}",
        out.text
    );
}

#[tokio::test]
async fn the_handler_gates_every_fixing_tool_like_the_other_changes() {
    let (context, log) = setup().await;
    let (tx, rx) = watch::channel(false);
    let (approver, _) = approver(Decision::Approved);
    let writes_on = |enabled: watch::Receiver<bool>| Writes {
        enabled,
        approver: approver.clone(),
        off_message: "Changes are off.".into(),
    };
    let (_ctx, crx) = watch::channel(context.clone());
    let handler = ToolsHandler::new(Scope::Cluster(crx), Some(writes_on(rx)));
    let names: Vec<String> = handler
        .tools()
        .iter()
        .filter_map(|t| t["name"].as_str().map(String::from))
        .collect();
    for name in fixes::NAMES {
        assert!(names.contains(&name.to_string()), "{name} is listed");
        let out = handler
            .call(
                name,
                json!({"name": "n1", "kind": "deploy", "namespace": "shop"}),
            )
            .await;
        assert_eq!(out.text, "Changes are off.", "{name}");
    }
    assert!(writes(&log).is_empty());

    // On, but the cluster is read-only.
    tx.send(true).unwrap();
    let mut locked = context.clone();
    locked.caps.read_only = true;
    let (_ctx, crx) = watch::channel(locked);
    let (_tx2, rx2) = watch::channel(true);
    let handler = ToolsHandler::new(Scope::Cluster(crx), Some(writes_on(rx2)));
    for name in fixes::NAMES {
        let out = handler
            .call(
                name,
                json!({"name": "n1", "kind": "deploy", "namespace": "shop"}),
            )
            .await;
        assert!(
            out.is_error && out.text.contains("read-only"),
            "{name}: {}",
            out.text
        );
    }
    assert!(writes(&log).is_empty());
}

fn labeled(mut pod: Value, labels: Value) -> Value {
    pod["metadata"]["labels"] = labels;
    pod
}

fn with_emptydir(mut pod: Value) -> Value {
    pod["spec"]["volumes"] = json!([{"name": "cache", "emptyDir": {}}]);
    pod
}

fn replica_owner(name: &str) -> Value {
    json!({"apiVersion": "apps/v1", "kind": "ReplicaSet", "name": name, "uid": "rs", "controller": true})
}

fn node_pods() -> Vec<Value> {
    vec![
        labeled(
            pod("web-1", Some(replica_owner("web-3")), json!({})),
            json!({"app": "web"}),
        ),
        labeled(
            pod("api-1", Some(replica_owner("api-1")), json!({})),
            json!({"app": "api"}),
        ),
        pod(
            "agent-x",
            Some(
                json!({"apiVersion": "apps/v1", "kind": "DaemonSet", "name": "agent", "uid": "ds", "controller": true}),
            ),
            json!({}),
        ),
        pod(
            "static-n1",
            Some(
                json!({"apiVersion": "v1", "kind": "Node", "name": "n1", "uid": "n1", "controller": true}),
            ),
            json!({"kubernetes.io/config.mirror": "abc"}),
        ),
    ]
}

fn budget(allowed: i64) -> Value {
    json!({"apiVersion": "policy/v1", "kind": "PodDisruptionBudget",
        "metadata": {"name": "api-pdb", "namespace": "shop"},
        "spec": {"selector": {"matchLabels": {"app": "api"}}},
        "status": {"disruptionsAllowed": allowed}})
}

async fn drain_setup(pods: Vec<Value>, node_cordoned: bool, allowed: i64) -> (ToolContext, Log) {
    let router: Router = Arc::new(move |method, path, _, _| match (method, path) {
        ("GET", "/api/v1/nodes/n1") => (200, node(node_cordoned)),
        ("PATCH", "/api/v1/nodes/n1") => (200, node(true)),
        ("GET", "/api/v1/pods") => (200, list_of("Pod", pods.clone())),
        ("GET", "/apis/policy/v1/poddisruptionbudgets") => {
            (200, list_of("PodDisruptionBudget", vec![budget(allowed)]))
        }
        ("GET", p) if p.starts_with("/api/v1/namespaces/shop/pods/") => {
            let name = p.trim_start_matches("/api/v1/namespaces/shop/pods/");
            pods.iter()
                .find(|pod| pod["metadata"]["name"] == name)
                .map_or((404, status(404, "not found")), |pod| (200, pod.clone()))
        }
        ("POST", p) if p.ends_with("/eviction") => (200, ok_status()),
        _ => (404, status(404, "not found")),
    });
    let (client, log) = fake_api(router).await;
    (context(client), log)
}

#[tokio::test]
async fn a_drain_shows_every_pod_that_goes_and_cordons_then_evicts_once_approved() {
    let (context, log) = drain_setup(node_pods(), false, 1).await;
    let (out, proposals) = run(
        &context,
        Decision::Rejected,
        "drain_node",
        json!({"name": "n1"}),
    )
    .await;
    assert!(
        out.is_error && out.text.contains("did not approve"),
        "{}",
        out.text
    );
    assert!(writes(&log).is_empty());
    let card = &proposals[0];
    assert_eq!(card.title, "Drain node n1: cordon, evict 2 Pod(s)");
    let pods = card
        .docs
        .iter()
        .find(|d| d.label.starts_with("Pods evicted"))
        .unwrap();
    assert!(
        pods.new.contains("shop/web-1 (ReplicaSet web-3)") && pods.new.contains("shop/api-1"),
        "{}",
        pods.new
    );
    assert!(
        pods.new.contains("stays: shop/agent-x (DaemonSet)")
            && pods.new.contains("stays: shop/static-n1 (static Pod)"),
        "{}",
        pods.new
    );
    assert!(
        card.docs
            .iter()
            .any(|d| d.new.contains("unschedulable: true"))
    );

    let (out, _) = run(
        &context,
        Decision::Approved,
        "drain_node",
        json!({"name": "n1"}),
    )
    .await;
    assert!(!out.is_error, "{}", out.text);
    assert!(
        out.text.contains("Eviction accepted for 2 Pod(s)"),
        "{}",
        out.text
    );
    let writes = writes(&log);
    assert!(
        writes[0].starts_with("PATCH /api/v1/nodes/n1"),
        "cordon first: {writes:?}"
    );
    let mut evicted: Vec<&String> = writes.iter().filter(|w| w.contains("/eviction")).collect();
    evicted.sort();
    assert_eq!(evicted.len(), 2, "{writes:?}");
    assert!(
        evicted[0].contains("pods/api-1/eviction") && evicted[1].contains("pods/web-1/eviction")
    );
}

#[tokio::test]
async fn a_budget_that_allows_nothing_is_on_the_card() {
    let (context, _) = drain_setup(node_pods(), true, 0).await;
    let (_, proposals) = run(
        &context,
        Decision::Rejected,
        "drain_node",
        json!({"name": "n1"}),
    )
    .await;
    assert!(
        proposals[0]
            .warnings
            .iter()
            .any(|w| w.contains("api-pdb allows no disruption")),
        "{:?}",
        proposals[0].warnings
    );
    assert_eq!(
        proposals[0].title, "Drain node n1: evict 2 Pod(s)",
        "already cordoned"
    );
}

#[tokio::test]
async fn bare_pods_and_emptydir_data_block_a_drain_unless_forced() {
    let mut pods = node_pods();
    pods.push(pod("bare", None, json!({})));
    pods.push(with_emptydir(pod(
        "cache-1",
        Some(replica_owner("cache")),
        json!({}),
    )));
    let (context, log) = drain_setup(pods, false, 1).await;
    let (out, proposals) = run(
        &context,
        Decision::Approved,
        "drain_node",
        json!({"name": "n1"}),
    )
    .await;
    assert!(out.is_error, "{}", out.text);
    assert!(
        out.text.contains("shop/bare has no controller")
            && out.text.contains("shop/cache-1 uses an emptyDir"),
        "{}",
        out.text
    );
    assert!(proposals.is_empty() && writes(&log).is_empty());

    let (_, proposals) = run(
        &context,
        Decision::Rejected,
        "drain_node",
        json!({"name": "n1", "force": true, "delete_emptydir_data": true}),
    )
    .await;
    let card = &proposals[0];
    assert!(
        card.warnings
            .iter()
            .any(|w| w.contains("bare") && w.contains("gone for good"))
    );
    assert!(
        card.warnings
            .iter()
            .any(|w| w.contains("cache-1") && w.contains("emptyDir data is lost"))
    );
}

#[tokio::test]
async fn a_drained_node_with_nothing_left_changes_nothing() {
    let only_kept = vec![node_pods().remove(2), node_pods().remove(3)];
    let (context, log) = drain_setup(only_kept, true, 1).await;
    let (out, proposals) = run(
        &context,
        Decision::Approved,
        "drain_node",
        json!({"name": "n1"}),
    )
    .await;
    assert!(
        out.text.contains("already cordoned")
            || out.text.contains("is cordoned and has no Pods to evict"),
        "{}",
        out.text
    );
    assert!(proposals.is_empty() && writes(&log).is_empty());
}

#[tokio::test]
async fn a_pod_orphaned_while_the_approval_was_open_is_not_removed() {
    let reads = std::sync::atomic::AtomicUsize::new(0);
    let router: Router = Arc::new(move |method, path, _, _| match (method, path) {
        ("GET", "/api/v1/namespaces/shop/pods/web-1") => {
            let owned = reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0;
            let owner = owned.then(|| {
                json!({"apiVersion": "apps/v1", "kind": "ReplicaSet", "name": "web-3", "uid": "rs-3", "controller": true})
            });
            (200, pod("web-1", owner, json!({})))
        }
        ("DELETE", _) | ("POST", _) => (200, ok_status()),
        _ => (404, status(404, "not found")),
    });
    let (client, log) = fake_api(router).await;
    let context = context(client);
    let (out, _) = run(
        &context,
        Decision::Approved,
        "delete_pod",
        json!({"name": "web-1", "namespace": "shop"}),
    )
    .await;
    // The first read is the review; the second, after approval, finds no owner.
    assert!(
        out.is_error && out.text.contains("changed owners"),
        "{}",
        out.text
    );
    assert!(writes(&log).is_empty(), "{:?}", writes(&log));
}
