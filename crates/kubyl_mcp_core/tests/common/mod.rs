//! Shared by the integration tests: a small fake Kubernetes API server, discovery for a few
//! kinds, a recording approver and a fake port-forward.
#![allow(dead_code)]

use std::sync::Arc;

use futures::future::BoxFuture;
use http_body_util::{BodyExt as _, Full};
use hyper::body::{Bytes, Incoming};
use hyper_util::rt::TokioIo;
use kubyl_base::{ClusterId, Gvk, Gvr};
use kubyl_kube_core::discovery::{ApiResourceInfo, Discovery};
use kubyl_mcp_core::approval::{Approver, Decision, Proposal};
use kubyl_mcp_core::tools::ToolContext;
use kubyl_portforward_core::reach::{FakeReached, Reach, ReachTarget, Reached};
use parking_lot::Mutex;
use serde_json::{Value, json};

/// Every request the fake API saw: `METHOD /path?query`, and `BODY {json}` lines for writes.
pub type Log = Arc<Mutex<Vec<String>>>;

/// Answers a request: `(method, path, query, body)` to `(status, JSON)`.
pub type Router = Arc<dyn Fn(&str, &str, &str, &Value) -> (u16, Value) + Send + Sync>;

pub fn status(code: u16, message: &str) -> Value {
    let reason = if code == 404 { "NotFound" } else { "Failure" };
    json!({"kind": "Status", "apiVersion": "v1", "status": "Failure", "message": message, "reason": reason, "code": code})
}

async fn handle(
    log: Log,
    router: Router,
    request: http::Request<Incoming>,
) -> http::Response<Full<Bytes>> {
    let method = request.method().to_string();
    let path = request.uri().path().to_string();
    let query = request.uri().query().unwrap_or_default().to_string();
    let body = request.into_body().collect().await.unwrap().to_bytes();
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    if method != "GET" {
        log.lock().push(format!("BODY {body}"));
    }
    log.lock().push(format!(
        "{method} {path}{}",
        if query.is_empty() {
            String::new()
        } else {
            format!("?{query}")
        }
    ));
    let (code, answer) = router(&method, &path, &query, &body);
    http::Response::builder()
        .status(code)
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from(answer.to_string())))
        .unwrap()
}

/// A kube client for a fake API answering with `router`, and the log of what it was asked.
pub async fn fake_api(router: Router) -> (kube::Client, Log) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let log: Log = Arc::default();
    let served = log.clone();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let (log, router) = (served.clone(), router.clone());
            tokio::spawn(async move {
                let service = hyper::service::service_fn(move |request| {
                    let (log, router) = (log.clone(), router.clone());
                    async move { Ok::<_, std::convert::Infallible>(handle(log, router, request).await) }
                });
                hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await
                    .ok();
            });
        }
    });
    let config = kube::Config::new(format!("http://{addr}").parse().unwrap());
    (kube::Client::try_from(config).unwrap(), log)
}

pub fn info(
    group: &str,
    version: &str,
    kind: &str,
    plural: &str,
    subresources: &[&str],
) -> ApiResourceInfo {
    ApiResourceInfo {
        gvk: Gvk::new(group, version, kind),
        gvr: Gvr::new(group, version, plural),
        singular: kind.to_lowercase(),
        namespaced: !matches!(kind, "Node" | "Namespace"),
        verbs: ["get", "list", "patch", "delete", "create", "update"]
            .map(String::from)
            .to_vec(),
        short_names: match kind {
            "Deployment" => vec!["deploy".into()],
            "Pod" => vec!["po".into()],
            "Service" => vec!["svc".into()],
            _ => Vec::new(),
        },
        categories: Vec::new(),
        subresources: subresources.iter().map(|s| s.to_string()).collect(),
        preferred: true,
    }
}

/// Discovery for the kinds the tests use.
pub fn discovery() -> Arc<Discovery> {
    Arc::new(Discovery {
        groups: Vec::new(),
        resources: vec![
            info("", "v1", "Pod", "pods", &["log", "exec", "eviction"]),
            info("", "v1", "Service", "services", &[]),
            info("", "v1", "Secret", "secrets", &[]),
            info("", "v1", "ConfigMap", "configmaps", &[]),
            info("", "v1", "Node", "nodes", &[]),
            info("", "v1", "Event", "events", &[]),
            info(
                "apps",
                "v1",
                "Deployment",
                "deployments",
                &["scale", "status"],
            ),
            info("apps", "v1", "StatefulSet", "statefulsets", &["scale"]),
            info("apps", "v1", "DaemonSet", "daemonsets", &[]),
            info("apps", "v1", "ReplicaSet", "replicasets", &[]),
            info("batch", "v1", "CronJob", "cronjobs", &[]),
            info("batch", "v1", "Job", "jobs", &[]),
            info(
                "",
                "v1",
                "PersistentVolumeClaim",
                "persistentvolumeclaims",
                &[],
            ),
            info("networking.k8s.io", "v1", "Ingress", "ingresses", &[]),
            info(
                "discovery.k8s.io",
                "v1",
                "EndpointSlice",
                "endpointslices",
                &[],
            ),
            info(
                "apps",
                "v1",
                "ControllerRevision",
                "controllerrevisions",
                &[],
            ),
            info(
                "kustomize.toolkit.fluxcd.io",
                "v1",
                "Kustomization",
                "kustomizations",
                &[],
            ),
            info(
                "helm.toolkit.fluxcd.io",
                "v2",
                "HelmRelease",
                "helmreleases",
                &[],
            ),
            info(
                "source.toolkit.fluxcd.io",
                "v1",
                "GitRepository",
                "gitrepositories",
                &[],
            ),
            info(
                "argoproj.io",
                "v1alpha1",
                "Application",
                "applications",
                &[],
            ),
            info(
                "policy",
                "v1",
                "PodDisruptionBudget",
                "poddisruptionbudgets",
                &[],
            ),
        ],
        aggregated: true,
    })
}

pub fn context(client: kube::Client) -> ToolContext {
    ToolContext {
        cluster: Some(ClusterId::new("kind-dev")),
        cluster_name: "kind-dev".into(),
        client: Some(client),
        discovery: Some(discovery()),
        max_output: 64 * 1024,
        ..ToolContext::default()
    }
}

/// Records every proposal and answers with a fixed decision.
pub struct Recording {
    pub decision: Decision,
    pub seen: Arc<Mutex<Vec<Proposal>>>,
}

impl Approver for Recording {
    fn approve(&self, proposal: Proposal) -> BoxFuture<'static, Decision> {
        self.seen.lock().push(proposal);
        let decision = self.decision;
        Box::pin(async move { decision })
    }
}

pub fn approver(decision: Decision) -> (Arc<dyn Approver>, Arc<Mutex<Vec<Proposal>>>) {
    let seen: Arc<Mutex<Vec<Proposal>>> = Arc::default();
    (
        Arc::new(Recording {
            decision,
            seen: seen.clone(),
        }),
        seen,
    )
}

/// The writes a log holds (everything but GETs and bodies).
pub fn writes(log: &Log) -> Vec<String> {
    log.lock()
        .iter()
        .filter(|line| !line.starts_with("GET") && !line.starts_with("BODY"))
        .cloned()
        .collect()
}

/// The JSON bodies of the writes, in order.
pub fn bodies(log: &Log) -> Vec<Value> {
    log.lock()
        .iter()
        .filter_map(|line| line.strip_prefix("BODY "))
        .map(|body| serde_json::from_str(body).unwrap_or(Value::Null))
        .collect()
}

/// A port-forward that forwards to one local port and remembers what it was asked for.
pub struct FakeReach {
    pub port: u16,
    pub asked: Arc<Mutex<Vec<ReachTarget>>>,
    pub hosts: Arc<Mutex<Vec<FakeReached>>>,
}

impl FakeReach {
    pub fn new(port: u16) -> Arc<Self> {
        Arc::new(Self {
            port,
            asked: Arc::default(),
            hosts: Arc::default(),
        })
    }

    /// How many of the forwards it opened were dropped again.
    pub fn released(&self) -> usize {
        self.hosts
            .lock()
            .iter_mut()
            .filter_map(|h| h.released().then_some(()))
            .count()
    }
}

impl Reach for FakeReach {
    fn reach(
        &self,
        _: kubyl_portforward_core::reach::ReachRequest,
    ) -> BoxFuture<'static, Result<Reached, String>> {
        Box::pin(async { Err("not used".to_string()) })
    }

    fn reach_target(&self, request: ReachTarget) -> BoxFuture<'static, Result<Reached, String>> {
        self.asked.lock().push(request);
        let (reached, host) = Reached::fake(self.port);
        self.hosts.lock().push(host);
        Box::pin(async move { Ok(reached) })
    }
}

/// An HTTP server standing in for a workload: every request is recorded as
/// `METHOD path` plus its headers and body, and `answer` decides the reply.
pub struct Workload {
    pub port: u16,
    pub seen: Arc<Mutex<Vec<Seen>>>,
}

#[derive(Clone, Debug)]
pub struct Seen {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

pub async fn workload(
    answer: impl Fn(&Seen) -> (u16, Vec<(String, String)>, Vec<u8>) + Send + Sync + 'static,
) -> Workload {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
    let answer = Arc::new(answer);
    let record = seen.clone();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let (record, answer) = (record.clone(), answer.clone());
            tokio::spawn(async move {
                let service =
                    hyper::service::service_fn(move |request: http::Request<Incoming>| {
                        let (record, answer) = (record.clone(), answer.clone());
                        async move {
                            let method = request.method().to_string();
                            let path = request
                                .uri()
                                .path_and_query()
                                .map(|p| p.to_string())
                                .unwrap_or_default();
                            let headers = request
                                .headers()
                                .iter()
                                .map(|(n, v)| (n.to_string(), v.to_str().unwrap_or("").to_string()))
                                .collect();
                            let body = request.into_body().collect().await.unwrap().to_bytes();
                            let seen = Seen {
                                method,
                                path,
                                headers,
                                body: String::from_utf8_lossy(&body).into_owned(),
                            };
                            record.lock().push(seen.clone());
                            let (code, headers, body) = answer(&seen);
                            let mut response = http::Response::builder().status(code);
                            for (name, value) in headers {
                                response = response.header(name, value);
                            }
                            Ok::<_, std::convert::Infallible>(
                                response.body(Full::new(Bytes::from(body))).unwrap(),
                            )
                        }
                    });
                hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await
                    .ok();
            });
        }
    });
    Workload { port, seen }
}

/// A `List` answer for `kind` (`PodList`…).
pub fn list_of(kind: &str, items: Vec<Value>) -> Value {
    json!({"kind": format!("{kind}List"), "apiVersion": "v1", "metadata": {}, "items": items})
}

// ----- a fake exec endpoint -----

/// What a fake `exec` answers.
#[derive(Clone, Debug, Default)]
pub struct ExecReply {
    pub stdout: String,
    pub stderr: String,
    /// `0` is success; anything else a non-zero exit.
    pub exit_code: i32,
}

/// Every exec request the fake saw: `pod command…` (the query's `command` values, joined).
pub type ExecLog = Arc<Mutex<Vec<String>>>;

/// Like [`fake_api`], and the API answers `exec` over WebSocket (channel protocol v4) with
/// `reply(pod, command)`.
pub async fn fake_api_with_exec(
    router: Router,
    reply: impl Fn(&str, &[String]) -> ExecReply + Send + Sync + 'static,
) -> (kube::Client, Log, ExecLog) {
    use futures::SinkExt as _;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
    use tokio_tungstenite::tungstenite::protocol::Role;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let log: Log = Arc::default();
    let execs: ExecLog = Arc::default();
    let reply = Arc::new(reply);
    let (served, exec_log) = (log.clone(), execs.clone());
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let (log, router, execs, reply) = (
                served.clone(),
                router.clone(),
                exec_log.clone(),
                reply.clone(),
            );
            tokio::spawn(async move {
                let service = hyper::service::service_fn(
                    move |mut request: http::Request<Incoming>| {
                        let (log, router, execs, reply) =
                            (log.clone(), router.clone(), execs.clone(), reply.clone());
                        async move {
                            let path = request.uri().path().to_string();
                            if path.ends_with("/exec")
                                && request.headers().contains_key("sec-websocket-key")
                            {
                                let key = request.headers()["sec-websocket-key"]
                                    .to_str()
                                    .unwrap()
                                    .to_string();
                                let query = request.uri().query().unwrap_or_default().to_string();
                                let command: Vec<String> = query
                                    .split('&')
                                    .filter_map(|pair| pair.strip_prefix("command="))
                                    .map(percent_decode)
                                    .collect();
                                let pod = path.rsplit('/').nth(1).unwrap_or_default().to_string();
                                execs.lock().push(format!("{pod} {}", command.join(" ")));
                                let answer = reply(&pod, &command);
                                let upgrade = hyper::upgrade::on(&mut request);
                                tokio::spawn(async move {
                                    let Ok(upgraded) = upgrade.await else { return };
                                    let mut ws =
                                        tokio_tungstenite::WebSocketStream::from_raw_socket(
                                            TokioIo::new(upgraded),
                                            Role::Server,
                                            None,
                                        )
                                        .await;
                                    let send = |channel: u8, data: &[u8]| {
                                        let mut bytes = vec![channel];
                                        bytes.extend_from_slice(data);
                                        Message::Binary(bytes.into())
                                    };
                                    if !answer.stdout.is_empty() {
                                        ws.send(send(1, answer.stdout.as_bytes())).await.ok();
                                    }
                                    if !answer.stderr.is_empty() {
                                        ws.send(send(2, answer.stderr.as_bytes())).await.ok();
                                    }
                                    let status = if answer.exit_code == 0 {
                                        json!({"metadata": {}, "status": "Success"})
                                    } else {
                                        json!({"metadata": {}, "status": "Failure", "reason": "NonZeroExitCode",
                                        "message": format!("command terminated with non-zero exit code: exit status {}", answer.exit_code),
                                        "details": {"causes": [{"reason": "ExitCode", "message": answer.exit_code.to_string()}]}})
                                    };
                                    ws.send(send(3, status.to_string().as_bytes())).await.ok();
                                    ws.close(None).await.ok();
                                });
                                return Ok::<_, std::convert::Infallible>(
                                    http::Response::builder()
                                        .status(101)
                                        .header("upgrade", "websocket")
                                        .header("connection", "Upgrade")
                                        .header(
                                            "sec-websocket-accept",
                                            derive_accept_key(key.as_bytes()),
                                        )
                                        .header("sec-websocket-protocol", "v4.channel.k8s.io")
                                        .body(Full::new(Bytes::new()))
                                        .unwrap(),
                                );
                            }
                            Ok(handle(log, router, request).await)
                        }
                    },
                );
                hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .with_upgrades()
                    .await
                    .ok();
            });
        }
    });
    let config = kube::Config::new(format!("http://{addr}").parse().unwrap());
    (kube::Client::try_from(config).unwrap(), log, execs)
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("00");
                out.push(u8::from_str_radix(hex, 16).unwrap_or(b'?'));
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}
