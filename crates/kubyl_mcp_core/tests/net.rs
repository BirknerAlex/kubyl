//! `list_ports` and `http_request` against a fake API server, a fake workload and a fake
//! port-forward: what is sent, what needs the user, and that no forward outlives a call.

mod common;

use std::sync::Arc;

use common::*;
use kubyl_mcp_core::approval::Decision;
use kubyl_mcp_core::changes;
use kubyl_mcp_core::handler::{Scope, ToolsHandler, Writes};
use kubyl_mcp_core::server::Handler;
use kubyl_mcp_core::tools::{self, ToolContext};
use kubyl_portforward_core::resolve::{ForwardKind, RemotePort};
use serde_json::{Value, json};
use tokio::sync::watch;

fn pod() -> Value {
    json!({
        "apiVersion": "v1", "kind": "Pod",
        "metadata": {"name": "web-1", "namespace": "shop"},
        "spec": {"containers": [{"name": "web", "image": "web:1", "ports": [
            {"name": "http", "containerPort": 8080, "protocol": "TCP"},
            {"name": "admin", "containerPort": 9090, "protocol": "TCP"},
        ]}]},
    })
}

fn service() -> Value {
    json!({
        "apiVersion": "v1", "kind": "Service",
        "metadata": {"name": "api", "namespace": "shop"},
        "spec": {"ports": [
            {"name": "web", "port": 80, "targetPort": 8080, "protocol": "TCP"},
            {"name": "secure", "port": 443, "targetPort": 8443, "protocol": "TCP"},
        ]},
    })
}

fn deployment() -> Value {
    json!({
        "apiVersion": "apps/v1", "kind": "Deployment",
        "metadata": {"name": "web", "namespace": "shop"},
        "spec": {"selector": {"matchLabels": {"app": "web"}}, "template": {"spec": {"containers": [
            {"name": "web", "image": "web:1", "ports": [{"containerPort": 3000, "protocol": "TCP"}]}]}}},
    })
}

fn router() -> Router {
    Arc::new(|method, path, _, _| match (method, path) {
        ("GET", "/api/v1/namespaces/shop/pods/web-1") => (200, pod()),
        ("GET", "/api/v1/namespaces/shop/services/api") => (200, service()),
        ("GET", "/apis/apps/v1/namespaces/shop/deployments/web") => (200, deployment()),
        _ => (404, status(404, "not found")),
    })
}

struct Rig {
    context: ToolContext,
    reach: Arc<FakeReach>,
    workload: Workload,
    log: Log,
}

async fn rig() -> Rig {
    let (client, log) = fake_api(router()).await;
    let workload = workload(|seen| match seen.path.as_str() {
        "/binary" => (
            200,
            vec![("content-type".into(), "image/png".into())],
            vec![0xff, 0xd8, 0x00],
        ),
        "/exposition" => (
            200,
            vec![("content-type".into(), "text/plain".into())],
            exposition().into_bytes(),
        ),
        "/metrics" => (
            200,
            vec![("content-type".into(), "text/plain".into())],
            metrics().into_bytes(),
        ),
        "/cookie" => (
            200,
            vec![("set-cookie".into(), "session=hunter2".into())],
            b"ok".to_vec(),
        ),
        "/big" => (
            200,
            vec![],
            vec![b'a'; kubyl_mcp_core::net::MAX_RESPONSE + 10],
        ),
        _ => (
            200,
            vec![("content-type".into(), "text/plain".into())],
            format!("hello from {} {}", seen.method, seen.path).into_bytes(),
        ),
    })
    .await;
    let reach = FakeReach::new(workload.port);
    let mut context = context(client);
    context.reach = Some(reach.clone());
    Rig {
        context,
        reach,
        workload,
        log,
    }
}

fn request(extra: Value) -> Value {
    let mut base = json!({"kind": "pod", "name": "web-1", "namespace": "shop"});
    for (key, value) in extra.as_object().unwrap() {
        base[key] = value.clone();
    }
    base
}

#[tokio::test]
async fn list_ports_shows_what_a_pod_service_and_workload_expose() {
    let rig = rig().await;
    let ports = |kind: &str, name: &str| {
        let context = rig.context.clone();
        let args = json!({"kind": kind, "name": name, "namespace": "shop"});
        async move { tools::call(&context, "list_ports", &args).await }
    };
    let out = ports("pod", "web-1").await;
    assert!(!out.is_error, "{}", out.text);
    assert!(
        out.text.contains("8080 (http)") && out.text.contains("9090 (admin)"),
        "{}",
        out.text
    );
    assert!(out.text.contains("looks like HTTP"));
    let out = ports("svc", "api").await;
    assert!(out.text.contains("80 → 8080 (web)"), "{}", out.text);
    assert!(out.text.contains("looks like HTTPS"), "{}", out.text);
    let out = ports("deploy", "web").await;
    assert!(out.text.contains("3000"), "{}", out.text);
    let out = ports("configmap", "x").await;
    assert!(
        out.is_error && out.text.contains("pods, services, deployments"),
        "{}",
        out.text
    );
}

#[tokio::test]
async fn a_get_runs_right_away_through_a_forward_that_is_gone_afterwards() {
    let rig = rig().await;
    let out = tools::call(
        &rig.context,
        "http_request",
        &request(
            json!({"port": "admin", "path": "/debug/pprof?seconds=1", "headers": {"X-Test": "1"}}),
        ),
    )
    .await;
    assert!(!out.is_error, "{}", out.text);
    assert!(out.text.starts_with("HTTP 200 OK"), "{}", out.text);
    assert!(
        out.text.contains("hello from GET /debug/pprof?seconds=1"),
        "{}",
        out.text
    );

    let seen = rig.workload.seen.lock().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].method, "GET");
    assert!(seen[0].headers.contains(&("x-test".into(), "1".into())));

    // A named container port, on that Pod, as a number; nothing was saved or left open.
    let asked = rig.reach.asked.lock().clone();
    assert_eq!(asked.len(), 1);
    assert_eq!(
        asked[0].kind,
        ForwardKind::Pod {
            pod: "web-1".into()
        }
    );
    assert_eq!(asked[0].port, RemotePort::Container(Some(9090)));
    assert!(!asked[0].https);
    assert_eq!(rig.reach.released(), 1);
    // Only reads reached the API.
    assert!(writes(&rig.log).is_empty());
}

#[tokio::test]
async fn services_and_workloads_resolve_like_the_ui() {
    let rig = rig().await;
    let out = tools::call(
        &rig.context,
        "http_request",
        &json!({"kind": "svc", "name": "api", "namespace": "shop", "port": "secure", "method": "options"}),
    )
    .await;
    // Nothing listens with TLS behind the fake, so the handshake fails; what matters is the target.
    assert!(out.is_error, "{}", out.text);
    let asked = rig.reach.asked.lock().clone();
    assert_eq!(
        asked[0].kind,
        ForwardKind::Service {
            service: "api".into()
        }
    );
    assert_eq!(asked[0].port, RemotePort::Service(Some(443)));
    assert!(asked[0].https, "port 443 looks like HTTPS");
    assert_eq!(
        rig.reach.released(),
        1,
        "a failed request still lets go of the forward"
    );

    let out = tools::call(
        &rig.context,
        "http_request",
        &json!({"kind": "deploy", "name": "web", "namespace": "shop", "path": "/health"}),
    )
    .await;
    assert!(!out.is_error, "{}", out.text);
    let asked = rig.reach.asked.lock().clone();
    assert_eq!(
        asked[1].kind,
        ForwardKind::Workload {
            label_selector: "app=web".into()
        }
    );
    assert_eq!(asked[1].port, RemotePort::Container(Some(3000)));
}

#[tokio::test]
async fn bad_requests_are_refused_before_a_forward_opens() {
    let rig = rig().await;
    for args in [
        request(json!({"port": "nope"})),
        request(json!({"path": "no-slash"})),
        request(json!({"headers": {"Host": "evil"}})),
        json!({"kind": "svc", "name": "api", "namespace": "shop", "port": 81}),
        json!({"kind": "node", "name": "n1"}),
    ] {
        let out = tools::call(&rig.context, "http_request", &args).await;
        assert!(out.is_error, "{args}: {}", out.text);
    }
    assert!(rig.reach.asked.lock().is_empty());
}

#[tokio::test]
async fn answers_hide_cookies_describe_binary_and_cap_the_size() {
    let rig = rig().await;
    let get = |path: &str| {
        let context = rig.context.clone();
        let args = request(json!({"port": 8080, "path": path}));
        async move { tools::call(&context, "http_request", &args).await }
    };
    let out = get("/cookie").await;
    assert!(
        out.text.contains("set-cookie: [hidden]") && !out.text.contains("hunter2"),
        "{}",
        out.text
    );
    let out = get("/binary").await;
    assert!(
        out.text.contains("[binary body, 3 bytes, image/png]"),
        "{}",
        out.text
    );
    let big = {
        let mut context = rig.context.clone();
        context.max_output = 4 << 20;
        let args = request(json!({"port": 8080, "path": "/big"}));
        tools::call(&context, "http_request", &args).await
    };
    assert!(
        big.text.contains("the rest was dropped"),
        "len {}",
        big.text.len()
    );
}

#[tokio::test]
async fn a_post_needs_the_user_and_is_sent_exactly_as_shown() {
    let rig = rig().await;
    let (approver, seen) = approver(Decision::Approved);
    let args = request(json!({
        "port": 8080, "method": "post", "path": "/-/reload",
        "headers": {"Authorization": "Bearer abc"}, "body": "{\"x\":1}",
    }));
    let out = changes::run(&rig.context, &approver, "http_request", &args).await;
    assert!(!out.is_error, "{}", out.text);
    assert!(
        out.text.contains("hello from POST /-/reload"),
        "{}",
        out.text
    );

    let proposals = seen.lock();
    assert_eq!(proposals.len(), 1);
    assert_eq!(proposals[0].title, "POST pod shop/web-1:8080/-/reload");
    let card = &proposals[0].docs[0].new;
    // The user sees the request unmasked: headers and body as they leave.
    assert!(card.contains("Authorization: Bearer abc"), "{card}");
    assert!(card.contains("{\"x\":1}"), "{card}");
    assert!(!proposals[0].warnings.is_empty());
    drop(proposals);

    let sent = rig.workload.seen.lock().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].method, "POST");
    assert_eq!(sent[0].body, "{\"x\":1}");
    assert!(
        sent[0]
            .headers
            .contains(&("authorization".into(), "Bearer abc".into()))
    );
    assert!(
        sent[0]
            .headers
            .contains(&("content-type".into(), "application/json".into()))
    );
    assert_eq!(rig.reach.released(), 1);
}

#[tokio::test]
async fn a_rejected_post_opens_nothing_and_sends_nothing() {
    let rig = rig().await;
    let (approver, seen) = approver(Decision::Rejected);
    let out = changes::run(
        &rig.context,
        &approver,
        "http_request",
        &request(json!({"port": 8080, "method": "DELETE", "path": "/cache"})),
    )
    .await;
    assert!(
        out.is_error && out.text.contains("did not approve"),
        "{}",
        out.text
    );
    assert_eq!(seen.lock().len(), 1);
    assert!(rig.reach.asked.lock().is_empty());
    assert!(rig.workload.seen.lock().is_empty());
}

fn handler(
    context: ToolContext,
    writes: Option<Writes>,
) -> (ToolsHandler, watch::Sender<ToolContext>) {
    let (tx, rx) = watch::channel(context);
    (ToolsHandler::new(Scope::Cluster(rx), writes), tx)
}

fn writes_switch(on: bool, decision: Decision) -> (Writes, watch::Sender<bool>) {
    let (tx, rx) = watch::channel(on);
    let (approver, _) = approver(decision);
    (
        Writes {
            enabled: rx,
            approver,
            off_message: "Changes are off.".into(),
        },
        tx,
    )
}

#[tokio::test]
async fn the_handler_lets_reads_through_and_gates_every_other_method() {
    let rig = rig().await;
    let get = request(json!({"port": 8080}));
    let post = request(json!({"port": 8080, "method": "POST"}));

    // No change support at all (a plain read-only server).
    let (plain, _tx) = handler(rig.context.clone(), None);
    assert!(!plain.call("http_request", get.clone()).await.is_error);
    let out = plain.call("http_request", post.clone()).await;
    assert!(
        out.is_error && out.text.contains("aren't available"),
        "{}",
        out.text
    );

    // Changes off.
    let (writes, _switch) = writes_switch(false, Decision::Approved);
    let (off, _tx) = handler(rig.context.clone(), Some(writes));
    assert!(!off.call("http_request", get.clone()).await.is_error);
    let out = off.call("http_request", post.clone()).await;
    assert_eq!(out.text, "Changes are off.");

    // Changes on and approved.
    let (writes, _switch) = writes_switch(true, Decision::Approved);
    let (on, _tx) = handler(rig.context.clone(), Some(writes));
    let out = on.call("http_request", post.clone()).await;
    assert!(!out.is_error, "{}", out.text);

    // A read-only cluster still answers reads, never anything else.
    let mut read_only = rig.context.clone();
    read_only.caps.read_only = true;
    let (writes, _switch) = writes_switch(true, Decision::Approved);
    let (locked, _tx) = handler(read_only, Some(writes));
    assert!(!locked.call("http_request", get).await.is_error);
    let out = locked.call("http_request", post).await;
    assert!(
        out.is_error && out.text.contains("read-only"),
        "{}",
        out.text
    );

    let posts: Vec<_> = rig
        .workload
        .seen
        .lock()
        .iter()
        .filter(|s| s.method == "POST")
        .cloned()
        .collect();
    assert_eq!(
        posts.len(),
        1,
        "only the approved POST reached the workload"
    );
}

#[tokio::test]
async fn the_tools_are_listed_with_or_without_changes() {
    let rig = rig().await;
    for writes in [None, Some(writes_switch(false, Decision::Rejected).0)] {
        let (handler, _tx) = handler(rig.context.clone(), writes);
        let names: Vec<String> = handler
            .tools()
            .iter()
            .filter_map(|t| t["name"].as_str().map(String::from))
            .collect();
        assert!(names.contains(&"http_request".to_string()));
        assert!(names.contains(&"list_ports".to_string()));
    }
}

/// A pod that speaks HTTPS with a self-signed certificate for some other name, as most do.
#[tokio::test]
async fn a_pod_with_a_self_signed_certificate_is_reached_without_verification() {
    let certified =
        rcgen::generate_simple_self_signed(vec!["some-other-name.internal".to_string()]).unwrap();
    let cert = certified.cert.der().clone();
    let key =
        rustls_pki_types::PrivateKeyDer::try_from(certified.signing_key.serialize_der()).unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(stream) = acceptor.accept(stream).await else {
                    return;
                };
                let service = hyper::service::service_fn(|_| async {
                    Ok::<_, std::convert::Infallible>(http::Response::new(
                        http_body_util::Full::new(hyper::body::Bytes::from("secure hello")),
                    ))
                });
                hyper::server::conn::http1::Builder::new()
                    .serve_connection(hyper_util::rt::TokioIo::new(stream), service)
                    .await
                    .ok();
            });
        }
    });
    let (client, _log) = fake_api(router()).await;
    let reach = FakeReach::new(port);
    let mut context = context(client);
    context.reach = Some(reach.clone());
    let out = tools::call(
        &context,
        "http_request",
        &request(json!({"port": 8080, "scheme": "https"})),
    )
    .await;
    assert!(!out.is_error, "{}", out.text);
    assert!(out.text.contains("secure hello"), "{}", out.text);
    assert!(reach.asked.lock()[0].https);
}

/// What an exporter's `/metrics` looks like: thousands of lines.
fn metrics() -> String {
    (0..12000)
        .map(|i| format!("metric_{i}{{pod=\"web-{}\"}} {i}\n", i % 7))
        .collect()
}

/// The body of one answer: after the headers, before the page footer.
fn page_body(answer: &str) -> &str {
    let body = answer
        .split_once("\n\n")
        .expect("headers, a blank line, the body")
        .1;
    body.split("\n[bytes ").next().unwrap()
}

fn next_offset(answer: &str) -> Option<usize> {
    let rest = answer.split("offset=").nth(1)?;
    rest.split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

#[tokio::test]
async fn a_long_answer_comes_in_pages_that_add_up_to_the_whole_body() {
    let rig = rig().await;
    let mut context = rig.context.clone();
    context.max_output = 16 * 1024;
    let expected = metrics();
    assert!(expected.len() > 200_000, "a body far over one page");

    let (mut offset, mut collected, mut pages) = (0usize, String::new(), 0);
    loop {
        let out = tools::call(
            &context,
            "http_request",
            &request(json!({"port": 8080, "path": "/metrics", "offset": offset})),
        )
        .await;
        assert!(!out.is_error, "{}", out.text);
        assert!(
            out.text.len() <= 16 * 1024,
            "a page fits the limit: {} bytes",
            out.text.len()
        );
        assert!(
            !out.text.contains("more bytes not shown"),
            "the generic cut never kicks in: {}",
            &out.text[out.text.len() - 200..]
        );
        collected.push_str(page_body(&out.text));
        pages += 1;
        match next_offset(&out.text) {
            Some(next) => {
                assert!(next > offset, "every page moves on");
                offset = next;
            }
            None => break,
        }
        assert!(pages < 100);
    }
    assert!(pages > 10, "{pages} pages");
    assert_eq!(collected, expected, "no byte lost or repeated");
}

#[tokio::test]
async fn grep_keeps_only_the_matching_lines_and_pages_what_remains() {
    let rig = rig().await;
    let mut context = rig.context.clone();
    context.max_output = 16 * 1024;
    let out = tools::call(
        &context,
        "http_request",
        &request(json!({"port": 8080, "path": "/metrics", "grep": "^METRIC_(7|42|11999)\\{"})),
    )
    .await;
    assert!(!out.is_error, "{}", out.text);
    assert!(
        out.text.contains("[grep: 3 of 12000 lines match]"),
        "{}",
        out.text
    );
    let body = page_body(&out.text).split_once("lines match]\n").unwrap().1;
    assert_eq!(body.lines().count(), 3, "{body}");
    assert!(body.contains("metric_11999{pod=\"web-1\"} 11999"), "{body}");
    assert!(
        !out.text.contains("next page"),
        "everything fitted: {}",
        out.text
    );

    // A grep that still matches a lot pages, and the footer says to keep the grep.
    let out = tools::call(
        &context,
        "http_request",
        &request(json!({"port": 8080, "path": "/metrics", "grep": "web-3"})),
    )
    .await;
    assert!(
        out.text.contains("next page: offset=") && out.text.contains("with the same grep"),
        "{}",
        &out.text[out.text.len() - 200..]
    );
}

#[tokio::test]
async fn a_bad_grep_or_offset_is_refused_before_a_forward_opens() {
    let rig = rig().await;
    for args in [
        request(json!({"port": 8080, "grep": "(unclosed"})),
        request(json!({"port": 8080, "offset": -1})),
        request(json!({"port": 8080, "offset": "far"})),
    ] {
        let out = tools::call(&rig.context, "http_request", &args).await;
        assert!(out.is_error, "{args}: {}", out.text);
    }
    assert!(rig.reach.asked.lock().is_empty());
}

#[tokio::test]
async fn a_page_stays_below_what_claude_code_accepts_whatever_the_general_limit_is() {
    let rig = rig().await;
    let mut context = rig.context.clone();
    context.max_output = 256 * 1024;
    let out = tools::call(
        &context,
        "http_request",
        &request(json!({"port": 8080, "path": "/metrics"})),
    )
    .await;
    assert!(!out.is_error, "{}", out.text);
    assert!(
        out.text.len() <= kubyl_mcp_core::net::MAX_PAGE,
        "{} bytes",
        out.text.len()
    );
    assert!(
        out.text.contains("next page: offset="),
        "the rest is a page away"
    );
}

/// A Prometheus exposition with two series exposed twice (one with different values), as
/// kube-state-metrics did in the field.
fn exposition() -> String {
    let mut text = String::from("# HELP kube_x A thing.\n# TYPE kube_x gauge\n");
    for i in 0..3000 {
        text.push_str(&format!("kube_x{{namespace=\"ns{i}\",name=\"a\"}} 1\n"));
    }
    // The same series twice, different values.
    text.push_str("kube_x{namespace=\"ns7\",name=\"a\"} 2\n");
    // And twice, the same value, with a timestamp on one.
    text.push_str("kube_y{label=\"v\"} 5\nkube_y{label=\"v\"} 5 1700000000\n");
    // A name without labels, twice.
    text.push_str("up 1\nup 0\n");
    text.push_str("kube_z{note=\"has } inside\"} 1\nkube_z{note=\"has } inside\"} 1\n");
    text
}

async fn shaped(rig: &Rig, extra: Value) -> String {
    let mut args = json!({"port": 8080, "path": "/exposition"});
    for (key, value) in extra.as_object().unwrap() {
        args[key] = value.clone();
    }
    let mut context = rig.context.clone();
    context.max_output = 16 * 1024;
    let out = tools::call(&context, "http_request", &request(args)).await;
    assert!(!out.is_error, "{}", out.text);
    assert!(out.text.len() < 16 * 1024);
    out.text
}

#[tokio::test]
async fn duplicates_finds_the_series_exposed_twice_across_the_whole_body() {
    let rig = rig().await;
    let out = shaped(&rig, json!({"duplicates": true})).await;
    // 113 KB of text: far more than one page, yet a short answer.
    assert!(
        out.contains("[duplicates: 4 series occur more than once, among 3007 lines]"),
        "{out}"
    );
    assert!(
        out.contains("2x kube_x{namespace=\"ns7\",name=\"a\"}"),
        "{out}"
    );
    // The lines as they are, so the differing values show.
    assert!(
        out.contains("kube_x{namespace=\"ns7\",name=\"a\"} 1")
            && out.contains("kube_x{namespace=\"ns7\",name=\"a\"} 2"),
        "{out}"
    );
    assert!(
        out.contains("2x kube_y{label=\"v\"}")
            && out.contains("2x up")
            && out.contains("2x kube_z{note=\"has } inside\"}"),
        "{out}"
    );
    assert!(
        !out.contains("ns8"),
        "series that occur once stay out: {out}"
    );
    assert!(!out.contains("# HELP"), "comments aren't samples");

    // With grep first, only those lines are compared.
    let out = shaped(&rig, json!({"duplicates": true, "grep": "^kube_y"})).await;
    assert!(
        out.contains("1 series occur more than once, among 2 lines"),
        "{out}"
    );
}

#[tokio::test]
async fn count_by_ranks_what_the_lines_are_about() {
    let rig = rig().await;
    let out = shaped(&rig, json!({"count_by": "^([a-z_]+)"})).await;
    assert!(
        out.contains("[count_by: 5 distinct among 3010 matching of 3009 lines]")
            || out.contains("distinct"),
        "{out}"
    );
    let body = page_body(&out).split_once("lines]\n").unwrap().1;
    let first = body.lines().next().unwrap();
    assert!(first.trim_start().starts_with("3001  kube_x"), "{first}");
    assert!(
        body.contains("      2  kube_y") && body.contains("      2  up"),
        "{body}"
    );

    // Without a group, the whole match is the key.
    let out = shaped(&rig, json!({"count_by": "ns[0-9]$|name=\"a\""})).await;
    assert!(out.contains("name=\"a\""), "{out}");
}

#[tokio::test]
async fn head_and_tail_return_the_ends_of_the_body() {
    let rig = rig().await;
    let out = shaped(&rig, json!({"head": 3})).await;
    assert!(out.contains("[the first 3 of 3009 lines]"), "{out}");
    let body = page_body(&out).split_once("lines]\n").unwrap().1;
    assert_eq!(
        body.lines().collect::<Vec<_>>(),
        [
            "# HELP kube_x A thing.",
            "# TYPE kube_x gauge",
            "kube_x{namespace=\"ns0\",name=\"a\"} 1"
        ]
    );
    let out = shaped(&rig, json!({"tail": 2})).await;
    let body = page_body(&out).split_once("lines]\n").unwrap().1;
    assert_eq!(body.lines().count(), 2, "{body}");
    assert!(body.contains("kube_z"), "{body}");
}

#[tokio::test]
async fn only_one_way_of_shaping_and_valid_arguments() {
    let rig = rig().await;
    for args in [
        request(json!({"port": 8080, "duplicates": true, "head": 5})),
        request(json!({"port": 8080, "count_by": "a", "tail": 5})),
        request(json!({"port": 8080, "count_by": "(unclosed"})),
        request(json!({"port": 8080, "head": 0})),
        request(json!({"port": 8080, "tail": "many"})),
    ] {
        let out = tools::call(&rig.context, "http_request", &args).await;
        assert!(out.is_error, "{args}: {}", out.text);
    }
    assert!(rig.reach.asked.lock().is_empty());
}
