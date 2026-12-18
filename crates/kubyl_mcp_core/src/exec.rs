//! Commands inside the cluster: `exec_in_pod`, and `dns_check` and `connectivity_check`, which
//! run a lookup or a connection test from a short-lived Pod.
//!
//! `exec_in_pod` is the most powerful tool Kubyl gives an agent: code in a workload, with the
//! workload's permissions and mounted Secrets. It is a change tool, so it needs the writes
//! switch and the user's approval of the exact command line, and it is refused on read-only
//! clusters. There is no terminal and no stdin; time and output are capped, and credential-like
//! `NAME=value` lines in the output are masked (an `env` dump).

use std::fmt::Write as _;
use std::time::Duration;

use k8s_openapi::api::core::v1::Pod;
use kube::api::{Api, AttachParams, DeleteParams, DynamicObject, PostParams};
use kubyl_resources_core::{format, redact, store};
use serde_json::{Value, json};
use tokio::io::AsyncReadExt as _;

use crate::approval::ChangeDoc;
use crate::changes::{Action, Checked, Job, proposal};
use crate::inspect::fetch;
use crate::tools::{ToolContext, kube_error, required, resolve, str_arg};

pub const NAMES: &[&str] = &["exec_in_pod", "dns_check", "connectivity_check"];

/// How long a command may run.
const EXEC_TIMEOUT: Duration = Duration::from_secs(30);
/// Most bytes kept of stdout and of stderr.
const MAX_STREAM: usize = 64 * 1024;
/// How long a check Pod may take to finish.
const CHECK_TIMEOUT: Duration = Duration::from_secs(45);
/// Image of check Pods when settings don't name one.
pub const DEFAULT_DEBUG_IMAGE: &str = "busybox:1.37";

pub fn definitions() -> Vec<Value> {
    let namespace = json!({"type": "string", "description": "Default: the namespace Kubyl shows."});
    let tool = |name: &str,
                description: &str,
                properties: Value,
                required: &[&str],
                destructive: bool| {
        json!({
            "name": name,
            "description": description,
            "inputSchema": {
                "type": "object", "properties": properties, "required": required,
                "additionalProperties": false,
            },
            "annotations": { "readOnlyHint": false, "destructiveHint": destructive, "openWorldHint": false },
        })
    };
    vec![
        tool(
            "exec_in_pod",
            "Run a command in a running container (no terminal or input, 30 s, output capped) with the workload's permissions. Pass `command` (argv) or `shell` (run as `sh -c`). The user approves the exact line; credential-like variables are masked in the output.",
            json!({
                "name": {"type": "string", "description": "Pod name."}, "namespace": namespace,
                "container": {"type": "string", "description": "Required when the Pod has several containers."},
                "command": {"type": "array", "items": {"type": "string"}, "description": "Program and arguments."},
                "shell": {"type": "string", "description": "A shell line, run as `sh -c <line>`. Use instead of `command`."},
            }),
            &["name"],
            true,
        ),
        tool(
            "dns_check",
            "Resolve a name from inside the cluster (`nslookup` in a short-lived Pod). The user approves.",
            json!({"host": {"type": "string", "description": "e.g. `api.shop.svc.cluster.local`, or `example.com`."}, "namespace": namespace}),
            &["host"],
            false,
        ),
        tool(
            "connectivity_check",
            "Test a TCP connection from inside the cluster (`nc -z` in a short-lived Pod), so DNS and network policies apply. The user approves.",
            json!({"host": {"type": "string"}, "port": {"type": "integer", "minimum": 1, "maximum": 65535}, "namespace": namespace}),
            &["host", "port"],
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
        "exec_in_pod" => check_exec(context, args).await,
        "dns_check" => check_dns(context, args),
        "connectivity_check" => check_connectivity(context, args),
        _ => return None,
    })
}

fn s<'a>(object: &'a Value, pointer: &str) -> &'a str {
    format::str_at(object, pointer)
}

fn namespace_of<'a>(context: &'a ToolContext, args: &'a Value) -> Result<&'a str, String> {
    str_arg(args, "namespace")
        .or(context.namespace.as_deref())
        .ok_or_else(|| "`namespace` is required.".to_string())
}

// ----- exec_in_pod -----

/// The argv: `command`, or `sh -c <shell>`.
fn argv(args: &Value) -> Result<Vec<String>, String> {
    let command = args.get("command").filter(|v| !v.is_null());
    let shell = str_arg(args, "shell");
    match (command, shell) {
        (Some(_), Some(_)) => Err("Pass `command` or `shell`, not both.".into()),
        (None, None) => {
            Err("`command` (program and arguments) or `shell` (a shell line) is required.".into())
        }
        (None, Some(line)) => Ok(vec!["sh".into(), "-c".into(), line.to_string()]),
        (Some(value), None) => {
            let items = value
                .as_array()
                .ok_or("`command` is an array of strings; use `shell` for a shell line.")?;
            let argv: Vec<String> = items
                .iter()
                .map(|v| {
                    v.as_str()
                        .map(String::from)
                        .ok_or("`command` holds only strings.")
                })
                .collect::<Result<_, _>>()?;
            if argv.first().is_none_or(|program| program.trim().is_empty()) {
                return Err("`command` needs a program as its first element.".into());
            }
            Ok(argv)
        }
    }
}

/// The command as the card shows it: `["sh","-c",…]` as the shell line it is.
fn shown(argv: &[String]) -> String {
    match argv {
        [sh, flag, line] if sh == "sh" && flag == "-c" => {
            format!("sh -c '{}'", line.replace('\'', r"'\''"))
        }
        _ => argv
            .iter()
            .map(|arg| {
                if !arg.is_empty()
                    && arg
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c))
                {
                    arg.clone()
                } else {
                    format!("'{}'", arg.replace('\'', r"'\''"))
                }
            })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

/// What a command line deserves a warning for inside a container.
fn command_warnings(line: &str, secret_mounts: &[String]) -> Vec<String> {
    use std::sync::LazyLock;
    static PATTERNS: LazyLock<Vec<(regex::Regex, &'static str)>> = LazyLock::new(|| {
        let pattern =
            |p: &str, text: &'static str| (regex::Regex::new(p).expect("valid pattern"), text);
        vec![
            pattern(
                r"(?i)(?:^|[\s'\x22=:])(?:/var/run|/run)/secrets/kubernetes\.io/serviceaccount/token",
                "Reads the Pod's service-account token.",
            ),
            pattern(
                r"(?i)(?:^|[\s;&|'\x22])(?:env|printenv|export\s*-p|set)(?:$|[\s;&|'\x22])|/proc/[^\s]*/environ",
                "Prints the container's environment, which often holds credentials.",
            ),
            pattern(
                r"(?i)(?:\.aws/credentials|\.docker/config\.json|\.netrc|id_rsa|id_ed25519|kubeconfig|\.kube/config|/etc/shadow)",
                "Reads a credentials file.",
            ),
        ]
    });
    let mut warnings: Vec<String> = PATTERNS
        .iter()
        .filter(|(pattern, _)| pattern.is_match(line))
        .map(|(_, text)| text.to_string())
        .collect();
    for mount in secret_mounts {
        if line.contains(mount.as_str()) {
            warnings.push(format!("Reads a mounted Secret ({mount})."));
        }
    }
    warnings
}

fn container_of(pod: &Value, wanted: Option<&str>) -> Result<String, String> {
    let containers: Vec<&str> = format::array_at(pod, "/spec/containers")
        .iter()
        .map(|c| s(c, "/name"))
        .collect();
    match wanted {
        Some(name) if containers.contains(&name) => Ok(name.to_string()),
        Some(name) => Err(format!(
            "The Pod has no container `{name}` (it has: {}).",
            containers.join(", ")
        )),
        None => {
            let default = s(
                pod,
                "/metadata/annotations/kubectl.kubernetes.io~1default-container",
            );
            match containers.as_slice() {
                [one] => Ok(one.to_string()),
                _ if containers.contains(&default) => Ok(default.to_string()),
                _ => Err(format!(
                    "The Pod has several containers; pass `container` (one of: {}).",
                    containers.join(", ")
                )),
            }
        }
    }
}

async fn check_exec(context: &ToolContext, args: &Value) -> Result<Checked, String> {
    let name = required(args, "name")?;
    let namespace = namespace_of(context, args)?;
    let argv = argv(args)?;
    let pod = fetch(context, "pods", Some(namespace), name)
        .await?
        .ok_or_else(|| format!("Pod {namespace}/{name} doesn't exist."))?;
    let container = container_of(&pod, str_arg(args, "container"))?;
    let phase = kubyl_resources_core::status::pod_status(&pod).reason;
    let running = format::array_at(&pod, "/status/containerStatuses")
        .iter()
        .find(|c| s(c, "/name") == container)
        .is_some_and(|c| c.pointer("/state/running").is_some());
    if !running {
        return Err(format!(
            "Container {container} of {namespace}/{name} isn't running ({phase}), so nothing can be executed in it. diagnose_pod says why."
        ));
    }
    // Mounted Secrets of that container, for the warning.
    let secret_volumes: Vec<&str> = format::array_at(&pod, "/spec/volumes")
        .iter()
        .filter(|v| {
            v.get("secret").is_some()
                || v.get("projected")
                    .is_some_and(|p| p.to_string().contains("\"secret\""))
        })
        .map(|v| s(v, "/name"))
        .collect();
    let secret_mounts: Vec<String> = format::array_at(&pod, "/spec/containers")
        .iter()
        .filter(|c| s(c, "/name") == container)
        .flat_map(|c| format::array_at(c, "/volumeMounts"))
        .filter(|m| secret_volumes.contains(&s(m, "/name")))
        .map(|m| s(m, "/mountPath").to_string())
        .collect();
    let line = shown(&argv);
    let mut proposal = proposal(
        context,
        format!("Run `{}` in pod {namespace}/{name}", truncate(&line, 80)),
    )?;
    proposal
        .warnings
        .push("The command runs inside the workload with its permissions; it can change files and processes there.".into());
    proposal
        .warnings
        .extend(command_warnings(&argv.join(" "), &secret_mounts));
    proposal.docs.push(ChangeDoc {
        label: format!("pod {namespace}/{name}, container {container}"),
        old: None,
        new: format!("{line}\n"),
    });
    let (namespace, name) = (namespace.to_string(), name.to_string());
    let uid = s(&pod, "/metadata/uid").to_string();
    Ok(Checked::Change(Box::new((
        proposal,
        Action::Run(Job::new(move |client| async move {
            run_in_pod(client, &namespace, &name, &uid, &container, argv).await
        })),
    ))))
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        format!("{}…", text.chars().take(max).collect::<String>())
    }
}

/// Masks `NAME=value` lines whose name looks like a credential (an `env` or
/// `export -p` dump). A value that spans lines keeps its continuation lines
/// masked too: a line that doesn't start a new assignment right after a masked
/// one belongs to that value.
fn mask_env_lines(text: &str) -> String {
    let mut in_secret = false;
    text.lines()
        .map(|line| {
            let assignment = line
                .strip_prefix("declare -x ")
                .or_else(|| line.strip_prefix("export "))
                .unwrap_or(line);
            match assignment.split_once('=') {
                Some((name, value))
                    if !name.is_empty()
                        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') =>
                {
                    let secret = !value.is_empty()
                        && name != "PWD"
                        && name != "OLDPWD"
                        && redact::is_credential_name(name);
                    in_secret = secret;
                    if secret {
                        let prefix = &line[..line.len() - assignment.len()];
                        format!("{prefix}{name}={}", redact::MASK)
                    } else {
                        line.to_string()
                    }
                }
                _ if in_secret => redact::MASK.to_string(),
                _ => line.to_string(),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

async fn read_capped(mut stream: impl tokio::io::AsyncRead + Unpin) -> (String, bool) {
    let mut bytes = Vec::new();
    let mut limited = (&mut stream).take(MAX_STREAM as u64 + 1);
    limited.read_to_end(&mut bytes).await.ok();
    let truncated = bytes.len() > MAX_STREAM;
    bytes.truncate(MAX_STREAM);
    // Keep draining so the process isn't blocked writing to a full pipe.
    tokio::io::copy(&mut stream, &mut tokio::io::sink())
        .await
        .ok();
    (String::from_utf8_lossy(&bytes).into_owned(), truncated)
}

/// The exit code of a finished command, from the API's status object.
fn exit_code(
    status: &Option<k8s_openapi::apimachinery::pkg::apis::meta::v1::Status>,
) -> Option<i32> {
    let status = status.as_ref()?;
    if status.status.as_deref() == Some("Success") {
        return Some(0);
    }
    status
        .details
        .as_ref()?
        .causes
        .as_ref()?
        .iter()
        .find(|c| c.reason.as_deref() == Some("ExitCode"))
        .and_then(|c| c.message.as_deref())
        .and_then(|m| m.trim().parse().ok())
}

async fn run_in_pod(
    client: kube::Client,
    namespace: &str,
    name: &str,
    uid: &str,
    container: &str,
    argv: Vec<String>,
) -> Result<String, String> {
    let api: Api<Pod> = Api::namespaced(client, namespace);
    // The Pod the user approved, not a replacement that took its name meanwhile.
    let live = api
        .get(name)
        .await
        .map_err(|e| format!("Couldn't check Pod {namespace}/{name}: {}", kube_error(e)))?;
    if !uid.is_empty() && live.metadata.uid.as_deref() != Some(uid) {
        return Err(format!(
            "Pod {namespace}/{name} was replaced while the approval was open; nothing ran. Ask again."
        ));
    }
    let params = AttachParams::default()
        .container(container)
        .stdin(false)
        .stdout(true)
        .stderr(true)
        .tty(false);
    let work = async {
        let mut attached = api
            .exec(name, argv, &params)
            .await
            .map_err(|e| format!("Couldn't start the command: {}", kube_error(e)))?;
        let stdout = attached.stdout();
        let stderr = attached.stderr();
        let status = attached.take_status();
        let (out, err) = tokio::join!(
            async {
                match stdout {
                    Some(stream) => read_capped(stream).await,
                    None => (String::new(), false),
                }
            },
            async {
                match stderr {
                    Some(stream) => read_capped(stream).await,
                    None => (String::new(), false),
                }
            }
        );
        let status = match status {
            Some(status) => status.await,
            None => None,
        };
        attached.join().await.ok();
        Ok::<_, String>((out, err, status))
    };
    let ((stdout, out_cut), (stderr, err_cut), status) = tokio::time::timeout(EXEC_TIMEOUT, work)
        .await
        .map_err(|_| {
            format!(
                "The command didn't finish within {}s and Kubyl stopped waiting; it may still run in the container.",
                EXEC_TIMEOUT.as_secs()
            )
        })??;
    let code = exit_code(&status);
    if code.is_none() {
        return Err(format!(
            "The session ended without an exit status, so it isn't known whether the command finished. Output so far:\n{}{}",
            mask_env_lines(stdout.trim_end()),
            if stderr.is_empty() {
                String::new()
            } else {
                format!("\n--- stderr ---\n{}", mask_env_lines(stderr.trim_end()))
            }
        ));
    }
    let mut out = match code {
        Some(0) => "Exit code 0\n".to_string(),
        Some(code) => format!("Exit code {code}\n"),
        None => "Exit code unknown\n".to_string(),
    };
    if !stdout.is_empty() {
        write!(
            out,
            "--- stdout ---\n{}\n",
            mask_env_lines(stdout.trim_end())
        )
        .ok();
    }
    if !stderr.is_empty() {
        write!(
            out,
            "--- stderr ---\n{}\n",
            mask_env_lines(stderr.trim_end())
        )
        .ok();
    }
    if out_cut || err_cut {
        writeln!(out, "[output cut at {} KiB per stream]", MAX_STREAM / 1024).ok();
    }
    if stdout.is_empty() && stderr.is_empty() {
        out.push_str("(no output)\n");
    }
    // A failing command is a result, not a tool error: the agent reads why.
    Ok(out)
}

// ----- dns_check, connectivity_check -----

fn host_arg(args: &Value) -> Result<String, String> {
    let host = required(args, "host")?;
    // A name or an address: nothing a shell or `nc` could take as an option or a second word.
    if host.len() > 253
        || host.starts_with('-')
        || !host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '_'))
    {
        return Err(format!("`{host}` isn't a host name or an IP address."));
    }
    Ok(host.to_string())
}

fn check_dns(context: &ToolContext, args: &Value) -> Result<Checked, String> {
    let host = host_arg(args)?;
    let namespace = namespace_of(context, args)?.to_string();
    check_pod(
        context,
        &namespace,
        format!("Resolve {host} from inside the cluster"),
        vec!["nslookup".into(), host],
    )
}

fn check_connectivity(context: &ToolContext, args: &Value) -> Result<Checked, String> {
    let host = host_arg(args)?;
    let port = args
        .get("port")
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        })
        .filter(|p| (1..=65535).contains(p))
        .ok_or("`port` must be 1 to 65535.")?;
    let namespace = namespace_of(context, args)?.to_string();
    check_pod(
        context,
        &namespace,
        format!("Test a TCP connection to {host}:{port} from inside the cluster"),
        // Plain `nc -w`: connecting and closing is what BusyBox's nc supports (no -z or -v).
        vec![
            "sh".into(),
            "-c".into(),
            "nc -w 5 \"$1\" \"$2\" </dev/null && echo \"connected to $1:$2\"".into(),
            "check".into(),
            host,
            port.to_string(),
        ],
    )
}

fn check_pod(
    context: &ToolContext,
    namespace: &str,
    title: String,
    command: Vec<String>,
) -> Result<Checked, String> {
    let info = resolve(context, "pods")?;
    let image = if context.debug_image.trim().is_empty() {
        DEFAULT_DEBUG_IMAGE.to_string()
    } else {
        context.debug_image.clone()
    };
    let suffix = crate::changes::name_suffix(6);
    let pod_name = format!("kubyl-check-{suffix}");
    let pod = json!({
        "apiVersion": "v1", "kind": "Pod",
        "metadata": {"name": pod_name, "namespace": namespace, "labels": {"kubyl.dev/check": "true"}},
        "spec": {
            "restartPolicy": "Never",
            "activeDeadlineSeconds": 60,
            "automountServiceAccountToken": false,
            "securityContext": {"runAsNonRoot": true, "runAsUser": 65534, "seccompProfile": {"type": "RuntimeDefault"}},
            "containers": [{
                "name": "check", "image": image, "command": command,
                "securityContext": {"allowPrivilegeEscalation": false, "capabilities": {"drop": ["ALL"]}},
                "resources": {"limits": {"cpu": "100m", "memory": "64Mi"}},
            }],
        },
    });
    let mut proposal = proposal(context, title)?;
    proposal.warnings.push(format!(
        "Creates a short-lived Pod ({pod_name}, image {image}) in {namespace} and deletes it when done; the Pod's traffic follows the namespace's network policies."
    ));
    proposal.docs.push(ChangeDoc {
        label: format!("pod {namespace}/{pod_name}"),
        old: None,
        new: crate::changes::masked_yaml(pod.clone()),
    });
    let resource = store::api_resource(info);
    let namespace = namespace.to_string();
    Ok(Checked::Change(Box::new((
        proposal,
        // Longer than the wait for the Pod, so its cleanup always gets to run.
        Action::Run(Job::with_timeout(
            CHECK_TIMEOUT + Duration::from_secs(30),
            move |client| async move {
                run_check_pod(client, resource, &namespace, &pod_name, pod).await
            },
        )),
    ))))
}

async fn run_check_pod(
    client: kube::Client,
    resource: kube::discovery::ApiResource,
    namespace: &str,
    name: &str,
    pod: Value,
) -> Result<String, String> {
    let dynamic: Api<DynamicObject> = Api::namespaced_with(client.clone(), namespace, &resource);
    let pods: Api<Pod> = Api::namespaced(client, namespace);
    let object: DynamicObject = serde_json::from_value(pod).map_err(|e| e.to_string())?;
    let params = PostParams {
        field_manager: Some(kubyl_resources_core::ops::FIELD_MANAGER.into()),
        ..Default::default()
    };
    let created = dynamic
        .create(&params, &object)
        .await
        .map_err(|e| format!("Couldn't create the check Pod: {}", kube_error(e)))?;
    // Everything below belongs to this Pod, not to one that reuses its name.
    let uid = created.metadata.uid.clone().unwrap_or_default();
    let outcome = tokio::time::timeout(CHECK_TIMEOUT, async {
        loop {
            tokio::time::sleep(Duration::from_millis(700)).await;
            let current = match pods.get(name).await {
                Ok(current) => current,
                // A refusal won't pass by waiting: say it instead of timing out.
                Err(kube::Error::Api(status)) if status.code == 401 || status.code == 403 => {
                    return Err(format!(
                        "The check Pod was created but its status can't be read: {}",
                        status.message
                    ));
                }
                Err(_) => continue,
            };
            if !uid.is_empty() && current.metadata.uid.as_deref() != Some(uid.as_str()) {
                return Err("The check Pod was replaced by another Pod of the same name.".into());
            }
            let phase = current
                .status
                .as_ref()
                .and_then(|s| s.phase.clone())
                .unwrap_or_default();
            if matches!(phase.as_str(), "Succeeded" | "Failed") {
                let code = current
                    .status
                    .as_ref()
                    .and_then(|s| s.container_statuses.as_ref())
                    .and_then(|c| c.first())
                    .and_then(|c| c.state.as_ref())
                    .and_then(|s| s.terminated.as_ref())
                    .map(|t| t.exit_code);
                let logs = match pods
                    .logs(
                        name,
                        &kube::api::LogParams {
                            limit_bytes: Some(16 * 1024),
                            ..Default::default()
                        },
                    )
                    .await
                {
                    Ok(logs) => logs,
                    Err(e) => format!("(the check's output couldn't be read: {})", kube_error(e)),
                };
                return Ok::<_, String>((phase, code, logs));
            }
            // A Pod that can't start won't finish: say why instead of waiting.
            if let Some(waiting) = current
                .status
                .as_ref()
                .and_then(|s| s.container_statuses.as_ref())
                .and_then(|c| c.first())
                .and_then(|c| c.state.as_ref())
                .and_then(|s| s.waiting.as_ref())
                && matches!(
                    waiting.reason.as_deref(),
                    Some(
                        "ImagePullBackOff"
                            | "ErrImagePull"
                            | "InvalidImageName"
                            | "CreateContainerConfigError"
                    )
                )
            {
                return Err(format!(
                    "The check Pod can't start: {} {}",
                    waiting.reason.clone().unwrap_or_default(),
                    waiting.message.clone().unwrap_or_default()
                ));
            }
        }
    })
    .await;
    // Always clean up, whatever happened, but only the Pod this check created.
    let cleanup = pods
        .delete(
            name,
            &DeleteParams {
                grace_period_seconds: Some(0),
                preconditions: (!uid.is_empty()).then(|| kube::api::Preconditions {
                    uid: Some(uid.clone()),
                    resource_version: None,
                }),
                ..Default::default()
            },
        )
        .await;
    let leftover = match &cleanup {
        // Gone, or (a failed UID precondition) no longer this check's Pod: nothing to remove.
        Err(kube::Error::Api(status)) if status.code == 404 || status.code == 409 => String::new(),
        Err(e) => format!(
            "\nThe check Pod {namespace}/{name} couldn't be deleted ({e}); remove it by hand."
        ),
        Ok(_) => String::new(),
    };
    let outcome = outcome.map(|r| r.map_err(|m| format!("{m}{leftover}")));
    match outcome {
        Err(_) => Err(format!(
            "The check Pod didn't finish within {}s (it was deleted). The namespace may not schedule or allow it.",
            CHECK_TIMEOUT.as_secs()
        )),
        Ok(Err(message)) => Err(message),
        Ok(Ok((phase, code, logs))) => {
            let verdict = if phase == "Succeeded" {
                "succeeded"
            } else {
                "failed"
            };
            Ok(format!(
                "The check {verdict} (exit code {}).\n{}",
                code.map_or("unknown".into(), |c| c.to_string()),
                logs.trim_end()
            ) + &leftover)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_assignments_are_masked_in_env_and_export_dumps() {
        let dump = "PATH=/bin\nDB_PASSWORD=hunter2\nexport API_TOKEN=\"abc\"\ndeclare -x CLIENT_SECRET=\"k\"\nPWD=/app";
        let out = mask_env_lines(dump);
        assert!(out.contains("PATH=/bin") && out.contains("PWD=/app"));
        assert!(!out.contains("hunter2") && !out.contains("abc") && !out.contains("\"k\""));
        assert!(out.contains(&format!("export API_TOKEN={}", redact::MASK)));
        assert!(out.contains(&format!("declare -x CLIENT_SECRET={}", redact::MASK)));
    }

    #[test]
    fn the_rest_of_a_multiline_credential_is_masked_too() {
        let out = mask_env_lines("A=1\nTLS_PRIVATE_KEY=-----BEGIN\nline two\nline three\nB=2");
        assert_eq!(
            out,
            format!("A=1\nTLS_PRIVATE_KEY={m}\n{m}\n{m}\nB=2", m = redact::MASK)
        );
    }
}
