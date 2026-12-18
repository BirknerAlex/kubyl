//! The diagnosing tools: read-only bundles that answer "why isn't this running?" in one call.
//!
//! `diagnose_pod`, `related_resources`, `rollout_status`, `rollout_history` and `node_status`
//! read what the user's account may read, like the other read tools, and everything goes
//! through the same masking and size cap. Nothing here changes a cluster.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use jiff::Timestamp;
use kube::api::{Api, ListParams, LogParams};
use kubyl_resources_core::{format, redact, status};
use serde_json::{Value, json};

use crate::tools::{ToolContext, client, kube_error, required, str_arg, typed_json};

const MAX_LISTED: u32 = 500;

/// The tools for `tools/list`.
pub fn definitions() -> Vec<Value> {
    let tool = |name: &str, description: &str, properties: Value, required: &[&str]| {
        json!({
            "name": name,
            "description": description,
            "inputSchema": {
                "type": "object",
                "properties": properties,
                "required": required,
                "additionalProperties": false,
            },
            "annotations": { "readOnlyHint": true, "openWorldHint": false },
        })
    };
    let namespace = json!({"type": "string", "description": "Default: the namespace Kubyl shows."});
    let kind = json!({"type": "string", "description": "Kind, plural or short name (`deploy`)."});
    vec![
        tool(
            "diagnose_pod",
            "Why a Pod isn't running or ready, in one call: status, container states and terminations (OOM, exit codes), probes, events, previous logs, and findings.",
            json!({"name": {"type": "string", "description": "Pod name."}, "namespace": namespace}),
            &["name"],
        ),
        tool(
            "related_resources",
            "What an object connects to: owners, children, Services and endpoints, Ingresses, volumes, node. Best for Pods, Services, Ingresses, PVCs and workloads.",
            json!({"kind": kind, "name": {"type": "string"}, "namespace": namespace}),
            &["kind", "name"],
        ),
        tool(
            "rollout_status",
            "Whether a Deployment, StatefulSet or DaemonSet rollout is complete, in progress or stuck, and why.",
            json!({"kind": kind, "name": {"type": "string"}, "namespace": namespace}),
            &["kind", "name"],
        ),
        tool(
            "rollout_history",
            "Revisions of a Deployment, StatefulSet or DaemonSet: number, images, change cause, age.",
            json!({"kind": kind, "name": {"type": "string"}, "namespace": namespace}),
            &["kind", "name"],
        ),
        tool(
            "node_status",
            "A node's conditions, taints, cordon state, requested vs allocatable resources, unhealthy Pods and events.",
            json!({"name": {"type": "string", "description": "Node name."}}),
            &["name"],
        ),
    ]
}

pub const NAMES: &[&str] = &[
    "diagnose_pod",
    "related_resources",
    "rollout_status",
    "rollout_history",
    "node_status",
];

pub(crate) async fn call(
    context: &ToolContext,
    name: &str,
    args: &Value,
) -> Option<Result<String, String>> {
    if !NAMES.contains(&name) {
        return None;
    }
    Some(
        with_gaps(async {
            match name {
                "diagnose_pod" => diagnose_pod(context, args).await,
                "related_resources" => related_resources(context, args).await,
                "rollout_status" => rollout_status(context, args).await,
                "rollout_history" => rollout_history(context, args).await,
                _ => node_status(context, args).await,
            }
        })
        .await,
    )
}

tokio::task_local! {
    /// What a report couldn't read (a denied or cut-off list), so it says so instead of
    /// presenting an empty section as a fact.
    static GAPS: std::cell::RefCell<Vec<String>>;
}

/// Runs a report and adds what it couldn't read to its text.
pub(crate) async fn with_gaps(
    report: impl std::future::Future<Output = Result<String, String>>,
) -> Result<String, String> {
    let (result, gaps) = GAPS
        .scope(std::cell::RefCell::new(Vec::new()), async {
            let result = report.await;
            (result, GAPS.with(|g| g.borrow().clone()))
        })
        .await;
    result.map(|mut text| {
        if !gaps.is_empty() {
            text.push_str("\nCouldn't read everything, so the sections above may be incomplete:\n");
            for gap in gaps {
                text.push_str(&format!("- {gap}\n"));
            }
        }
        text
    })
}

/// Records that part of a report is missing.
pub(crate) fn gap(note: String) {
    GAPS.try_with(|g| {
        let mut g = g.borrow_mut();
        if !g.contains(&note) {
            g.push(note);
        }
    })
    .ok();
}

// ----- reading -----

fn namespace_of<'a>(context: &'a ToolContext, args: &'a Value) -> Result<&'a str, String> {
    str_arg(args, "namespace")
        .or(context.namespace.as_deref())
        .ok_or_else(|| "`namespace` is required.".to_string())
}

/// One object as JSON; `None` when it doesn't exist or the cluster doesn't serve the kind.
pub(crate) async fn fetch(
    context: &ToolContext,
    kind: &str,
    namespace: Option<&str>,
    name: &str,
) -> Result<Option<Value>, String> {
    let Some(info) = context.discovery.as_ref().and_then(|d| d.resolve(kind)) else {
        return Ok(None);
    };
    let api = crate::tools::api_for(client(context)?, info, namespace);
    match api.get_opt(name).await {
        Ok(object) => Ok(object.and_then(|o| typed_json(&o, info))),
        Err(kube::Error::Api(status)) if status.code == 404 => Ok(None),
        Err(err) => Err(kube_error(err)),
    }
}

/// A list of objects as JSON, following continuation tokens (up to a limit). Empty when the
/// cluster doesn't serve the kind; a refused or cut-off list is recorded with [`gap`] for the
/// report to mention.
pub(crate) async fn list(
    context: &ToolContext,
    kind: &str,
    namespace: Option<&str>,
    params: ListParams,
) -> Vec<Value> {
    const MAX_PAGES: usize = 10;
    let (Some(info), Ok(client)) = (
        context.discovery.as_ref().and_then(|d| d.resolve(kind)),
        client(context),
    ) else {
        return Vec::new();
    };
    let api = crate::tools::api_for(client, info, namespace);
    let mut out = Vec::new();
    let mut token: Option<String> = None;
    for _ in 0..MAX_PAGES {
        let mut page = params.clone().limit(MAX_LISTED);
        if let Some(token) = &token {
            page = page.continue_token(token);
        }
        match api.list(&page).await {
            Ok(list) => {
                out.extend(list.items.iter().filter_map(|o| typed_json(o, info)));
                match list.metadata.continue_.filter(|t| !t.is_empty()) {
                    Some(next) => token = Some(next),
                    None => return out,
                }
            }
            Err(err) => {
                gap(format!("{kind} couldn't be listed: {}", kube_error(err)));
                return out;
            }
        }
    }
    gap(format!(
        "{kind}: only the first {} were read",
        MAX_PAGES * MAX_LISTED as usize
    ));
    out
}

/// Every object of a kind, following continuation tokens. A failed read is an error, not an
/// empty list: change planning must not proceed from a partial or denied inventory.
pub(crate) async fn list_all(
    context: &ToolContext,
    kind: &str,
    namespace: Option<&str>,
    params: ListParams,
) -> Result<Vec<Value>, String> {
    const MAX_PAGES: usize = 20;
    let info = context
        .discovery
        .as_ref()
        .and_then(|d| d.resolve(kind))
        .ok_or_else(|| format!("The cluster doesn't serve {kind}."))?;
    let api = crate::tools::api_for(client(context)?, info, namespace);
    let mut out = Vec::new();
    let mut token: Option<String> = None;
    for _ in 0..MAX_PAGES {
        let mut page = params.clone().limit(MAX_LISTED);
        if let Some(token) = &token {
            page = page.continue_token(token);
        }
        let list = api
            .list(&page)
            .await
            .map_err(|e| format!("Couldn't list {kind}: {}", kube_error(e)))?;
        out.extend(list.items.iter().filter_map(|o| typed_json(o, info)));
        match list.metadata.continue_.filter(|t| !t.is_empty()) {
            Some(next) => token = Some(next),
            None => return Ok(out),
        }
    }
    Err(format!(
        "The {kind} list was still incomplete after {MAX_PAGES} pages; not planning a change from a partial list."
    ))
}

fn s<'a>(object: &'a Value, pointer: &str) -> &'a str {
    format::str_at(object, pointer)
}

fn items<'a>(object: &'a Value, pointer: &str) -> &'a [Value] {
    format::array_at(object, pointer)
}

fn label(object: &Value) -> String {
    let kind = s(object, "/kind").to_lowercase();
    match format::namespace(object) {
        Some(ns) => format!("{kind} {ns}/{}", format::name(object)),
        None => format!("{kind} {}", format::name(object)),
    }
}

/// The ReplicaSet/Deployment/… chain above an object, nearest first.
async fn owners(context: &ToolContext, object: &Value) -> Vec<Value> {
    let mut chain = Vec::new();
    let mut current = object.clone();
    for _ in 0..5 {
        let Some(owner) = items(&current, "/metadata/ownerReferences")
            .iter()
            .find(|o| o["controller"].as_bool().unwrap_or(false))
            .or_else(|| items(&current, "/metadata/ownerReferences").first())
        else {
            break;
        };
        let group = s(owner, "/apiVersion").split('/').next().unwrap_or("");
        let kind = if s(owner, "/apiVersion").contains('/') {
            format!("{}.{group}", s(owner, "/kind"))
        } else {
            s(owner, "/kind").to_string()
        };
        let namespace = format::namespace(&current);
        match fetch(context, &kind, namespace, s(owner, "/name")).await {
            // A same-named replacement is not the owner this object points at.
            Ok(Some(found))
                if !s(owner, "/uid").is_empty()
                    && !s(&found, "/metadata/uid").is_empty()
                    && s(owner, "/uid") != s(&found, "/metadata/uid") =>
            {
                chain.push(json!({
                    "kind": s(owner, "/kind"),
                    "metadata": {"name": s(owner, "/name"), "namespace": namespace},
                }));
                break;
            }
            Ok(Some(found)) => {
                chain.push(found.clone());
                current = found;
            }
            _ => {
                // Not readable or not served: keep the reference so the chain still says what it is.
                chain.push(json!({
                    "kind": s(owner, "/kind"),
                    "metadata": {"name": s(owner, "/name"), "namespace": namespace},
                }));
                break;
            }
        }
    }
    chain
}

pub(crate) fn event_lines(events: &mut [Value], limit: usize, now: Timestamp) -> Vec<String> {
    events.sort_by_key(|e| std::cmp::Reverse(status::event_time(e)));
    events
        .iter()
        .take(limit)
        .map(|e| {
            let last = status::event_time(e)
                .map(|t| format::human_duration(format::seconds_since(t, now)))
                .unwrap_or_else(|| "-".into());
            format!(
                "{last} ago  {}  {}  {}{}",
                s(e, "/type"),
                s(e, "/reason"),
                status::event_message(e),
                match e["count"].as_i64() {
                    Some(count) if count > 1 => format!(" (x{count})"),
                    _ => String::new(),
                }
            )
        })
        .collect()
}

pub(crate) async fn events_of(context: &ToolContext, object: &Value) -> Vec<Value> {
    let Some(uid) = object["metadata"]["uid"].as_str() else {
        return events_by_name(context, object).await;
    };
    // A cluster-scoped object (a Node) has its Events in any namespace.
    list(
        context,
        "events",
        format::namespace(object),
        ListParams::default().fields(&format!("involvedObject.uid={uid}")),
    )
    .await
}

async fn events_by_name(context: &ToolContext, object: &Value) -> Vec<Value> {
    list(
        context,
        "events",
        format::namespace(object),
        ListParams::default().fields(&format!(
            "involvedObject.kind={},involvedObject.name={}",
            s(object, "/kind"),
            format::name(object)
        )),
    )
    .await
}

/// `a, b` or `<none>`.
fn list_or_none<S: AsRef<str>>(items: &[S]) -> String {
    if items.is_empty() {
        "<none>".into()
    } else {
        items
            .iter()
            .map(AsRef::as_ref)
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn scrub(text: &str) -> String {
    redact::scrub_text(text).into_owned()
}

// ----- diagnose_pod -----

async fn diagnose_pod(context: &ToolContext, args: &Value) -> Result<String, String> {
    let name = required(args, "name")?;
    let namespace = namespace_of(context, args)?;
    let pod = fetch(context, "pods", Some(namespace), name)
        .await?
        .ok_or_else(|| format!("Pod {namespace}/{name} doesn't exist."))?;
    let now = Timestamp::now();
    let pod_status = status::pod_status(&pod);
    let mut out = String::new();
    let mut findings: Vec<String> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    writeln!(out, "Pod {namespace}/{name}").ok();
    writeln!(
        out,
        "Status: {} (ready {}, restarts {}), phase {}, age {}",
        pod_status.reason,
        pod_status.ready_label(),
        pod_status.restarts,
        s(&pod, "/status/phase"),
        format::object_age(&pod, now)
    )
    .ok();
    let node = s(&pod, "/spec/nodeName");
    writeln!(
        out,
        "Node: {}   Pod IP: {}   QoS: {}",
        if node.is_empty() {
            "(not scheduled)"
        } else {
            node
        },
        s(&pod, "/status/podIP"),
        s(&pod, "/status/qosClass")
    )
    .ok();
    let chain = owners(context, &pod).await;
    if !chain.is_empty() {
        let names: Vec<String> = chain.iter().map(label).collect();
        writeln!(out, "Owned by: {}", names.join(" → ")).ok();
    } else {
        notes.push("The Pod has no controller: nothing recreates it if it is deleted.".into());
    }

    // Conditions that aren't True.
    for condition in items(&pod, "/status/conditions") {
        if s(condition, "/status") != "True" {
            let line = format!(
                "{} is {}: {} {}",
                s(condition, "/type"),
                s(condition, "/status"),
                s(condition, "/reason"),
                s(condition, "/message")
            );
            writeln!(out, "Condition {}", line.trim_end()).ok();
            if s(condition, "/type") == "PodScheduled" && s(condition, "/status") == "False" {
                findings.push(format!(
                    "The Pod can't be scheduled: {}",
                    s(condition, "/message")
                ));
            }
        }
    }

    // Containers.
    let groups = [
        (
            "init container",
            "/spec/initContainers",
            "/status/initContainerStatuses",
        ),
        ("container", "/spec/containers", "/status/containerStatuses"),
        (
            "ephemeral container",
            "/spec/ephemeralContainers",
            "/status/ephemeralContainerStatuses",
        ),
    ];
    let mut crashed: BTreeMap<String, bool> = BTreeMap::new();
    for (title, spec_path, status_path) in groups {
        for spec in items(&pod, spec_path) {
            let cname = s(spec, "/name");
            let state = items(&pod, status_path)
                .iter()
                .find(|c| s(c, "/name") == cname)
                .cloned()
                .unwrap_or(Value::Null);
            writeln!(out, "\n{title} {cname}: image {}", s(spec, "/image")).ok();
            writeln!(
                out,
                "  ready: {}, restarts: {}",
                state["ready"].as_bool().unwrap_or(false),
                state["restartCount"].as_i64().unwrap_or(0)
            )
            .ok();
            if let Some(running) = state.pointer("/state/running") {
                writeln!(out, "  state: running since {}", s(running, "/startedAt")).ok();
            } else if let Some(waiting) = state.pointer("/state/waiting") {
                let reason = s(waiting, "/reason");
                writeln!(out, "  state: waiting: {reason} {}", s(waiting, "/message")).ok();
                match reason {
                    "ImagePullBackOff" | "ErrImagePull" | "InvalidImageName" => findings.push(format!(
                        "{cname} can't pull {}: {}",
                        s(spec, "/image"),
                        s(waiting, "/message")
                    )),
                    "CrashLoopBackOff" => {
                        findings.push(format!("{cname} keeps crashing and is being backed off."));
                        crashed.entry(cname.to_string()).or_insert(true);
                    }
                    "CreateContainerConfigError" | "CreateContainerError" => findings.push(format!(
                        "{cname} can't be created: {} (often a missing ConfigMap, Secret or key).",
                        s(waiting, "/message")
                    )),
                    _ => {}
                }
            } else if let Some(terminated) = state.pointer("/state/terminated") {
                writeln!(
                    out,
                    "  state: terminated: {} exit code {} {}",
                    s(terminated, "/reason"),
                    terminated["exitCode"].as_i64().unwrap_or(0),
                    s(terminated, "/message")
                )
                .ok();
                if terminated["exitCode"].as_i64().unwrap_or(0) != 0 {
                    // The run that failed is the current one: its logs are not "previous".
                    crashed.insert(cname.to_string(), false);
                }
            }
            if let Some(last) = state.pointer("/lastState/terminated") {
                let reason = s(last, "/reason");
                let code = last["exitCode"].as_i64().unwrap_or(0);
                writeln!(
                    out,
                    "  last termination: {reason} exit code {code} at {} {}",
                    s(last, "/finishedAt"),
                    s(last, "/message")
                )
                .ok();
                if code != 0 || reason == "OOMKilled" {
                    crashed.entry(cname.to_string()).or_insert(true);
                }
                if reason == "OOMKilled" {
                    let limit = s(spec, "/resources/limits/memory");
                    findings.push(format!(
                        "{cname} was killed for running out of memory (limit {}). Raise the limit or fix the leak.",
                        if limit.is_empty() { "none set: the node ran out" } else { limit }
                    ));
                } else if code == 137 {
                    findings.push(format!("{cname} was killed (exit 137: SIGKILL, often the OOM killer or a failed liveness probe)."));
                } else if code != 0 {
                    findings.push(format!(
                        "{cname} last exited with code {code} ({reason}); its logs (below, if they could be read) say why."
                    ));
                }
            }
            for probe in ["livenessProbe", "readinessProbe", "startupProbe"] {
                if spec.get(probe).is_some() {
                    let p = &spec[probe];
                    let target = if p.get("httpGet").is_some() {
                        format!(
                            "http get {} :{}",
                            s(p, "/httpGet/path"),
                            p["httpGet"]["port"]
                        )
                    } else if p.get("tcpSocket").is_some() {
                        format!("tcp :{}", p["tcpSocket"]["port"])
                    } else if p.get("grpc").is_some() {
                        format!("grpc :{}", p["grpc"]["port"])
                    } else {
                        "exec".to_string()
                    };
                    writeln!(out, "  {probe}: {target}").ok();
                }
            }
            if title == "container"
                && !state["ready"].as_bool().unwrap_or(true)
                && state.pointer("/state/running").is_some()
            {
                findings.push(if spec.get("readinessProbe").is_some() || spec.get("startupProbe").is_some() {
                    format!("{cname} is running but not ready: a readiness or startup probe hasn't passed yet (the events say which).")
                } else {
                    format!("{cname} is running but not ready.")
                });
            }
        }
    }

    // Events.
    let mut events = events_of(context, &pod).await;
    let warnings: Vec<Value> = events
        .iter()
        .filter(|e| s(e, "/type") == "Warning")
        .cloned()
        .collect();
    for event in &warnings {
        let reason = s(event, "/reason");
        let message = status::event_message(event);
        match reason {
            "FailedScheduling" => findings.push(format!("Scheduling failed: {message}")),
            "Evicted" => findings.push(format!("The Pod was evicted: {message}")),
            "FailedMount" | "FailedAttachVolume" => {
                findings.push(format!("A volume can't be mounted: {message}"))
            }
            "Unhealthy" => findings.push(format!("A probe failed: {message}")),
            "BackOff" | "Failed" | "FailedCreatePodSandBox" | "FailedPostStartHook" => {
                findings.push(format!("{reason}: {message}"))
            }
            _ => {}
        }
    }
    let lines = event_lines(&mut events, 15, now);
    if lines.is_empty() {
        writeln!(
            out,
            "\nEvents: none (Kubernetes keeps them for about an hour)."
        )
        .ok();
    } else {
        writeln!(out, "\nEvents (newest first):").ok();
        for line in &lines {
            writeln!(out, "  {}", scrub(line)).ok();
        }
    }

    // The logs of the run that failed (the previous one, or the current one if it ended).
    if crashed.len() > 2 {
        let names: Vec<&str> = crashed.keys().skip(2).map(String::as_str).collect();
        notes.push(format!(
            "More containers failed than the logs shown: {}.",
            names.join(", ")
        ));
    }
    for (container, previous) in crashed.iter().take(2) {
        let api: Api<k8s_openapi::api::core::v1::Pod> =
            Api::namespaced(client(context)?, namespace);
        let params = LogParams {
            container: Some(container.clone()),
            previous: *previous,
            tail_lines: Some(30),
            limit_bytes: Some(16 * 1024),
            ..LogParams::default()
        };
        let kind = if *previous { "Previous logs" } else { "Logs" };
        match api.logs(name, &params).await {
            Ok(text) if !text.trim().is_empty() => {
                writeln!(
                    out,
                    "\n{kind} of {container} (last 30 lines):\n{}",
                    scrub(text.trim_end())
                )
                .ok();
            }
            first => {
                let why = match first {
                    Ok(_) => "empty".to_string(),
                    Err(e) => format!("couldn't be read: {}", kube_error(e)),
                };
                if !*previous {
                    writeln!(out, "\n{kind} of {container}: {why}.").ok();
                    continue;
                }
                let params = LogParams {
                    container: Some(container.clone()),
                    tail_lines: Some(30),
                    limit_bytes: Some(16 * 1024),
                    ..LogParams::default()
                };
                match api.logs(name, &params).await {
                    Ok(text) if !text.trim().is_empty() => {
                        writeln!(
                            out,
                            "\nPrevious logs of {container}: {why}. Current logs instead (last 30 lines):\n{}",
                            scrub(text.trim_end())
                        )
                        .ok();
                    }
                    Ok(_) => {
                        writeln!(out, "\nLogs of {container}: previous {why}; current empty.").ok();
                    }
                    Err(e) => {
                        writeln!(
                            out,
                            "\nLogs of {container}: previous {why}; current couldn't be read: {}.",
                            kube_error(e)
                        )
                        .ok();
                    }
                }
            }
        }
    }

    findings.dedup();
    for note in &notes {
        writeln!(out, "\nNote: {note}").ok();
    }
    if findings.is_empty() {
        if pod_status.reason == "Running" && !pod_status.is_degraded() && pod_ready(&pod) {
            writeln!(
                out,
                "\nFindings: nothing wrong found; the Pod is running and ready."
            )
            .ok();
        } else {
            writeln!(
                out,
                "\nFindings: no single cause stands out; read the states, events and logs above."
            )
            .ok();
        }
    } else {
        writeln!(out, "\nFindings:").ok();
        for finding in &findings {
            writeln!(out, "- {}", scrub(finding)).ok();
        }
    }
    Ok(out)
}

// ----- related_resources -----

/// A workload's whole label selector (`matchLabels` and `matchExpressions`) as a query string.
fn full_selector(object: &Value) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if let Some(map) = object
        .pointer("/spec/selector/matchLabels")
        .and_then(Value::as_object)
    {
        parts.extend(
            map.iter()
                .filter_map(|(k, v)| v.as_str().map(|v| format!("{k}={v}"))),
        );
    }
    for e in items(object, "/spec/selector/matchExpressions") {
        let key = s(e, "/key");
        let values = items(e, "/values")
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(",");
        match s(e, "/operator") {
            "In" => parts.push(format!("{key} in ({values})")),
            "NotIn" => parts.push(format!("{key} notin ({values})")),
            "Exists" => parts.push(key.to_string()),
            "DoesNotExist" => parts.push(format!("!{key}")),
            _ => {}
        }
    }
    (!parts.is_empty()).then(|| parts.join(","))
}

fn selector_of(object: &Value, pointer: &str) -> Option<String> {
    let map = object.pointer(pointer)?.as_object()?;
    if map.is_empty() {
        return None;
    }
    Some(
        map.iter()
            .filter_map(|(k, v)| v.as_str().map(|v| format!("{k}={v}")))
            .collect::<Vec<_>>()
            .join(","),
    )
}

fn selects(selector: &Value, labels: &Value) -> bool {
    let Some(selector) = selector.as_object().filter(|m| !m.is_empty()) else {
        return false;
    };
    selector
        .iter()
        .all(|(key, value)| labels.get(key) == Some(value))
}

fn pod_line(pod: &Value) -> String {
    let st = status::pod_status(pod);
    format!(
        "pod {} {} ready {} restarts {} on {}",
        format::name(pod),
        st.reason,
        st.ready_label(),
        st.restarts,
        match s(pod, "/spec/nodeName") {
            "" => "(no node)",
            node => node,
        }
    )
}

async fn pods_of(context: &ToolContext, namespace: &str, selector: &str) -> Vec<Value> {
    list(
        context,
        "pods",
        Some(namespace),
        ListParams::default().labels(selector),
    )
    .await
}

/// The kind with its API group (`Widget.example.org`), so a lookup by name can't land on
/// another group's kind of the same name.
fn qualified(info: &kubyl_kube_core::discovery::ApiResourceInfo) -> String {
    if info.gvk.group.is_empty() {
        info.gvk.kind.clone()
    } else {
        format!("{}.{}", info.gvk.kind, info.gvk.group)
    }
}

/// `Ready=True` on the Pod (readiness gates included), not just ready containers.
fn pod_ready(pod: &Value) -> bool {
    items(pod, "/status/conditions")
        .iter()
        .any(|c| s(c, "/type") == "Ready" && s(c, "/status") == "True")
}

/// The Pods a workload really owns (its label selector can also match Pods of another
/// controller). A Deployment's are those of its newest ReplicaSet: the new revision.
async fn workload_pods(
    context: &ToolContext,
    object: &Value,
    namespace: &str,
    selector: &str,
    newest_only: bool,
) -> Vec<Value> {
    let pods = pods_of(context, namespace, selector).await;
    let uid = s(object, "/metadata/uid");
    if uid.is_empty() {
        return pods;
    }
    let controller_uid = |pod: &Value| {
        items(pod, "/metadata/ownerReferences")
            .iter()
            .find(|o| o["controller"].as_bool().unwrap_or(false))
            .map(|o| s(o, "/uid").to_string())
    };
    let wanted: Vec<String> = if s(object, "/kind") == "Deployment" {
        let sets = list(
            context,
            "replicasets",
            Some(namespace),
            ListParams::default(),
        )
        .await;
        let owned = sets.iter().filter(|set| {
            items(set, "/metadata/ownerReferences")
                .iter()
                .any(|o| s(o, "/uid") == uid)
        });
        if newest_only {
            owned
                .max_by_key(|set| {
                    s(
                        set,
                        "/metadata/annotations/deployment.kubernetes.io~1revision",
                    )
                    .parse::<i64>()
                    .unwrap_or(0)
                })
                .map(|set| s(set, "/metadata/uid").to_string())
                .into_iter()
                .collect()
        } else {
            owned
                .map(|set| s(set, "/metadata/uid").to_string())
                .collect()
        }
    } else {
        vec![uid.to_string()]
    };
    pods.into_iter()
        .filter(|pod| controller_uid(pod).is_some_and(|c| wanted.contains(&c)))
        .collect()
}

async fn related_resources(context: &ToolContext, args: &Value) -> Result<String, String> {
    let info = crate::tools::resolve(context, required(args, "kind")?)?.clone();
    let name = required(args, "name")?;
    let namespace = if info.namespaced {
        Some(namespace_of(context, args)?)
    } else {
        None
    };
    let object = fetch(context, &qualified(&info), namespace, name)
        .await?
        .ok_or_else(|| format!("{} {name} doesn't exist.", info.gvk.kind))?;
    crate::tools::refuse_helm_release(&info, &object)?;
    let mut out = format!("{}\n", label(&object));
    let chain = owners(context, &object).await;
    if !chain.is_empty() {
        writeln!(
            out,
            "Owners: {}",
            chain.iter().map(label).collect::<Vec<_>>().join(" → ")
        )
        .ok();
    }
    let kind = info.gvk.kind.as_str();
    let ns = namespace.unwrap_or_default();
    match kind {
        "Pod" => {
            let node = s(&object, "/spec/nodeName");
            if !node.is_empty() {
                writeln!(out, "Node: {node}").ok();
            }
            let sa = s(&object, "/spec/serviceAccountName");
            if !sa.is_empty() {
                writeln!(out, "ServiceAccount: {sa}").ok();
            }
            // Services that select it, and whether it is an endpoint.
            let labels = object["metadata"]["labels"].clone();
            let services = list(context, "services", Some(ns), ListParams::default()).await;
            let mut matching = Vec::new();
            let mut membership = Vec::new();
            let pod_name = format::name(&object).to_string();
            let all_ingresses = list(
                context,
                "ingresses.networking.k8s.io",
                Some(ns),
                ListParams::default(),
            )
            .await;
            for service in &services {
                if selects(&service["spec"]["selector"], &labels) {
                    matching.push(format!(
                        "service {} ({})",
                        format::name(service),
                        s(service, "/spec/type")
                    ));
                    let ingresses = ingresses_for(&all_ingresses, format::name(service));
                    matching.extend(ingresses);
                    // Membership is what the EndpointSlices say, not whether the Pod looks healthy.
                    let slices = list(
                        context,
                        "endpointslices.discovery.k8s.io",
                        Some(ns),
                        ListParams::default().labels(&format!(
                            "kubernetes.io/service-name={}",
                            format::name(service)
                        )),
                    )
                    .await;
                    let endpoint = slices
                        .iter()
                        .flat_map(|slice| items(slice, "/endpoints"))
                        .find(|e| {
                            s(e, "/targetRef/kind") == "Pod" && s(e, "/targetRef/name") == pod_name
                        });
                    membership.push(match endpoint {
                        Some(e)
                            if e.pointer("/conditions/ready").and_then(Value::as_bool)
                                != Some(false) =>
                        {
                            format!("{}: endpoint, ready", format::name(service))
                        }
                        Some(_) => format!("{}: endpoint, not ready", format::name(service)),
                        None if slices.is_empty() => {
                            format!(
                                "{}: unknown (no EndpointSlices read)",
                                format::name(service)
                            )
                        }
                        None => format!("{}: not an endpoint", format::name(service)),
                    });
                }
            }
            writeln!(out, "Services selecting it: {}", list_or_none(&matching)).ok();
            if !membership.is_empty() {
                writeln!(out, "Endpoint membership: {}", membership.join("; ")).ok();
            }
            // Volumes.
            for volume in items(&object, "/spec/volumes") {
                if let Some(claim) = volume
                    .pointer("/persistentVolumeClaim/claimName")
                    .and_then(Value::as_str)
                {
                    let pvc = fetch(context, "persistentvolumeclaims", Some(ns), claim)
                        .await
                        .ok()
                        .flatten();
                    let detail = pvc.map_or("not readable".to_string(), |pvc| {
                        format!(
                            "{} → volume {} ({})",
                            s(&pvc, "/status/phase"),
                            s(&pvc, "/spec/volumeName"),
                            s(&pvc, "/spec/storageClassName")
                        )
                    });
                    writeln!(
                        out,
                        "Volume {}: claim {claim}, {detail}",
                        s(volume, "/name")
                    )
                    .ok();
                } else if let Some(map) = volume.pointer("/configMap/name").and_then(Value::as_str)
                {
                    writeln!(out, "Volume {}: configmap {map}", s(volume, "/name")).ok();
                } else if let Some(secret) =
                    volume.pointer("/secret/secretName").and_then(Value::as_str)
                {
                    writeln!(out, "Volume {}: secret {secret}", s(volume, "/name")).ok();
                }
            }
        }
        "Service" => {
            let selector = selector_of(&object, "/spec/selector");
            writeln!(
                out,
                "Type: {}   ClusterIP: {}   Ports: {}",
                s(&object, "/spec/type"),
                s(&object, "/spec/clusterIP"),
                items(&object, "/spec/ports")
                    .iter()
                    .map(|p| format!("{}→{}", p["port"], p["targetPort"]))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
            .ok();
            match &selector {
                Some(selector) => {
                    let pods = pods_of(context, ns, selector).await;
                    writeln!(out, "Selector {selector} matches {} pod(s):", pods.len()).ok();
                    for pod in &pods {
                        writeln!(out, "  - {}", pod_line(pod)).ok();
                    }
                    if pods.is_empty() {
                        writeln!(
                            out,
                            "  The selector matches no Pod, so the Service has nothing to send traffic to."
                        )
                        .ok();
                    }
                }
                None => {
                    writeln!(
                        out,
                        "No selector: its endpoints are managed by hand or by another controller."
                    )
                    .ok();
                }
            }
            let slices = list(
                context,
                "endpointslices.discovery.k8s.io",
                Some(ns),
                ListParams::default().labels(&format!("kubernetes.io/service-name={name}")),
            )
            .await;
            let (mut ready, mut total) = (0, 0);
            for slice in &slices {
                for endpoint in items(slice, "/endpoints") {
                    total += 1;
                    if endpoint
                        .pointer("/conditions/ready")
                        .and_then(Value::as_bool)
                        != Some(false)
                    {
                        ready += 1;
                    }
                }
            }
            if slices.is_empty() {
                writeln!(out, "EndpointSlices: none readable").ok();
            } else {
                writeln!(out, "Endpoints: {ready} ready of {total}").ok();
            }
            let all_ingresses = list(
                context,
                "ingresses.networking.k8s.io",
                Some(ns),
                ListParams::default(),
            )
            .await;
            let ingresses = ingresses_for(&all_ingresses, name);
            writeln!(out, "Exposed by: {}", list_or_none(&ingresses)).ok();
        }
        "Ingress" => {
            let mut backends: Vec<String> = Vec::new();
            if let Some(default) = object
                .pointer("/spec/defaultBackend/service/name")
                .and_then(Value::as_str)
            {
                backends.push(default.to_string());
            }
            for rule in items(&object, "/spec/rules") {
                let host = s(rule, "/host");
                for path in items(rule, "/http/paths") {
                    if let Some(service) = path
                        .pointer("/backend/service/name")
                        .and_then(Value::as_str)
                    {
                        writeln!(out, "Rule: {host}{} → service {service}", s(path, "/path")).ok();
                        backends.push(service.to_string());
                    }
                }
            }
            backends.sort();
            backends.dedup();
            for backend in &backends {
                let fetched = match fetch(context, "services", Some(ns), backend).await {
                    Ok(found) => found,
                    Err(why) => {
                        gap(format!("Service {backend} couldn't be read: {why}"));
                        writeln!(out, "Backend service {backend}: couldn't be read").ok();
                        continue;
                    }
                };
                match fetched {
                    Some(service) => {
                        let pods = match selector_of(&service, "/spec/selector") {
                            Some(selector) => pods_of(context, ns, &selector).await,
                            None => Vec::new(),
                        };
                        let ready = pods.iter().filter(|p| pod_ready(p)).count();
                        writeln!(
                            out,
                            "Backend service {backend}: {ready} of {} pod(s) ready",
                            pods.len()
                        )
                        .ok();
                    }
                    None => {
                        writeln!(out, "Backend service {backend}: doesn't exist").ok();
                    }
                }
            }
            for tls in items(&object, "/spec/tls") {
                if let Some(secret) = tls.get("secretName").and_then(Value::as_str) {
                    writeln!(out, "TLS certificate from Secret {secret}").ok();
                }
            }
        }
        "PersistentVolumeClaim" => {
            writeln!(
                out,
                "Phase: {}   Volume: {}   Class: {}",
                s(&object, "/status/phase"),
                s(&object, "/spec/volumeName"),
                s(&object, "/spec/storageClassName")
            )
            .ok();
            let pods = list(context, "pods", Some(ns), ListParams::default()).await;
            let users: Vec<String> = pods
                .iter()
                .filter(|pod| {
                    items(pod, "/spec/volumes").iter().any(|v| {
                        v.pointer("/persistentVolumeClaim/claimName")
                            .and_then(Value::as_str)
                            == Some(name)
                    })
                })
                .map(pod_line)
                .collect();
            writeln!(out, "Used by: {}", list_or_none(&users)).ok();
        }
        "Deployment" | "StatefulSet" | "DaemonSet" | "ReplicaSet" | "Job" => {
            let selector = full_selector(&object)
                .or_else(|| selector_of(&object, "/spec/template/metadata/labels"));
            if kind == "Deployment" {
                let sets = list(context, "replicasets", Some(ns), ListParams::default()).await;
                let uid = s(&object, "/metadata/uid");
                for set in sets.iter().filter(|set| {
                    items(set, "/metadata/ownerReferences")
                        .iter()
                        .any(|o| s(o, "/uid") == uid)
                }) {
                    writeln!(
                        out,
                        "ReplicaSet {}: {} ready of {} desired, revision {}",
                        format::name(set),
                        set["status"]["readyReplicas"].as_i64().unwrap_or(0),
                        set["spec"]["replicas"].as_i64().unwrap_or(0),
                        s(
                            set,
                            "/metadata/annotations/deployment.kubernetes.io~1revision"
                        )
                    )
                    .ok();
                }
            }
            if let Some(selector) = selector {
                let pods = workload_pods(context, &object, ns, &selector, false).await;
                writeln!(out, "Pods ({}):", pods.len()).ok();
                for pod in &pods {
                    writeln!(out, "  - {}", pod_line(pod)).ok();
                }
                let services = list(context, "services", Some(ns), ListParams::default()).await;
                let template = &object["spec"]["template"]["metadata"]["labels"];
                let names: Vec<String> = services
                    .iter()
                    .filter(|svc| selects(&svc["spec"]["selector"], template))
                    .map(|svc| format!("service {}", format::name(svc)))
                    .collect();
                writeln!(out, "Services selecting its Pods: {}", list_or_none(&names)).ok();
            }
        }
        "CronJob" => {
            let jobs = list(context, "jobs", Some(ns), ListParams::default()).await;
            let uid = s(&object, "/metadata/uid");
            let mine: Vec<&Value> = jobs
                .iter()
                .filter(|job| {
                    items(job, "/metadata/ownerReferences")
                        .iter()
                        .any(|o| s(o, "/uid") == uid)
                })
                .collect();
            writeln!(
                out,
                "Suspended: {}   Schedule: {}",
                object["spec"]["suspend"].as_bool().unwrap_or(false),
                s(&object, "/spec/schedule")
            )
            .ok();
            writeln!(out, "Jobs ({}):", mine.len()).ok();
            for job in mine.iter().rev().take(10) {
                writeln!(
                    out,
                    "  - job {} {}",
                    format::name(job),
                    status::job_status(job)
                )
                .ok();
            }
        }
        _ => {}
    }
    Ok(out)
}

fn ingresses_for(ingresses: &[Value], service: &str) -> Vec<String> {
    let mut found = Vec::new();
    for ingress in ingresses {
        let backends =
            |v: &Value| v.pointer("/backend/service/name").and_then(Value::as_str) == Some(service);
        let default = ingress
            .pointer("/spec/defaultBackend/service/name")
            .and_then(Value::as_str)
            == Some(service);
        let rule = items(ingress, "/spec/rules")
            .iter()
            .any(|r| items(r, "/http/paths").iter().any(backends));
        if default || rule {
            found.push(format!("ingress {}", format::name(ingress)));
        }
    }
    found
}

// ----- rollouts -----

fn workload_kind(info_kind: &str) -> Result<&str, String> {
    match info_kind {
        "Deployment" | "StatefulSet" | "DaemonSet" => Ok(info_kind),
        other => Err(format!(
            "Rollouts exist for Deployments, StatefulSets and DaemonSets, not {other}."
        )),
    }
}

async fn workload(context: &ToolContext, args: &Value) -> Result<(Value, String), String> {
    let info = crate::tools::resolve(context, required(args, "kind")?)?.clone();
    let kind = workload_kind(&info.gvk.kind)?.to_string();
    let name = required(args, "name")?;
    let namespace = namespace_of(context, args)?;
    let object = fetch(context, &qualified(&info), Some(namespace), name)
        .await?
        .ok_or_else(|| format!("{kind} {namespace}/{name} doesn't exist."))?;
    Ok((object, kind))
}

async fn rollout_status(context: &ToolContext, args: &Value) -> Result<String, String> {
    let (object, kind) = workload(context, args).await?;
    let namespace = format::namespace(&object).unwrap_or_default().to_string();
    let name = format::name(&object).to_string();
    let spec = &object["spec"];
    let st = &object["status"];
    let generation = object["metadata"]["generation"].as_i64().unwrap_or(0);
    let observed = st["observedGeneration"].as_i64().unwrap_or(0);
    let int = |v: &Value| v.as_i64().unwrap_or(0);
    let mut out = format!("{kind} {namespace}/{name}\n");
    let (desired, updated, ready, available, verdict);
    match kind.as_str() {
        "Deployment" => {
            desired = spec["replicas"].as_i64().unwrap_or(1);
            updated = int(&st["updatedReplicas"]);
            ready = int(&st["readyReplicas"]);
            available = int(&st["availableReplicas"]);
            let total = int(&st["replicas"]);
            writeln!(out, "Replicas: {desired} desired, {updated} updated, {total} total, {ready} ready, {available} available").ok();
            let progressing = items(&object, "/status/conditions")
                .iter()
                .find(|c| s(c, "/type") == "Progressing");
            let deadline_exceeded =
                progressing.is_some_and(|c| s(c, "/reason") == "ProgressDeadlineExceeded");
            verdict = if observed < generation {
                "in progress: the controller hasn't seen the latest spec yet".to_string()
            } else if deadline_exceeded {
                format!("stuck: {}", progressing.map_or("", |c| s(c, "/message")))
            } else if updated < desired || total > updated || available < updated {
                "in progress".to_string()
            } else {
                "complete".to_string()
            };
        }
        "StatefulSet" => {
            desired = spec["replicas"].as_i64().unwrap_or(1);
            updated = int(&st["updatedReplicas"]);
            ready = int(&st["readyReplicas"]);
            available = int(&st["availableReplicas"]).max(ready);
            writeln!(out, "Replicas: {desired} desired, {updated} updated, {ready} ready; current revision {}, update revision {}", s(&object, "/status/currentRevision"), s(&object, "/status/updateRevision")).ok();
            let partition = spec
                .pointer("/updateStrategy/rollingUpdate/partition")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            // Complete for a partition: every Pod from that ordinal up runs the update revision
            // (the count of updated Pods alone can include Pods below the partition).
            let update_revision = s(&object, "/status/updateRevision").to_string();
            let partition_done = if partition > 0 {
                let pods = match full_selector(&object) {
                    Some(selector) => {
                        workload_pods(context, &object, &namespace, &selector, false).await
                    }
                    None => Vec::new(),
                };
                let targeted: Vec<&Value> = pods
                    .iter()
                    .filter(|p| {
                        format::name(p)
                            .rsplit('-')
                            .next()
                            .and_then(|n| n.parse::<i64>().ok())
                            .is_some_and(|ordinal| ordinal >= partition)
                    })
                    .collect();
                targeted.len() as i64 >= (desired - partition).max(0)
                    && targeted.iter().all(|p| {
                        s(p, "/metadata/labels/controller-revision-hash") == update_revision
                            && pod_ready(p)
                    })
            } else {
                false
            };
            verdict = if observed < generation {
                "in progress: the controller hasn't seen the latest spec yet".to_string()
            } else if s(&object, "/spec/updateStrategy/type") == "OnDelete" {
                "OnDelete strategy: Pods update only when deleted".to_string()
            } else if partition > 0 {
                if partition_done {
                    format!(
                        "complete for partition {partition}: Pods below ordinal {partition} intentionally stay on the old revision"
                    )
                } else {
                    format!(
                        "in progress, limited by partition {partition}: only Pods from ordinal {partition} up are updated"
                    )
                }
            } else if updated < desired || ready < desired {
                "in progress".to_string()
            } else {
                "complete".to_string()
            };
        }
        _ => {
            desired = int(&st["desiredNumberScheduled"]);
            updated = int(&st["updatedNumberScheduled"]);
            ready = int(&st["numberReady"]);
            available = int(&st["numberAvailable"]);
            writeln!(out, "Pods: {desired} desired, {updated} updated, {ready} ready, {available} available, {} misscheduled", int(&st["numberMisscheduled"])).ok();
            verdict = if observed < generation {
                "in progress: the controller hasn't seen the latest spec yet".to_string()
            } else if s(&object, "/spec/updateStrategy/type") == "OnDelete" {
                "OnDelete strategy: Pods update only when deleted".to_string()
            } else if updated < desired || available < desired {
                "in progress".to_string()
            } else {
                "complete".to_string()
            };
        }
    }
    let _ = (available, ready);
    writeln!(out, "Rollout: {verdict}").ok();
    for condition in items(&object, "/status/conditions") {
        writeln!(
            out,
            "Condition {}={} {} {}",
            s(condition, "/type"),
            s(condition, "/status"),
            s(condition, "/reason"),
            s(condition, "/message")
        )
        .ok();
    }
    // What is wrong with the Pods of the new revision.
    if verdict != "complete"
        && let Some(selector) = full_selector(&object)
    {
        let pods = workload_pods(context, &object, &namespace, &selector, true).await;
        let mut problems = Vec::new();
        for pod in pods.iter().filter(|p| status::pod_status(p).is_degraded()) {
            let mut line = pod_line(pod);
            for container in items(pod, "/status/containerStatuses") {
                if let Some(waiting) = container.pointer("/state/waiting") {
                    write!(
                        line,
                        "; {}: {} {}",
                        s(container, "/name"),
                        s(waiting, "/reason"),
                        s(waiting, "/message")
                    )
                    .ok();
                }
            }
            for condition in items(pod, "/status/conditions") {
                if s(condition, "/type") == "PodScheduled" && s(condition, "/status") == "False" {
                    write!(line, "; unschedulable: {}", s(condition, "/message")).ok();
                }
            }
            problems.push(scrub(&line));
        }
        if problems.is_empty() {
            writeln!(
                out,
                "No Pod of it is failing right now; it may just be waiting."
            )
            .ok();
        } else {
            writeln!(out, "Pods with problems (use diagnose_pod on one):").ok();
            for line in problems.iter().take(10) {
                writeln!(out, "  - {line}").ok();
            }
        }
    }
    Ok(out)
}

fn images(template: &Value) -> String {
    items(template, "/spec/containers")
        .iter()
        .map(|c| format!("{}={}", s(c, "/name"), s(c, "/image")))
        .collect::<Vec<_>>()
        .join(", ")
}

async fn rollout_history(context: &ToolContext, args: &Value) -> Result<String, String> {
    let (object, kind) = workload(context, args).await?;
    let namespace = format::namespace(&object).unwrap_or_default().to_string();
    let uid = s(&object, "/metadata/uid").to_string();
    let now = Timestamp::now();
    let mut rows: BTreeMap<i64, String> = BTreeMap::new();
    if kind == "Deployment" {
        let sets = list(
            context,
            "replicasets",
            Some(&namespace),
            ListParams::default(),
        )
        .await;
        for set in sets.iter().filter(|set| {
            items(set, "/metadata/ownerReferences")
                .iter()
                .any(|o| s(o, "/uid") == uid)
        }) {
            let annotations = &set["metadata"]["annotations"];
            let revision = annotations["deployment.kubernetes.io/revision"]
                .as_str()
                .and_then(|r| r.parse::<i64>().ok())
                .unwrap_or(0);
            rows.insert(
                revision,
                format!(
                    "revision {revision}: {}  [{} replicas, {}]  cause: {}",
                    images(&set["spec"]["template"]),
                    set["spec"]["replicas"].as_i64().unwrap_or(0),
                    format::object_age(set, now),
                    match annotations["kubernetes.io/change-cause"].as_str() {
                        Some(cause) if !cause.is_empty() => cause,
                        _ => "<none>",
                    }
                ),
            );
        }
    } else {
        let revisions = list(
            context,
            "controllerrevisions.apps",
            Some(&namespace),
            ListParams::default(),
        )
        .await;
        for revision in revisions.iter().filter(|r| {
            items(r, "/metadata/ownerReferences")
                .iter()
                .any(|o| s(o, "/uid") == uid)
        }) {
            let number = revision["revision"].as_i64().unwrap_or(0);
            rows.insert(
                number,
                format!(
                    "revision {number}: {}  [{}]  name {}",
                    images(&revision["data"]["spec"]["template"]),
                    format::object_age(revision, now),
                    format::name(revision)
                ),
            );
        }
    }
    if rows.is_empty() {
        return Ok(format!(
            "No revisions found for {kind} {namespace}/{}. The cluster may not serve or allow reading them.",
            format::name(&object)
        ));
    }
    let mut out = format!(
        "{kind} {namespace}/{} revisions, newest first:\n",
        format::name(&object)
    );
    for (_, row) in rows.iter().rev() {
        writeln!(out, "- {}", scrub(row)).ok();
    }
    Ok(out)
}

// ----- node_status -----

async fn node_status(context: &ToolContext, args: &Value) -> Result<String, String> {
    let name = required(args, "name")?;
    let node = fetch(context, "nodes", None, name)
        .await?
        .ok_or_else(|| format!("Node {name} doesn't exist."))?;
    let now = Timestamp::now();
    let mut out = String::new();
    writeln!(
        out,
        "Node {name}: {}   roles {}   kubelet {}   age {}",
        status::node_status(&node),
        list_or_none(&status::node_roles(&node)),
        s(&node, "/status/nodeInfo/kubeletVersion"),
        format::object_age(&node, now)
    )
    .ok();
    writeln!(
        out,
        "OS: {} {}   container runtime: {}",
        s(&node, "/status/nodeInfo/osImage"),
        s(&node, "/status/nodeInfo/kernelVersion"),
        s(&node, "/status/nodeInfo/containerRuntimeVersion")
    )
    .ok();
    let mut findings = Vec::new();
    if node.pointer("/spec/unschedulable").and_then(Value::as_bool) == Some(true) {
        findings.push("The node is cordoned: no new Pods are scheduled on it.".to_string());
    }
    writeln!(out, "\nConditions:").ok();
    for condition in items(&node, "/status/conditions") {
        let kind = s(condition, "/type");
        let value = s(condition, "/status");
        let bad = (kind == "Ready") != (value == "True");
        writeln!(
            out,
            "  {kind}={value}{}  {} {}",
            if bad { "  <-- problem" } else { "" },
            s(condition, "/reason"),
            s(condition, "/message")
        )
        .ok();
        if bad {
            findings.push(format!(
                "{kind} is {value}: {} {}",
                s(condition, "/reason"),
                s(condition, "/message")
            ));
        }
    }
    let taints: Vec<String> = items(&node, "/spec/taints")
        .iter()
        .map(|t| format!("{}={}:{}", s(t, "/key"), s(t, "/value"), s(t, "/effect")))
        .collect();
    writeln!(out, "Taints: {}", list_or_none(&taints)).ok();

    let pods = list(
        context,
        "pods",
        None,
        ListParams::default().fields(&format!("spec.nodeName={name}")),
    )
    .await;
    let running: Vec<&Value> = pods
        .iter()
        .filter(|p| !matches!(s(p, "/status/phase"), "Succeeded" | "Failed"))
        .collect();
    // What the scheduler reserves for a Pod: the larger of the app containers plus sidecars
    // and the biggest init container, plus the Pod's overhead.
    let request = |resource: &str| -> f64 {
        let of = |c: &Value| {
            c.pointer(&format!("/resources/requests/{resource}"))
                .and_then(Value::as_str)
                .and_then(format::parse_quantity)
                .unwrap_or(0.0)
        };
        running
            .iter()
            .map(|pod| {
                let sidecars: f64 = items(pod, "/spec/initContainers")
                    .iter()
                    .filter(|c| s(c, "/restartPolicy") == "Always")
                    .map(of)
                    .sum();
                let apps: f64 = items(pod, "/spec/containers").iter().map(of).sum();
                let biggest_init = items(pod, "/spec/initContainers")
                    .iter()
                    .filter(|c| s(c, "/restartPolicy") != "Always")
                    .map(of)
                    .fold(0.0, f64::max);
                let overhead = pod
                    .pointer(&format!("/spec/overhead/{resource}"))
                    .and_then(Value::as_str)
                    .and_then(format::parse_quantity)
                    .unwrap_or(0.0);
                (apps + sidecars).max(biggest_init) + overhead
            })
            .sum()
    };
    let (cpu_requested, memory_requested) = (request("cpu"), request("memory"));
    let capacity = |resource: &str, section: &str| {
        node.pointer(&format!("/status/{section}/{resource}"))
            .and_then(Value::as_str)
            .and_then(format::parse_quantity)
            .unwrap_or(0.0)
    };
    let (cpu_alloc, mem_alloc) = (
        capacity("cpu", "allocatable"),
        capacity("memory", "allocatable"),
    );
    writeln!(
        out,
        "\nCPU: capacity {}, allocatable {}, requested by Pods {} ({}%)",
        format::format_cpu(capacity("cpu", "capacity")),
        format::format_cpu(cpu_alloc),
        format::format_cpu(cpu_requested),
        percent(cpu_requested, cpu_alloc)
    )
    .ok();
    writeln!(
        out,
        "Memory: capacity {}, allocatable {}, requested by Pods {} ({}%)",
        format::format_bytes(capacity("memory", "capacity")),
        format::format_bytes(mem_alloc),
        format::format_bytes(memory_requested),
        percent(memory_requested, mem_alloc)
    )
    .ok();
    let pod_capacity = node
        .pointer("/status/allocatable/pods")
        .and_then(Value::as_str)
        .unwrap_or("?");
    writeln!(out, "Pods: {} of {pod_capacity}", running.len()).ok();
    if cpu_alloc > 0.0 && cpu_requested / cpu_alloc > 0.9 {
        findings.push(
            "CPU requests are above 90% of what is allocatable: new Pods may not fit.".into(),
        );
    }
    if mem_alloc > 0.0 && memory_requested / mem_alloc > 0.9 {
        findings.push(
            "Memory requests are above 90% of what is allocatable: new Pods may not fit.".into(),
        );
    }
    let unhealthy: Vec<String> = pods
        .iter()
        .filter(|p| {
            let st = status::pod_status(p);
            st.is_degraded() || !matches!(st.reason.as_str(), "Running" | "Completed" | "Succeeded")
        })
        .map(|p| {
            format!(
                "{}/{} {}",
                format::namespace(p).unwrap_or_default(),
                format::name(p),
                status::pod_status(p).reason
            )
        })
        .collect();
    if !unhealthy.is_empty() {
        writeln!(out, "\nPods that aren't healthy ({}):", unhealthy.len()).ok();
        for pod in unhealthy.iter().take(20) {
            writeln!(out, "  - {pod}").ok();
        }
    }
    let mut events = events_by_name(context, &node).await;
    let lines = event_lines(&mut events, 10, now);
    if !lines.is_empty() {
        writeln!(out, "\nEvents (newest first):").ok();
        for line in &lines {
            writeln!(out, "  {}", scrub(line)).ok();
        }
    }
    if findings.is_empty() {
        writeln!(out, "\nFindings: nothing wrong found on the node.").ok();
    } else {
        writeln!(out, "\nFindings:").ok();
        for finding in &findings {
            writeln!(out, "- {}", scrub(finding)).ok();
        }
    }
    Ok(out)
}

fn percent(part: f64, whole: f64) -> i64 {
    if whole <= 0.0 {
        0
    } else {
        (part / whole * 100.0).round() as i64
    }
}
