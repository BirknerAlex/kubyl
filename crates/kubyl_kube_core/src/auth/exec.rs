//! Exec credential plugins (`aws eks get-token`, `gke-gcloud-auth-plugin`, `kubelogin`…).
//!
//! Plugins run on the Tokio runtime with the login shell's `PATH`. Their credential is cached
//! until shortly before it expires, shared by every context with the same exec config, and so is
//! a run: everyone who needs the credential meanwhile waits for the same process, which is killed
//! (with what it started, like `kubelogin`'s `az`) once nobody waits anymore. stderr is captured
//! and shown when a plugin fails.
//!
//! The UI shows a prompt modal for plugins with `interactiveMode: Always` (their output, and a
//! line for their stdin), and for any other plugin as soon as it asks for a device code
//! ([`device_prompt`]): AKS kubeconfigs run `kubelogin --login devicecode` with `IfAvailable`,
//! which would otherwise wait unseen until the timeout.

use std::collections::HashMap;
use std::ffi::OsString;
use std::process::Stdio;
use std::sync::{Arc, LazyLock, OnceLock};
use std::time::Duration;

use futures::channel::{mpsc, oneshot};
use futures::future::{BoxFuture, Shared, WeakShared};
use futures::{FutureExt as _, StreamExt as _};
use jiff::Timestamp;
use kube::config::{ExecAuthCluster, ExecConfig, ExecInteractiveMode};
use parking_lot::Mutex;
use secrecy::SecretString;
use serde::Deserialize;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use super::{AuthError, shell_env};

/// Refresh credentials this long before they expire.
const EXPIRY_MARGIN: Duration = Duration::from_secs(60);
/// Plugins that wait for a browser sign-in can take a while.
const TIMEOUT: Duration = Duration::from_secs(300);
/// How long output is read after the plugin exited: something it left running may hold the pipes.
const DRAIN: Duration = Duration::from_secs(2);

/// How much of the newest output is searched for a device code.
const PROMPT_SIZE: usize = 4096;

/// A credential returned by a plugin.
#[derive(Clone)]
pub enum Credential {
    Token(SecretString),
    ClientCertificate {
        certificate: String,
        key: SecretString,
    },
}

#[derive(Clone)]
struct Cached {
    credential: Credential,
    /// `None`: the plugin gave no expiry; the credential is reused until the plugin is run again
    /// after an authentication failure.
    expires_at: Option<Timestamp>,
}

impl Cached {
    fn is_fresh(&self) -> bool {
        self.expires_at
            .is_none_or(|at| Timestamp::now() + EXPIRY_MARGIN < at)
    }
}

type Run = BoxFuture<'static, Result<Cached, AuthError>>;

#[derive(Default)]
struct State {
    cached: Option<Cached>,
    /// The plugin run in progress. Weak: only the callers waiting for it keep it alive.
    running: Option<WeakShared<Run>>,
    /// The user was asked to sign in, and cancelled or it failed. Returned until [`ExecAuth::retry`], so
    /// the requests of an open cluster don't ask again and again.
    declined: Option<AuthError>,
}

impl State {
    /// Remembers that the user declined, unless a connection test signed in meanwhile.
    fn decline(&mut self, err: AuthError) {
        if !self.cached.as_ref().is_some_and(Cached::is_fresh) {
            self.declined = Some(err);
        }
    }
}

type Slot = Arc<Mutex<State>>;

/// Cached credentials by exec config, shared across contexts.
static CACHE: LazyLock<Mutex<HashMap<u64, Slot>>> = LazyLock::new(Default::default);

/// Runs one exec plugin config and caches its credential.
pub struct ExecAuth {
    context: String,
    config: ExecConfig,
    cluster: Option<ExecAuthCluster>,
    slot: Slot,
}

impl ExecAuth {
    pub fn new(context: String, config: ExecConfig, cluster: Option<ExecAuthCluster>) -> Self {
        let key = cache_key(&config, cluster.as_ref());
        let slot = CACHE.lock().entry(key).or_default().clone();
        Self {
            context,
            config,
            cluster,
            slot,
        }
    }

    /// The cached credential, or a fresh one from the plugin.
    pub async fn credential(&self) -> Result<Credential, AuthError> {
        let run = {
            let mut state = self.slot.lock();
            if let Some(cached) = state.cached.as_ref().filter(|c| c.is_fresh()) {
                return Ok(cached.credential.clone());
            }
            if let Some(declined) = &state.declined {
                return Err(declined.clone());
            }
            match state.running.as_ref().and_then(WeakShared::upgrade) {
                Some(run) => run,
                None => {
                    let run = self.start();
                    state.running = run.downgrade();
                    run
                }
            }
        };
        run.await.map(|cached| cached.credential)
    }

    /// A plugin run that stores its outcome in the slot.
    fn start(&self) -> Shared<Run> {
        let slot = self.slot.clone();
        let context = self.context.clone();
        let config = self.config.clone();
        let cluster = self.cluster.clone();
        async move {
            let mut asked = false;
            let result = run(&context, &config, cluster.as_ref(), &mut asked).await;
            let mut state = slot.lock();
            state.running = None;
            match result {
                Ok(cached) => {
                    state.cached = Some(cached.clone());
                    Ok(cached)
                }
                Err(Failure::Cancelled) => {
                    state.decline(AuthError::Cancelled);
                    Err(AuthError::Cancelled)
                }
                Err(Failure::Failed(err)) => {
                    // Declined on the web page, timed out…: don't ask again unprompted.
                    if asked {
                        state.decline(err.clone());
                    }
                    Err(err)
                }
            }
        }
        .boxed()
        .shared()
    }

    /// Runs the plugin even if a credential is cached, for connection tests. Clusters in use keep
    /// theirs unless it succeeds: a cancelled or failed test must not disconnect them.
    pub async fn test(&self) -> Result<Credential, AuthError> {
        let cluster = self.cluster.as_ref();
        match run(&self.context, &self.config, cluster, &mut false).await {
            Ok(cached) => {
                let mut state = self.slot.lock();
                state.cached = Some(cached.clone());
                state.declined = None;
                Ok(cached.credential)
            }
            Err(Failure::Cancelled) => Err(AuthError::Cancelled),
            Err(Failure::Failed(err)) => Err(err),
        }
    }

    pub async fn expires_at(&self) -> Option<Timestamp> {
        self.slot.lock().cached.as_ref()?.expires_at
    }

    /// The user connects again: a sign-in that was cancelled or failed may ask once more.
    pub fn retry(&self) {
        self.slot.lock().declined = None;
    }

    /// Drops the cached credential, so the next request runs the plugin again (after a 401).
    pub async fn invalidate(&self) {
        let mut state = self.slot.lock();
        state.cached = None;
        state.declined = None;
    }
}

fn cache_key(config: &ExecConfig, cluster: Option<&ExecAuthCluster>) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    config.command.hash(&mut hasher);
    config.args.hash(&mut hasher);
    config.api_version.hash(&mut hasher);
    if let Some(env) = &config.env {
        for var in env {
            let mut pairs: Vec<_> = var.iter().collect();
            pairs.sort();
            pairs.hash(&mut hasher);
        }
    }
    if config.provide_cluster_info {
        cluster.and_then(|c| c.server.clone()).hash(&mut hasher);
    }
    hasher.finish()
}

/// A running plugin that needs the user, shown in a prompt modal.
pub struct ExecPrompt {
    pub context: String,
    pub command: String,
    /// The plugin's stderr from its start, in chunks as they arrive. Ends when it exits.
    pub output: mpsc::UnboundedReceiver<String>,
    /// Lines to write to the plugin's stdin. `None`: it runs non-interactively and only waits
    /// for the user to sign in on a web page.
    pub input: Option<mpsc::UnboundedSender<String>>,
    /// Kills the plugin.
    pub cancel: oneshot::Sender<()>,
}

static PROMPTS: OnceLock<mpsc::UnboundedSender<ExecPrompt>> = OnceLock::new();

/// Receives interactive plugins that need the user. Called once by the UI; without a receiver
/// interactive plugins run like non-interactive ones.
pub fn prompt_receiver() -> Option<mpsc::UnboundedReceiver<ExecPrompt>> {
    let (tx, rx) = mpsc::unbounded();
    PROMPTS.set(tx).ok().map(|_| rx)
}

/// A page to open and the code to enter there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DevicePrompt {
    pub url: String,
    pub code: String,
}

/// The device code sign-in a plugin's output asks for, the last one if it asked again: the code,
/// and the page named on its line, else right before it (not a link in some other message). Azure:
/// `open the page https://microsoft.com/devicelogin and enter the code ABC123DEF to authenticate`;
/// AWS SSO: the page, then `Then enter the code:` and the code on its own line. The output may
/// still be arriving: a word at its very end isn't read before it is complete.
pub fn device_prompt(output: &str) -> Option<DevicePrompt> {
    let complete = &output[..output.rfind(char::is_whitespace)?];
    // Every word with the number of its line.
    let words: Vec<(usize, &str)> = complete
        .lines()
        .enumerate()
        .flat_map(|(line, text)| text.split_whitespace().map(move |word| (line, word)))
        .map(|(line, word)| {
            let word = word.trim_matches(['.', ',', ';', ':', '(', ')', '"', '\'', '<', '>']);
            (line, word)
        })
        .collect();
    let is_page = |(_, word): &&(usize, &str)| {
        url::Url::parse(word).is_ok_and(|url| match url.scheme() {
            "https" => url.has_host(),
            // A sign-in service on this machine (tests, simulators).
            "http" => matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")),
            _ => false,
        })
    };
    // "the code" and not only "code", which error messages use too ("error code AADSTS50173").
    let (at, (line, code)) = words.windows(3).enumerate().rev().find_map(|(at, w)| {
        let (_, code) = w[2];
        (w[0].1.eq_ignore_ascii_case("the")
            && w[1].1.eq_ignore_ascii_case("code")
            && (4..=24).contains(&code.len())
            && code
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'-'))
        .then_some((at, w[2]))
    })?;
    let (before, after) = words.split_at(at);
    let on_line = |word: &&(usize, &str)| word.0 == line && is_page(word);
    let (_, url) = before
        .iter()
        .rev()
        .find(on_line)
        .or_else(|| after.iter().find(on_line))
        .or_else(|| before.iter().rev().find(is_page))
        .or_else(|| after.iter().find(is_page))?;
    Some(DevicePrompt {
        url: url.to_string(),
        code: code.to_string(),
    })
}

/// At most the last `max` bytes of `text`.
fn end_of(text: &str, max: usize) -> &str {
    let mut start = text.len().saturating_sub(max);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

#[derive(Deserialize)]
struct ExecCredentialOutput {
    status: Option<ExecCredentialStatus>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExecCredentialStatus {
    expiration_timestamp: Option<String>,
    token: Option<String>,
    client_certificate_data: Option<String>,
    client_key_data: Option<String>,
}

/// Parses the plugin's stdout. Errors never include the output (it may hold a token).
fn parse_output(stdout: &[u8]) -> Result<Cached, String> {
    let output: ExecCredentialOutput = serde_json::from_slice(stdout).map_err(|err| {
        format!(
            "the plugin's output is not an ExecCredential (line {}, column {})",
            err.line(),
            err.column()
        )
    })?;
    let status = output
        .status
        .ok_or("the plugin's ExecCredential has no status")?;
    let expires_at = status
        .expiration_timestamp
        .map(|ts| ts.parse::<Timestamp>())
        .transpose()
        .map_err(|err| format!("invalid expirationTimestamp: {err}"))?;
    let credential = match (
        status.token,
        status.client_certificate_data,
        status.client_key_data,
    ) {
        (_, Some(certificate), Some(key)) => Credential::ClientCertificate {
            certificate,
            key: SecretString::from(key),
        },
        (Some(token), _, _) => Credential::Token(SecretString::from(token)),
        _ => return Err("the plugin returned neither a token nor a client certificate".into()),
    };
    Ok(Cached {
        credential,
        expires_at,
    })
}

enum Failure {
    Failed(AuthError),
    /// The user cancelled the prompt.
    Cancelled,
}

impl From<AuthError> for Failure {
    fn from(err: AuthError) -> Self {
        Failure::Failed(err)
    }
}

/// The running plugins for [`stop_all`], as `kill` takes them: negative for a process group.
static RUNNING: Mutex<Vec<i32>> = Mutex::new(Vec::new());

/// Whether plugins get their own process group, so what they start can be killed with them. Not
/// when Kubyl was started from a terminal: there they may ask on `/dev/tty`, which stops a
/// background group, and Ctrl+C must reach them.
#[cfg(unix)]
fn own_group() -> bool {
    cfg!(test) || std::fs::File::open("/dev/tty").is_err()
}

/// Kills every running plugin and what it started. For quitting: the runtime isn't shut down then,
/// so nothing drops the runs, and a sign-in would go on waiting without the app.
pub fn stop_all() {
    for target in std::mem::take(&mut *RUNNING.lock()) {
        kill(target);
    }
}

fn kill(target: i32) {
    // SAFETY: signals the plugin, or the process group it leads (`process_group(0)`); it wasn't
    // reaped yet, so the id is still its own. No memory is touched.
    #[cfg(unix)]
    unsafe {
        libc::kill(target, libc::SIGKILL)
    };
    #[cfg(not(unix))]
    let _ = target;
}

/// Kills a plugin's process group when dropped before the plugin exited: `kill_on_drop` only
/// reaches the plugin itself, not what it started.
struct GroupGuard(Option<i32>);

impl GroupGuard {
    fn new(pid: Option<u32>, group: bool) -> Self {
        let target = pid
            .and_then(|pid| i32::try_from(pid).ok())
            .map(|pid| if group { -pid } else { pid });
        RUNNING.lock().extend(target);
        Self(target)
    }

    /// The plugin was reaped: its process group id may be reused.
    fn release(&mut self) {
        if let Some(target) = self.0.take() {
            RUNNING.lock().retain(|t| *t != target);
        }
    }
}

impl Drop for GroupGuard {
    fn drop(&mut self) {
        if let Some(target) = self.0 {
            kill(target);
            self.release();
        }
    }
}

/// Runs the plugin once. `asked` is set when the user was shown a prompt.
async fn run(
    context: &str,
    config: &ExecConfig,
    cluster: Option<&ExecAuthCluster>,
    asked: &mut bool,
) -> Result<Cached, Failure> {
    let command = config.command.clone().ok_or_else(|| AuthError::Exec {
        message: "the exec config has no command".into(),
        stderr: None,
    })?;
    let path = shell_env::path();
    let interactive =
        config.interactive_mode == Some(ExecInteractiveMode::Always) && PROMPTS.get().is_some();

    let exec_info = serde_json::json!({
        "apiVersion": config.api_version.clone()
            .unwrap_or_else(|| "client.authentication.k8s.io/v1beta1".into()),
        "kind": "ExecCredential",
        "spec": {
            "interactive": interactive,
            "cluster": if config.provide_cluster_info { serde_json::to_value(cluster).ok() } else { None },
        },
    });

    let mut cmd = resolve_command(&command, path.as_ref());
    if let Some(args) = &config.args {
        cmd.args(args);
    }
    if let Some(path) = &path {
        cmd.env("PATH", path);
    }
    for var in config.env.iter().flatten() {
        if let (Some(name), Some(value)) = (var.get("name"), var.get("value")) {
            cmd.env(name, value);
        }
    }
    cmd.env("KUBERNETES_EXEC_INFO", exec_info.to_string())
        .stdin(if interactive {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    let group = own_group();
    #[cfg(not(unix))]
    let group = false;
    #[cfg(unix)]
    if group {
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    tracing::info!(context, command = %command, "running exec credential plugin");
    let mut child = cmd.spawn().map_err(|err| AuthError::Exec {
        message: match (err.kind(), &config.install_hint) {
            (std::io::ErrorKind::NotFound, Some(hint)) => {
                format!("{command} was not found. {}", hint.trim())
            }
            (std::io::ErrorKind::NotFound, None) => format!("{command} was not found in PATH"),
            _ => format!("couldn't start {command}: {err}"),
        },
        stderr: None,
    })?;

    // Declared after `child`, so it's dropped (and kills the group) before the child is reaped.
    let mut group = GroupGuard::new(child.id(), group);

    let mut stdout_pipe = child.stdout.take().expect("piped stdout");
    let mut stderr_pipe = child.stderr.take().expect("piped stderr");
    let (output_tx, output_rx) = mpsc::unbounded::<String>();
    let (cancel_tx, cancel_rx) = oneshot::channel::<()>();
    let mut prompt = Some(ExecPrompt {
        context: context.to_string(),
        command: command.clone(),
        output: output_rx,
        input: None,
        cancel: cancel_tx,
    });
    let mut show = |input: Option<mpsc::UnboundedSender<String>>| {
        if let (Some(prompts), Some(prompt)) = (PROMPTS.get(), prompt.take()) {
            *asked |= prompts
                .unbounded_send(ExecPrompt { input, ..prompt })
                .is_ok();
        }
    };
    let stdin_task = if interactive {
        let (input_tx, mut input_rx) = mpsc::unbounded::<String>();
        let mut stdin = child.stdin.take().expect("piped stdin");
        show(Some(input_tx));
        Some(tokio::spawn(async move {
            while let Some(line) = input_rx.next().await {
                if stdin
                    .write_all(format!("{line}\n").as_bytes())
                    .await
                    .is_err()
                {
                    break;
                }
                stdin.flush().await.ok();
            }
        }))
    } else {
        None
    };

    let mut stdout = Vec::new();
    let mut stderr = String::new();
    let outcome = {
        let read_stdout = stdout_pipe.read_to_end(&mut stdout);
        let read_stderr = async {
            let mut chunk = [0u8; 1024];
            // An interactive plugin has its prompt already.
            let mut watching = !interactive;
            while let Ok(n @ 1..) = stderr_pipe.read(&mut chunk).await {
                let text = String::from_utf8_lossy(&chunk[..n]).into_owned();
                stderr.push_str(&text);
                output_tx.unbounded_send(text).ok();
                if watching && device_prompt(end_of(&stderr, PROMPT_SIZE)).is_some() {
                    watching = false;
                    show(None);
                }
            }
        };
        let mut reading = std::pin::pin!(async { tokio::join!(read_stdout, read_stderr).0 });
        let finished = async {
            tokio::select! {
                read = &mut reading => {
                    let status = child.wait().await;
                    group.release();
                    (status, read.map(|_| ()))
                }
                status = child.wait() => {
                    group.release();
                    let read = match tokio::time::timeout(DRAIN, &mut reading).await {
                        Ok(read) => read.map(|_| ()),
                        Err(_) => Ok(()),
                    };
                    (status, read)
                }
            }
        };
        // A dropped sender (no prompt modal) must not count as a cancel.
        let cancelled = async move {
            if cancel_rx.await.is_err() {
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            finished = finished => Outcome::Finished(finished),
            _ = tokio::time::sleep(TIMEOUT) => Outcome::TimedOut,
            _ = cancelled => Outcome::Cancelled,
        }
    };
    if let Some(task) = stdin_task {
        task.abort();
    }
    let stderr = Some(stderr.trim().to_string()).filter(|s| !s.is_empty());
    let (status, read) = match outcome {
        Outcome::Finished(finished) => finished,
        Outcome::TimedOut => {
            return Err(Failure::Failed(AuthError::Exec {
                message: format!("{command} didn't finish within {} s", TIMEOUT.as_secs()),
                stderr,
            }));
        }
        Outcome::Cancelled => {
            return Err(Failure::Cancelled);
        }
    };
    let status = status.map_err(|err| AuthError::Exec {
        message: format!("{command} failed: {err}"),
        stderr: stderr.clone(),
    })?;
    if !status.success() {
        return Err(AuthError::Exec {
            message: format!(
                "{command} exited with {}",
                status
                    .code()
                    .map(|c| format!("code {c}"))
                    .unwrap_or_else(|| "a signal".into())
            ),
            stderr,
        }
        .into());
    }
    read.map_err(|err| AuthError::Exec {
        message: format!("couldn't read the output of {command}: {err}"),
        stderr: stderr.clone(),
    })?;
    parse_output(&stdout).map_err(|message| {
        AuthError::Exec {
            message: format!("{command}: {message}"),
            stderr,
        }
        .into()
    })
}

enum Outcome {
    /// The exit status, and whether stdout could be read.
    Finished(
        (
            std::io::Result<std::process::ExitStatus>,
            std::io::Result<()>,
        ),
    ),
    TimedOut,
    Cancelled,
}

/// The command to run. On Windows, plugins installed as `.cmd`/`.bat` shims (gcloud, az) must
/// be run through `cmd /C`, and `Command` doesn't look for them by itself.
fn resolve_command(command: &str, path: Option<&OsString>) -> tokio::process::Command {
    #[cfg(windows)]
    {
        let has_extension = std::path::Path::new(command).extension().is_some();
        if !has_extension {
            let dirs: Vec<_> = path
                .map(|p| std::env::split_paths(p).collect())
                .unwrap_or_default();
            for dir in &dirs {
                if dir.join(format!("{command}.exe")).is_file() {
                    return tokio::process::Command::new(dir.join(format!("{command}.exe")));
                }
                for ext in ["cmd", "bat"] {
                    let shim = dir.join(format!("{command}.{ext}"));
                    if shim.is_file() {
                        let mut cmd = tokio::process::Command::new("cmd");
                        cmd.arg("/C").arg(shim);
                        return cmd;
                    }
                }
            }
        }
    }
    #[cfg(not(windows))]
    {
        // `Command` looks up the program in the child's PATH only on some platforms; resolve it
        // against the login shell PATH ourselves.
        if !command.contains('/')
            && let Some(path) = path
        {
            for dir in std::env::split_paths(path) {
                let candidate = dir.join(command);
                if candidate.is_file() {
                    return tokio::process::Command::new(candidate);
                }
            }
        }
    }
    tokio::process::Command::new(command)
}

#[cfg(test)]
mod tests {
    use super::*;
    use secrecy::ExposeSecret as _;

    /// Held by every test that runs plugins: [`stop_all`] kills those of the others too.
    #[cfg(unix)]
    static PLUGINS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[test]
    fn parses_tokens_and_certificates() {
        let token = parse_output(
            br#"{"kind":"ExecCredential","status":{"token":"t0k","expirationTimestamp":"2030-01-01T00:00:00Z"}}"#,
        )
        .ok()
        .unwrap();
        assert!(matches!(&token.credential, Credential::Token(t) if t.expose_secret() == "t0k"));
        assert!(token.is_fresh());

        let cert = parse_output(br#"{"status":{"clientCertificateData":"C","clientKeyData":"K"}}"#)
            .ok()
            .unwrap();
        assert!(matches!(
            cert.credential,
            Credential::ClientCertificate { .. }
        ));
        assert!(cert.expires_at.is_none() && cert.is_fresh());

        let expired = parse_output(
            br#"{"status":{"token":"x","expirationTimestamp":"2001-01-01T00:00:00Z"}}"#,
        )
        .ok()
        .unwrap();
        assert!(!expired.is_fresh());
    }

    #[test]
    fn parse_errors_never_contain_the_output() {
        let err = parse_output(br#"{"status": {"token": "sekrit"#)
            .err()
            .unwrap();
        assert!(!err.contains("sekrit"));
        let err = parse_output(br#"{"status":{}}"#).err().unwrap();
        assert!(err.contains("neither"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn runs_plugins_captures_stderr_and_caches() {
        let _plugins = PLUGINS.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let counter = dir.path().join("count");
        let script = dir.path().join("plugin.sh");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho run >> {}\necho '{{\"status\":{{\"token\":\"abc\"}}}}'\n",
                counter.display()
            ),
        )
        .unwrap();
        let failing = dir.path().join("fail.sh");
        std::fs::write(
            &failing,
            "#!/bin/sh\necho 'profile not found' >&2\nexit 3\n",
        )
        .unwrap();
        for file in [&script, &failing] {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let config = |command: &std::path::Path| ExecConfig {
            command: Some(command.display().to_string()),
            api_version: Some("client.authentication.k8s.io/v1".into()),
            ..Default::default()
        };
        let auth = ExecAuth::new("ctx".into(), config(&script), None);
        let Credential::Token(token) = auth.credential().await.ok().unwrap() else {
            panic!("expected a token");
        };
        assert_eq!(token.expose_secret(), "abc");
        // Same config: served from the cache, even through a second ExecAuth.
        let again = ExecAuth::new("other".into(), config(&script), None);
        again.credential().await.ok().unwrap();
        assert_eq!(
            std::fs::read_to_string(&counter).unwrap().lines().count(),
            1
        );
        again.invalidate().await;
        auth.credential().await.ok().unwrap();
        assert_eq!(
            std::fs::read_to_string(&counter).unwrap().lines().count(),
            2
        );

        let failing = ExecAuth::new("ctx".into(), config(&failing), None);
        match failing.credential().await {
            Err(AuthError::Exec { message, stderr }) => {
                assert!(message.contains("code 3"), "{message}");
                assert_eq!(stderr.as_deref(), Some("profile not found"));
            }
            _ => panic!("expected an exec error"),
        }

        let missing = ExecAuth::new(
            "ctx".into(),
            ExecConfig {
                command: Some("kubyl-no-such-plugin".into()),
                install_hint: Some("Install it.".into()),
                ..Default::default()
            },
            None,
        );
        match missing.credential().await {
            Err(AuthError::Exec { message, .. }) => {
                assert!(message.contains("Install it."), "{message}")
            }
            _ => panic!("expected an exec error"),
        }
    }

    const AZURE: &str = "To sign in, use a web browser to open the page https://microsoft.com/devicelogin and enter the code ABC123DEF to authenticate.\n";

    #[test]
    fn finds_the_page_and_code_of_a_device_sign_in() {
        let prompt = |url: &str, code: &str| {
            Some(DevicePrompt {
                url: url.into(),
                code: code.into(),
            })
        };
        assert_eq!(
            device_prompt(AZURE),
            prompt("https://microsoft.com/devicelogin", "ABC123DEF")
        );
        assert_eq!(
            device_prompt(
                "If the browser does not open, open the following URL:\n\nhttps://device.sso.us-east-1.amazonaws.com/\n\nThen enter the code:\n\nWXYZ-ABCD\n"
            ),
            prompt("https://device.sso.us-east-1.amazonaws.com/", "WXYZ-ABCD")
        );
        // A link in a later message isn't the page.
        assert_eq!(
            device_prompt(&format!(
                "{AZURE}A new version is out: https://aka.ms/new now\n"
            )),
            prompt("https://microsoft.com/devicelogin", "ABC123DEF")
        );
        assert_eq!(
            device_prompt("Enter the code ABC123DEF at https://example.com/device now\n"),
            prompt("https://example.com/device", "ABC123DEF")
        );
        // Asked twice: the page belongs to the last code, whichever comes first.
        assert_eq!(
            device_prompt(
                "Enter the code ABCD at https://example.com/first now\nEnter the code EFGH at https://example.com/second now\n"
            ),
            prompt("https://example.com/second", "EFGH")
        );
        assert_eq!(
            device_prompt(&format!(
                "{AZURE}{}",
                AZURE
                    .replace("ABC123DEF", "XYZ789GHI")
                    .replace("devicelogin", "again")
            )),
            prompt("https://microsoft.com/again", "XYZ789GHI")
        );
        // Half a code has arrived.
        let cut = AZURE.find("123DEF").unwrap();
        assert_eq!(device_prompt(&AZURE[..cut]), None);
        for other in [
            "",
            "Go to https://accounts.google.com/o/oauth2/auth and enter the code to sign in.\n",
            "ERROR: error code AADSTS50173: see https://login.microsoftonline.com/error for more\n",
            "open http://example.com/devicelogin and enter the code ABC123DEF now\n",
        ] {
            assert_eq!(device_prompt(other), None, "{other}");
        }
    }

    #[cfg(unix)]
    fn plugin(dir: &std::path::Path, body: &str) -> ExecConfig {
        use std::os::unix::fs::PermissionsExt as _;
        let file = dir.join("plugin.sh");
        std::fs::write(&file, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        ExecConfig {
            command: Some(file.display().to_string()),
            interactive_mode: Some(ExecInteractiveMode::IfAvailable),
            ..Default::default()
        }
    }

    #[cfg(unix)]
    async fn eventually(what: &str, check: impl Fn() -> bool) {
        for _ in 0..500 {
            if check() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("timed out: {what}");
    }

    #[cfg(unix)]
    fn alive(pid: &str) -> bool {
        // SAFETY: signal 0 only checks that the process exists.
        unsafe { libc::kill(pid.trim().parse().unwrap(), 0) == 0 }
    }

    /// One test: the prompt receiver exists once per process.
    #[cfg(unix)]
    #[tokio::test]
    async fn device_codes_are_shown_and_a_cancel_sticks() {
        let _plugins = PLUGINS.lock().await;
        let mut prompts = prompt_receiver().expect("only this test takes it");
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        // Waits for the "browser" (the file `ok`), with a helper process like kubelogin's `az`.
        let config = plugin(
            dir.path(),
            &format!(
                "echo run >> '{runs}'\nsleep 60 &\necho $! > '{helper}'\necho '{azure}' >&2\nwhile [ ! -f '{ok}' ]; do sleep 0.05; done\nkill $!\n[ -f '{fail}' ] && exit 1\necho '{{\"status\":{{\"token\":\"abc\"}}}}'",
                runs = path("runs").display(),
                helper = path("helper").display(),
                azure = AZURE.trim(),
                ok = path("ok").display(),
                fail = path("fail").display(),
            ),
        );
        let runs = || {
            std::fs::read_to_string(path("runs"))
                .unwrap()
                .lines()
                .count()
        };
        let auth = Arc::new(ExecAuth::new("aks".into(), config, None));
        let ask = || {
            let auth = auth.clone();
            tokio::spawn(async move { auth.credential().await.map(|_| ()) })
        };

        // Cancelled: everyone waiting fails, the helper is gone, and nobody is asked again.
        let (first, second) = (ask(), ask());
        let mut prompt = prompts.next().await.unwrap();
        assert_eq!(prompt.context, "aks");
        assert!(prompt.input.is_none());
        let mut output = String::new();
        while device_prompt(&output).is_none() {
            output.push_str(&prompt.output.next().await.unwrap());
        }
        prompt.cancel.send(()).unwrap();
        for waiting in [first, second] {
            assert!(matches!(waiting.await.unwrap(), Err(AuthError::Cancelled)));
        }
        let helper = std::fs::read_to_string(path("helper")).unwrap();
        eventually("the helper is killed", || !alive(&helper)).await;
        assert!(ask().await.unwrap().is_err());
        assert_eq!(runs(), 1);

        // The user connects again. One waiter going away doesn't end the sign-in.
        auth.retry();
        let first = ask();
        let prompt = prompts.next().await.unwrap();
        let second = ask();
        tokio::time::sleep(Duration::from_millis(50)).await;
        first.abort();
        std::fs::write(path("ok"), "").unwrap();
        assert!(second.await.unwrap().is_ok());
        assert_eq!(runs(), 2);
        // The output ends with the plugin, which closes the dialog.
        prompt.output.collect::<Vec<_>>().await;

        // A cancelled connection test leaves the credential in use alone.
        std::fs::remove_file(path("ok")).unwrap();
        let test = {
            let auth = auth.clone();
            tokio::spawn(async move { auth.test().await.map(|_| ()) })
        };
        prompts.next().await.unwrap().cancel.send(()).unwrap();
        assert!(matches!(test.await.unwrap(), Err(AuthError::Cancelled)));
        assert!(ask().await.unwrap().is_ok());
        assert_eq!(runs(), 3);

        // Declined on the web page: nobody is asked again either.
        auth.invalidate().await;
        for file in ["fail", "ok"] {
            std::fs::write(path(file), "").unwrap();
        }
        assert!(ask().await.unwrap().is_err());
        prompts.next().await.unwrap();
        assert!(ask().await.unwrap().is_err());
        assert_eq!(runs(), 4);
        std::fs::remove_file(path("fail")).unwrap();

        // Nobody waits anymore: the plugin is stopped.
        std::fs::remove_file(path("ok")).unwrap();
        auth.invalidate().await;
        let only = ask();
        let prompt = prompts.next().await.unwrap();
        only.abort();
        prompt.output.collect::<Vec<_>>().await;
        let helper = std::fs::read_to_string(path("helper")).unwrap();
        eventually("the helper is killed", || !alive(&helper)).await;

        // Quitting stops a sign-in too.
        let quit = ask();
        let prompt = prompts.next().await.unwrap();
        stop_all();
        assert!(quit.await.unwrap().is_err());
        prompt.output.collect::<Vec<_>>().await;
        let helper = std::fs::read_to_string(path("helper")).unwrap();
        eventually("the helper is killed", || !alive(&helper)).await;

        // Cancelled after a connection test signed in: the test's result stands, so the next
        // run (its credential expired) isn't refused.
        let dir = tempfile::tempdir().unwrap();
        let signed_in = dir.path().join("signed-in");
        let config = plugin(
            dir.path(),
            &format!(
                "if [ ! -f '{}' ]; then echo '{}' >&2; exec sleep 60; fi\necho '{{\"status\":{{\"token\":\"abc\"}}}}'",
                signed_in.display(),
                AZURE.trim(),
            ),
        );
        let auth = Arc::new(ExecAuth::new("aks".into(), config, None));
        let waiting = {
            let auth = auth.clone();
            tokio::spawn(async move { auth.credential().await.map(|_| ()) })
        };
        let prompt = prompts.next().await.unwrap();
        std::fs::write(&signed_in, "").unwrap();
        assert!(auth.test().await.is_ok());
        prompt.cancel.send(()).unwrap();
        assert!(matches!(waiting.await.unwrap(), Err(AuthError::Cancelled)));
        auth.slot.lock().cached = None;
        assert!(auth.credential().await.is_ok());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_process_left_behind_does_not_hold_up_the_credential() {
        let _plugins = PLUGINS.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let config = plugin(
            dir.path(),
            "sleep 20 &\necho '{\"status\":{\"token\":\"abc\"}}'",
        );
        let started = std::time::Instant::now();
        let auth = ExecAuth::new("ctx".into(), config, None);
        assert!(auth.credential().await.is_ok());
        assert!(started.elapsed() < Duration::from_secs(15));
    }
}
