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
