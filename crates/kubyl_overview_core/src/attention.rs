//! The overview's "Needs attention" list and health line (mockup 02): problems from pods and
//! nodes, worst first, each with the next step.

use jiff::Timestamp;
use kubyl_base::Tone;
use kubyl_resources_core::format::{array_at, seconds_since, str_at, timestamp};
use kubyl_resources_core::status::{node_status, pod_status};
use serde_json::Value;

/// Pods younger than this aren't reported as pending or not ready (they're still starting).
const GRACE_SECONDS: i64 = 60;
/// Messages are cut to this many characters.
const MESSAGE_CHARS: usize = 120;

/// What the row's button does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NextStep {
    /// Open the pod's logs (it restarts or failed).
    Logs,
    /// Open the details, where the scheduling conditions explain it.
    Why,
    /// Open the details.
    Open,
}

impl NextStep {
    pub fn label(self) -> &'static str {
        match self {
            NextStep::Logs => "Logs",
            NextStep::Why => "Why?",
            NextStep::Open => "Open",
        }
    }
}

/// The kind of problem, for the health line's summary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Problem {
    PodCrashing,
    NodeNotReady,
    PodPending,
    PodNotReady,
    NodePressure,
}

/// One row of "Needs attention".
#[derive(Clone, Debug, PartialEq)]
pub struct Attention {
    /// `Bad` (red) or `Warning` (amber).
    pub tone: Tone,
    pub problem: Problem,
    /// `Pod`, `Node`.
    pub kind: &'static str,
    pub namespace: Option<String>,
    pub name: String,
    /// `CrashLoopBackOff · 30 restarts · <container message>`.
    pub message: String,
    pub step: NextStep,
}

impl Attention {
    /// `namespace/name`, or the name of a cluster-scoped object.
    pub fn path(&self) -> String {
        match &self.namespace {
            Some(ns) => format!("{ns}/{}", self.name),
            None => self.name.clone(),
        }
    }
}

fn clip(text: &str) -> String {
    let text = text.trim();
    match text.char_indices().nth(MESSAGE_CHARS) {
        Some((end, _)) => format!("{}…", text[..end].trim_end()),
        None => text.to_string(),
    }
}

fn age(object: &Value, now: Timestamp) -> i64 {
    timestamp(str_at(object, "/metadata/creationTimestamp"))
        .map(|t| seconds_since(t, now))
        .unwrap_or(i64::MAX)
}

/// The first container message that explains a failure: the last crash's (a crash loop's
/// waiting message is only "back-off …"), the current termination's, then the waiting one.
fn container_message(pod: &Value) -> Option<String> {
    let statuses = || {
        array_at(pod, "/status/initContainerStatuses")
            .iter()
            .chain(array_at(pod, "/status/containerStatuses"))
    };
    statuses()
        .map(|c| str_at(c, "/lastState/terminated/message"))
        .chain(statuses().map(|c| str_at(c, "/state/terminated/message")))
        .chain(statuses().map(|c| str_at(c, "/state/waiting/message")))
        // A crash loop's "back-off 5m0s restarting failed container…" says nothing new.
        .find(|m| !m.trim().is_empty() && !m.starts_with("back-off "))
        .map(|m| m.lines().next().unwrap_or(m).to_string())
}

/// The scheduler's `PodScheduled=False` message (`0/3 nodes are available: …`).
fn unschedulable_message(pod: &Value) -> Option<String> {
    array_at(pod, "/status/conditions")
        .iter()
        .find(|c| str_at(c, "/type") == "PodScheduled" && str_at(c, "/status") == "False")
        .map(|c| str_at(c, "/message").to_string())
        .filter(|m| !m.is_empty())
}

fn pod_attention(pod: &Value, now: Timestamp) -> Option<Attention> {
    if matches!(str_at(pod, "/status/phase"), "Succeeded" | "Failed") {
        return None;
    }
    let status = pod_status(pod);
    let young = age(pod, now) < GRACE_SECONDS;
    let (tone, problem, mut parts, step) = if status.tone() == Tone::Bad {
        let step = if status.restarts > 0
            || matches!(
                status.reason.as_str(),
                "CrashLoopBackOff" | "Error" | "OOMKilled"
            ) {
            NextStep::Logs
        } else {
            NextStep::Open
        };
        let mut parts = vec![status.reason.clone()];
        if status.restarts > 0 {
            parts.push(match status.restarts {
                1 => "1 restart".to_string(),
                n => format!("{n} restarts"),
            });
        }
        (Tone::Bad, Problem::PodCrashing, parts, step)
    } else if str_at(pod, "/status/phase") == "Pending" && status.reason == "Pending" {
        if young {
            return None;
        }
        match unschedulable_message(pod) {
            Some(message) => (
                Tone::Warning,
                Problem::PodPending,
                vec!["Unschedulable".to_string(), message],
                NextStep::Why,
            ),
            None => (
                Tone::Warning,
                Problem::PodPending,
                vec!["Pending".to_string()],
                NextStep::Why,
            ),
        }
    } else if status.is_degraded()
        && status.reason == "Running"
        && !young
        && str_at(pod, "/metadata/deletionTimestamp").is_empty()
    {
        (
            Tone::Warning,
            Problem::PodNotReady,
            vec![format!("Running, {} ready", status.ready_label())],
            NextStep::Open,
        )
    } else {
        return None;
    };
    if problem != Problem::PodPending
        && let Some(message) = container_message(pod)
    {
        parts.push(message);
    }
    Some(Attention {
        tone,
        problem,
        kind: "Pod",
        namespace: Some(str_at(pod, "/metadata/namespace").to_string()).filter(|n| !n.is_empty()),
        name: str_at(pod, "/metadata/name").to_string(),
        message: clip(&parts.join(" · ")),
        step,
    })
}

const PRESSURE: [&str; 3] = ["MemoryPressure", "DiskPressure", "PIDPressure"];

/// The node's pressure condition that is `True`, if any.
pub fn node_pressure(node: &Value) -> Option<&'static str> {
    let conditions = array_at(node, "/status/conditions");
    PRESSURE.into_iter().find(|kind| {
        conditions
            .iter()
            .any(|c| str_at(c, "/type") == *kind && str_at(c, "/status") == "True")
    })
}

fn condition_message<'a>(node: &'a Value, kind: &str) -> &'a str {
    array_at(node, "/status/conditions")
        .iter()
        .find(|c| str_at(c, "/type") == kind)
        .map(|c| str_at(c, "/message"))
        .unwrap_or("")
}

fn node_attention(node: &Value) -> Option<Attention> {
    let name = str_at(node, "/metadata/name").to_string();
    let status = node_status(node);
    let ready = status.split(',').next().unwrap_or_default();
    let (tone, problem, reason, message) = if ready != "Ready" {
        (
            Tone::Bad,
            Problem::NodeNotReady,
            ready.to_string(),
            condition_message(node, "Ready"),
        )
    } else {
        let pressure = node_pressure(node)?;
        (
            Tone::Warning,
            Problem::NodePressure,
            pressure.to_string(),
            condition_message(node, pressure),
        )
    };
    let message = if message.is_empty() {
        reason
    } else {
        format!("{reason} · {message}")
    };
    Some(Attention {
        tone,
        problem,
        kind: "Node",
        namespace: None,
        name,
        message: clip(&message),
        step: NextStep::Open,
    })
}

/// Everything that needs attention, sorted by severity (red first), then problem and name.
pub fn collect<'a>(
    pods: impl IntoIterator<Item = &'a Value>,
    nodes: impl IntoIterator<Item = &'a Value>,
    now: Timestamp,
) -> Vec<Attention> {
    let mut items: Vec<Attention> = nodes
        .into_iter()
        .filter_map(node_attention)
        .chain(pods.into_iter().filter_map(|p| pod_attention(p, now)))
        .collect();
    items.sort_by(|a, b| {
        let rank = |a: &Attention| (a.tone != Tone::Bad, a.problem);
        rank(a).cmp(&rank(b)).then_with(|| a.path().cmp(&b.path()))
    });
    items
}

/// The health line's second sentence: `1 pod crashing · 1 pending · 1 node not ready`.
pub fn summary(items: &[Attention]) -> String {
    let count = |p: Problem| items.iter().filter(|a| a.problem == p).count();
    let plural = |n: usize, one: &str, many: &str| {
        if n == 1 {
            format!("1 {one}")
        } else {
            format!("{n} {many}")
        }
    };
    let mut parts = Vec::new();
    let crashing = count(Problem::PodCrashing);
    if crashing > 0 {
        parts.push(plural(crashing, "pod failing", "pods failing"));
    }
    let not_ready = count(Problem::NodeNotReady);
    if not_ready > 0 {
        parts.push(plural(not_ready, "node not ready", "nodes not ready"));
    }
    let pending = count(Problem::PodPending);
    if pending > 0 {
        parts.push(format!("{pending} pending"));
    }
    let unready = count(Problem::PodNotReady);
    if unready > 0 {
        parts.push(plural(unready, "pod not ready", "pods not ready"));
    }
    let pressure = count(Problem::NodePressure);
    if pressure > 0 {
        parts.push(plural(
            pressure,
            "node under pressure",
            "nodes under pressure",
        ));
    }
    parts.join(" · ")
}

/// `3 things need attention`, `1 thing needs attention`.
pub fn headline(count: usize) -> String {
    match count {
        0 => "Everything looks healthy".into(),
        1 => "1 thing needs attention".into(),
        n => format!("{n} things need attention"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn now() -> Timestamp {
        "2026-12-10T12:00:00Z".parse().unwrap()
    }

    fn pod(name: &str, phase: &str, status: Value) -> Value {
        let mut status = status;
        status["phase"] = json!(phase);
        json!({
            "metadata": {"name": name, "namespace": "shop", "creationTimestamp": "2026-12-10T10:00:00Z"},
            "spec": {"containers": [{"name": "api"}]},
            "status": status,
        })
    }

    #[test]
    fn crashing_pod_comes_first_with_logs() {
        let crashing = pod(
            "api-1",
            "Running",
            json!({"containerStatuses": [{"name": "api", "ready": false, "restartCount": 30,
                "state": {"waiting": {"reason": "CrashLoopBackOff", "message": "back-off 5m0s"}},
                "lastState": {"terminated": {"message": "STRIPE_API_KEY is not set\nmore"}}}]}),
        );
        let pending = pod(
            "worker-1",
            "Pending",
            json!({"conditions": [{"type": "PodScheduled", "status": "False",
                "message": "0/3 nodes are available: 3 Insufficient cpu."}]}),
        );
        let healthy = pod(
            "ok",
            "Running",
            json!({"containerStatuses": [{"name": "api", "ready": true, "state": {"running": {}}}]}),
        );
        let items = collect([&pending, &healthy, &crashing], [], now());
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].name, "api-1");
        assert_eq!(items[0].tone, Tone::Bad);
        assert_eq!(items[0].step, NextStep::Logs);
        assert_eq!(
            items[0].message,
            "CrashLoopBackOff · 30 restarts · STRIPE_API_KEY is not set"
        );
        assert_eq!(items[0].path(), "shop/api-1");
        assert_eq!(items[1].step, NextStep::Why);
        assert_eq!(
            items[1].message,
            "Unschedulable · 0/3 nodes are available: 3 Insufficient cpu."
        );
        assert_eq!(summary(&items), "1 pod failing · 1 pending");
        assert_eq!(headline(items.len()), "2 things need attention");
    }

    #[test]
    fn young_pending_pods_are_left_out() {
        let mut young = pod("new", "Pending", json!({}));
        young["metadata"]["creationTimestamp"] = json!("2026-12-10T11:59:50Z");
        assert!(collect([&young], [], now()).is_empty());
        assert_eq!(headline(0), "Everything looks healthy");
    }

    #[test]
    fn nodes_not_ready_and_under_pressure() {
        let node = |name: &str, conditions: Value| json!({"metadata": {"name": name}, "status": {"conditions": conditions}});
        let down = node(
            "a",
            json!([{"type": "Ready", "status": "Unknown", "message": "Kubelet stopped posting node status."}]),
        );
        let pressure = node(
            "b",
            json!([{"type": "Ready", "status": "True"},
                   {"type": "MemoryPressure", "status": "True", "message": "low memory"}]),
        );
        let fine = node("c", json!([{"type": "Ready", "status": "True"}]));
        assert_eq!(node_pressure(&pressure), Some("MemoryPressure"));
        assert_eq!(node_pressure(&fine), None);
        let items = collect([], [&pressure, &fine, &down], now());
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].name, "a");
        assert_eq!(
            items[0].message,
            "Unknown · Kubelet stopped posting node status."
        );
        assert_eq!(items[1].message, "MemoryPressure · low memory");
        assert_eq!(summary(&items), "1 node not ready · 1 node under pressure");
    }
}
