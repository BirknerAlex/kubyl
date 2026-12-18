//! Helm for agents against a fake API server (the release storage Secrets) and a fake `helm`
//! script: what the read tools show and hide, and that a rollback or upgrade runs only after
//! the user approved it.
#![cfg(unix)]

mod common;

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::Engine as _;
use common::*;
use kubyl_helm_core::cli::{HelmEnv, HelmInfo, Version};
use kubyl_helm_core::decode;
use kubyl_kube_core::cli::{CliEnv, CliTarget};
use kubyl_mcp_core::approval::Decision;
use kubyl_mcp_core::changes;
use kubyl_mcp_core::helm::HelmAccess;
use kubyl_mcp_core::tools::{self, ToolContext};
use serde_json::{Value, json};

fn manifest(image: &str, replicas: u32) -> String {
    format!(
        "---\n# Source: pg/templates/deploy.yaml\napiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: db\n  namespace: shop\nspec:\n  replicas: {replicas}\n  template:\n    spec:\n      containers:\n        - name: db\n          image: {image}\n"
    )
}

fn release(
    revision: u32,
    status: &str,
    chart_version: &str,
    replicas: u32,
    image: &str,
    password: &str,
) -> Value {
    json!({
        "name": "shop-db", "namespace": "shop", "version": revision,
        "info": {"first_deployed": "2026-12-01T10:00:00Z", "last_deployed": "2026-12-18T07:00:00Z",
                 "description": format!("operation {revision}"), "status": status},
        "chart": {"metadata": {"name": "postgresql", "version": chart_version, "appVersion": "17.2.0"},
                  "values": {"replicas": 1, "image": {"tag": "17"}}},
        "config": {"replicas": replicas, "auth": {"password": password, "database": "app"}},
        "manifest": manifest(image, replicas),
        "hooks": [],
    })
}

fn revisions() -> Vec<(u32, Value)> {
    vec![
        (1, release(1, "failed", "16.0.0", 1, "pg:16.0", "pw-one")),
        (
            2,
            release(2, "superseded", "16.1.0", 1, "pg:16.1", "pw-two"),
        ),
        (
            3,
            release(3, "deployed", "16.2.1", 2, "pg:16.2", "hunter2-very-secret"),
        ),
    ]
}

fn storage_meta(revision: u32, status: &str) -> Value {
    json!({
        "apiVersion": "v1", "kind": "Secret",
        "metadata": {"name": format!("sh.helm.release.v1.shop-db.v{revision}"), "namespace": "shop",
            "resourceVersion": "10", "creationTimestamp": "2026-12-18T07:00:00Z",
            "labels": {"owner": "helm", "name": "shop-db", "version": revision.to_string(), "status": status}},
    })
}

fn storage_secret(revision: u32, release: &Value) -> Value {
    let mut secret = storage_meta(revision, release["info"]["status"].as_str().unwrap());
    let encoded = decode::encode(release);
    secret["data"] = json!({"release": base64::engine::general_purpose::STANDARD.encode(encoded)});
    secret
}

fn router() -> Router {
    Arc::new(|method, path, _, _| {
        if method != "GET" {
            return (405, status(405, "read-only"));
        }
        if path == "/api/v1/secrets" || path == "/api/v1/namespaces/shop/secrets" {
            let items: Vec<Value> = revisions()
                .iter()
                .map(|(n, r)| storage_meta(*n, r["info"]["status"].as_str().unwrap()))
                .collect();
            return (200, list_of("Secret", items));
        }
        if path == "/api/v1/configmaps" || path == "/api/v1/namespaces/shop/configmaps" {
            return (200, list_of("ConfigMap", vec![]));
        }
        for (n, r) in revisions() {
            if path == format!("/api/v1/namespaces/shop/secrets/sh.helm.release.v1.shop-db.v{n}") {
                return (200, storage_secret(n, &r));
            }
        }
        (404, status(404, "not found"))
    })
}

struct Rig {
    context: ToolContext,
    log: Log,
    dir: tempfile::TempDir,
}

impl Rig {
    fn helm_calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.path().join("calls.log"))
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect()
    }

    fn stdin(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("stdin.log")).unwrap_or_default()
    }
}

fn fake_helm(dir: &Path, dry_run_release: &Value) -> PathBuf {
    std::fs::write(dir.join("dry.json"), dry_run_release.to_string()).unwrap();
    // The directory is quoted in the script, so a path with a space works.
    let script = format!(
        "#!/bin/sh\nd='{dir}'\necho \"$@\" >> \"$d/calls.log\"\ncat > \"$d/stdin.log\"\ncase \"$*\" in\n  *--dry-run*) cat \"$d/dry.json\" ;;\n  *) echo '{{\"version\": 4}}' ;;\nesac\n",
        dir = dir.display()
    );
    let path = dir.join("helm");
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

async fn rig(with_helm: bool, dry_run_release: Value) -> Rig {
    let (client, log) = fake_api(router()).await;
    let dir = tempfile::tempdir().unwrap();
    let helm = fake_helm(dir.path(), &dry_run_release);
    let mut context = context(client);
    if with_helm {
        context.helm = Some(Arc::new(HelmAccess {
            info: HelmInfo {
                path: helm,
                version: Version::parse("v3.17.0").unwrap(),
                version_text: "v3.17.0".into(),
                env: HelmEnv::parse(""),
                search_path: None,
                cli_env: Arc::new(CliEnv::inherit()),
            },
            target: Some(CliTarget::new(dir.path().join("kubeconfig"), "kind-dev")),
        }));
    }
    Rig { context, log, dir }
}

async fn read(rig: &Rig, tool: &str, args: Value) -> String {
    let out = tools::call(&rig.context, tool, &args).await;
    assert!(!out.is_error, "{tool}: {}", out.text);
    out.text
}

#[tokio::test]
async fn helm_list_and_history_show_releases_and_revisions() {
    let rig = rig(false, release(4, "deployed", "16.3.0", 2, "pg:16.3", "x")).await;
    let text = read(&rig, "helm_list", json!({})).await;
    assert!(
        text.contains("shop  shop-db  3  deployed  postgresql-16.2.1  17.2.0"),
        "{text}"
    );
    let text = read(&rig, "helm_history", json!({"name": "shop-db"})).await;
    let (three, one) = (
        text.find("revision 3").unwrap(),
        text.find("revision 1").unwrap(),
    );
    assert!(three < one, "newest first: {text}");
    assert!(
        text.contains("revision 2  superseded  postgresql-16.1.0") && text.contains("operation 2"),
        "{text}"
    );
    let missing = tools::call(&rig.context, "helm_history", &json!({"name": "nope"})).await;
    assert!(
        missing.is_error && missing.text.contains("No Helm release named nope"),
        "{}",
        missing.text
    );
}

#[tokio::test]
async fn helm_values_mask_credentials_and_never_return_the_storage_object() {
    let rig = rig(false, release(4, "deployed", "16.3.0", 2, "pg:16.3", "x")).await;
    let text = read(
        &rig,
        "helm_values",
        json!({"name": "shop-db", "namespace": "shop"}),
    )
    .await;
    assert!(
        text.contains("database: app") && text.contains("replicas: 2"),
        "{text}"
    );
    assert!(
        text.contains("password: ••••••••") && !text.contains("hunter2"),
        "{text}"
    );
    assert!(
        !text.contains("image:"),
        "the chart's defaults only come with `all`: {text}"
    );
    let all = read(&rig, "helm_values", json!({"name": "shop-db", "all": true})).await;
    assert!(
        all.contains("tag: '17'") || all.contains("tag: \"17\"") || all.contains("tag: 17"),
        "{all}"
    );
    let old = read(
        &rig,
        "helm_values",
        json!({"name": "shop-db", "revision": 2}),
    )
    .await;
    assert!(
        old.contains("revision 2") && old.contains("replicas: 1"),
        "{old}"
    );
    // The raw object stays refused for agents.
    let raw = tools::call(
        &rig.context,
        "get_resource",
        &json!({"kind": "secret", "name": "sh.helm.release.v1.shop-db.v3", "namespace": "shop"}),
    )
    .await;
    assert!(
        raw.is_error && raw.text.contains("Helm release"),
        "{}",
        raw.text
    );
}

#[tokio::test]
async fn helm_diff_says_where_things_change_without_values_or_manifests() {
    let rig = rig(false, release(4, "deployed", "16.3.0", 2, "pg:16.3", "x")).await;
    let text = read(&rig, "helm_diff", json!({"name": "shop-db"})).await;
    assert!(
        text.contains("revision 2 (postgresql-16.1.0) → 3 (postgresql-16.2.1)"),
        "{text}"
    );
    assert!(text.contains("replicas"), "{text}");
    assert!(text.contains("~ Deployment db: ~ spec.replicas"), "{text}");
    assert!(
        text.contains("spec.template.spec.containers[0].image"),
        "{text}"
    );
    assert!(
        !text.contains("hunter2") && !text.contains("pw-two"),
        "{text}"
    );
    let same = read(
        &rig,
        "helm_diff",
        json!({"name": "shop-db", "from_revision": 3, "to_revision": 3}),
    )
    .await;
    assert!(
        same.contains("Values: unchanged") && same.contains("Objects: 1 unchanged"),
        "{same}"
    );
}

#[tokio::test]
async fn a_rollback_runs_helm_only_after_the_user_approved() {
    let rig = rig(true, release(4, "deployed", "16.3.0", 2, "pg:16.3", "x")).await;
    let args = json!({"name": "shop-db", "namespace": "shop"});
    let (approver, seen) = approver(Decision::Rejected);
    let out = changes::run(&rig.context, &approver, "helm_rollback", &args).await;
    assert!(
        out.is_error && out.text.contains("did not approve"),
        "{}",
        out.text
    );
    assert!(
        rig.helm_calls().is_empty(),
        "nothing ran: {:?}",
        rig.helm_calls()
    );
    let card = seen.lock()[0].clone();
    assert_eq!(
        card.title,
        "Roll back helm release shop/shop-db from revision 3 to 2"
    );
    let values = card
        .docs
        .iter()
        .find(|d| d.label.starts_with("values"))
        .unwrap();
    assert!(
        values.new.contains("replicas: 1")
            && values.old.as_deref().unwrap().contains("replicas: 2")
    );
    assert!(!values.old.as_deref().unwrap().contains("hunter2") && !values.new.contains("pw-two"));
    assert!(card.docs.iter().any(|d| d.label.starts_with("objects")));
    assert!(
        card.warnings
            .iter()
            .any(|w| w.contains("postgresql-16.2.1 to postgresql-16.1.0"))
    );

    let (approver, _) = approver_for(Decision::Approved);
    let out = changes::run(
        &rig.context,
        &approver,
        "helm_rollback",
        &json!({"name": "shop-db", "namespace": "shop", "revision": 1}),
    )
    .await;
    assert!(!out.is_error, "{}", out.text);
    assert!(out.text.contains("revision 1"), "{}", out.text);
    let calls = rig.helm_calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(
        calls[0].starts_with("rollback shop-db 1 --namespace shop"),
        "{}",
        calls[0]
    );
    assert!(calls[0].contains("--kube-context kind-dev"), "{}", calls[0]);
    assert!(
        rig.log.lock().iter().all(|l| l.starts_with("GET")),
        "Kubyl itself only read"
    );
}

fn approver_for(
    decision: Decision,
) -> (
    Arc<dyn kubyl_mcp_core::approval::Approver>,
    Arc<parking_lot::Mutex<Vec<kubyl_mcp_core::approval::Proposal>>>,
) {
    approver(decision)
}

#[tokio::test]
async fn a_rollback_to_the_current_revision_or_a_missing_one_changes_nothing() {
    let rig = rig(true, release(4, "deployed", "16.3.0", 2, "pg:16.3", "x")).await;
    let (approver, seen) = approver_for(Decision::Approved);
    let out = changes::run(
        &rig.context,
        &approver,
        "helm_rollback",
        &json!({"name": "shop-db", "revision": 3}),
    )
    .await;
    assert!(out.text.contains("already at revision 3"), "{}", out.text);
    let out = changes::run(
        &rig.context,
        &approver,
        "helm_rollback",
        &json!({"name": "shop-db", "revision": 9}),
    )
    .await;
    assert!(
        out.is_error && out.text.contains("has no revision 9 (it has: 3, 2, 1)"),
        "{}",
        out.text
    );
    assert!(seen.lock().is_empty() && rig.helm_calls().is_empty());
}

#[tokio::test]
async fn an_upgrade_is_dry_run_shown_and_applied_with_the_previewed_chart_version() {
    let rig = rig(
        true,
        release(
            4,
            "pending-upgrade",
            "16.3.0",
            3,
            "pg:16.3",
            "new-secret-pw",
        ),
    )
    .await;
    let (approver, seen) = approver_for(Decision::Approved);
    let args = json!({"name": "shop-db", "namespace": "shop", "chart": "bitnami/postgresql", "values": "replicas: 3\n"});
    let out = changes::run(&rig.context, &approver, "helm_upgrade", &args).await;
    assert!(!out.is_error, "{}", out.text);
    let card = seen.lock()[0].clone();
    assert_eq!(
        card.title,
        "Upgrade helm release shop/shop-db to postgresql-16.3.0"
    );
    assert!(
        card.warnings
            .iter()
            .any(|w| w.contains("postgresql-16.2.1 to postgresql-16.3.0"))
    );
    let values = card
        .docs
        .iter()
        .find(|d| d.label.starts_with("values"))
        .unwrap();
    assert!(
        values.new.contains("replicas: 3") && !values.new.contains("new-secret-pw"),
        "{}",
        values.new
    );

    let calls = rig.helm_calls();
    assert_eq!(calls.len(), 2, "a dry run, then the upgrade: {calls:?}");
    assert!(
        calls[0].contains("upgrade shop-db bitnami/postgresql")
            && calls[0].contains("--dry-run=server"),
        "{}",
        calls[0]
    );
    assert!(
        calls[1].contains("--version 16.3.0")
            && calls[1].contains("--reuse-values")
            && !calls[1].contains("--dry-run"),
        "{}",
        calls[1]
    );
    assert_eq!(
        rig.stdin().trim(),
        "replicas: 3",
        "values go through stdin, never the command line"
    );
}

#[tokio::test]
async fn a_rejected_upgrade_only_dry_runs_and_bad_input_runs_nothing() {
    let rig = rig(
        true,
        release(4, "pending-upgrade", "16.3.0", 3, "pg:16.3", "x"),
    )
    .await;
    let (approver, _) = approver_for(Decision::Rejected);
    let out = changes::run(
        &rig.context,
        &approver,
        "helm_upgrade",
        &json!({"name": "shop-db", "chart": "bitnami/postgresql"}),
    )
    .await;
    assert!(
        out.is_error && out.text.contains("did not approve"),
        "{}",
        out.text
    );
    assert_eq!(
        rig.helm_calls().len(),
        1,
        "only the dry run: {:?}",
        rig.helm_calls()
    );
    assert!(rig.helm_calls()[0].contains("--dry-run"));
    for args in [
        json!({"name": "shop-db", "chart": "justaname"}),
        json!({"name": "shop-db", "chart": "--evil/flag"}),
        json!({"name": "shop-db", "chart": "a/b", "values": "a: [unclosed"}),
    ] {
        let out = changes::run(&rig.context, &approver, "helm_upgrade", &args).await;
        assert!(out.is_error, "{args}: {}", out.text);
    }
    assert_eq!(rig.helm_calls().len(), 1);
}

#[tokio::test]
async fn an_upgrade_that_produces_the_same_release_changes_nothing() {
    // The dry run renders exactly what is deployed.
    let same = release(
        4,
        "pending-upgrade",
        "16.2.1",
        2,
        "pg:16.2",
        "hunter2-very-secret",
    );
    let rig = rig(true, same).await;
    let (approver, seen) = approver_for(Decision::Approved);
    let out = changes::run(
        &rig.context,
        &approver,
        "helm_upgrade",
        &json!({"name": "shop-db", "chart": "bitnami/postgresql"}),
    )
    .await;
    assert!(out.text.contains("Nothing would change"), "{}", out.text);
    assert!(seen.lock().is_empty());
}

#[tokio::test]
async fn without_a_usable_helm_the_change_tools_say_so_and_the_read_tools_still_work() {
    let rig = rig(false, release(4, "deployed", "16.3.0", 2, "pg:16.3", "x")).await;
    let (approver, seen) = approver_for(Decision::Approved);
    for (tool, args) in [
        ("helm_rollback", json!({"name": "shop-db"})),
        ("helm_upgrade", json!({"name": "shop-db", "chart": "a/b"})),
    ] {
        let out = changes::run(&rig.context, &approver, tool, &args).await;
        assert!(
            out.is_error && out.text.contains("`helm` CLI isn't available"),
            "{}",
            out.text
        );
    }
    assert!(seen.lock().is_empty());
    assert!(read(&rig, "helm_list", json!({})).await.contains("shop-db"));
}
