//! The fixing tools: the small, usual changes as tools of their own, so the card says what they
//! do. Rolling back, cordoning, removing a Pod and running or pausing a CronJob.
//!
//! They are change tools like the ones in [`crate::changes`]: checked against the live object,
//! shown to the user as a proposal, and only carried out once they approve. Everything else
//! (the writes switch, read-only clusters, the re-check after approval) is the handler's.

use kube::api::{Api, DynamicObject, PostParams};
use kubyl_resources_core::{format, store};
use serde_json::{Value, json};

use crate::approval::ChangeDoc;
use crate::changes::{Action, Checked, Job, label, masked_yaml, proposal, refuse_secret, target};
use crate::inspect::{fetch, list_all};
use crate::tools::{
    ToolContext, api_for, client, int_arg, kube_error, required, resolve, str_arg, typed_json,
};

/// How long an eviction may be refused before it is given up on.
const EVICTION_WAIT: std::time::Duration = std::time::Duration::from_secs(20);

pub const NAMES: &[&str] = &[
    "rollback_resource",
    "cordon_node",
    "uncordon_node",
    "drain_node",
    "delete_pod",
    "evict_pod",
    "trigger_cronjob",
    "suspend_cronjob",
    "resume_cronjob",
];

/// The tools for `tools/list`.
pub fn definitions() -> Vec<Value> {
    let tool = |name: &str,
                description: &str,
                properties: Value,
                required: &[&str],
                destructive: bool| {
        json!({
            "name": name,
            "description": description,
            "inputSchema": {
                "type": "object",
                "properties": properties,
                "required": required,
                "additionalProperties": false,
            },
            "annotations": { "readOnlyHint": false, "destructiveHint": destructive, "openWorldHint": false },
        })
    };
    let namespace = json!({"type": "string", "description": "Default: the namespace Kubyl shows."});
    let name = json!({"type": "string", "description": "Object name."});
    let node = json!({"name": {"type": "string", "description": "Node name."}});
    vec![
        tool(
            "rollback_resource",
            "Roll a Deployment, StatefulSet or DaemonSet back to an earlier revision (default: the previous one), like `kubectl rollout undo`. The user approves the template diff.",
            json!({
                "kind": {"type": "string", "description": "`deployment`, `statefulset` or `daemonset`."},
                "name": name, "namespace": namespace,
                "revision": {"type": "integer", "minimum": 1, "description": "Default: the previous revision."},
            }),
            &["kind", "name"],
            false,
        ),
        tool(
            "cordon_node",
            "Mark a node unschedulable, so no new Pods land on it; running Pods stay. The user must approve.",
            node.clone(),
            &["name"],
            false,
        ),
        tool(
            "uncordon_node",
            "Make a cordoned node schedulable again. The user must approve.",
            node,
            &["name"],
            false,
        ),
        tool(
            "drain_node",
            "Cordon a node and evict its Pods through the eviction API (budgets respected), like `kubectl drain`. DaemonSet and static Pods stay. Refuses Pods without a controller or with emptyDir data unless `force` / `delete_emptydir_data`. The user approves.",
            json!({
                "name": {"type": "string", "description": "Node name."},
                "force": {"type": "boolean", "description": "Also evict Pods without a controller (they are gone for good)."},
                "delete_emptydir_data": {"type": "boolean", "description": "Also evict Pods with emptyDir volumes (their data is lost)."},
            }),
            &["name"],
            true,
        ),
        tool(
            "delete_pod",
            "Delete a Pod that a controller recreates (refuses bare and static Pods). The user approves.",
            json!({"name": name, "namespace": namespace}),
            &["name"],
            true,
        ),
        tool(
            "evict_pod",
            "Like delete_pod, through the eviction API, which respects PodDisruptionBudgets.",
            json!({"name": name, "namespace": namespace}),
            &["name"],
            true,
        ),
        tool(
            "trigger_cronjob",
            "Run a CronJob now by creating a Job from its template, like `kubectl create job --from=cronjob/…`. The user must approve.",
            json!({"name": name, "namespace": namespace}),
            &["name"],
            false,
        ),
        tool(
            "suspend_cronjob",
            "Pause a CronJob (`spec.suspend: true`): no new Jobs start; running ones continue. The user must approve.",
            json!({"name": name, "namespace": namespace}),
            &["name"],
            false,
        ),
        tool(
            "resume_cronjob",
            "Resume a paused CronJob. The user must approve.",
            json!({"name": name, "namespace": namespace}),
            &["name"],
            false,
        ),
    ]
}

pub(crate) async fn check(
    context: &ToolContext,
    name: &str,
    args: &Value,
) -> Option<Result<Checked, String>> {
    Some(match name {
        "rollback_resource" => check_rollback(context, args).await,
        "cordon_node" => check_cordon(context, args, true).await,
        "uncordon_node" => check_cordon(context, args, false).await,
        "delete_pod" => check_pod_removal(context, args, false).await,
        "evict_pod" => check_pod_removal(context, args, true).await,
        "trigger_cronjob" => check_trigger(context, args).await,
        "suspend_cronjob" => check_suspend(context, args, true).await,
        "resume_cronjob" => check_suspend(context, args, false).await,
        "drain_node" => check_drain(context, args).await,
        _ => return None,
    })
}

fn s<'a>(object: &'a Value, pointer: &str) -> &'a str {
    format::str_at(object, pointer)
}

fn owned_by(object: &Value, uid: &str) -> bool {
    format::array_at(object, "/metadata/ownerReferences")
        .iter()
        .any(|o| s(o, "/uid") == uid)
}

// ----- rollback_resource -----

/// `(revision, Pod template)` of a workload's history, newest first.
async fn revisions(
    context: &ToolContext,
    kind: &str,
    namespace: &str,
    uid: &str,
) -> Result<Vec<(i64, Value)>, String> {
    let mut found = Vec::new();
    if kind == "Deployment" {
        for set in list_all(context, "replicasets", Some(namespace), Default::default()).await? {
            if !owned_by(&set, uid) {
                continue;
            }
            let revision = s(
                &set,
                "/metadata/annotations/deployment.kubernetes.io~1revision",
            )
            .parse::<i64>()
            .unwrap_or(0);
            let mut template = set["spec"]["template"].clone();
            // The ReplicaSet's own label; a Deployment's template doesn't carry it.
            if let Some(labels) = template
                .pointer_mut("/metadata/labels")
                .and_then(Value::as_object_mut)
            {
                labels.remove("pod-template-hash");
            }
            found.push((revision, template));
        }
    } else {
        for revision in list_all(
            context,
            "controllerrevisions.apps",
            Some(namespace),
            Default::default(),
        )
        .await?
        {
            if owned_by(&revision, uid) {
                found.push((revision["revision"].as_i64().unwrap_or(0), {
                    // A strategic-merge directive Kubernetes stores in the template.
                    let mut template = revision["data"]["spec"]["template"].clone();
                    if let Some(map) = template.as_object_mut() {
                        map.remove("$patch");
                    }
                    template
                }));
            }
        }
    }
    found.retain(|(revision, template)| *revision > 0 && template.is_object());
    found.sort_by_key(|(revision, _)| std::cmp::Reverse(*revision));
    Ok(found)
}

async fn check_rollback(context: &ToolContext, args: &Value) -> Result<Checked, String> {
    let (info, namespace, name) = target(context, args)?;
    let kind = info.gvk.kind.as_str();
    if !(info.gvk.group == "apps" && matches!(kind, "Deployment" | "StatefulSet" | "DaemonSet")) {
        return Err(
            "Only Deployments, StatefulSets and DaemonSets have revisions to roll back to.".into(),
        );
    }
    let namespace = namespace.ok_or("`namespace` is required.")?;
    let api = api_for(client(context)?, info, Some(namespace));
    let live = api.get(name).await.map_err(kube_error)?;
    let live_json = typed_json(&live, info).ok_or("The object couldn't be read.")?;
    let uid = s(&live_json, "/metadata/uid").to_string();
    let history = revisions(context, kind, namespace, &uid).await?;
    let what = label(info, Some(namespace), name);
    let current = if kind == "Deployment" {
        s(
            &live_json,
            "/metadata/annotations/deployment.kubernetes.io~1revision",
        )
        .parse::<i64>()
        .ok()
        .or_else(|| history.first().map(|(r, _)| *r))
    } else {
        history.first().map(|(r, _)| *r)
    }
    .ok_or_else(|| format!("{what} has no revision history to roll back to."))?;
    let wanted = match int_arg(args, "revision") {
        Some(revision) if revision > 0 => revision,
        Some(revision) => {
            return Err(format!(
                "`revision` must be a positive revision number, not {revision}."
            ));
        }
        None if args.get("revision").is_some_and(|v| !v.is_null()) => {
            return Err("`revision` must be a positive whole number.".into());
        }
        None => history
            .iter()
            .map(|(r, _)| *r)
            .find(|r| *r < current)
            .ok_or_else(|| format!("{what} has no revision before {current}."))?,
    };
    if wanted == current {
        return Ok(Checked::Nothing(format!(
            "Nothing would change: {what} is already at revision {current}."
        )));
    }
    let Some((_, template)) = history.iter().find(|(r, _)| *r == wanted) else {
        let known: Vec<String> = history.iter().map(|(r, _)| r.to_string()).collect();
        return Err(format!(
            "{what} has no revision {wanted} (it has: {}).",
            known.join(", ")
        ));
    };
    let old = json!({"spec": {"template": live_json["spec"]["template"]}});
    let new = json!({"spec": {"template": template}});
    let mut proposal = proposal(
        context,
        format!("Roll back {what} from revision {current} to {wanted}"),
    )?;
    proposal.docs.push(ChangeDoc {
        label: what,
        old: Some(masked_yaml(old)),
        new: masked_yaml(new),
    });
    proposal.warnings.push(
        "Its pods are replaced one by one with the old template; the workload may be briefly degraded."
            .into(),
    );
    Ok(Checked::Change(Box::new((
        proposal,
        Action::Patch {
            resource: store::api_resource(info),
            namespace: Some(namespace.to_string()),
            name: name.to_string(),
            patch_type: "json".into(),
            patch: json!([{"op": "replace", "path": "/spec/template", "value": template}]),
            resource_version: live.metadata.resource_version.clone(),
        },
    ))))
}

// ----- cordon_node, uncordon_node -----

async fn check_cordon(
    context: &ToolContext,
    args: &Value,
    cordon: bool,
) -> Result<Checked, String> {
    let name = required(args, "name")?;
    let info = resolve(context, "nodes")?;
    let api = api_for(client(context)?, info, None);
    let live = api.get(name).await.map_err(kube_error)?;
    let current = live
        .data
        .pointer("/spec/unschedulable")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if current == cordon {
        return Ok(Checked::Nothing(format!(
            "Nothing would change: node {name} is already {}.",
            if cordon { "cordoned" } else { "schedulable" }
        )));
    }
    let mut proposal = proposal(
        context,
        format!("{} node {name}", if cordon { "Cordon" } else { "Uncordon" }),
    )?;
    if cordon {
        proposal
            .warnings
            .push("Running Pods stay; no new Pods are scheduled on the node.".into());
    }
    proposal.docs.push(ChangeDoc {
        label: format!("node {name}"),
        old: Some(format!("spec:\n  unschedulable: {current}\n")),
        new: format!("spec:\n  unschedulable: {cordon}\n"),
    });
    Ok(Checked::Change(Box::new((
        proposal,
        Action::Patch {
            resource: store::api_resource(info),
            namespace: None,
            name: name.to_string(),
            patch_type: "merge".into(),
            patch: json!({"spec": {"unschedulable": cordon}}),
            resource_version: live.metadata.resource_version.clone(),
        },
    ))))
}

// ----- delete_pod, evict_pod -----

async fn check_pod_removal(
    context: &ToolContext,
    args: &Value,
    evict: bool,
) -> Result<Checked, String> {
    let name = required(args, "name")?;
    let namespace = str_arg(args, "namespace")
        .or(context.namespace.as_deref())
        .ok_or("`namespace` is required.")?;
    let info = resolve(context, "pods")?;
    refuse_secret(info, "remove")?;
    let pod = fetch(context, "pods", Some(namespace), name)
        .await?
        .ok_or_else(|| format!("Pod {namespace}/{name} doesn't exist."))?;
    let owners = format::array_at(&pod, "/metadata/ownerReferences");
    let controller = owners
        .iter()
        .find(|o| o["controller"].as_bool().unwrap_or(false));
    if pod["metadata"]["annotations"]["kubernetes.io/config.mirror"].is_string() {
        return Err(format!(
            "Pod {namespace}/{name} is a static Pod mirrored from a node's manifest; deleting it does nothing (the kubelet recreates it from the file)."
        ));
    }
    let Some(controller) = controller else {
        return Err(format!(
            "Pod {namespace}/{name} has no controller, so nothing would recreate it and it would be gone for good. Use delete_resource if that is what the user wants."
        ));
    };
    let what = format!("pod {namespace}/{name}");
    let verb = if evict { "Evict" } else { "Delete" };
    let mut proposal = proposal(context, format!("{verb} {what}"))?;
    let owner_kind = s(controller, "/kind");
    proposal.warnings.push(format!(
        "{owner_kind} {} will create a replacement.",
        s(controller, "/name")
    ));
    match owner_kind {
        "StatefulSet" => proposal.warnings.push(
            "A StatefulSet recreates the Pod with the same name; it is down until the new one is ready.".into(),
        ),
        "Job" => proposal
            .warnings
            .push("A Job may count this as a failed attempt.".into()),
        _ => {}
    }
    let st = kubyl_resources_core::status::pod_status(&pod);
    proposal.docs.push(ChangeDoc {
        label: what,
        old: Some(format!(
            "status: {}\nready: {}\nnode: {}\nrestarts: {}\n",
            st.reason,
            st.ready_label(),
            s(&pod, "/spec/nodeName"),
            st.restarts
        )),
        new: String::new(),
    });
    let reviewed = Reviewed {
        uid: pod["metadata"]["uid"].as_str().map(String::from),
        controller: controller["uid"].as_str().map(String::from),
    };
    let (namespace, name) = (namespace.to_string(), name.to_string());
    let action = Action::Run(Job::new(move |client| async move {
        if evict {
            evict_pod_now(client, &namespace, &name, &reviewed).await
        } else {
            delete_pod_now(client, &namespace, &name, &reviewed).await
        }
    }));
    Ok(Checked::Change(Box::new((proposal, action))))
}

// ----- trigger_cronjob, suspend_cronjob, resume_cronjob -----

async fn cronjob(context: &ToolContext, args: &Value) -> Result<(Value, String, String), String> {
    let name = required(args, "name")?.to_string();
    let namespace = str_arg(args, "namespace")
        .or(context.namespace.as_deref())
        .ok_or("`namespace` is required.")?
        .to_string();
    let cron = fetch(context, "cronjobs", Some(&namespace), &name)
        .await?
        .ok_or_else(|| format!("CronJob {namespace}/{name} doesn't exist."))?;
    Ok((cron, namespace, name))
}

async fn check_trigger(context: &ToolContext, args: &Value) -> Result<Checked, String> {
    let (cron, namespace, name) = cronjob(context, args).await?;
    let jobs = resolve(context, "jobs")?;
    let suffix = crate::changes::name_suffix(6);
    // A Job name is a DNS label: cut the CronJob's name short, and not on a dash or dot.
    let short: String = name.chars().take(40).collect();
    let short = short.trim_end_matches(['-', '.']);
    let job_name = format!("{short}-manual-{suffix}");
    let template = &cron["spec"]["jobTemplate"];
    let mut annotations = template["metadata"]["annotations"].clone();
    if !annotations.is_object() {
        annotations = json!({});
    }
    annotations["cronjob.kubernetes.io/instantiate"] = json!("manual");
    let mut metadata = json!({
        "name": job_name,
        "namespace": namespace,
        "annotations": annotations,
        "ownerReferences": [{
            "apiVersion": "batch/v1", "kind": "CronJob", "name": name,
            "uid": s(&cron, "/metadata/uid"), "controller": true, "blockOwnerDeletion": true,
        }],
    });
    if template["metadata"]["labels"].is_object() {
        metadata["labels"] = template["metadata"]["labels"].clone();
    }
    let job = json!({"apiVersion": "batch/v1", "kind": "Job", "metadata": metadata, "spec": template["spec"]});
    let mut proposal = proposal(
        context,
        format!("Run cronjob {namespace}/{name} now as job {job_name}"),
    )?;
    if cron["spec"]["suspend"].as_bool().unwrap_or(false) {
        proposal
            .warnings
            .push("The CronJob is suspended; this still runs one Job.".into());
    }
    if s(&cron, "/spec/concurrencyPolicy") == "Forbid" {
        proposal.warnings.push(
            "Its concurrency policy is Forbid, but a manual Job isn't held back by it: it may run next to a scheduled one.".into(),
        );
    }
    proposal.docs.push(ChangeDoc {
        label: format!("job {namespace}/{job_name}"),
        old: None,
        new: masked_yaml(job.clone()),
    });
    let resource = store::api_resource(jobs);
    Ok(Checked::Change(Box::new((
        proposal,
        Action::Run(Job::new(move |client| async move {
            let api: Api<DynamicObject> = Api::namespaced_with(client, &namespace, &resource);
            let object: DynamicObject = serde_json::from_value(job).map_err(|e| e.to_string())?;
            let params = PostParams {
                field_manager: Some(kubyl_resources_core::ops::FIELD_MANAGER.into()),
                ..Default::default()
            };
            api.create(&params, &object)
                .await
                .map_err(|e| format!("Creating the Job failed: {}", kube_error(e)))?;
            Ok(format!("Created job {job_name} from cronjob {name}."))
        })),
    ))))
}

async fn check_suspend(
    context: &ToolContext,
    args: &Value,
    suspend: bool,
) -> Result<Checked, String> {
    let (cron, namespace, name) = cronjob(context, args).await?;
    let info = resolve(context, "cronjobs")?;
    let current = cron["spec"]["suspend"].as_bool().unwrap_or(false);
    if current == suspend {
        return Ok(Checked::Nothing(format!(
            "Nothing would change: cronjob {namespace}/{name} is already {}.",
            if suspend {
                "suspended"
            } else {
                "running on its schedule"
            }
        )));
    }
    let mut proposal = proposal(
        context,
        format!(
            "{} cronjob {namespace}/{name}",
            if suspend { "Suspend" } else { "Resume" }
        ),
    )?;
    if suspend {
        proposal
            .warnings
            .push("No new Jobs start while it is suspended; running ones continue.".into());
    }
    proposal.docs.push(ChangeDoc {
        label: format!("cronjob {namespace}/{name}"),
        old: Some(format!("spec:\n  suspend: {current}\n")),
        new: format!("spec:\n  suspend: {suspend}\n"),
    });
    Ok(Checked::Change(Box::new((
        proposal,
        Action::Patch {
            resource: store::api_resource(info),
            namespace: Some(namespace),
            name,
            patch_type: "merge".into(),
            patch: json!({"spec": {"suspend": suspend}}),
            resource_version: cron["metadata"]["resourceVersion"]
                .as_str()
                .map(String::from),
        },
    ))))
}

/// What the user reviewed about a Pod: which Pod, and who controlled it.
struct Reviewed {
    uid: Option<String>,
    /// UID of the controller; `None` for a Pod without one (only drain with `force`).
    controller: Option<String>,
}

/// The Pod as it is now, if it is still the one the user reviewed and still has the same
/// owner (an orphaning delete keeps the UID but drops the owner). `Ok(None)`: already gone.
async fn still_reviewed(
    client: &kube::Client,
    namespace: &str,
    name: &str,
    reviewed: &Reviewed,
) -> Result<Option<k8s_openapi::api::core::v1::Pod>, String> {
    let api: Api<k8s_openapi::api::core::v1::Pod> = Api::namespaced(client.clone(), namespace);
    let pod = match api.get_opt(name).await {
        Ok(Some(pod)) => pod,
        Ok(None) => return Ok(None),
        Err(e) => return Err(kube_error(e)),
    };
    if reviewed.uid.is_some() && pod.metadata.uid != reviewed.uid {
        return Err(format!(
            "{name} was replaced after the user reviewed it, so nothing was removed."
        ));
    }
    let controller = pod
        .metadata
        .owner_references
        .iter()
        .flatten()
        .find(|o| o.controller.unwrap_or(false))
        .map(|o| o.uid.clone());
    if controller != reviewed.controller {
        return Err(format!(
            "{name} changed owners after the user reviewed it (a controller may have been deleted or orphaned it), so nothing was removed."
        ));
    }
    Ok(Some(pod))
}

/// Deletes the reviewed Pod, only at the resource version just checked.
async fn delete_pod_now(
    client: kube::Client,
    namespace: &str,
    name: &str,
    reviewed: &Reviewed,
) -> Result<String, String> {
    let api: Api<k8s_openapi::api::core::v1::Pod> = Api::namespaced(client.clone(), namespace);
    for _ in 0..3 {
        let Some(pod) = still_reviewed(&client, namespace, name, reviewed).await? else {
            return Ok(format!("{name} was already gone."));
        };
        let params = kube::api::DeleteParams {
            preconditions: Some(kube::api::Preconditions {
                uid: pod.metadata.uid.clone(),
                resource_version: pod.metadata.resource_version.clone(),
            }),
            ..Default::default()
        };
        match api.delete(name, &params).await {
            Ok(_) => return Ok(format!("Deleted pod {namespace}/{name}.")),
            Err(kube::Error::Api(status)) if status.code == 404 => {
                return Ok(format!("{name} was already gone."));
            }
            // Changed between the check and the delete (a status update, or its owner): look again.
            Err(kube::Error::Api(status)) if status.code == 409 => continue,
            Err(e) => return Err(kube_error(e)),
        }
    }
    Err(format!(
        "{name} kept changing while it was being deleted; nothing was removed. Ask again."
    ))
}

/// Evicts one Pod through the eviction API, if it is still the one the user reviewed.
async fn evict_pod_now(
    client: kube::Client,
    namespace: &str,
    name: &str,
    reviewed: &Reviewed,
) -> Result<String, String> {
    for _ in 0..3 {
        let Some(pod) = still_reviewed(&client, namespace, name, reviewed).await? else {
            return Ok(format!("{name} was already gone."));
        };
        let uid = pod.metadata.uid.clone().or_else(|| reviewed.uid.clone());
        let resource_version = pod.metadata.resource_version.clone();
        // Built by hand: kube's `evict` names the delete options `delete_options`, which the API
        // server doesn't read, so the preconditions would be dropped.
        let eviction = json!({
            "apiVersion": "policy/v1",
            "kind": "Eviction",
            "metadata": {"name": name, "namespace": namespace},
            "deleteOptions": {"preconditions": {"uid": uid, "resourceVersion": resource_version}},
        });
        let request = http::Request::post(format!(
            "/api/v1/namespaces/{namespace}/pods/{name}/eviction"
        ))
        .header("content-type", "application/json")
        .body(eviction.to_string().into_bytes())
        .map_err(|e| e.to_string())?;
        // The client retries a 429 with a backoff, as kubectl does while a budget blocks; don't
        // make the agent wait for ever.
        match tokio::time::timeout(EVICTION_WAIT, client.request::<Value>(request)).await {
            // The Pod changed between the check and the eviction (often just a status update).
            Ok(Err(kube::Error::Api(status))) if status.code == 409 => continue,
            Ok(result) => return eviction_outcome(name, result),
            // A client timeout doesn't say whether the API server accepted it.
            Err(_) => {
                return Err(format!(
                    "The eviction of {name} got no answer within {}s: it may or may not have been accepted (a PodDisruptionBudget may be holding it back). Check the Pod with get_resource before asking again.",
                    EVICTION_WAIT.as_secs()
                ));
            }
        }
    }
    Err(format!(
        "{name} kept changing while it was being evicted, so it was not evicted. Ask again."
    ))
}

fn blocked_message(name: &str, detail: &str) -> String {
    format!(
        "The eviction of {name} was refused: a PodDisruptionBudget doesn't allow it right now ({detail}). Nothing was changed."
    )
}

/// What an eviction request's answer means for the agent.
fn eviction_outcome(name: &str, result: Result<Value, kube::Error>) -> Result<String, String> {
    match result {
        Ok(_) => Ok(format!("Evicted {name}.")),
        Err(kube::Error::Api(status)) if status.code == 404 => {
            Ok(format!("{name} was already gone."))
        }
        Err(kube::Error::Api(status)) if status.code == 429 => {
            Err(blocked_message(name, &status.message))
        }
        Err(kube::Error::Api(status)) if status.code == 409 => Err(format!(
            "{name} was replaced after the user reviewed it, so it was not evicted."
        )),
        Err(err) => Err(kube_error(err)),
    }
}

// ----- drain_node -----

/// Whether a label selector (`matchLabels` and `matchExpressions`) selects `labels`.
fn selector_matches(selector: &Value, labels: &Value) -> bool {
    let Some(selector) = selector.as_object() else {
        return false;
    };
    let wanted = selector.get("matchLabels").and_then(Value::as_object);
    let expressions = selector.get("matchExpressions").and_then(Value::as_array);
    if wanted.is_none_or(|m| m.is_empty()) && expressions.is_none_or(|e| e.is_empty()) {
        // An empty selector selects everything in the namespace for a budget.
        return true;
    }
    if !wanted
        .into_iter()
        .flatten()
        .all(|(k, v)| labels.get(k) == Some(v))
    {
        return false;
    }
    expressions.into_iter().flatten().all(|expression| {
        let key = s(expression, "/key");
        let value = labels.get(key).and_then(Value::as_str);
        let values: Vec<&str> = format::array_at(expression, "/values")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        match s(expression, "/operator") {
            "In" => value.is_some_and(|v| values.contains(&v)),
            "NotIn" => value.is_none_or(|v| !values.contains(&v)),
            "Exists" => value.is_some(),
            "DoesNotExist" => value.is_none(),
            _ => false,
        }
    })
}

async fn check_drain(context: &ToolContext, args: &Value) -> Result<Checked, String> {
    let name = required(args, "name")?;
    let force = crate::tools::bool_arg(args, "force");
    let emptydir = crate::tools::bool_arg(args, "delete_emptydir_data");
    let info = resolve(context, "nodes")?;
    let live = api_for(client(context)?, info, None)
        .get(name)
        .await
        .map_err(kube_error)?;
    let cordoned = live
        .data
        .pointer("/spec/unschedulable")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let pods = list_all(
        context,
        "pods",
        None,
        kube::api::ListParams::default().fields(&format!("spec.nodeName={name}")),
    )
    .await?;
    // Budgets only add warnings; if they can't be read, say so instead of staying silent.
    let (budgets, budgets_unread) = match list_all(
        context,
        "poddisruptionbudgets.policy",
        None,
        Default::default(),
    )
    .await
    {
        Ok(budgets) => (budgets, None),
        Err(why) => (Vec::new(), Some(why)),
    };
    let (mut evict_list, mut kept, mut blockers, mut warnings) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for pod in &pods {
        let label = format!(
            "{}/{}",
            format::namespace(pod).unwrap_or_default(),
            format::name(pod)
        );
        let phase = s(pod, "/status/phase");
        if matches!(phase, "Succeeded" | "Failed") {
            continue;
        }
        let owners = format::array_at(pod, "/metadata/ownerReferences");
        let controller = owners
            .iter()
            .find(|o| o["controller"].as_bool().unwrap_or(false));
        if pod["metadata"]["annotations"]["kubernetes.io/config.mirror"].is_string() {
            kept.push(format!("{label} (static Pod)"));
            continue;
        }
        if controller.is_some_and(|c| s(c, "/kind") == "DaemonSet") {
            kept.push(format!("{label} (DaemonSet)"));
            continue;
        }
        if controller.is_none() && !force {
            blockers.push(format!("{label} has no controller: evicting it would delete it for good (set `force` to do it anyway)"));
            continue;
        }
        let has_emptydir = format::array_at(pod, "/spec/volumes")
            .iter()
            .any(|v| v.get("emptyDir").is_some());
        if has_emptydir && !emptydir {
            blockers.push(format!("{label} uses an emptyDir volume: its data would be lost (set `delete_emptydir_data` to do it anyway)"));
            continue;
        }
        if controller.is_none() {
            warnings.push(format!("{label} has no controller and is gone for good."));
        }
        if has_emptydir {
            warnings.push(format!("{label}: its emptyDir data is lost."));
        }
        let labels = &pod["metadata"]["labels"];
        for budget in budgets
            .iter()
            .filter(|b| format::namespace(b) == format::namespace(pod))
        {
            if selector_matches(&budget["spec"]["selector"], labels)
                && budget["status"]["disruptionsAllowed"].as_i64().unwrap_or(1) <= 0
            {
                warnings.push(format!(
                    "PodDisruptionBudget {} allows no disruption right now: evicting {label} will wait or fail.",
                    format::name(budget)
                ));
            }
        }
        let owner = controller.map_or("no controller".to_string(), |c| {
            format!("{} {}", s(c, "/kind"), s(c, "/name"))
        });
        evict_list.push((
            format::namespace(pod).unwrap_or_default().to_string(),
            format::name(pod).to_string(),
            Reviewed {
                uid: pod["metadata"]["uid"].as_str().map(String::from),
                controller: controller.and_then(|c| c["uid"].as_str().map(String::from)),
            },
            format!("{label} ({owner})"),
        ));
    }
    if let Some(why) = &budgets_unread {
        warnings.push(format!(
            "PodDisruptionBudgets couldn't be read ({why}), so evictions may wait or fail on them."
        ));
    }
    if !blockers.is_empty() {
        return Err(format!(
            "Node {name} can't be drained as asked:\n- {}",
            blockers.join("\n- ")
        ));
    }
    if evict_list.is_empty() && cordoned {
        return Ok(Checked::Nothing(format!(
            "Nothing would change: node {name} is cordoned and has no Pods to evict ({} stay).",
            kept.len()
        )));
    }
    let mut proposal = proposal(
        context,
        format!(
            "Drain node {name}: {}evict {} Pod(s)",
            if cordoned { "" } else { "cordon, " },
            evict_list.len()
        ),
    )?;
    proposal.warnings.push("The evicted Pods are recreated on other nodes by their controllers; their workloads may be briefly degraded.".into());
    proposal.warnings.extend(warnings);
    let mut listing = String::new();
    for (_, _, _, line) in &evict_list {
        listing.push_str(&format!("- {line}\n"));
    }
    for line in &kept {
        listing.push_str(&format!("  stays: {line}\n"));
    }
    proposal.docs.push(ChangeDoc {
        label: format!("node {name}"),
        old: Some(format!("spec:\n  unschedulable: {cordoned}\n")),
        new: "spec:\n  unschedulable: true\n".into(),
    });
    proposal.docs.push(ChangeDoc {
        label: format!("Pods evicted ({})", evict_list.len()),
        old: Some(String::new()),
        new: listing,
    });
    let (resource, node) = (store::api_resource(info), name.to_string());
    let node_uid = live.metadata.uid.clone();
    Ok(Checked::Change(Box::new((
        proposal,
        Action::Run(Job::new(move |client| async move {
            // The Node the user reviewed, in the state they reviewed.
            let api: Api<DynamicObject> = Api::all_with(client.clone(), &resource);
            let mut cordon_done = false;
            for _ in 0..3 {
                let live = api
                    .get(&node)
                    .await
                    .map_err(|e| format!("Couldn't read node {node}: {}", kube_error(e)))?;
                if node_uid.is_some() && live.metadata.uid != node_uid {
                    return Err(format!(
                        "Node {node} was replaced after the user reviewed it; nothing was changed. Ask again."
                    ));
                }
                let now = live
                    .data
                    .pointer("/spec/unschedulable")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if now != cordoned {
                    return Err(format!(
                        "Node {node} was {} after the user reviewed it; nothing was changed. Ask again.",
                        if now { "cordoned" } else { "uncordoned" }
                    ));
                }
                if cordoned {
                    cordon_done = true;
                    break;
                }
                // Only at the version just read, so a replacement or another change can't slip in.
                let patch = json!({
                    "metadata": {"resourceVersion": live.metadata.resource_version},
                    "spec": {"unschedulable": true},
                });
                match api
                    .patch(
                        &node,
                        &kube::api::PatchParams::default(),
                        &kube::api::Patch::Merge(patch),
                    )
                    .await
                {
                    Ok(_) => {
                        cordon_done = true;
                        break;
                    }
                    Err(kube::Error::Api(status)) if status.code == 409 => continue,
                    Err(e) => return Err(format!("Cordoning {node} failed: {}", kube_error(e))),
                }
            }
            if !cordon_done {
                return Err(format!(
                    "Node {node} kept changing while it was being cordoned; nothing was evicted."
                ));
            }
            // All at once: each waits at most EVICTION_WAIT for its budget.
            let results = futures::future::join_all(evict_list.into_iter().map(
                |(namespace, pod, reviewed, _)| {
                    let client = client.clone();
                    async move {
                        let outcome = evict_pod_now(client, &namespace, &pod, &reviewed).await;
                        (format!("{namespace}/{pod}"), outcome)
                    }
                },
            ))
            .await;
            let (mut done, mut gone, mut failed, mut unconfirmed) = (0, 0, Vec::new(), Vec::new());
            for (pod, outcome) in results {
                match outcome {
                    Ok(message) if message.contains("already gone") => gone += 1,
                    Ok(_) => done += 1,
                    // No answer in time: the eviction may have been accepted.
                    Err(message) if message.contains("may or may not have been accepted") => {
                        unconfirmed.push(pod)
                    }
                    Err(message) => failed.push(format!("{pod}: {message}")),
                }
            }
            let summary = format!(
                "Node {node} is cordoned. Eviction accepted for {done} Pod(s){}; they terminate and are recreated elsewhere (node_status shows what is left).",
                if gone > 0 {
                    format!(", {gone} more were already gone")
                } else {
                    String::new()
                }
            );
            let mut summary = summary;
            if !unconfirmed.is_empty() {
                summary.push_str(&format!(
                    "\nNo answer in time (they may or may not have been evicted; check them):\n- {}",
                    unconfirmed.join("\n- ")
                ));
            }
            if failed.is_empty() && unconfirmed.is_empty() {
                Ok(summary)
            } else if failed.is_empty() {
                Err(summary)
            } else {
                Err(format!(
                    "{summary}\nNot evicted:\n- {}",
                    failed.join("\n- ")
                ))
            }
        })),
    ))))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn api(code: u16, message: &str) -> kube::Error {
        kube::Error::Api(
            kube::core::Status::failure(message, "x")
                .with_code(code)
                .boxed(),
        )
    }

    #[test]
    fn an_eviction_answer_says_what_happened() {
        assert_eq!(
            eviction_outcome("a", Ok(json!({}))),
            Ok("Evicted a.".into())
        );
        assert_eq!(
            eviction_outcome("a", Err(api(404, "gone"))),
            Ok("a was already gone.".into())
        );
        let blocked = eviction_outcome("a", Err(api(429, "would violate the budget"))).unwrap_err();
        assert!(
            blocked.contains("PodDisruptionBudget") && blocked.contains("would violate"),
            "{blocked}"
        );
        let replaced = eviction_outcome("a", Err(api(409, "uid mismatch"))).unwrap_err();
        assert!(replaced.contains("replaced"), "{replaced}");
    }
}
