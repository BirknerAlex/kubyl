//! Pod status exactly like `kubectl get pods` (`printPod` in kubectl's printers).

use jiff::Timestamp;
use kubyl_base::Tone;
use serde_json::Value;

use crate::format::{array_at, int_at, seconds_since, str_at, timestamp};
use crate::route::Route;

/// What `kubectl get pods` shows in READY, STATUS and RESTARTS.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PodStatus {
    /// `Running`, `CrashLoopBackOff`, `Init:0/2`, `Terminating`…
    pub reason: String,
    pub ready: u32,
    pub total: u32,
    pub restarts: u32,
    pub last_restart: Option<Timestamp>,
}

impl PodStatus {
    /// `1/2`.
    pub fn ready_label(&self) -> String {
        format!("{}/{}", self.ready, self.total)
    }

    pub fn tone(&self) -> Tone {
        status_tone(&self.reason)
    }

    /// Not all containers are ready, and the pod isn't done.
    pub fn is_degraded(&self) -> bool {
        self.ready < self.total && !matches!(self.reason.as_str(), "Completed" | "Succeeded")
    }
}

/// Status color, as in the mockup: Running green, Pending yellow, ContainerCreating blue,
/// failures red, Completed dim.
pub fn status_tone(reason: &str) -> Tone {
    match reason {
        "Running" | "Succeeded" | "Ready" | "Active" | "Bound" | "Available" | "Complete"
        | "SuccessCriteriaMet" => Tone::Good,
        // Gateway API, VPA (phase 24).
        "Accepted" | "Programmed" | "RecommendationProvided" => Tone::Good,
        // ResourceClaims: allocated but not in use yet; in use.
        "Allocated" => Tone::Info,
        r if r.starts_with("Allocated, reserved") => Tone::Good,
        "Deleting" | "Partly accepted" => Tone::Warning,
        r if r.starts_with("Not accepted")
            || r.starts_with("Not programmed")
            || r.starts_with("Refs not resolved") =>
        {
            Tone::Bad
        }
        "Completed" => Tone::Muted,
        "Pending" | "Terminating" | "Unknown" | "SchedulingGated" | "Suspended" => Tone::Warning,
        "ContainerCreating" | "PodInitializing" => Tone::Info,
        r if r.starts_with("Init:") => {
            let rest = &r[5..];
            if rest.contains('/') {
                Tone::Info
            } else {
                Tone::Bad
            }
        }
        "CrashLoopBackOff"
        | "OOMKilled"
        | "Error"
        | "Failed"
        | "FailureTarget"
        | "NotReady"
        | "ImagePullBackOff"
        | "ErrImagePull"
        | "InvalidImageName"
        | "CreateContainerConfigError"
        | "CreateContainerError"
        | "RunContainerError"
        | "Evicted"
        | "ContainerStatusUnknown"
        | "DeadlineExceeded"
        | "Lost" => Tone::Bad,
        r if r.starts_with("ExitCode:") || r.starts_with("Signal:") => Tone::Bad,
        _ => Tone::Neutral,
    }
}

fn restartable_init(spec: &Value, name: &str) -> bool {
    array_at(spec, "/initContainers")
        .iter()
        .find(|c| str_at(c, "/name") == name)
        .is_some_and(|c| str_at(c, "/restartPolicy") == "Always")
}

fn condition_true(status: &Value, kind: &str) -> bool {
    array_at(status, "/conditions")
        .iter()
        .any(|c| str_at(c, "/type") == kind && str_at(c, "/status") == "True")
}

fn later(a: Option<Timestamp>, b: Option<Timestamp>) -> Option<Timestamp> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}

/// A container that failed again after failing before: it's in a crash loop, even while it
/// waits for no back-off right now.
fn crash_looping(spec: &Value, container: &Value, terminated: &Value) -> bool {
    let failed = |exit: &Value| exit["exitCode"].as_i64().is_some_and(|code| code != 0);
    str_at(spec, "/restartPolicy") != "Never"
        && failed(terminated)
        && container["restartCount"].as_u64().unwrap_or_default() > 0
        && container
            .pointer("/lastState/terminated")
            .is_some_and(failed)
}

/// Derives READY/STATUS/RESTARTS like kubectl, except that a crash loop stays
/// `CrashLoopBackOff` between restarts.
pub fn pod_status(pod: &Value) -> PodStatus {
    let spec = &pod["spec"];
    let status = &pod["status"];
    let init_specs = array_at(spec, "/initContainers");
    let mut total = array_at(spec, "/containers").len() as u32;
    let mut ready = 0;
    let mut restarts = 0u32;
    let mut restartable_restarts = 0u32;
    let mut last_restart = None;
    let mut last_restartable_restart = None;

    let phase = str_at(status, "/phase");
    let mut reason = match str_at(status, "/reason") {
        "" => phase.to_string(),
        reason => reason.to_string(),
    };
    for condition in array_at(status, "/conditions") {
        if str_at(condition, "/type") == "PodScheduled"
            && str_at(condition, "/reason") == "SchedulingGated"
        {
            reason = "SchedulingGated".into();
        }
    }
    total += init_specs
        .iter()
        .filter(|c| str_at(c, "/restartPolicy") == "Always")
        .count() as u32;

    let mut initializing = false;
    for (i, container) in array_at(status, "/initContainerStatuses")
        .iter()
        .enumerate()
    {
        let count = container["restartCount"].as_u64().unwrap_or_default() as u32;
        restarts += count;
        let finished = timestamp(str_at(container, "/lastState/terminated/finishedAt"));
        last_restart = later(last_restart, finished);
        let name = str_at(container, "/name");
        let restartable = restartable_init(spec, name);
        if restartable {
            restartable_restarts += count;
            last_restartable_restart = later(last_restartable_restart, finished);
        }
        let terminated = container.pointer("/state/terminated");
        let waiting_reason = str_at(container, "/state/waiting/reason");
        if let Some(terminated) = terminated
            && terminated["exitCode"].as_i64() == Some(0)
        {
            continue;
        }
        if restartable && container["started"].as_bool() == Some(true) {
            if container["ready"].as_bool() == Some(true) {
                ready += 1;
            }
            continue;
        }
        if let Some(terminated) = terminated {
            let why = str_at(terminated, "/reason");
            reason = if why.is_empty() {
                match terminated["signal"].as_i64().unwrap_or_default() {
                    0 => format!(
                        "Init:ExitCode:{}",
                        terminated["exitCode"].as_i64().unwrap_or_default()
                    ),
                    signal => format!("Init:Signal:{signal}"),
                }
            } else {
                format!("Init:{why}")
            };
        } else if !waiting_reason.is_empty() && waiting_reason != "PodInitializing" {
            reason = format!("Init:{waiting_reason}");
        } else {
            reason = format!("Init:{i}/{}", init_specs.len());
        }
        initializing = true;
        break;
    }

    if !initializing || condition_true(status, "Initialized") {
        restarts = restartable_restarts;
        last_restart = last_restartable_restart;
        let mut has_running = false;
        for container in array_at(status, "/containerStatuses").iter().rev() {
            restarts += container["restartCount"].as_u64().unwrap_or_default() as u32;
            last_restart = later(
                last_restart,
                timestamp(str_at(container, "/lastState/terminated/finishedAt")),
            );
            let waiting = str_at(container, "/state/waiting/reason");
            let terminated = container.pointer("/state/terminated");
            if !waiting.is_empty() {
                reason = waiting.to_string();
            } else if let Some(terminated) = terminated
                && crash_looping(spec, container, terminated)
            {
                // Between two restarts of a crash loop kubectl shows the exit (`Error`) for a
                // moment; keep `CrashLoopBackOff` so the status doesn't flicker.
                reason = "CrashLoopBackOff".into();
            } else if let Some(terminated) = terminated {
                let why = str_at(terminated, "/reason");
                reason = if !why.is_empty() {
                    why.to_string()
                } else {
                    match terminated["signal"].as_i64().unwrap_or_default() {
                        0 => format!(
                            "ExitCode:{}",
                            terminated["exitCode"].as_i64().unwrap_or_default()
                        ),
                        signal => format!("Signal:{signal}"),
                    }
                };
            } else if container["ready"].as_bool() == Some(true)
                && container.pointer("/state/running").is_some()
            {
                has_running = true;
                ready += 1;
            }
        }
        if reason == "Completed" && has_running {
            reason = if condition_true(status, "Ready") {
                "Running".into()
            } else {
                "NotReady".into()
            };
        }
    }

    let deleting = pod.pointer("/metadata/deletionTimestamp").is_some();
    if deleting && str_at(status, "/reason") == "NodeLost" {
        reason = "Unknown".into();
    } else if deleting && !matches!(phase, "Succeeded" | "Failed") {
        reason = "Terminating".into();
    }

    PodStatus {
        reason,
        ready,
        total,
        restarts,
        last_restart,
    }
}

/// `Complete`, `Failed`, `Terminating`, `Suspended`, `FailureTarget`, `SuccessCriteriaMet` or
/// `Running`, in kubectl's order.
pub fn job_status(job: &Value) -> &'static str {
    let condition = |kind: &str| {
        array_at(job, "/status/conditions")
            .iter()
            .any(|c| str_at(c, "/type") == kind && str_at(c, "/status") == "True")
    };
    if condition("Complete") {
        "Complete"
    } else if condition("Failed") {
        "Failed"
    } else if job.pointer("/metadata/deletionTimestamp").is_some() {
        "Terminating"
    } else if condition("Suspended") {
        "Suspended"
    } else if condition("FailureTarget") {
        "FailureTarget"
    } else if condition("SuccessCriteriaMet") {
        "SuccessCriteriaMet"
    } else {
        "Running"
    }
}

/// The tone of a [`job_status`] in the Jobs list (a running Job is `Info`).
pub fn job_tone(status: &str) -> Tone {
    match status {
        "Complete" | "SuccessCriteriaMet" => Tone::Good,
        "Failed" | "FailureTarget" => Tone::Bad,
        "Suspended" | "Terminating" => Tone::Warning,
        _ => Tone::Info,
    }
}

/// The tone of one of an object's `status.conditions`. Most are good when `True`; some report a
/// problem, and some a state that is neither.
pub fn condition_tone(kind: &str, object: &Value, condition: &Value) -> Tone {
    let name = str_at(condition, "/type");
    let reason = str_at(condition, "/reason");
    let on = str_at(condition, "/status") == "True";
    let when_on = |tone: Tone| if on { tone } else { Tone::Good };
    match (kind, name) {
        // A finished pod is no longer ready.
        ("Pod", "Ready" | "ContainersReady" | "PodReadyToStartContainers")
            if !on && str_at(object, "/status/phase") == "Succeeded" =>
        {
            Tone::Muted
        }
        ("Pod", "DisruptionTarget") | ("Job", "Suspended") => when_on(Tone::Warning),
        // Held at the maximum; at the minimum or slowed down by its policy is normal.
        ("HorizontalPodAutoscaler", "ScalingLimited") => when_on(match reason {
            "TooManyReplicas" => Tone::Warning,
            _ => Tone::Muted,
        }),
        // Scaled to zero.
        ("HorizontalPodAutoscaler", "ScalingActive") if !on && reason == "ScalingDisabled" => {
            Tone::Muted
        }
        ("ClusterOperator" | "ClusterVersion", "Progressing") => when_on(Tone::Info),
        _ if reports_problem(kind, name) => match str_at(condition, "/status") {
            "True" => Tone::Bad,
            "False" => Tone::Good,
            _ => Tone::Warning,
        },
        _ if on => Tone::Good,
        _ => Tone::Bad,
    }
}

/// Whether a condition type is bad when `True`.
fn reports_problem(kind: &str, name: &str) -> bool {
    match kind {
        // Pressure, NetworkUnavailable and what the node problem detector adds.
        "Node" => name != "Ready",
        "PersistentVolumeClaim" if name == "Unused" => true,
        "Job" if name == "FailureTarget" => true,
        "Namespace"
            if matches!(
                name,
                "NamespaceContentRemaining" | "NamespaceFinalizersRemaining"
            ) =>
        {
            true
        }
        // `Failed`, `ReplicaFailure`, `ControllerResizeError`; also those of custom resources
        // (Flux's `Stalled`, OpenShift's `Degraded`).
        _ => [
            "Failed", "Failure", "Failing", "Error", "Degraded", "Stalled", "Denied",
        ]
        .iter()
        .any(|suffix| name.ends_with(suffix)),
    }
}

/// `succeeded/wanted`, with `X/1 of N` for a work queue (no `completions`, parallelism N).
pub fn job_completions(job: &Value) -> String {
    let succeeded = int_at(job, "/status/succeeded");
    match job.pointer("/spec/completions").and_then(Value::as_i64) {
        Some(completions) => format!("{succeeded}/{completions}"),
        None => match int_at(job, "/spec/parallelism") {
            p if p > 1 => format!("{succeeded}/1 of {p}"),
            _ => format!("{succeeded}/1"),
        },
    }
}

/// How long a finished Job ran, in seconds: until its completion time, or until the `Failed`
/// condition. `None` while it runs.
pub fn job_run_time(job: &Value) -> Option<i64> {
    let start = timestamp(str_at(job, "/status/startTime"))?;
    let end = timestamp(str_at(job, "/status/completionTime")).or_else(|| {
        array_at(job, "/status/conditions")
            .iter()
            .find(|c| str_at(c, "/type") == "Failed" && str_at(c, "/status") == "True")
            .and_then(|c| timestamp(str_at(c, "/lastTransitionTime")))
    })?;
    Some(seconds_since(start, end).max(0))
}

/// `Ready`, `NotReady` or `Unknown`, plus `,SchedulingDisabled` when cordoned.
pub fn node_status(node: &Value) -> String {
    let ready = array_at(node, "/status/conditions")
        .iter()
        .find(|c| str_at(c, "/type") == "Ready")
        .map(|c| match str_at(c, "/status") {
            "True" => "Ready",
            "False" => "NotReady",
            _ => "Unknown",
        })
        .unwrap_or("Unknown");
    if node.pointer("/spec/unschedulable").and_then(Value::as_bool) == Some(true) {
        format!("{ready},SchedulingDisabled")
    } else {
        ready.to_string()
    }
}

/// Node roles from `node-role.kubernetes.io/<role>` and `kubernetes.io/role` labels.
pub fn node_roles(node: &Value) -> Vec<String> {
    let mut roles: Vec<String> = node
        .pointer("/metadata/labels")
        .and_then(Value::as_object)
        .map(|labels| {
            labels
                .iter()
                .filter_map(|(k, v)| {
                    if let Some(role) = k.strip_prefix("node-role.kubernetes.io/") {
                        Some(role.to_string()).filter(|r| !r.is_empty())
                    } else if k == "kubernetes.io/role" {
                        v.as_str().map(String::from)
                    } else {
                        None
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    roles.sort();
    roles.dedup();
    roles
}

/// When an event last happened (core/v1 and events.k8s.io/v1).
pub fn event_time(event: &Value) -> Option<Timestamp> {
    [
        "/series/lastObservedTime",
        "/lastTimestamp",
        "/deprecatedLastTimestamp",
        "/eventTime",
        "/firstTimestamp",
        "/metadata/creationTimestamp",
    ]
    .iter()
    .find_map(|p| timestamp(str_at(event, p)))
}

/// `Kind/name` of the object an event is about.
pub fn event_object(event: &Value) -> String {
    let object = event
        .get("involvedObject")
        .or_else(|| event.get("regarding"))
        .unwrap_or(&Value::Null);
    format!(
        "{}/{}",
        str_at(object, "/kind").to_lowercase(),
        str_at(object, "/name")
    )
}

pub fn event_message(event: &Value) -> &str {
    match str_at(event, "/message") {
        "" => str_at(event, "/note"),
        message => message,
    }
}

/// Whether an object of `group`/`kind` needs attention (toolbar "failing" count, sidebar).
pub fn is_failing(group: &str, kind: &str, object: &Value) -> bool {
    match (group, kind) {
        ("", "Pod") => pod_status(object).tone() == Tone::Bad,
        ("apps", "Deployment" | "StatefulSet" | "ReplicaSet") => {
            int_at(object, "/status/readyReplicas") < int_at(object, "/spec/replicas")
        }
        ("apps", "DaemonSet") => {
            int_at(object, "/status/numberReady") < int_at(object, "/status/desiredNumberScheduled")
        }
        ("batch", "Job") => job_status(object) == "Failed",
        ("", "Node") => !node_status(object).starts_with("Ready"),
        ("", "PersistentVolumeClaim") => str_at(object, "/status/phase") != "Bound",
        ("" | "events.k8s.io", "Event") => str_at(object, "/type") == "Warning",
        (crate::route::GROUP, crate::route::KIND) => Route::parse(object).is_rejected(),
        (crate::gateway::GROUP, "Gateway") => {
            crate::gateway::Gateway::parse(object).state().1 == Tone::Bad
        }
        (crate::gateway::GROUP, "GatewayClass") => {
            crate::gateway::gateway_class(object).1.1 == Tone::Bad
        }
        (crate::gateway::GROUP, kind) if crate::gateway::is_route(crate::gateway::GROUP, kind) => {
            crate::gateway::Route::parse(object).state().1 == Tone::Bad
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pod(spec: Value, status: Value) -> Value {
        json!({"metadata": {"name": "p"}, "spec": spec, "status": status})
    }

    #[test]
    fn running() {
        let p = pod(
            json!({"containers": [{"name": "a"}, {"name": "b"}]}),
            json!({"phase": "Running", "containerStatuses": [
                {"name": "a", "ready": true, "restartCount": 1, "state": {"running": {}}},
                {"name": "b", "ready": true, "restartCount": 0, "state": {"running": {}}}
            ]}),
        );
        let s = pod_status(&p);
        assert_eq!(s.reason, "Running");
        assert_eq!(s.ready_label(), "2/2");
        assert_eq!(s.restarts, 1);
        assert_eq!(s.tone(), Tone::Good);
        assert!(!s.is_degraded());
    }

    #[test]
    fn crash_loop() {
        let p = pod(
            json!({"containers": [{"name": "a"}, {"name": "b"}]}),
            json!({"phase": "Running", "containerStatuses": [
                {"name": "a", "ready": false, "restartCount": 14,
                 "state": {"waiting": {"reason": "CrashLoopBackOff"}},
                 "lastState": {"terminated": {"exitCode": 1, "finishedAt": "2026-09-24T10:00:00Z"}}},
                {"name": "b", "ready": true, "restartCount": 0, "state": {"running": {}}}
            ]}),
        );
        let s = pod_status(&p);
        assert_eq!(s.reason, "CrashLoopBackOff");
        assert_eq!(s.ready_label(), "1/2");
        assert_eq!(s.restarts, 14);
        assert!(s.last_restart.is_some());
        assert_eq!(s.tone(), Tone::Bad);
        assert!(s.is_degraded());
    }

    #[test]
    fn oom_killed_and_exit_codes() {
        let p = pod(
            json!({"containers": [{"name": "a"}]}),
            json!({"phase": "Running", "containerStatuses": [
                {"name": "a", "ready": false, "restartCount": 3,
                 "state": {"terminated": {"reason": "OOMKilled", "exitCode": 137}}}
            ]}),
        );
        assert_eq!(pod_status(&p).reason, "OOMKilled");
        let p = pod(
            json!({"containers": [{"name": "a"}]}),
            json!({"phase": "Running", "containerStatuses": [
                {"name": "a", "ready": false, "restartCount": 0,
                 "state": {"terminated": {"exitCode": 2}}}
            ]}),
        );
        assert_eq!(pod_status(&p).reason, "ExitCode:2");
    }

    #[test]
    fn init_containers() {
        let spec = json!({"initContainers": [{"name": "i1"}, {"name": "i2"}], "containers": [{"name": "a"}]});
        let p = pod(
            spec.clone(),
            json!({"phase": "Pending", "initContainerStatuses": [
                {"name": "i1", "restartCount": 0, "state": {"terminated": {"exitCode": 0}}},
                {"name": "i2", "restartCount": 0, "state": {"running": {}}}
            ]}),
        );
        assert_eq!(pod_status(&p).reason, "Init:1/2");
        assert_eq!(pod_status(&p).tone(), Tone::Info);
        let p = pod(
            spec.clone(),
            json!({"phase": "Pending", "initContainerStatuses": [
                {"name": "i1", "restartCount": 2, "state": {"terminated": {"exitCode": 1, "reason": "Error"}}}
            ]}),
        );
        assert_eq!(pod_status(&p).reason, "Init:Error");
        assert_eq!(pod_status(&p).tone(), Tone::Bad);
        let p = pod(
            spec,
            json!({"phase": "Pending", "initContainerStatuses": [
                {"name": "i1", "restartCount": 0, "state": {"waiting": {"reason": "ImagePullBackOff"}}}
            ]}),
        );
        assert_eq!(pod_status(&p).reason, "Init:ImagePullBackOff");
    }

    #[test]
    fn sidecars_count_towards_ready() {
        let p = pod(
            json!({"initContainers": [{"name": "proxy", "restartPolicy": "Always"}], "containers": [{"name": "a"}]}),
            json!({"phase": "Running",
            "conditions": [{"type": "Initialized", "status": "True"}],
            "initContainerStatuses": [
                {"name": "proxy", "restartCount": 1, "started": true, "ready": true, "state": {"running": {}}}
            ],
            "containerStatuses": [
                {"name": "a", "ready": true, "restartCount": 0, "state": {"running": {}}}
            ]}),
        );
        let s = pod_status(&p);
        assert_eq!(s.ready_label(), "2/2");
        assert_eq!(s.restarts, 1);
        assert_eq!(s.reason, "Running");
    }

    #[test]
    fn terminating_and_completed() {
        let mut p = pod(
            json!({"containers": [{"name": "a"}]}),
            json!({"phase": "Running", "containerStatuses": [
                {"name": "a", "ready": true, "restartCount": 0, "state": {"running": {}}}
            ]}),
        );
        p["metadata"]["deletionTimestamp"] = json!("2026-09-24T10:00:00Z");
        assert_eq!(pod_status(&p).reason, "Terminating");

        let p = pod(
            json!({"containers": [{"name": "a"}]}),
            json!({"phase": "Succeeded", "containerStatuses": [
                {"name": "a", "ready": false, "restartCount": 0,
                 "state": {"terminated": {"reason": "Completed", "exitCode": 0}}}
            ]}),
        );
        let s = pod_status(&p);
        assert_eq!(s.reason, "Completed");
        assert_eq!(s.tone(), Tone::Muted);
        assert!(!s.is_degraded());
    }

    #[test]
    fn pending_and_gated() {
        let p = pod(
            json!({"containers": [{"name": "a"}]}),
            json!({"phase": "Pending"}),
        );
        assert_eq!(pod_status(&p).reason, "Pending");
        assert_eq!(pod_status(&p).tone(), Tone::Warning);
        let p = pod(
            json!({"containers": [{"name": "a"}]}),
            json!({"phase": "Pending", "conditions": [{"type": "PodScheduled", "status": "False", "reason": "SchedulingGated"}]}),
        );
        assert_eq!(pod_status(&p).reason, "SchedulingGated");
        let p = pod(
            json!({"containers": [{"name": "a"}]}),
            json!({"phase": "Pending", "containerStatuses": [
                {"name": "a", "ready": false, "restartCount": 0, "state": {"waiting": {"reason": "ContainerCreating"}}}
            ]}),
        );
        assert_eq!(pod_status(&p).reason, "ContainerCreating");
        assert_eq!(pod_status(&p).tone(), Tone::Info);
    }

    #[test]
    fn crash_loop_between_restarts() {
        let pod = serde_json::json!({
            "spec": {"containers": [{"name": "app"}]},
            "status": {"phase": "Running", "containerStatuses": [{
                "name": "app", "restartCount": 5, "ready": false,
                "state": {"terminated": {"exitCode": 1, "reason": "Error"}},
                "lastState": {"terminated": {"exitCode": 1, "reason": "Error"}}
            }]}
        });
        assert_eq!(pod_status(&pod).reason, "CrashLoopBackOff");
        // A first failure (no earlier one) is still just the exit.
        let mut first = pod.clone();
        first["status"]["containerStatuses"][0]["restartCount"] = 0.into();
        first["status"]["containerStatuses"][0]["lastState"] = serde_json::json!({});
        assert_eq!(pod_status(&first).reason, "Error");
    }

    #[test]
    fn condition_tones() {
        let tone = |kind: &str, name: &str, status: &str, reason: &str| {
            condition_tone(
                kind,
                &json!({"status": {"phase": "Running"}}),
                &json!({"type": name, "status": status, "reason": reason}),
            )
        };
        // Good when True.
        assert_eq!(tone("Pod", "Ready", "True", ""), Tone::Good);
        assert_eq!(tone("Pod", "Ready", "False", ""), Tone::Bad);
        assert_eq!(tone("Node", "Ready", "Unknown", ""), Tone::Bad);
        assert_eq!(tone("Deployment", "Progressing", "False", ""), Tone::Bad);
        assert_eq!(tone("Job", "Complete", "True", ""), Tone::Good);
        // Bad when True.
        for (kind, name) in [
            ("Job", "Failed"),
            ("Job", "FailureTarget"),
            ("Deployment", "ReplicaFailure"),
            ("ReplicaSet", "ReplicaFailure"),
            ("Node", "DiskPressure"),
            ("PersistentVolumeClaim", "Unused"),
            ("Namespace", "NamespaceDeletionContentFailure"),
            ("Kustomization", "Stalled"),
            ("ClusterOperator", "Degraded"),
        ] {
            assert_eq!(tone(kind, name, "True", ""), Tone::Bad, "{kind} {name}");
            assert_eq!(tone(kind, name, "False", ""), Tone::Good, "{kind} {name}");
        }
        assert_eq!(tone("Node", "DiskPressure", "Unknown", ""), Tone::Warning);
        // Neither.
        let hpa = "HorizontalPodAutoscaler";
        let limited = |status, reason| tone(hpa, "ScalingLimited", status, reason);
        assert_eq!(limited("True", "TooManyReplicas"), Tone::Warning);
        assert_eq!(limited("True", "TooFewReplicas"), Tone::Muted);
        assert_eq!(limited("False", "DesiredWithinRange"), Tone::Good);
        assert_eq!(
            tone(hpa, "ScalingActive", "False", "ScalingDisabled"),
            Tone::Muted
        );
        assert_eq!(
            tone(hpa, "ScalingActive", "False", "FailedGetResourceMetric"),
            Tone::Bad
        );
        assert_eq!(tone("Job", "Suspended", "True", ""), Tone::Warning);
        assert_eq!(tone("Job", "Suspended", "False", ""), Tone::Good);
        assert_eq!(
            tone("ClusterOperator", "Progressing", "False", ""),
            Tone::Good
        );
    }

    #[test]
    fn a_finished_pod_is_not_unready() {
        let ready = json!({"type": "Ready", "status": "False", "reason": "PodCompleted"});
        let tone =
            |phase: &str| condition_tone("Pod", &json!({"status": {"phase": phase}}), &ready);
        assert_eq!(tone("Succeeded"), Tone::Muted);
        assert_eq!(tone("Failed"), Tone::Bad);
        assert_eq!(tone("Running"), Tone::Bad);
    }
}
