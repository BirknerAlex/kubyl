//! Helm for agents: what is installed and how it changed (read tools, from the release storage
//! objects, no `helm` needed), and rolling back or upgrading a release (change tools, through
//! the user's `helm`).
//!
//! Release storage is Helm's own Secrets and ConfigMaps. They are never handed to an agent as
//! objects (`get_resource` refuses them); these tools decode them here and pass on only what the
//! user's Helm tab shows: status, chart, history, and values with credential-like keys masked.
//! Rendered manifests aren't returned; `helm_diff` says which objects change and which fields.

use std::fmt::Write as _;
use std::sync::Arc;

use futures::StreamExt as _;
use k8s_openapi::api::core::v1::{ConfigMap, Secret};
use kube::api::{Api, ListParams};
use kubyl_helm_core::cli::{self, HelmInfo};
use kubyl_helm_core::cmd::{self, Mode, RollbackSpec, UpgradeSpec, ValuesMode, WriteOptions};
use kubyl_helm_core::decode::{Driver, Release, Summary};
use kubyl_helm_core::preview::{self, Change, ObjectChange};
use kubyl_helm_core::release::{self, Revision, SELECTOR};
use kubyl_helm_core::repo::ChartRef;
use kubyl_kube_core::cli::CliTarget;
use kubyl_resources_core::{format, redact};
use serde_json::{Value, json};

use crate::approval::ChangeDoc;
use crate::changes::{Action, Checked, Job, proposal};
use crate::tools::{ToolContext, client, kube_error, required, str_arg};

/// How the user's `helm` reaches a cluster: what the writes need.
#[derive(Clone)]
pub struct HelmAccess {
    pub info: HelmInfo,
    pub target: Option<CliTarget>,
}

impl std::fmt::Debug for HelmAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HelmAccess")
            .field("helm", &self.info.path)
            .finish_non_exhaustive()
    }
}

/// Most releases `helm_list` shows summaries for.
const MAX_RELEASES: usize = 200;
/// Most revisions `helm_history` loads summaries of.
const MAX_REVISIONS: usize = 15;

pub const READ_NAMES: &[&str] = &["helm_list", "helm_history", "helm_values", "helm_diff"];
pub const CHANGE_NAMES: &[&str] = &["helm_rollback", "helm_upgrade"];

fn tool(name: &str, description: &str, properties: Value, required: &[&str], read: bool) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        },
        "annotations": if read {
            json!({ "readOnlyHint": true, "openWorldHint": false })
        } else {
            json!({ "readOnlyHint": false, "destructiveHint": false, "openWorldHint": false })
        },
    })
}

fn props() -> (Value, Value) {
    (
        json!({"type": "string", "description": "Release name."}),
        json!({"type": "string", "description": "Release namespace."}),
    )
}

/// The read tools for `tools/list`.
pub fn read_definitions() -> Vec<Value> {
    let (name, namespace) = props();
    vec![
        tool(
            "helm_list",
            "The Helm releases in the cluster, like `helm list -A`: namespace, name, revision, status, chart and app version.",
            json!({"namespace": {"type": "string", "description": "Only this namespace."}}),
            &[],
            true,
        ),
        tool(
            "helm_history",
            "The revisions of a release, newest first, like `helm history`: revision, status, chart, when and what the operation was.",
            json!({"name": name, "namespace": namespace}),
            &["name"],
            true,
        ),
        tool(
            "helm_values",
            "The values a release was installed with (`helm get values`); `all` adds the chart's defaults. Credential-like values are masked.",
            json!({"name": name, "namespace": namespace,
                "revision": {"type": "integer", "minimum": 1, "description": "Default: the latest."},
                "all": {"type": "boolean"}}),
            &["name"],
            true,
        ),
        tool(
            "helm_diff",
            "What differs between two revisions of a release (default: latest vs the one before): chart, value key paths (credentials masked) and changed objects. No manifests.",
            json!({"name": name, "namespace": namespace,
                "from_revision": {"type": "integer", "minimum": 1},
                "to_revision": {"type": "integer", "minimum": 1}}),
            &["name"],
            true,
        ),
    ]
}

/// The change tools for `tools/list`.
pub fn change_definitions() -> Vec<Value> {
    let (name, namespace) = props();
    vec![
        tool(
            "helm_rollback",
            "Roll a Helm release back to an earlier revision (default: the one before the latest), like `helm rollback`. The user approves the values and object changes. Needs `helm`.",
            json!({"name": name, "namespace": namespace,
                "revision": {"type": "integer", "minimum": 1, "description": "Default: the revision before the latest."}}),
            &["name"],
            false,
        ),
        tool(
            "helm_upgrade",
            "Upgrade a Helm release (dry run first; the user approves the changes). `values`: YAML merged on the current values (`reuse_values`, default true). Needs `helm`.",
            json!({"name": name, "namespace": namespace,
                "chart": {"type": "string", "description": "`repo/name` of an added repository, or `oci://registry/path/name`."},
                "version": {"type": "string", "description": "Chart version. Default: the latest."},
                "values": {"type": "string", "description": "YAML values to set."},
                "reuse_values": {"type": "boolean", "description": "Keep the current values and merge `values` on top (default true); false resets to the chart's defaults plus `values`."}}),
            &["name", "chart"],
            false,
        ),
    ]
}

pub(crate) async fn call(
    context: &ToolContext,
    name: &str,
    args: &Value,
) -> Option<Result<String, String>> {
    Some(match name {
        "helm_list" => helm_list(context, args).await,
        "helm_history" => helm_history(context, args).await,
        "helm_values" => helm_values(context, args).await,
        "helm_diff" => helm_diff(context, args).await,
        _ => return None,
    })
}

pub(crate) async fn check(
    context: &ToolContext,
    name: &str,
    args: &Value,
) -> Option<Result<Checked, String>> {
    Some(match name {
        "helm_rollback" => check_rollback(context, args).await,
        "helm_upgrade" => check_upgrade(context, args).await,
        _ => return None,
    })
}

// ----- storage -----

#[derive(Clone, Debug)]
struct Row {
    namespace: String,
    name: String,
    driver: Driver,
    /// Newest first.
    revisions: Vec<Revision>,
}

fn meta_json<T: serde::Serialize>(items: Vec<T>) -> Vec<Value> {
    items
        .iter()
        .filter_map(|item| serde_json::to_value(item).ok())
        .collect()
}

async fn rows(
    context: &ToolContext,
    namespace: Option<&str>,
    name: Option<&str>,
) -> Result<Vec<Row>, String> {
    rows_noted(context, namespace, name)
        .await
        .map(|(rows, _)| rows)
}

/// The releases, and a note when one kind of release storage couldn't be read.
async fn rows_noted(
    context: &ToolContext,
    namespace: Option<&str>,
    name: Option<&str>,
) -> Result<(Vec<Row>, Option<String>), String> {
    let client = client(context)?;
    let mut selector = SELECTOR.to_string();
    if let Some(name) = name {
        selector.push_str(&format!(",name={name}"));
    }
    let params = ListParams::default().labels(&selector);
    let secrets: Api<Secret> = match namespace {
        Some(ns) => Api::namespaced(client.clone(), ns),
        None => Api::all(client.clone()),
    };
    let mut objects: Vec<(Driver, Arc<Value>)> = Vec::new();
    let mut problem = None;
    match secrets.list_metadata(&params).await {
        Ok(list) => objects.extend(
            meta_json(list.items)
                .into_iter()
                .map(|o| (Driver::Secret, Arc::new(o))),
        ),
        Err(err) => problem = Some(kube_error(err)),
    }
    // Releases stored as ConfigMaps (HELM_DRIVER=configmap): rare, and fine to miss on a refusal.
    let maps: Api<ConfigMap> = match namespace {
        Some(ns) => Api::namespaced(client, ns),
        None => Api::all(client),
    };
    let mut maps_problem = None;
    match maps.list_metadata(&params).await {
        Ok(list) => objects.extend(
            meta_json(list.items)
                .into_iter()
                .map(|o| (Driver::ConfigMap, Arc::new(o))),
        ),
        Err(err) => maps_problem = Some(kube_error(err)),
    }
    let partial = match (&problem, &maps_problem) {
        (Some(p), None) => Some(format!("Secret-backed releases couldn't be read: {p}")),
        (None, Some(p)) => Some(format!("ConfigMap-backed releases couldn't be read: {p}")),
        _ => None,
    };
    if objects.is_empty()
        && let Some(problem) = problem
    {
        return Err(format!(
            "Helm's release storage can't be read: {problem}{}",
            if namespace.is_none() {
                " Pass `namespace` if the user may read Secrets only there."
            } else {
                ""
            }
        ));
    }
    let partial = partial.map(|p| {
        if namespace.is_none() {
            format!(
                "{p} (the list may be incomplete; pass `namespace` if the user may read only there)"
            )
        } else {
            format!("{p} (the list may be incomplete)")
        }
    });
    Ok((
        release::group(&objects)
            .into_iter()
            .map(|(namespace, name, driver, revisions, _)| Row {
                namespace,
                name,
                driver,
                revisions,
            })
            .collect(),
        partial,
    ))
}

async fn row_for(context: &ToolContext, args: &Value) -> Result<Row, String> {
    let name = required(args, "name")?;
    let namespace = str_arg(args, "namespace");
    let mut found = rows(context, namespace, Some(name)).await?;
    found.retain(|row| row.name == name);
    match found.len() {
        0 => Err(format!(
            "No Helm release named {name}{}. helm_list shows what is installed.",
            namespace.map(|ns| format!(" in {ns}")).unwrap_or_default()
        )),
        1 => Ok(found.remove(0)),
        _ => Err(format!(
            "{name} exists in several namespaces ({}); pass `namespace`.",
            found
                .iter()
                .map(|r| r.namespace.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

fn revision_of(row: &Row, wanted: u32) -> Result<&Revision, String> {
    row.revisions
        .iter()
        .find(|r| r.revision == wanted)
        .ok_or_else(|| {
            format!(
                "{}/{} has no revision {wanted} (it has: {}).",
                row.namespace,
                row.name,
                row.revisions
                    .iter()
                    .map(|r| r.revision.to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
}

async fn load(context: &ToolContext, row: &Row, revision: &Revision) -> Result<Release, String> {
    release::load(
        client(context)?,
        row.driver,
        row.namespace.clone(),
        revision.object.clone(),
    )
    .await
}

fn revision_arg(args: &Value, key: &str) -> Result<Option<u32>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .or_else(|| value.as_str().and_then(|s| s.trim().parse().ok()))
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n > 0)
            .map(Some)
            .ok_or_else(|| format!("`{key}` must be a revision number.")),
    }
}

/// Values as YAML with credential-like values masked.
fn masked_values(values: &Value) -> String {
    let mut values = values.clone();
    redact::mask_credential_fields(&mut values);
    preview::values_yaml(&values)
}

// ----- helm_list, helm_history -----

fn ago(timestamp: Option<jiff::Timestamp>, now: jiff::Timestamp) -> String {
    timestamp.map_or("-".into(), |t| {
        format::human_duration(format::seconds_since(t, now))
    })
}

async fn helm_list(context: &ToolContext, args: &Value) -> Result<String, String> {
    let (mut found, partial) = rows_noted(context, str_arg(args, "namespace"), None).await?;
    if found.is_empty() {
        return Ok(format!(
            "No Helm releases found (or the user may not read Helm's release storage).{}",
            partial.map(|p| format!("\n{p}")).unwrap_or_default()
        ));
    }
    let truncated = found.len() > MAX_RELEASES;
    found.truncate(MAX_RELEASES);
    let client = client(context)?;
    let jobs: Vec<_> = found
        .iter()
        .cloned()
        .map(|row| {
            let client = client.clone();
            async move {
                release::fetch_summary(
                    client,
                    row.driver,
                    row.namespace.clone(),
                    row.revisions[0].object.clone(),
                )
                .await
            }
        })
        .collect();
    let summaries: Vec<Result<Summary, String>> =
        futures::stream::iter(jobs).buffered(8).collect().await;
    let now = jiff::Timestamp::now();
    let mut out = String::from("NAMESPACE  NAME  REVISION  STATUS  CHART  APP VERSION  UPDATED\n");
    for (row, summary) in found.iter().zip(summaries) {
        let latest = &row.revisions[0];
        let (chart, app) = match &summary {
            Ok(s) => (
                s.chart_label(),
                s.chart.app_version.clone().unwrap_or_default(),
            ),
            Err(_) => ("?".into(), String::new()),
        };
        writeln!(
            out,
            "{}  {}  {}  {}  {}  {}  {} ago",
            row.namespace,
            row.name,
            latest.revision,
            latest.status,
            chart,
            app,
            ago(latest.modified, now)
        )
        .ok();
    }
    if truncated {
        writeln!(out, "[more than {MAX_RELEASES} releases: pass `namespace`]").ok();
    }
    if let Some(partial) = partial {
        writeln!(out, "[{partial}]").ok();
    }
    Ok(out)
}

async fn helm_history(context: &ToolContext, args: &Value) -> Result<String, String> {
    let row = row_for(context, args).await?;
    let now = jiff::Timestamp::now();
    let client = client(context)?;
    let shown: Vec<&Revision> = row.revisions.iter().take(MAX_REVISIONS).collect();
    let summaries = release::load_summaries(
        client,
        row.driver,
        row.namespace.clone(),
        shown.iter().map(|r| r.object.clone()).collect(),
    )
    .await;
    let mut out = format!(
        "Helm release {}/{} (newest first):\n",
        row.namespace, row.name
    );
    for (revision, (_, summary)) in shown.iter().zip(summaries) {
        let (chart, description) = match summary {
            Ok(s) => (s.chart_label(), s.description.unwrap_or_default()),
            Err(_) => ("?".into(), String::new()),
        };
        writeln!(
            out,
            "- revision {}  {}  {}  {} ago  {}",
            revision.revision,
            revision.status,
            chart,
            ago(revision.modified, now),
            description
        )
        .ok();
    }
    if row.revisions.len() > shown.len() {
        writeln!(
            out,
            "[{} older revisions not shown]",
            row.revisions.len() - shown.len()
        )
        .ok();
    }
    Ok(out)
}

// ----- helm_values, helm_diff -----

async fn helm_values(context: &ToolContext, args: &Value) -> Result<String, String> {
    let row = row_for(context, args).await?;
    let revision = match revision_arg(args, "revision")? {
        Some(wanted) => revision_of(&row, wanted)?,
        None => &row.revisions[0],
    };
    let release = load(context, &row, revision).await?;
    let all = args
        .get("all")
        .is_some_and(|v| v.as_bool().unwrap_or(false) || v.as_str() == Some("true"));
    let values = if all {
        release.all_values()
    } else {
        release.values.clone()
    };
    let text = masked_values(&values);
    Ok(format!(
        "Values of {}/{} revision {} ({}):\n{}",
        row.namespace,
        row.name,
        revision.revision,
        if all {
            "with the chart's defaults"
        } else {
            "set by the user"
        },
        if text.trim().is_empty() {
            "(none)\n".to_string()
        } else {
            text
        }
    ))
}

/// One line per changed object: where it changes (key paths), never values.
fn object_lines(changes: &[ObjectChange]) -> Vec<String> {
    let mut lines = Vec::new();
    for change in changes {
        let mark = match change.change {
            Change::Added => "+",
            Change::Removed => "-",
            Change::Changed => "~",
            Change::Unchanged => continue,
        };
        let mut line = format!("{mark} {}", change.key.label());
        if let Some((old, new)) = &change.api_version {
            write!(line, " (apiVersion {old} → {new})").ok();
        }
        if change.secret_data_changed {
            line.push_str(" (Secret data changed; values are never shown)");
        }
        if change.change == Change::Changed && !change.diff.summary.is_empty() {
            let shown: Vec<&str> = change
                .diff
                .summary
                .iter()
                .take(6)
                .map(String::as_str)
                .collect();
            write!(line, ": {}", shown.join("; ")).ok();
            if change.diff.summary.len() > 6 {
                write!(line, "; … {} more", change.diff.summary.len() - 6).ok();
            }
        }
        lines.push(line);
    }
    lines
}

async fn helm_diff(context: &ToolContext, args: &Value) -> Result<String, String> {
    let row = row_for(context, args).await?;
    let to = match revision_arg(args, "to_revision")? {
        Some(wanted) => revision_of(&row, wanted)?,
        None => &row.revisions[0],
    };
    let from = match revision_arg(args, "from_revision")? {
        Some(wanted) => revision_of(&row, wanted)?,
        None => row
            .revisions
            .iter()
            .find(|r| r.revision < to.revision)
            .ok_or_else(|| {
                format!(
                    "{}/{} has no revision before {}.",
                    row.namespace, row.name, to.revision
                )
            })?,
    };
    let (old, new) = (
        load(context, &row, from).await?,
        load(context, &row, to).await?,
    );
    let mut out = format!(
        "{}/{}: revision {} ({}) → {} ({})\n",
        row.namespace,
        row.name,
        from.revision,
        old.summary.chart_label(),
        to.revision,
        new.summary.chart_label()
    );
    let (mut old_values, mut new_values) = (old.values.clone(), new.values.clone());
    redact::mask_credential_fields(&mut old_values);
    redact::mask_credential_fields(&mut new_values);
    let values = preview::values_diff(&old_values, &new_values);
    if values.summary.is_empty() {
        writeln!(out, "Values: unchanged (credential-like values are masked, so a changed password doesn't show).").ok();
    } else {
        writeln!(out, "Values:").ok();
        for line in &values.summary {
            writeln!(out, "  {line}").ok();
        }
    }
    let changes = preview::object_changes(&old.manifest, &new.manifest, &row.namespace);
    writeln!(out, "Objects: {}", preview::Counts::of(&changes).label()).ok();
    for line in object_lines(&changes) {
        writeln!(out, "  {line}").ok();
    }
    Ok(out)
}

// ----- helm_rollback, helm_upgrade -----

/// `repo/name` or `oci://…`; a chart from a repository that isn't added has to be added first.
fn parse_chart(text: &str) -> Result<ChartRef, String> {
    if text.starts_with("oci://") {
        return Ok(ChartRef::Oci {
            reference: text.to_string(),
        });
    }
    match text.split_once('/') {
        // Helm prefers a local directory or file of that name over the repository chart.
        Some(_) if std::path::Path::new(text).exists() => Err(format!(
            "`{text}` is also a local path, which helm would use instead of the repository chart; run from elsewhere or name the chart another way."
        )),
        Some((repo, name)) if !repo.is_empty() && !name.is_empty() && !name.contains('/') => {
            Ok(ChartRef::Repo {
                repo: repo.to_string(),
                name: name.to_string(),
            })
        }
        _ => Err(format!(
            "`chart` is `repo/name` of a repository added to helm, or `oci://…`; `{text}` is neither."
        )),
    }
}

/// Helm's own timeout is five minutes; the step may take that plus hooks and the record.
const HELM_STEP: std::time::Duration = std::time::Duration::from_secs(6 * 60);

/// The release is still at the revision the user reviewed: someone else may have upgraded or
/// rolled it back while the card was open.
async fn release_unchanged(client: kube::Client, row: &Row) -> Result<(), String> {
    async fn newest<K>(client: kube::Client, row: &Row) -> Result<u32, String>
    where
        K: kube::Resource<Scope = kube::core::NamespaceResourceScope, DynamicType = ()>
            + Clone
            + serde::de::DeserializeOwned
            + std::fmt::Debug,
    {
        let api: Api<K> = Api::namespaced(client, &row.namespace);
        let params = ListParams::default().labels(&format!("owner=helm,name={}", row.name));
        let list = api.list_metadata(&params).await.map_err(kube_error)?;
        Ok(list
            .items
            .iter()
            .filter_map(|o| {
                o.metadata
                    .labels
                    .as_ref()?
                    .get("version")?
                    .parse::<u32>()
                    .ok()
            })
            .max()
            .unwrap_or(0))
    }
    let now = match row.driver {
        Driver::Secret => newest::<Secret>(client, row).await,
        Driver::ConfigMap => newest::<ConfigMap>(client, row).await,
    }
    .map_err(|e| {
        format!(
            "Couldn't check release {} before changing it: {e}",
            row.name
        )
    })?;
    let reviewed = row.revisions.first().map_or(0, |r| r.revision);
    if now != reviewed {
        return Err(format!(
            "Release {}/{} changed while the approval was open (revision {reviewed} reviewed, {now} now); nothing was changed. Ask again.",
            row.namespace, row.name
        ));
    }
    Ok(())
}

fn access(context: &ToolContext) -> Result<&HelmAccess, String> {
    context.helm.as_deref().ok_or_else(|| {
        "The `helm` CLI isn't available to Kubyl (not installed, too old, or not found in the login shell's PATH), so releases can't be changed from here. The read tools (helm_list, helm_history, helm_values, helm_diff) still work.".to_string()
    })
}

fn release_label(row: &Row) -> String {
    format!("helm release {}/{}", row.namespace, row.name)
}

fn values_doc(old: &Value, new: &Value) -> Option<ChangeDoc> {
    let (old, new) = (masked_values(old), masked_values(new));
    (old != new).then(|| ChangeDoc {
        label: "values (credential-like values are masked)".into(),
        old: Some(old),
        new,
    })
}

fn objects_doc(changes: &[ObjectChange]) -> Option<ChangeDoc> {
    let lines = object_lines(changes);
    (!lines.is_empty()).then(|| ChangeDoc {
        label: format!("objects ({})", preview::Counts::of(changes).label()),
        old: Some(String::new()),
        new: lines.join("\n") + "\n",
    })
}

async fn check_rollback(context: &ToolContext, args: &Value) -> Result<Checked, String> {
    let helm = access(context)?.clone();
    let row = row_for(context, args).await?;
    let current = &row.revisions[0];
    let target = match revision_arg(args, "revision")? {
        Some(wanted) => revision_of(&row, wanted)?,
        None => row
            .revisions
            .iter()
            .find(|r| r.revision < current.revision)
            .ok_or_else(|| {
                format!(
                    "{} has no revision before {}.",
                    release_label(&row),
                    current.revision
                )
            })?,
    };
    let what = release_label(&row);
    if target.revision == current.revision {
        return Ok(Checked::Nothing(format!(
            "Nothing would change: {what} is already at revision {}.",
            current.revision
        )));
    }
    let (now, then) = (
        load(context, &row, current).await?,
        load(context, &row, target).await?,
    );
    let preview = preview::rollback_preview(&now, &then);
    let mut proposal = proposal(
        context,
        format!(
            "Roll back {what} from revision {} to {}",
            current.revision, target.revision
        ),
    )?;
    proposal.docs.extend(values_doc(&now.values, &then.values));
    proposal.docs.extend(objects_doc(&preview.changes));
    if now.summary.chart_label() != then.summary.chart_label() {
        proposal.warnings.push(format!(
            "The chart goes from {} to {}.",
            now.summary.chart_label(),
            then.summary.chart_label()
        ));
    }
    if !preview.hooks.is_empty() {
        proposal.warnings.push(format!(
            "Runs {} hook(s) of the rollback.",
            preview.hooks.len()
        ));
    }
    if !preview.crds.is_empty() {
        proposal.warnings.push("Helm never rolls CRDs back.".into());
    }
    let spec = RollbackSpec {
        name: row.name.clone(),
        namespace: row.namespace.clone(),
        driver: row.driver,
        revision: target.revision,
        wait: false,
        timeout: "5m0s".into(),
        cleanup_on_fail: true,
        no_hooks: false,
    };
    let (name, revision) = (row.name.clone(), target.revision);
    let reviewed = row.clone();
    Ok(Checked::Change(Box::new((
        proposal,
        Action::Run(Job::with_timeout(HELM_STEP, move |client| async move {
            release_unchanged(client, &reviewed).await?;
            cli::run(
                &helm.info,
                helm.target.as_ref(),
                cmd::rollback(&spec),
                None,
                None,
            )
            .await
            .map(|_| format!("Rolled {name} back to revision {revision}."))
            .map_err(|e| format!("helm rollback failed: {}", e.message))
        })),
    ))))
}

async fn check_upgrade(context: &ToolContext, args: &Value) -> Result<Checked, String> {
    let helm = access(context)?.clone();
    let row = row_for(context, args).await?;
    let chart = parse_chart(required(args, "chart")?)?;
    chart.validate()?;
    let version = str_arg(args, "version").map(String::from);
    let values = match args.get("values") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(_) => return Err("`values` is a YAML string.".into()),
    };
    if !values.trim().is_empty() {
        kubyl_helm_core::values::parse(&values)
            .map_err(|e| format!("`values` isn't valid YAML: {e}"))?;
    }
    let reuse = match args.get("reuse_values") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(flag)) => *flag,
        Some(_) => return Err("`reuse_values` is true or false.".into()),
    };
    let current = load(context, &row, &row.revisions[0]).await?;
    let mut spec = UpgradeSpec {
        name: row.name.clone(),
        namespace: row.namespace.clone(),
        driver: row.driver,
        chart,
        version,
        values_mode: if reuse {
            ValuesMode::Reuse
        } else {
            ValuesMode::Replace
        },
        options: WriteOptions::default(),
    };
    let dry = preview::upgrade_dry_run(&helm.info, helm.target.as_ref(), &spec, &values, &current)
        .await
        .map_err(|e| format!("The dry run of the upgrade failed: {e}"))?;
    let counts = preview::Counts::of(&dry.changes);
    let values_changed = dry.values.as_ref().is_some_and(|v| !v.is_empty());
    // A new chart version or a changed hook is a change even if the objects are the same.
    let chart_changed = current.summary.chart_label() != dry.release.summary.chart_label()
        || current.hooks.len() != dry.release.hooks.len()
        || current
            .hooks
            .iter()
            .zip(&dry.release.hooks)
            .any(|(a, b)| a.manifest != b.manifest);
    if counts.changed + counts.added + counts.removed == 0 && !values_changed && !chart_changed {
        return Ok(Checked::Nothing(format!(
            "Nothing would change: upgrading {} with this chart and values produces the same release.",
            release_label(&row)
        )));
    }
    let what = release_label(&row);
    let mut proposal = proposal(
        context,
        format!("Upgrade {what} to {}", dry.release.summary.chart_label()),
    )?;
    proposal
        .docs
        .extend(values_doc(&current.values, &dry.release.values));
    proposal.docs.extend(objects_doc(&dry.changes));
    if current.summary.chart_label() != dry.release.summary.chart_label() {
        proposal.warnings.push(format!(
            "The chart goes from {} to {}.",
            current.summary.chart_label(),
            dry.release.summary.chart_label()
        ));
    }
    if dry.client_side {
        proposal.warnings.push("Rendered client-side (the server-side dry run isn't allowed): the preview is less exact.".into());
    }
    if !dry.hooks.is_empty() {
        proposal
            .warnings
            .push(format!("Runs {} hook(s) of the upgrade.", dry.hooks.len()));
    }
    proposal
        .warnings
        .push("With atomic upgrades on, Helm rolls the release back by itself if it fails.".into());
    // Apply the chart version the preview showed, even when the repository moves on meanwhile.
    spec.version = preview::rendered_version(&dry).or(spec.version);
    let name = row.name.clone();
    let reviewed = row.clone();
    Ok(Checked::Change(Box::new((
        proposal,
        Action::Run(Job::with_timeout(HELM_STEP, move |client| async move {
            release_unchanged(client, &reviewed).await?;
            let invocation = cmd::upgrade(&spec, &values, Mode::Apply, helm.info.version);
            cli::run(&helm.info, helm.target.as_ref(), invocation, None, None)
                .await
                .map(|_| format!("Upgraded {name}."))
                .map_err(|e| format!("helm upgrade failed: {}", e.message))
        })),
    ))))
}
