//! Why a pod's containers have no logs yet: not scheduled, or waiting to start.

use serde_json::Value;

/// Why the containers of `pod` (only `container` when given) never started: the scheduler's
/// reason and message for a pod that isn't scheduled, else the waiting reason and message of
/// containers that wait and never ran. `None` once one of them runs or ever ran.
pub fn not_started(pod: &Value, container: Option<&str>) -> Option<(String, String)> {
    let text = |v: &Value, p: &str| {
        v.pointer(p)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    if text(pod, "/status/phase") == "Pending"
        && let Some(condition) = pod
            .pointer("/status/conditions")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|c| text(c, "/type") == "PodScheduled" && text(c, "/status") == "False")
    {
        let reason = match text(condition, "/reason") {
            r if r.is_empty() => "Unschedulable".to_string(),
            r => r,
        };
        return Some((reason, text(condition, "/message")));
    }
    let statuses: Vec<&Value> = pod
        .pointer("/status/containerStatuses")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|s| container.is_none_or(|c| text(s, "/name") == c))
        .collect();
    if statuses.is_empty() {
        return (text(pod, "/status/phase") == "Pending")
            .then(|| ("Pending".into(), String::new()));
    }
    let never_ran = |s: &&Value| {
        s.pointer("/state/waiting").is_some()
            && s.pointer("/restartCount")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                == 0
            && s.pointer("/lastState/terminated").is_none()
    };
    if !statuses.iter().all(never_ran) {
        return None;
    }
    let first = statuses[0];
    Some((
        text(first, "/state/waiting/reason"),
        text(first, "/state/waiting/message"),
    ))
}

/// Whether a container of `pod` (only `container` when given) waits in `CrashLoopBackOff`: its
/// stream drops and comes back with each restart, so "reconnecting" says nothing useful.
pub fn backing_off(pod: &Value, container: Option<&str>) -> bool {
    pod.pointer("/status/containerStatuses")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|s| container.is_none_or(|c| s.pointer("/name").and_then(Value::as_str) == Some(c)))
        .any(|s| {
            s.pointer("/state/waiting/reason").and_then(Value::as_str) == Some("CrashLoopBackOff")
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn back_off_is_the_waiting_reason() {
        let pod = json!({"status": {"phase": "Running", "containerStatuses": [
            {"name": "app", "restartCount": 4, "state": {"waiting": {"reason": "CrashLoopBackOff"}}},
            {"name": "sidecar", "restartCount": 0, "state": {"running": {}}}
        ]}});
        assert!(backing_off(&pod, None));
        assert!(backing_off(&pod, Some("app")));
        assert!(!backing_off(&pod, Some("sidecar")));
    }

    #[test]
    fn unscheduled_pods_give_the_scheduler_message() {
        let pod = json!({"status": {"phase": "Pending", "conditions": [{
            "type": "PodScheduled", "status": "False", "reason": "Unschedulable",
            "message": "0/2 nodes are available"
        }]}});
        assert_eq!(
            not_started(&pod, None),
            Some(("Unschedulable".into(), "0/2 nodes are available".into()))
        );
    }

    #[test]
    fn waiting_containers_that_never_ran() {
        let pod = json!({"status": {"phase": "Pending", "containerStatuses": [
            {"name": "app", "restartCount": 0, "state": {"waiting": {"reason": "ContainerCreating"}}}
        ]}});
        assert_eq!(
            not_started(&pod, Some("app")),
            Some(("ContainerCreating".into(), String::new()))
        );
        // A crashing container ran before: its logs exist.
        let crashing = json!({"status": {"phase": "Running", "containerStatuses": [
            {"name": "app", "restartCount": 3, "state": {"waiting": {"reason": "CrashLoopBackOff"}},
             "lastState": {"terminated": {"exitCode": 1}}}
        ]}});
        assert_eq!(not_started(&crashing, None), None);
        let running = json!({"status": {"phase": "Running", "containerStatuses": [
            {"name": "app", "restartCount": 0, "state": {"running": {}}}
        ]}});
        assert_eq!(not_started(&running, None), None);
    }
}
