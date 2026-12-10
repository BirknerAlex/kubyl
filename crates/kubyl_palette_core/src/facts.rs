//! The one-word status the palette preview shows for a loaded object.

use kubyl_resources_core::format::{int_at, str_at};
use kubyl_resources_core::status::{job_status, node_status, pod_status};
use serde_json::Value;

/// `Running`, `Ready`, `2/3 ready`, `Bound`… for an object of `kind` in API `group`; `None`
/// when the object says nothing useful.
///
/// Workloads read `spec.replicas` and `status.readyReplicas` (absent = 0); DaemonSets read
/// `status.numberReady` / `status.desiredNumberScheduled`.
pub fn object_status(group: &str, kind: &str, object: &Value) -> Option<String> {
    // Metadata only (`PartialObjectMetadata`): nothing to read a state from.
    if object.get("spec").is_none() && object.get("status").is_none() {
        return None;
    }
    let status = match (group, kind) {
        ("", "Pod") => pod_status(object).reason,
        ("", "Node") => node_status(object),
        ("batch", "Job") => job_status(object).to_string(),
        ("apps", "Deployment" | "StatefulSet" | "ReplicaSet") => {
            // `spec.replicas` defaults to 1 when the server hasn't filled it in.
            let desired = object
                .pointer("/spec/replicas")
                .and_then(Value::as_i64)
                .unwrap_or(1);
            format!(
                "{}/{desired} ready",
                int_at(object, "/status/readyReplicas")
            )
        }
        ("apps", "DaemonSet") => format!(
            "{}/{} ready",
            int_at(object, "/status/numberReady"),
            int_at(object, "/status/desiredNumberScheduled")
        ),
        _ => str_at(object, "/status/phase").to_string(),
    };
    (!status.is_empty()).then_some(status)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn deployment_reads_spec_replicas_and_ready_replicas() {
        let deployment = json!({
            "spec": {"replicas": 3},
            "status": {"readyReplicas": 2, "replicas": 3}
        });
        assert_eq!(
            object_status("apps", "Deployment", &deployment).as_deref(),
            Some("2/3 ready")
        );
    }

    #[test]
    fn absent_ready_replicas_count_as_zero() {
        let deployment = json!({"spec": {"replicas": 2}, "status": {"replicas": 2}});
        assert_eq!(
            object_status("apps", "Deployment", &deployment).as_deref(),
            Some("0/2 ready")
        );
        let stateful = json!({"spec": {"replicas": 1}, "status": {}});
        assert_eq!(
            object_status("apps", "StatefulSet", &stateful).as_deref(),
            Some("0/1 ready")
        );
    }

    #[test]
    fn daemon_set_reads_number_ready() {
        let daemon = json!({"status": {"numberReady": 4, "desiredNumberScheduled": 5}});
        assert_eq!(
            object_status("apps", "DaemonSet", &daemon).as_deref(),
            Some("4/5 ready")
        );
    }

    #[test]
    fn other_kinds_read_the_phase() {
        let pvc = json!({"status": {"phase": "Bound"}});
        assert_eq!(
            object_status("", "PersistentVolumeClaim", &pvc).as_deref(),
            Some("Bound")
        );
        assert_eq!(object_status("", "ConfigMap", &json!({})), None);
    }

    #[test]
    fn metadata_only_objects_have_no_status() {
        let partial =
            json!({"metadata": {"name": "web", "creationTimestamp": "2026-01-01T00:00:00Z"}});
        assert_eq!(object_status("apps", "Deployment", &partial), None);
        assert_eq!(object_status("apps", "DaemonSet", &partial), None);
    }
}
