//! Flux and Argo CD for agents against a fake API server: what the status shows, and that
//! reconciling, refreshing and syncing only happen after the user approved.

mod common;

use std::sync::Arc;

use common::*;
use kubyl_mcp_core::approval::Decision;
use kubyl_mcp_core::changes;
use kubyl_mcp_core::tools::{self, ToolContext};
use serde_json::{Value, json};

fn kustomization(ready: bool, suspended: bool) -> Value {
    json!({
        "apiVersion": "kustomize.toolkit.fluxcd.io/v1", "kind": "Kustomization",
        "metadata": {"name": "apps", "namespace": "flux-system", "uid": "k-uid", "generation": 2,
            "annotations": {"reconcile.fluxcd.io/requestedAt": "2026-12-18T06:00:00Z"}},
        "spec": {"interval": "10m", "path": "./apps", "prune": true, "suspend": suspended,
            "sourceRef": {"kind": "GitRepository", "name": "infra"},
            "dependsOn": [{"name": "infra-core"}]},
        "status": {"observedGeneration": 2, "lastAppliedRevision": "main@sha1:0123456789abcdef",
            "lastHandledReconcileAt": "2026-12-18T06:00:00Z",
            "conditions": [if ready {
                json!({"type": "Ready", "status": "True", "reason": "ReconciliationSucceeded", "message": "Applied revision: main@sha1:0123456789abcdef"})
            } else {
                json!({"type": "Ready", "status": "False", "reason": "BuildFailed", "message": "kustomize build failed: accumulating resources: missing file"})
            }]},
    })
}

fn git_repository() -> Value {
    json!({
        "apiVersion": "source.toolkit.fluxcd.io/v1", "kind": "GitRepository",
        "metadata": {"name": "infra", "namespace": "flux-system", "uid": "g-uid", "generation": 1},
        "spec": {"interval": "1m", "url": "https://user:hunter2@git.example/infra.git"},
        "status": {"observedGeneration": 1,
            "artifact": {"revision": "main@sha1:0123456789abcdef", "lastUpdateTime": "2026-12-18T07:00:00Z"},
            "conditions": [{"type": "Ready", "status": "True", "reason": "Succeeded", "message": "stored artifact"}]},
    })
}

fn infra_core() -> Value {
    json!({
        "apiVersion": "kustomize.toolkit.fluxcd.io/v1", "kind": "Kustomization",
        "metadata": {"name": "infra-core", "namespace": "flux-system", "uid": "c-uid", "generation": 1},
        "spec": {"interval": "10m", "path": "./core", "sourceRef": {"kind": "GitRepository", "name": "infra"}},
        "status": {"observedGeneration": 1, "lastAppliedRevision": "main@sha1:aaaaaaaaaaaaaaaa",
            "conditions": [{"type": "Ready", "status": "True", "reason": "ReconciliationSucceeded", "message": "ok"}]},
    })
}

fn application(auto: bool, operation: bool) -> Value {
    let mut app = json!({
        "apiVersion": "argoproj.io/v1alpha1", "kind": "Application",
        "metadata": {"name": "shop", "namespace": "argocd", "resourceVersion": "77", "uid": "a-uid"},
        "spec": {"project": "default",
            "source": {"repoURL": "https://user:hunter2@git.example/shop.git", "path": "k8s", "targetRevision": "main"},
            "destination": {"server": "https://kubernetes.default.svc", "namespace": "shop"},
            "syncPolicy": {}},
        "status": {"sync": {"status": "OutOfSync", "revision": "abcdef0123456789"}, "health": {"status": "Degraded", "message": "1 pod failing"},
            "operationState": {"phase": "Failed", "message": "one or more objects failed to apply", "finishedAt": "2026-12-18T06:00:00Z"},
            "resources": [
                {"kind": "Deployment", "namespace": "shop", "name": "web", "status": "OutOfSync", "health": {"status": "Degraded", "message": "0/2 ready"}},
                {"kind": "Service", "namespace": "shop", "name": "web", "status": "Synced", "health": {"status": "Healthy"}},
            ]},
    });
    if auto {
        app["spec"]["syncPolicy"]["automated"] = json!({"prune": true});
    }
    if operation {
        app["operation"] = json!({"sync": {}});
    }
    app
}

fn router(auto: bool, operation: bool, suspended: bool) -> Router {
    // What the source's controller last handled: the request it was sent.
    let handled: Arc<parking_lot::Mutex<Option<Value>>> = Arc::default();
    Arc::new(move |method, path, _, body| {
        let answer = |v: Value| (200, v);
        match (method, path) {
            ("GET", "/apis/kustomize.toolkit.fluxcd.io/v1/kustomizations") => answer(list_of(
                "Kustomization",
                vec![kustomization(false, false), infra_core()],
            )),
            (
                "GET",
                "/apis/kustomize.toolkit.fluxcd.io/v1/namespaces/flux-system/kustomizations/apps",
            ) => answer(kustomization(false, suspended)),
            (
                "GET",
                "/apis/kustomize.toolkit.fluxcd.io/v1/namespaces/flux-system/kustomizations/infra-core",
            ) => answer(infra_core()),
            (
                "PATCH",
                "/apis/kustomize.toolkit.fluxcd.io/v1/namespaces/flux-system/kustomizations/apps",
            ) => answer(kustomization(false, false)),
            ("GET", "/apis/source.toolkit.fluxcd.io/v1/gitrepositories") => {
                answer(list_of("GitRepository", vec![git_repository()]))
            }
            (
                "GET",
                "/apis/source.toolkit.fluxcd.io/v1/namespaces/flux-system/gitrepositories/infra",
            ) => {
                let mut repo = git_repository();
                if let Some(at) = handled.lock().clone() {
                    repo["status"]["lastHandledReconcileAt"] = at;
                }
                answer(repo)
            }
            (
                "PATCH",
                "/apis/source.toolkit.fluxcd.io/v1/namespaces/flux-system/gitrepositories/infra",
            ) => {
                *handled.lock() = body
                    .pointer("/metadata/annotations/reconcile.fluxcd.io~1requestedAt")
                    .cloned();
                answer(git_repository())
            }
            ("GET", "/apis/argoproj.io/v1alpha1/applications") => {
                answer(list_of("Application", vec![application(auto, operation)]))
            }
            ("GET", "/apis/argoproj.io/v1alpha1/namespaces/argocd/applications/shop") => {
                answer(application(auto, operation))
            }
            ("PATCH", "/apis/argoproj.io/v1alpha1/namespaces/argocd/applications/shop") => {
                answer(application(auto, false))
            }
            ("GET", p) if p.ends_with("/events") => answer(list_of("Event", vec![])),
            _ => (404, status(404, "not found")),
        }
    })
}

async fn setup(auto: bool, operation: bool, suspended: bool) -> (ToolContext, Log) {
    let (client, log) = fake_api(router(auto, operation, suspended)).await;
    (context(client), log)
}

#[tokio::test]
async fn the_status_lists_problems_first_across_flux_and_argo_cd() {
    let (context, _) = setup(false, false, false).await;
    let out = tools::call(&context, "gitops_status", &json!({})).await;
    assert!(!out.is_error, "{}", out.text);
    let text = out.text;
    let (broken, fine) = (
        text.find("flux-system/apps").unwrap(),
        text.find("flux-system/infra-core").unwrap(),
    );
    assert!(broken < fine, "problems first: {text}");
    assert!(text.contains("kustomize build failed"), "{text}");
    assert!(
        text.contains("Application  argocd/shop  sync OutOfSync  health Degraded"),
        "{text}"
    );
    assert!(text.contains("2 with a problem"), "{text}");
}

#[tokio::test]
async fn a_flux_object_in_detail_never_shows_credentials_in_urls() {
    let (context, _) = setup(false, false, false).await;
    let out = tools::call(
        &context,
        "gitops_status",
        &json!({"kind": "kustomization", "name": "apps", "namespace": "flux-system"}),
    )
    .await;
    assert!(!out.is_error, "{}", out.text);
    assert!(out.text.contains("kustomize build failed"), "{}", out.text);
    assert!(
        out.text
            .contains("Depends on Kustomization/infra-core: Ready"),
        "{}",
        out.text
    );
    let repo = tools::call(
        &context,
        "gitops_status",
        &json!({"kind": "gitrepository", "name": "infra", "namespace": "flux-system"}),
    )
    .await;
    assert!(!repo.text.contains("hunter2"), "{}", repo.text);
    assert!(repo.text.contains("git.example/infra.git"), "{}", repo.text);
}

#[tokio::test]
async fn an_argo_application_in_detail_shows_what_is_out_of_sync_without_credentials() {
    let (context, _) = setup(false, false, false).await;
    let out = tools::call(
        &context,
        "gitops_status",
        &json!({"kind": "application", "name": "shop", "namespace": "argocd"}),
    )
    .await;
    assert!(!out.is_error, "{}", out.text);
    assert!(
        out.text.contains("Sync: OutOfSync") && out.text.contains("Health: Degraded"),
        "{}",
        out.text
    );
    assert!(
        out.text
            .contains("Deployment shop/web: OutOfSync Degraded 0/2 ready"),
        "{}",
        out.text
    );
    assert!(
        !out.text.contains("Service shop/web"),
        "synced and healthy resources stay out: {}",
        out.text
    );
    assert!(out.text.contains("Last operation: Failed"), "{}", out.text);
    assert!(!out.text.contains("hunter2"), "{}", out.text);
}

#[tokio::test]
async fn a_flux_reconcile_annotates_once_the_user_approved() {
    let (context, log) = setup(false, false, false).await;
    let (approver, seen) = approver(Decision::Rejected);
    let args = json!({"kind": "kustomization", "name": "apps", "namespace": "flux-system"});
    let out = changes::run(&context, &approver, "reconcile", &args).await;
    assert!(
        out.is_error && out.text.contains("did not approve"),
        "{}",
        out.text
    );
    assert_eq!(
        seen.lock()[0].title,
        "Reconcile kustomization flux-system/apps"
    );
    assert!(writes(&log).is_empty());

    let (approver, _) = approver_of(Decision::Approved);
    let out = changes::run(&context, &approver, "reconcile", &args).await;
    assert!(!out.is_error, "{}", out.text);
    assert_eq!(
        writes(&log),
        [
            "PATCH /apis/kustomize.toolkit.fluxcd.io/v1/namespaces/flux-system/kustomizations/apps?&fieldManager=kubyl"
        ]
    );
    let patch = &bodies(&log)[0];
    assert!(
        patch["metadata"]["annotations"]["reconcile.fluxcd.io/requestedAt"]
            .as_str()
            .unwrap()
            .contains("T")
    );
    assert!(
        patch.get("spec").is_none(),
        "nothing but the request annotation"
    );
}

fn approver_of(
    decision: Decision,
) -> (
    Arc<dyn kubyl_mcp_core::approval::Approver>,
    Arc<parking_lot::Mutex<Vec<kubyl_mcp_core::approval::Proposal>>>,
) {
    approver(decision)
}

#[tokio::test]
async fn reconciling_with_the_source_asks_the_source_first_and_waits_for_it() {
    let (context, log) = setup(false, false, false).await;
    let (approver, seen) = approver_of(Decision::Approved);
    let out = changes::run(
        &context,
        &approver,
        "reconcile",
        &json!({"kind": "kustomization", "name": "apps", "namespace": "flux-system", "with_source": true}),
    )
    .await;
    assert!(!out.is_error, "{}", out.text);
    assert!(seen.lock()[0].warnings.iter().any(|w| w.contains("source")));
    let writes = writes(&log);
    assert_eq!(writes.len(), 2, "{writes:?}");
    assert!(
        writes[0].contains("gitrepositories/infra"),
        "the source first: {writes:?}"
    );
    assert!(writes[1].contains("kustomizations/apps"), "{writes:?}");
}

#[tokio::test]
async fn a_suspended_flux_object_is_not_reconciled() {
    let (context, log) = setup(false, false, true).await;
    let (approver, seen) = approver_of(Decision::Approved);
    let out = changes::run(
        &context,
        &approver,
        "reconcile",
        &json!({"kind": "kustomization", "name": "apps", "namespace": "flux-system"}),
    )
    .await;
    assert!(
        out.is_error && out.text.contains("suspended"),
        "{}",
        out.text
    );
    assert!(seen.lock().is_empty() && writes(&log).is_empty());
}

#[tokio::test]
async fn an_argo_refresh_only_sets_the_refresh_annotation() {
    let (context, log) = setup(false, false, false).await;
    let (approver, seen) = approver_of(Decision::Approved);
    let out = changes::run(
        &context,
        &approver,
        "reconcile",
        &json!({"kind": "application", "name": "shop", "namespace": "argocd", "hard": true}),
    )
    .await;
    assert!(!out.is_error, "{}", out.text);
    assert_eq!(
        seen.lock()[0].title,
        "Hard refresh application shop/shop"
            .replace("application shop/shop", "application argocd/shop")
    );
    assert_eq!(
        bodies(&log)[0]["metadata"]["annotations"]["argocd.argoproj.io/refresh"],
        "hard"
    );
}

#[tokio::test]
async fn an_argo_sync_shows_the_out_of_sync_resources_and_starts_the_operation_once_approved() {
    let (context, log) = setup(false, false, false).await;
    let args = json!({"name": "shop", "namespace": "argocd", "prune": true});
    let (approver, seen) = approver_of(Decision::Rejected);
    let out = changes::run(&context, &approver, "sync", &args).await;
    assert!(
        out.is_error && out.text.contains("did not approve"),
        "{}",
        out.text
    );
    let card = seen.lock()[0].clone();
    assert_eq!(card.title, "Sync argo cd application argocd/shop");
    assert!(
        card.docs
            .iter()
            .any(|d| d.new.contains("~ Deployment shop/web: OutOfSync")),
        "{card:?}"
    );
    assert!(card.warnings.iter().any(|w| w.contains("Prune")));
    assert!(
        !card.docs.iter().any(|d| d.new.contains("hunter2")),
        "credentials in the repo URL are masked"
    );
    assert!(writes(&log).is_empty());

    let (approver, _) = approver_of(Decision::Approved);
    let out = changes::run(&context, &approver, "sync", &args).await;
    assert!(!out.is_error, "{}", out.text);
    let writes = writes(&log);
    assert_eq!(writes.len(), 1, "{writes:?}");
    let patch = &bodies(&log)[0];
    assert_eq!(patch["operation"]["sync"]["prune"], true);
    assert_eq!(patch["operation"]["initiatedBy"]["username"], "kubyl");
    assert_eq!(
        patch["metadata"]["resourceVersion"], "77",
        "conditional on the version it read"
    );
    assert!(patch["status"]["operationState"].is_null());
}

#[tokio::test]
async fn a_sync_is_refused_while_another_operation_runs_or_for_another_revision_with_auto_sync() {
    let (context, log) = setup(false, true, false).await;
    let (approver, seen) = approver_of(Decision::Approved);
    let out = changes::run(
        &context,
        &approver,
        "sync",
        &json!({"name": "shop", "namespace": "argocd"}),
    )
    .await;
    assert!(
        out.is_error && out.text.contains("already has an operation"),
        "{}",
        out.text
    );

    let (context, _) = setup(true, false, false).await;
    let out = changes::run(
        &context,
        &approver,
        "sync",
        &json!({"name": "shop", "namespace": "argocd", "revision": "feature"}),
    )
    .await;
    assert!(
        out.is_error && out.text.contains("auto-sync is on"),
        "{}",
        out.text
    );
    assert!(seen.lock().is_empty() && writes(&log).is_empty());
}
