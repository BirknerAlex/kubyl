//! GitOps for agents: what Flux and Argo CD report (`gitops_status`), and asking them to act
//! (`reconcile` for Flux and Argo CD refreshes, `sync` for Argo CD).
//!
//! Both only write what Kubyl's own buttons write: a request annotation, or an Argo CD
//! `operation` built the way the Argo CD API server builds it. The user sees what will happen
//! and approves first. Status comes from status fields; values, substitutions and credentials
//! are never included.

use std::fmt::Write as _;
use std::sync::Arc;

use jiff::Timestamp;
use kube::api::ListParams;
use kubyl_argocd_core::ops::{self as argo, AppTarget, SyncRequest};
use kubyl_flux_core::agent::{self as flux_agent, Warning};
use kubyl_flux_core::kinds::{Category, FluxKind};
use kubyl_flux_core::model::FluxObject;
use kubyl_flux_core::ops::{self as flux, Action as FluxAction};
use kubyl_resources_core::{format, status, store};
use serde_json::{Value, json};

use crate::approval::ChangeDoc;
use crate::changes::{Action, Checked, Job, label, masked_yaml, proposal, target};
use crate::inspect::{event_lines, events_of, fetch, list};
use crate::tools::{ToolContext, bool_arg, required, resolve, str_arg};

pub const READ_NAMES: &[&str] = &["gitops_status"];
pub const CHANGE_NAMES: &[&str] = &["reconcile", "sync"];

const MAX_ROWS: usize = 150;

pub fn read_definitions() -> Vec<Value> {
    vec![json!({
        "name": "gitops_status",
        "description": "Flux and Argo CD state. Without `name`: every Flux object and Argo CD Application, problems first. With `kind` and `name`: conditions, revision, source, dependencies, warnings (Argo CD: sync, health, out-of-sync resources).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "kind": {"type": "string", "description": "`kustomization`, `helmrelease`, `application`…"},
                "name": {"type": "string"},
                "namespace": {"type": "string"},
            },
            "required": [],
            "additionalProperties": false,
        },
        "annotations": { "readOnlyHint": true, "openWorldHint": false },
    })]
}

pub fn change_definitions() -> Vec<Value> {
    let tool = |name: &str, description: &str, properties: Value, required: &[&str]| {
        json!({
            "name": name,
            "description": description,
            "inputSchema": {
                "type": "object", "properties": properties, "required": required,
                "additionalProperties": false,
            },
            "annotations": { "readOnlyHint": false, "destructiveHint": false, "openWorldHint": false },
        })
    };
    let namespace = json!({"type": "string", "description": "Default: the namespace Kubyl shows."});
    vec![
        tool(
            "reconcile",
            "Ask Flux to reconcile an object now (`with_source`: its source first), or Argo CD to refresh an Application (`hard`: skip the cache). The user approves.",
            json!({
                "kind": {"type": "string", "description": "`kustomization`, `helmrelease`, `application`…"},
                "name": {"type": "string"}, "namespace": namespace,
                "with_source": {"type": "boolean", "description": "Flux: reconcile the source first."},
                "hard": {"type": "boolean", "description": "Argo CD: hard refresh."},
            }),
            &["kind", "name"],
        ),
        tool(
            "sync",
            "Sync an Argo CD Application like the Sync button; the user sees what is out of sync and approves. `prune` deletes resources no longer in Git; `dry_run` only checks.",
            json!({
                "name": {"type": "string"}, "namespace": namespace,
                "revision": {"type": "string", "description": "Default: the application's target revision."},
                "prune": {"type": "boolean"}, "dry_run": {"type": "boolean"},
            }),
            &["name"],
        ),
    ]
}

pub(crate) async fn call(
    context: &ToolContext,
    name: &str,
    args: &Value,
) -> Option<Result<String, String>> {
    match name {
        "gitops_status" => Some(
            crate::inspect::with_gaps(gitops_status(context, args))
                .await
                .map(|text| scrub_urls(&text)),
        ),
        _ => None,
    }
}

pub(crate) async fn check(
    context: &ToolContext,
    name: &str,
    args: &Value,
) -> Option<Result<Checked, String>> {
    Some(
        match name {
            "reconcile" => check_reconcile(context, args).await,
            "sync" => check_sync(context, args).await,
            _ => return None,
        }
        .map(scrub_checked),
    )
}

fn namespace_of<'a>(context: &'a ToolContext, args: &'a Value) -> Result<&'a str, String> {
    str_arg(args, "namespace")
        .or(context.namespace.as_deref())
        .ok_or_else(|| "`namespace` is required.".to_string())
}

fn flux_resource(kind: FluxKind) -> String {
    format!("{}.{}", kind.plural(), kind.group())
}

fn s<'a>(object: &'a Value, pointer: &str) -> &'a str {
    format::str_at(object, pointer)
}

fn is_argo_app(info: &kubyl_kube_core::discovery::ApiResourceInfo) -> bool {
    info.gvk.group == "argoproj.io" && info.gvk.kind == "Application"
}

// ----- gitops_status -----

async fn gitops_status(context: &ToolContext, args: &Value) -> Result<String, String> {
    if let Some(name) = str_arg(args, "name") {
        let kind = required(args, "kind")?;
        let info = resolve(context, kind)?.clone();
        let namespace = namespace_of(context, args)?;
        let object = fetch(context, &flux_or_plain(&info), Some(namespace), name)
            .await?
            .ok_or_else(|| format!("{} {namespace}/{name} doesn't exist.", info.gvk.kind))?;
        return if is_argo_app(&info) {
            Ok(argo_detail(context, &object).await)
        } else if let Some(kind) = FluxKind::from_group_kind(&info.gvk.group, &info.gvk.kind) {
            flux_detail(context, kind, object).await
        } else {
            Err(format!(
                "`{kind}` isn't a Flux kind or an Argo CD Application."
            ))
        };
    }
    let namespace = str_arg(args, "namespace");
    let kind_filter = match str_arg(args, "kind") {
        Some(kind) => Some(resolve(context, kind)?.clone()),
        None => None,
    };
    let mut rows: Vec<(bool, String)> = Vec::new();
    for kind in FluxKind::ALL {
        if !matches!(
            kind.category(),
            Category::Kustomizations | Category::HelmReleases | Category::Sources
        ) && kind_filter.is_none()
        {
            continue;
        }
        if let Some(wanted) = &kind_filter
            && !(wanted.gvk.group == kind.group() && wanted.gvk.kind == kind.kind())
        {
            continue;
        }
        for object in list(
            context,
            &flux_resource(kind),
            namespace,
            ListParams::default(),
        )
        .await
        {
            if let Some(parsed) = FluxObject::parse_as(kind, &Arc::new(object)) {
                let state = parsed.state();
                rows.push((
                    state.is_problem(),
                    format!(
                        "{}  {}/{}  {}  {}  {}",
                        kind.kind(),
                        parsed.namespace,
                        parsed.name,
                        state.label(),
                        parsed
                            .revision()
                            .map(|r| flux_short(&r))
                            .unwrap_or_default(),
                        one_line(&parsed.message())
                    ),
                ));
            }
        }
    }
    let wants_argo = kind_filter.as_ref().is_none_or(is_argo_app);
    if wants_argo {
        for app in list(
            context,
            "applications.argoproj.io",
            namespace,
            ListParams::default(),
        )
        .await
        {
            let (sync, health) = (
                s(&app, "/status/sync/status"),
                s(&app, "/status/health/status"),
            );
            let problem = sync != "Synced" || !matches!(health, "Healthy" | "Progressing" | "");
            rows.push((
                problem,
                format!(
                    "Application  {}/{}  sync {}  health {}  {}  {}",
                    s(&app, "/metadata/namespace"),
                    s(&app, "/metadata/name"),
                    sync,
                    health,
                    synced_revision(&app).chars().take(8).collect::<String>(),
                    one_line(s(&app, "/status/operationState/message"))
                ),
            ));
        }
    }
    if rows.is_empty() {
        return Ok("No Flux or Argo CD objects found (or the cluster doesn't serve them, or the user may not read them).".into());
    }
    rows.sort_by_key(|(problem, _)| !problem);
    let problems = rows.iter().filter(|(p, _)| *p).count();
    let truncated = rows.len() > MAX_ROWS;
    let mut out = format!(
        "{} object(s), {problems} with a problem (problems first). KIND  NAMESPACE/NAME  STATE  REVISION  MESSAGE\n",
        rows.len()
    );
    for (_, row) in rows.iter().take(MAX_ROWS) {
        writeln!(out, "{row}").ok();
    }
    if truncated {
        writeln!(out, "[more than {MAX_ROWS}: pass `namespace` or `kind`]").ok();
    }
    Ok(out)
}

/// The `kind.group` name discovery resolves a Flux kind by, or the plain kind.
fn flux_or_plain(info: &kubyl_kube_core::discovery::ApiResourceInfo) -> String {
    if info.gvk.group.is_empty() {
        info.gvk.kind.clone()
    } else {
        format!("{}.{}", info.gvr.resource, info.gvk.group)
    }
}

fn one_line(text: &str) -> String {
    let text: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() > 160 {
        format!("{}…", text.chars().take(160).collect::<String>())
    } else {
        text
    }
}

fn flux_short(revision: &str) -> String {
    kubyl_flux_core::model::short_revision(revision)
}

async fn flux_detail(
    context: &ToolContext,
    kind: FluxKind,
    object: Value,
) -> Result<String, String> {
    let object = Arc::new(object);
    let parsed = FluxObject::parse_as(kind, &object).ok_or("The object couldn't be read.")?;
    let mut events = events_of(context, &object).await;
    let now = Timestamp::now();
    let warnings: Vec<Warning> = events
        .iter()
        .filter(|e| s(e, "/type") == "Warning")
        .take(5)
        .map(|e| Warning {
            reason: s(e, "/reason").to_string(),
            message: status::event_message(e).to_string(),
            age: status::event_time(e)
                .map(|t| format::human_duration(format::seconds_since(t, now)))
                .unwrap_or_default(),
            count: e["count"].as_i64().unwrap_or(1),
        })
        .collect();
    let mut text = flux_agent::text(&parsed, &[], &[], &warnings);
    for dependency in &parsed.depends_on {
        let found = fetch(
            context,
            &flux_resource(dependency.kind.unwrap_or(kind)),
            Some(if dependency.namespace.is_empty() {
                &parsed.namespace
            } else {
                &dependency.namespace
            }),
            &dependency.name,
        )
        .await
        .ok()
        .flatten();
        let state = found
            .and_then(|o| FluxObject::parse_as(dependency.kind.unwrap_or(kind), &Arc::new(o)))
            .map_or("not found".to_string(), |o| o.state().label().to_string());
        writeln!(
            text,
            "Depends on {}: {state}",
            dependency.label(&parsed.namespace)
        )
        .ok();
    }
    if warnings.is_empty() {
        let recent = event_lines(&mut events, 5, now);
        if !recent.is_empty() {
            writeln!(text, "Recent events:").ok();
            for line in recent {
                writeln!(text, "  {line}").ok();
            }
        }
    }
    Ok(text)
}

async fn argo_detail(_context: &ToolContext, app: &Value) -> String {
    let mut out = format!(
        "Argo CD Application {}/{}\n",
        s(app, "/metadata/namespace"),
        s(app, "/metadata/name")
    );
    writeln!(
        out,
        "Sync: {} (revision {})   Health: {} {}",
        s(app, "/status/sync/status"),
        synced_revision(app),
        s(app, "/status/health/status"),
        s(app, "/status/health/message")
    )
    .ok();
    writeln!(
        out,
        "Project: {}   Destination: {} / {}",
        s(app, "/spec/project"),
        s(app, "/spec/destination/name").to_string() + s(app, "/spec/destination/server"),
        s(app, "/spec/destination/namespace")
    )
    .ok();
    let sources: Vec<&Value> = match app.pointer("/spec/sources").and_then(Value::as_array) {
        Some(many) if !many.is_empty() => many.iter().collect(),
        _ => app.pointer("/spec/source").into_iter().collect(),
    };
    for source in sources {
        writeln!(
            out,
            "Source: {} {} @ {}",
            strip_credentials(s(source, "/repoURL")),
            s(source, "/path"),
            s(source, "/targetRevision")
        )
        .ok();
    }
    let automated = auto_sync_on(app);
    writeln!(out, "Auto-sync: {}", if automated { "on" } else { "off" }).ok();
    if let Some(operation) = app.pointer("/status/operationState") {
        writeln!(
            out,
            "Last operation: {} {} ({})",
            s(operation, "/phase"),
            one_line(s(operation, "/message")),
            s(operation, "/finishedAt")
        )
        .ok();
    }
    if app.get("operation").is_some_and(|o| !o.is_null()) {
        writeln!(out, "An operation is waiting to run or running.").ok();
    }
    for condition in app
        .pointer("/status/conditions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        writeln!(
            out,
            "Condition {}: {}",
            s(condition, "/type"),
            one_line(s(condition, "/message"))
        )
        .ok();
    }
    let resources = app
        .pointer("/status/resources")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let bad: Vec<String> = resources
        .iter()
        .filter(|r| {
            s(r, "/status") != "Synced" || !matches!(s(r, "/health/status"), "Healthy" | "")
        })
        .map(|r| {
            format!(
                "{} {}/{}: {} {} {}",
                s(r, "/kind"),
                s(r, "/namespace"),
                s(r, "/name"),
                s(r, "/status"),
                s(r, "/health/status"),
                one_line(s(r, "/health/message"))
            )
        })
        .collect();
    if bad.is_empty() {
        writeln!(
            out,
            "Resources: all {} synced and healthy.",
            resources.len()
        )
        .ok();
    } else {
        writeln!(
            out,
            "Resources not synced or not healthy ({} of {}):",
            bad.len(),
            resources.len()
        )
        .ok();
        for line in bad.iter().take(30) {
            writeln!(out, "  - {line}").ok();
        }
    }
    out
}

/// Repository URLs without the `user:password@` part, wherever they are in `value`.
fn strip_urls(mut value: Value) -> Value {
    fn walk(value: &mut Value) {
        match value {
            Value::Object(map) => {
                for (key, child) in map.iter_mut() {
                    match child {
                        Value::String(url) if key == "repoURL" => *url = strip_credentials(url),
                        _ => walk(child),
                    }
                }
            }
            Value::Array(items) => items.iter_mut().for_each(walk),
            _ => {}
        }
    }
    walk(&mut value);
    value
}

fn strip_credentials(url: &str) -> String {
    kubyl_flux_core::links::strip_credentials(url)
}

// ----- reconcile -----

async fn check_reconcile(context: &ToolContext, args: &Value) -> Result<Checked, String> {
    let (info, namespace, name) = target(context, args)?;
    let namespace = namespace.ok_or("`namespace` is required.")?;
    let what = label(info, Some(namespace), name);
    if is_argo_app(info) {
        let hard = bool_arg(args, "hard");
        let app = fetch(context, &flux_or_plain(info), Some(namespace), name)
            .await?
            .ok_or_else(|| format!("{what} doesn't exist."))?;
        let mut proposal = proposal(
            context,
            format!("{} {what}", if hard { "Hard refresh" } else { "Refresh" }),
        )?;
        proposal.docs.push(ChangeDoc {
            label: what,
            old: Some(format!(
                "sync: {}\nhealth: {}\n",
                s(&app, "/status/sync/status"),
                s(&app, "/status/health/status")
            )),
            new: format!(
                "metadata:\n  annotations:\n    argocd.argoproj.io/refresh: {}\n",
                if hard { "hard" } else { "normal" }
            ),
        });
        if hard {
            proposal.warnings.push(
                "A hard refresh skips the repo server's cache and regenerates the manifests."
                    .into(),
            );
        }
        return Ok(Checked::Change(Box::new((
            proposal,
            Action::Patch {
                resource: store::api_resource(info),
                namespace: Some(namespace.to_string()),
                name: name.to_string(),
                patch_type: "merge".into(),
                patch: json!({"metadata": {"annotations": {"argocd.argoproj.io/refresh": if hard { "hard" } else { "normal" }}}}),
                resource_version: None,
            },
        ))));
    }
    let kind = FluxKind::from_group_kind(&info.gvk.group, &info.gvk.kind).ok_or_else(|| {
        format!(
            "`{}` isn't a Flux kind or an Argo CD Application.",
            info.gvk.kind
        )
    })?;
    let value = fetch(context, &flux_or_plain(info), Some(namespace), name)
        .await?
        .ok_or_else(|| format!("{what} doesn't exist."))?;
    let object =
        FluxObject::parse_as(kind, &Arc::new(value)).ok_or("The object couldn't be read.")?;
    if object.suspended {
        return Err(format!(
            "{what} is suspended; reconciling does nothing until it is resumed."
        ));
    }
    if !FluxAction::Reconcile.applies_to(&object) {
        return Err(format!("{what} can't be reconciled."));
    }
    let with_source = bool_arg(args, "with_source");
    let at = flux::now();
    let mut proposal = proposal(
        context,
        format!(
            "Reconcile {what}{}",
            if with_source { " with its source" } else { "" }
        ),
    )?;
    proposal.docs.push(ChangeDoc {
        label: what.clone(),
        old: Some(format!(
            "metadata:\n  annotations:\n    reconcile.fluxcd.io/requestedAt: {}\n",
            object.requested_at.as_deref().unwrap_or("(none)")
        )),
        new: "metadata:\n  annotations:\n    reconcile.fluxcd.io/requestedAt: <time of approval>\n"
            .into(),
    });
    if !with_source {
        return Ok(Checked::Change(Box::new((
            proposal,
            Action::Patch {
                resource: store::api_resource(info),
                namespace: Some(namespace.to_string()),
                name: name.to_string(),
                patch_type: "merge".into(),
                patch: flux::patch(FluxAction::Reconcile, &at).unwrap_or(Value::Null),
                resource_version: None,
            },
        ))));
    }
    let source = flux::source_to_reconcile(&object)
        .ok_or_else(|| format!("{what} has no source Kubyl can reconcile first."))?;
    let source_info = context
        .discovery
        .as_ref()
        .and_then(|d| {
            d.resolve(&flux_resource(
                source.kind.unwrap_or(FluxKind::GitRepository),
            ))
        })
        .ok_or("The cluster doesn't serve the source's kind.")?;
    proposal.warnings.push(format!(
        "Reconciles its source {} first and waits for it (up to 50 seconds).",
        source.label(namespace)
    ));
    let (object_target, source_target) = (
        flux::Target {
            resource: store::api_resource(info),
            namespace: namespace.to_string(),
            name: name.to_string(),
        },
        flux::Target {
            resource: store::api_resource(source_info),
            namespace: source.namespace.clone(),
            name: source.name.clone(),
        },
    );
    Ok(Checked::Change(Box::new((
        proposal,
        Action::Run(Job::new(move |client| async move {
            // Kubyl's own step limit is 60 s; say what happened before it cuts in.
            let run = flux::run(
                client,
                object_target,
                Some(source_target),
                FluxAction::ReconcileWithSource,
            );
            match tokio::time::timeout(std::time::Duration::from_secs(50), run).await {
                Ok(result) => result
                    .map(|()| format!("Requested a reconcile of {what} and its source."))
                    .map_err(|e| e.to_string()),
                Err(_) => Err(format!(
                    "The source of {what} hasn't handled the reconcile request within 50 s, so {what} itself wasn't reconciled yet. Check the source with gitops_status."
                )),
            }
        })),
    ))))
}

// ----- sync -----

async fn check_sync(context: &ToolContext, args: &Value) -> Result<Checked, String> {
    let name = required(args, "name")?;
    let namespace = namespace_of(context, args)?;
    let info = resolve(context, "applications.argoproj.io")?.clone();
    let app = fetch(context, "applications.argoproj.io", Some(namespace), name)
        .await?
        .ok_or_else(|| format!("Argo CD Application {namespace}/{name} doesn't exist."))?;
    let what = format!("argo cd application {namespace}/{name}");
    if app.get("operation").is_some_and(|o| !o.is_null()) {
        return Err(format!(
            "{what} already has an operation waiting or running; wait for it to finish."
        ));
    }
    let request = SyncRequest {
        revisions: vec![str_arg(args, "revision").map(String::from)],
        prune: bool_arg(args, "prune"),
        dry_run: bool_arg(args, "dry_run"),
        ..SyncRequest::default()
    };
    let operation = argo::sync_operation(&app, &request, "kubyl").map_err(|e| e.to_string())?;
    let out_of_sync: Vec<String> = app
        .pointer("/status/resources")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|r| s(r, "/status") != "Synced")
        .map(|r| {
            format!(
                "~ {} {}/{}: {}",
                s(r, "/kind"),
                s(r, "/namespace"),
                s(r, "/name"),
                s(r, "/status")
            )
        })
        .collect();
    let mut proposal = proposal(
        context,
        format!(
            "{} {what}",
            if request.dry_run {
                "Dry-run sync of"
            } else {
                "Sync"
            }
        ),
    )?;
    proposal.docs.push(ChangeDoc {
        label: "operation".into(),
        old: Some(format!(
            "sync: {}\nhealth: {}\nrevision: {}\n",
            s(&app, "/status/sync/status"),
            s(&app, "/status/health/status"),
            synced_revision(&app)
        )),
        new: masked_yaml(strip_urls(json!({"operation": operation["sync"]}))),
    });
    if !out_of_sync.is_empty() {
        proposal.docs.push(ChangeDoc {
            label: format!("resources out of sync ({})", out_of_sync.len()),
            old: Some(String::new()),
            new: out_of_sync.join("\n") + "\n",
        });
    } else {
        proposal.warnings.push(
            "Argo CD reports nothing out of sync; the sync will re-apply the manifests.".into(),
        );
    }
    if request.prune {
        proposal
            .warnings
            .push("Prune also deletes resources that are no longer in Git.".into());
    }
    if request.dry_run {
        proposal
            .warnings
            .push("Dry run: nothing is applied.".into());
    }
    if auto_sync_on(&app) {
        proposal
            .warnings
            .push("Auto-sync is on: Argo CD syncs this application by itself too.".into());
    }
    let resource = store::api_resource(&info);
    let target = AppTarget::new(namespace, name);
    // What the user reviewed: sync only that, never a source that changed since.
    let reviewed = sources_of(&app);
    Ok(Checked::Change(Box::new((
        proposal,
        Action::Run(Job::new(move |client| async move {
            let shown = target.name.clone();
            argo::start_operation(client, resource, target, move |app| {
                if sources_of(app) != reviewed {
                    return Err(argo::OpError::Invalid(
                        "The application's source changed while the approval was open; nothing was started. Ask again."
                            .into(),
                    ));
                }
                argo::sync_operation(app, &request, "kubyl")
            })
            .await
            .map(|()| format!("Started a sync of {shown}; Argo CD runs it now."))
            .map_err(|e| e.to_string())
        })),
    ))))
}

/// Whether Argo CD syncs the application by itself (`automated` present and not disabled).
fn auto_sync_on(app: &Value) -> bool {
    app.pointer("/spec/syncPolicy/automated")
        .is_some_and(|a| a.is_object() && a.get("enabled").and_then(Value::as_bool).unwrap_or(true))
}

/// The synced revision(s): one per source for a multi-source Application.
fn synced_revision(app: &Value) -> String {
    let many: Vec<&str> = format::array_at(app, "/status/sync/revisions")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    if many.is_empty() {
        s(app, "/status/sync/revision").to_string()
    } else {
        many.join(", ")
    }
}

/// What a sync would use from the application: its source(s), destination and sync options
/// (the operation inherits the options when the request names none).
fn sources_of(app: &Value) -> [Option<Value>; 4] {
    [
        app.pointer("/spec/source").cloned(),
        app.pointer("/spec/sources").cloned(),
        app.pointer("/spec/destination").cloned(),
        app.pointer("/spec/syncPolicy/syncOptions").cloned(),
    ]
}

/// Text without `user:token@` in the URLs in it (repository credentials can sit in messages).
fn scrub_urls(text: &str) -> String {
    static URL_USERINFO: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?i)\b([a-z][a-z0-9+.-]*://)[^/\s@"'<>]+@"#).expect("valid pattern")
    });
    URL_USERINFO.replace_all(text, "$1").into_owned()
}

fn scrub_checked(checked: Checked) -> Checked {
    match checked {
        Checked::Change(change) => {
            let (mut proposal, action) = *change;
            proposal.title = scrub_urls(&proposal.title);
            for warning in &mut proposal.warnings {
                *warning = scrub_urls(warning);
            }
            for doc in &mut proposal.docs {
                doc.old = doc.old.take().map(|old| scrub_urls(&old));
                doc.new = scrub_urls(&doc.new);
            }
            Checked::Change(Box::new((proposal, action)))
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_in_urls_inside_messages_are_removed() {
        assert_eq!(
            scrub_urls("failed to fetch https://ghp_abc123@git.example/private.git: 403"),
            "failed to fetch https://git.example/private.git: 403"
        );
        assert_eq!(
            scrub_urls("clone ssh://git:secret@host:22/x and https://ok.example/y"),
            "clone ssh://host:22/x and https://ok.example/y"
        );
    }

    #[test]
    fn a_changed_sync_option_is_a_changed_source() {
        let before = json!({"spec": {"syncPolicy": {"syncOptions": ["CreateNamespace=true"]}}});
        let after = json!({"spec": {"syncPolicy": {"syncOptions": ["CreateNamespace=true", "Replace=true"]}}});
        assert_ne!(sources_of(&before), sources_of(&after));
    }
}
