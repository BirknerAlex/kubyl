//! CPU and memory usage of pods and nodes, as metrics providers report it.

use kubyl_base::SharedString;
use serde_json::Value;

use crate::format::{array_at, parse_quantity, str_at};

/// Current usage of a pod or node.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Usage {
    /// CPU in cores (0.184 = 184m).
    pub cpu: f64,
    /// Memory in bytes.
    pub memory: f64,
}

/// A series of samples for sparklines (oldest first, evenly spaced).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UsageHistory {
    /// CPU in cores.
    pub cpu: Vec<f64>,
    /// Memory in bytes.
    pub memory: Vec<f64>,
    /// Time covered by the samples, e.g. `last 1h`.
    pub window: SharedString,
    /// e.g. `Prometheus` or `metrics-server`.
    pub source: SharedString,
}

/// What a provider knows about a cluster's metrics source, for "why is there no usage" hints.
#[derive(Clone, Debug, PartialEq)]
pub enum SourceStatus {
    /// Still looking (or the cluster isn't connected).
    Detecting,
    /// Usage is available; the label names the source (`Prometheus`, `metrics-server`).
    Ready(SharedString),
    /// No source; the text says why and what to install.
    Unavailable(SharedString),
}

/// Sum of a resource's requests or limits over a pod's containers (`resource` = `cpu`/`memory`).
/// A pod is unlimited (`None`) when any container lacks a limit, since the partial sum would
/// understate what the pod may use.
pub fn pod_resource(pod: &Value, kind: &str, resource: &str) -> Option<f64> {
    let containers = array_at(pod, "/spec/containers");
    let values: Vec<f64> = containers
        .iter()
        .filter_map(|c| parse_quantity(str_at(c, &format!("/resources/{kind}/{resource}"))))
        .collect();
    let complete = kind != "limits" || values.len() == containers.len();
    (!values.is_empty() && complete).then(|| values.iter().sum())
}

/// The limit that actually caps a pod's `resource` (`cpu`/`memory`), in cores or bytes: the sum
/// over the containers that run for the pod's whole life (app containers and native sidecars,
/// i.e. init containers with `restartPolicy: Always`), each with the limit the kubelet applied
/// (`status.containerStatuses[].resources`, which differs from the spec during an in-place
/// resize; a status that reports no limit means "unlimited right now", not "unreported") or
/// else its spec. A pod-level limit (`spec.resources.limits`) caps the sum, and
/// covers containers without one. `None` when the pod is unlimited.
pub fn pod_limit(pod: &Value, resource: &str) -> Option<f64> {
    let pointer = format!("/resources/limits/{resource}");
    let limit = |c: &Value| parse_quantity(str_at(c, &pointer)).filter(|v| *v > 0.0);
    // `None` for a container the kubelet reports without a limit (a limit just added to the spec
    // is not applied until the resize completes); absent entirely when it reports no resources.
    let applied: std::collections::HashMap<&str, Option<f64>> =
        ["/status/containerStatuses", "/status/initContainerStatuses"]
            .iter()
            .flat_map(|p| array_at(pod, p))
            .filter(|s| s.pointer("/resources").is_some_and(Value::is_object))
            .map(|s| (str_at(s, "/name"), limit(s)))
            .collect();
    let running = array_at(pod, "/spec/containers").iter().chain(
        array_at(pod, "/spec/initContainers")
            .iter()
            .filter(|c| str_at(c, "/restartPolicy") == "Always"),
    );
    let mut sum = 0.0;
    let mut count = 0;
    let mut complete = true;
    for container in running {
        count += 1;
        match applied
            .get(str_at(container, "/name"))
            .copied()
            .unwrap_or_else(|| limit(container))
        {
            Some(value) => sum += value,
            None => complete = false,
        }
    }
    let containers = (complete && count > 0).then_some(sum);
    let pod_level = parse_quantity(str_at(pod, &format!("/spec{pointer}"))).filter(|v| *v > 0.0);
    match (pod_level, containers) {
        (Some(pod), Some(sum)) => Some(pod.min(sum)),
        (pod, sum) => pod.or(sum),
    }
}

#[cfg(test)]
mod limit_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sums_running_containers_and_native_sidecars() {
        let pod = json!({"spec": {
            "containers": [{"name": "app", "resources": {"limits": {"memory": "512Mi", "cpu": "1"}}}],
            "initContainers": [
                {"name": "migrate"},
                {"name": "proxy", "restartPolicy": "Always", "resources": {"limits": {"memory": "128Mi"}}}
            ]
        }});
        assert_eq!(pod_limit(&pod, "memory"), Some(640.0 * 1024.0 * 1024.0));
        // The sidecar has no CPU limit: the pod isn't capped.
        assert_eq!(pod_limit(&pod, "cpu"), None);
        // A run-once init container without limits doesn't make the pod unlimited.
        let no_sidecar = json!({"spec": {
            "containers": [{"name": "app", "resources": {"limits": {"cpu": "500m"}}}],
            "initContainers": [{"name": "migrate"}]
        }});
        assert_eq!(pod_limit(&no_sidecar, "cpu"), Some(0.5));
        assert_eq!(pod_limit(&json!({}), "cpu"), None);
    }

    #[test]
    fn prefers_the_applied_limit_and_the_pod_level_cap() {
        // In-place resize: the spec asks for 1 core, the kubelet still runs with 500m.
        let resizing = json!({
            "spec": {"containers": [{"name": "app", "resources": {"limits": {"cpu": "1"}}}]},
            "status": {"containerStatuses": [{"name": "app", "resources": {"limits": {"cpu": "500m"}}}]}
        });
        assert_eq!(pod_limit(&resizing, "cpu"), Some(0.5));
        // A limit added by a resize isn't applied yet: the kubelet still reports requests only.
        let adding = json!({
            "spec": {"containers": [{"name": "app", "resources": {"limits": {"cpu": "1"}}}]},
            "status": {"containerStatuses": [{"name": "app", "resources": {"requests": {"cpu": "100m"}}}]}
        });
        assert_eq!(pod_limit(&adding, "cpu"), None);
        // No status resources (older clusters): the spec.
        let unreported = json!({
            "spec": {"containers": [{"name": "app", "resources": {"limits": {"cpu": "1"}}}]},
            "status": {"containerStatuses": [{"name": "app"}]}
        });
        assert_eq!(pod_limit(&unreported, "cpu"), Some(1.0));
        // Pod-level resources cap the sum and cover unlimited containers.
        let pod_level = json!({"spec": {
            "resources": {"limits": {"memory": "1Gi"}},
            "containers": [
                {"name": "a", "resources": {"limits": {"memory": "768Mi"}}},
                {"name": "b", "resources": {"limits": {"memory": "768Mi"}}}
            ]
        }});
        assert_eq!(
            pod_limit(&pod_level, "memory"),
            Some(1024.0 * 1024.0 * 1024.0)
        );
        let partly = json!({"spec": {
            "resources": {"limits": {"cpu": "2"}},
            "containers": [{"name": "a"}, {"name": "b", "resources": {"limits": {"cpu": "1"}}}]
        }});
        assert_eq!(pod_limit(&partly, "cpu"), Some(2.0));
        // A zero limit is no limit.
        let zero =
            json!({"spec": {"containers": [{"name": "a", "resources": {"limits": {"cpu": "0"}}}]}});
        assert_eq!(pod_limit(&zero, "cpu"), None);
    }
}
