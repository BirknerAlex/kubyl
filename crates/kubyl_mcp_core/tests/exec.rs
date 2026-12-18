//! `exec_in_pod`, `dns_check` and `connectivity_check` against a fake API server that also
//! answers exec over WebSocket: what the user is shown, and that nothing runs before they approve.

mod common;

use std::sync::Arc;

use common::*;
use kubyl_mcp_core::approval::Decision;
use kubyl_mcp_core::changes;
use kubyl_mcp_core::handler::{Scope, ToolsHandler, Writes};
use kubyl_mcp_core::server::Handler;
use kubyl_mcp_core::tools::ToolContext;
use serde_json::{Value, json};
use tokio::sync::watch;

fn pod(name: &str, containers: &[&str], running: bool) -> Value {
    json!({
        "apiVersion": "v1", "kind": "Pod",
        "metadata": {"name": name, "namespace": "shop", "uid": format!("{name}-uid")},
        "spec": {
            "containers": containers.iter().map(|c| json!({
                "name": c, "image": "web:1",
                "volumeMounts": [{"name": "creds", "mountPath": "/etc/creds"}, {"name": "data", "mountPath": "/data"}],
            })).collect::<Vec<_>>(),
            "volumes": [{"name": "creds", "secret": {"secretName": "db"}}, {"name": "data", "emptyDir": {}}],
        },
        "status": {"phase": if running { "Running" } else { "Pending" },
            "containerStatuses": containers.iter().map(|c| json!({
                "name": c, "ready": running, "restartCount": 0,
                "state": if running { json!({"running": {}}) } else { json!({"waiting": {"reason": "ContainerCreating"}}) },
            })).collect::<Vec<_>>()},
    })
}

fn router() -> Router {
    Arc::new(|method, path, _, _| match (method, path) {
        ("GET", "/api/v1/namespaces/shop/pods/web-1") => (200, pod("web-1", &["web"], true)),
        ("GET", "/api/v1/namespaces/shop/pods/two") => (200, pod("two", &["web", "sidecar"], true)),
        ("GET", "/api/v1/namespaces/shop/pods/pending") => (200, pod("pending", &["web"], false)),
        _ => (404, status(404, "not found")),
    })
}

async fn setup(
    reply: impl Fn(&str, &[String]) -> ExecReply + Send + Sync + 'static,
) -> (ToolContext, ExecLog) {
    let (client, _log, execs) = fake_api_with_exec(router(), reply).await;
    (context(client), execs)
}

fn echo(_: &str, command: &[String]) -> ExecReply {
    ExecReply {
        stdout: format!("ran: {}\n", command.join(" ")),
        ..ExecReply::default()
    }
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
async fn a_command_runs_after_the_user_saw_its_exact_line() {
    let (context, execs) = setup(echo).await;
    let args = json!({"name": "web-1", "namespace": "shop", "command": ["ls", "-la", "/my dir"]});
    let (out, proposals) = run(&context, Decision::Approved, "exec_in_pod", args).await;
    assert!(!out.is_error, "{}", out.text);
    assert!(
        out.text
            .starts_with("Exit code 0\n--- stdout ---\nran: ls -la /my dir"),
        "{}",
        out.text
    );
    assert_eq!(execs.lock().as_slice(), ["web-1 ls -la /my dir"]);
    let card = &proposals[0];
    assert_eq!(card.title, "Run `ls -la '/my dir'` in pod shop/web-1");
    assert_eq!(card.docs[0].label, "pod shop/web-1, container web");
    assert_eq!(card.docs[0].new, "ls -la '/my dir'\n");
    assert!(
        card.warnings
            .iter()
            .any(|w| w.contains("inside the workload"))
    );
}

#[tokio::test]
async fn a_shell_line_is_shown_as_the_shell_command_it_is() {
    let (context, execs) = setup(echo).await;
    let (out, proposals) = run(
        &context,
        Decision::Approved,
        "exec_in_pod",
        json!({"name": "web-1", "namespace": "shop", "shell": "ps aux | grep it's"}),
    )
    .await;
    assert!(!out.is_error, "{}", out.text);
    assert_eq!(proposals[0].docs[0].new, "sh -c 'ps aux | grep it'\\''s'\n");
    assert_eq!(execs.lock().as_slice(), ["web-1 sh -c ps aux | grep it's"]);
}

#[tokio::test]
async fn nothing_runs_without_approval() {
    let (context, execs) = setup(echo).await;
    let (out, proposals) = run(
        &context,
        Decision::Rejected,
        "exec_in_pod",
        json!({"name": "web-1", "namespace": "shop", "command": ["id"]}),
    )
    .await;
    assert!(
        out.is_error && out.text.contains("did not approve"),
        "{}",
        out.text
    );
    assert_eq!(proposals.len(), 1);
    assert!(execs.lock().is_empty());
}

#[tokio::test]
async fn a_failing_command_is_a_result_with_its_exit_code_and_stderr() {
    let (context, _) = setup(|_, _| ExecReply {
        stderr: "no such file\n".into(),
        exit_code: 3,
        ..ExecReply::default()
    })
    .await;
    let (out, _) = run(
        &context,
        Decision::Approved,
        "exec_in_pod",
        json!({"name": "web-1", "namespace": "shop", "command": ["cat", "/nope"]}),
    )
    .await;
    assert!(!out.is_error, "{}", out.text);
    assert!(out.text.starts_with("Exit code 3"), "{}", out.text);
    assert!(
        out.text.contains("--- stderr ---\nno such file"),
        "{}",
        out.text
    );
}

#[tokio::test]
async fn credential_like_lines_of_an_environment_dump_are_masked() {
    let (context, _) = setup(|_, _| ExecReply {
        stdout: "PATH=/usr/bin\nPWD=/app\nDB_PASSWORD=hunter2\nAPI_TOKEN=abc123\nREGION=eu\n"
            .into(),
        ..ExecReply::default()
    })
    .await;
    let (out, proposals) = run(
        &context,
        Decision::Approved,
        "exec_in_pod",
        json!({"name": "web-1", "namespace": "shop", "command": ["env"]}),
    )
    .await;
    assert!(
        out.text.contains("PATH=/usr/bin") && out.text.contains("REGION=eu"),
        "{}",
        out.text
    );
    assert!(
        out.text.contains("DB_PASSWORD=••••••••") && out.text.contains("API_TOKEN=••••••••"),
        "{}",
        out.text
    );
    assert!(
        !out.text.contains("hunter2") && !out.text.contains("abc123"),
        "{}",
        out.text
    );
    assert!(
        proposals[0]
            .warnings
            .iter()
            .any(|w| w.contains("environment"))
    );
}

#[tokio::test]
async fn commands_that_read_credentials_are_flagged_on_the_card() {
    let (context, _) = setup(echo).await;
    for (shell, expected) in [
        (
            "cat /var/run/secrets/kubernetes.io/serviceaccount/token",
            "service-account token",
        ),
        ("cat /etc/creds/password", "mounted Secret (/etc/creds)"),
        ("cat /root/.aws/credentials", "credentials file"),
        ("cat /proc/1/environ", "environment"),
    ] {
        let (_, proposals) = run(
            &context,
            Decision::Rejected,
            "exec_in_pod",
            json!({"name": "web-1", "namespace": "shop", "shell": shell}),
        )
        .await;
        assert!(
            proposals[0].warnings.iter().any(|w| w.contains(expected)),
            "{shell}: {:?}",
            proposals[0].warnings
        );
    }
    // A mount that holds no Secret isn't flagged.
    let (_, proposals) = run(
        &context,
        Decision::Rejected,
        "exec_in_pod",
        json!({"name": "web-1", "namespace": "shop", "shell": "ls /data"}),
    )
    .await;
    assert_eq!(
        proposals[0].warnings.len(),
        1,
        "{:?}",
        proposals[0].warnings
    );
}

#[tokio::test]
async fn bad_requests_never_reach_the_user_or_the_pod() {
    let (context, execs) = setup(echo).await;
    for (args, expected) in [
        (json!({"name": "web-1", "namespace": "shop"}), "`command`"),
        (
            json!({"name": "web-1", "namespace": "shop", "command": ["id"], "shell": "id"}),
            "not both",
        ),
        (
            json!({"name": "web-1", "namespace": "shop", "command": []}),
            "program",
        ),
        (
            json!({"name": "web-1", "namespace": "shop", "command": "id"}),
            "array",
        ),
        (
            json!({"name": "two", "namespace": "shop", "command": ["id"]}),
            "several containers",
        ),
        (
            json!({"name": "web-1", "namespace": "shop", "container": "nope", "command": ["id"]}),
            "no container `nope`",
        ),
        (
            json!({"name": "pending", "namespace": "shop", "command": ["id"]}),
            "isn't running",
        ),
        (
            json!({"name": "ghost", "namespace": "shop", "command": ["id"]}),
            "doesn't exist",
        ),
    ] {
        let (out, proposals) = run(&context, Decision::Approved, "exec_in_pod", args.clone()).await;
        assert!(
            out.is_error && out.text.contains(expected),
            "{args}: {}",
            out.text
        );
        assert!(proposals.is_empty(), "{args}");
    }
    assert!(execs.lock().is_empty());
    // With several containers, naming one works.
    let (out, _) = run(
        &context,
        Decision::Approved,
        "exec_in_pod",
        json!({"name": "two", "namespace": "shop", "container": "sidecar", "command": ["id"]}),
    )
    .await;
    assert!(!out.is_error, "{}", out.text);
}

#[tokio::test]
async fn the_handler_refuses_exec_while_changes_are_off_and_on_read_only_clusters() {
    let (context, execs) = setup(echo).await;
    let (tx, rx) = watch::channel(false);
    let (approver, _) = approver(Decision::Approved);
    let writes = |enabled| Writes {
        enabled,
        approver: approver.clone(),
        off_message: "Changes are off.".into(),
    };
    let args =
        json!({"name": "web-1", "namespace": "shop", "command": ["id"], "host": "a", "port": 80});
    let (_c, crx) = watch::channel(context.clone());
    let off = ToolsHandler::new(Scope::Cluster(crx), Some(writes(rx)));
    for name in kubyl_mcp_core::exec::NAMES {
        assert_eq!(
            off.call(name, args.clone()).await.text,
            "Changes are off.",
            "{name}"
        );
    }
    tx.send(true).unwrap();
    let mut locked = context.clone();
    locked.caps.read_only = true;
    let (_c, crx) = watch::channel(locked);
    let (_t, rx) = watch::channel(true);
    let read_only = ToolsHandler::new(Scope::Cluster(crx), Some(writes(rx)));
    for name in kubyl_mcp_core::exec::NAMES {
        let out = read_only.call(name, args.clone()).await;
        assert!(
            out.is_error && out.text.contains("read-only"),
            "{name}: {}",
            out.text
        );
    }
    assert!(execs.lock().is_empty());
}

// ----- the check Pods -----

fn check_router(created: Arc<parking_lot::Mutex<Option<Value>>>, exit_code: i32) -> Router {
    Arc::new(move |method, path, _, body| match (method, path) {
        ("POST", "/api/v1/namespaces/shop/pods") => {
            *created.lock() = Some(body.clone());
            (201, body.clone())
        }
        ("GET", p)
            if p.starts_with("/api/v1/namespaces/shop/pods/kubyl-check-")
                && p.ends_with("/log") =>
        {
            (
                200,
                Value::String(if exit_code == 0 {
                    "Connection to api open\n".into()
                } else {
                    "nc: api (10.0.0.1:80): Operation timed out\n".into()
                }),
            )
        }
        ("GET", p) if p.starts_with("/api/v1/namespaces/shop/pods/kubyl-check-") => {
            let mut pod = created.lock().clone().unwrap_or(Value::Null);
            pod["status"] = json!({"phase": if exit_code == 0 { "Succeeded" } else { "Failed" },
                "containerStatuses": [{"name": "check", "ready": false, "restartCount": 0,
                    "state": {"terminated": {"exitCode": exit_code}}}]});
            (200, pod)
        }
        ("DELETE", p) if p.starts_with("/api/v1/namespaces/shop/pods/kubyl-check-") => {
            (200, json!({"kind": "Status", "status": "Success"}))
        }
        _ => (404, status(404, "not found")),
    })
}

#[tokio::test]
async fn a_connectivity_check_runs_nc_in_a_short_lived_hardened_pod_and_deletes_it() {
    let created: Arc<parking_lot::Mutex<Option<Value>>> = Arc::default();
    let (client, log) = fake_api(check_router(created.clone(), 0)).await;
    let mut context = context(client);
    context.debug_image = "debug:1".into();
    let args = json!({"host": "api.shop.svc", "port": 80, "namespace": "shop"});
    let (out, proposals) = run(&context, Decision::Approved, "connectivity_check", args).await;
    assert!(!out.is_error, "{}", out.text);
    assert!(
        out.text.contains("succeeded (exit code 0)") && out.text.contains("Connection to api open"),
        "{}",
        out.text
    );
    assert!(
        proposals[0].title.contains("api.shop.svc:80"),
        "{}",
        proposals[0].title
    );
    assert!(
        proposals[0]
            .warnings
            .iter()
            .any(|w| w.contains("short-lived Pod") && w.contains("debug:1"))
    );
    let pod = created.lock().clone().unwrap();
    assert_eq!(
        pod["spec"]["containers"][0]["command"],
        json!([
            "sh",
            "-c",
            "nc -w 5 \"$1\" \"$2\" </dev/null && echo \"connected to $1:$2\"",
            "check",
            "api.shop.svc",
            "80"
        ])
    );
    assert_eq!(pod["spec"]["containers"][0]["image"], "debug:1");
    assert_eq!(pod["spec"]["restartPolicy"], "Never");
    assert_eq!(pod["spec"]["automountServiceAccountToken"], false);
    assert_eq!(pod["spec"]["securityContext"]["runAsNonRoot"], true);
    assert_eq!(
        pod["spec"]["containers"][0]["securityContext"]["allowPrivilegeEscalation"],
        false
    );
    let writes = writes(&log);
    assert!(
        writes[0].starts_with("POST /api/v1/namespaces/shop/pods"),
        "{writes:?}"
    );
    assert!(
        writes
            .last()
            .unwrap()
            .starts_with("DELETE /api/v1/namespaces/shop/pods/kubyl-check-"),
        "cleaned up: {writes:?}"
    );
}

#[tokio::test]
async fn a_failed_check_says_so_and_still_cleans_up_and_a_rejected_one_creates_nothing() {
    let created: Arc<parking_lot::Mutex<Option<Value>>> = Arc::default();
    let (client, log) = fake_api(check_router(created.clone(), 1)).await;
    let context = context(client);
    let (out, _) = run(
        &context,
        Decision::Rejected,
        "dns_check",
        json!({"host": "example.com", "namespace": "shop"}),
    )
    .await;
    assert!(out.is_error && out.text.contains("did not approve"));
    assert!(writes(&log).is_empty());

    let (out, _) = run(
        &context,
        Decision::Approved,
        "dns_check",
        json!({"host": "example.com", "namespace": "shop"}),
    )
    .await;
    assert!(!out.is_error, "a failed check is a result: {}", out.text);
    assert!(out.text.contains("failed (exit code 1)"), "{}", out.text);
    assert_eq!(
        created.lock().clone().unwrap()["spec"]["containers"][0]["command"],
        json!(["nslookup", "example.com"])
    );
    assert!(writes(&log).last().unwrap().starts_with("DELETE"));
    assert_eq!(
        created.lock().clone().unwrap()["spec"]["containers"][0]["image"],
        "busybox:1.37"
    );
}

#[tokio::test]
async fn hosts_that_could_be_options_or_shell_words_are_refused() {
    let created: Arc<parking_lot::Mutex<Option<Value>>> = Arc::default();
    let (client, log) = fake_api(check_router(created, 0)).await;
    let context = context(client);
    for host in ["-h", "a b", "a;rm -rf /", "$(id)", ""] {
        let (out, proposals) = run(
            &context,
            Decision::Approved,
            "dns_check",
            json!({"host": host, "namespace": "shop"}),
        )
        .await;
        assert!(out.is_error, "{host:?}: {}", out.text);
        assert!(proposals.is_empty());
    }
    let (out, _) = run(
        &context,
        Decision::Approved,
        "connectivity_check",
        json!({"host": "a", "port": 0, "namespace": "shop"}),
    )
    .await;
    assert!(out.is_error);
    assert!(writes(&log).is_empty());
}
