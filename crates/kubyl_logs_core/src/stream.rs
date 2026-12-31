//! Kube log streaming for one pod or every pod of a label selector, off the UI thread. The view
//! drives it through [`run`] via `kubyl_core::spawn_kube` and consumes [`StreamEvent`]s.
//!
//! - Every container streams on its own task with reconnect-and-backoff. Timestamps are always
//!   requested: they're split off the text ([`split_timestamp`]) so level detection and JSON
//!   parsing see the raw message, the view can show or hide them, and a reconnect resumes at
//!   the last line's `sinceTime` without duplicating lines.
//! - The initial backlog of all containers is fetched first and merged by timestamp, so a
//!   3-replica deployment shows its history interleaved in order; live lines follow afterwards.
//! - Selector sources watch their pods (`kube::runtime::watcher`): new pods join as soon as
//!   their containers start, deleted pods leave.
//! - A container whose pod finished (or was deleted) ends its stream instead of reconnecting.
//!   A single-pod source waits for a pod recreated under the same name (a StatefulSet's) and
//!   follows the new instance from its start.
//! - A quiet stream checks every [`IDLE_CHECK`] that its pod instance is still the one it
//!   follows, so a connection that hangs after its pod was replaced doesn't freeze the view.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use futures::channel::mpsc;
use futures::{AsyncBufReadExt as _, StreamExt as _};
use jiff::Timestamp;
use k8s_openapi::api::core::v1::Pod;
use kube::api::{Api, LogParams};
use kube::runtime::{WatchStreamExt as _, watcher};
use tokio::sync::{oneshot, watch};

/// Where the lines of one log view come from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LogSource {
    /// One pod.
    Pod { pod: String },
    /// Every pod matching a label selector: a workload's `spec.selector`, a Service's selector
    /// or one the user typed. Pods join and leave live.
    Selector { label_selector: String },
}

/// Which containers of each pod stream.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContainerFilter {
    /// Only this container; `None` streams every regular container.
    pub only: Option<String>,
    /// Also stream init containers.
    pub init: bool,
    /// Also stream ephemeral (debug) containers.
    pub ephemeral: bool,
}

/// How far back the stream starts.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Since {
    /// From the start of the container's log (limited by `tail_lines`).
    #[default]
    Start,
    /// The last `n` seconds (`kubectl logs --since`).
    Seconds(i64),
    /// From a point in time (`kubectl logs --since-time`).
    Time(Timestamp),
}

#[derive(Clone, Debug, PartialEq)]
pub struct LogOptions {
    /// Keep streaming new lines (`kubectl logs -f`).
    pub follow: bool,
    pub since: Since,
    /// Lines requested per container when the stream starts (`--tail`); `None` = all.
    pub tail_lines: Option<i64>,
    /// The previous (crashed) instance of each container (`--previous`). Never follows.
    pub previous: bool,
}

impl Default for LogOptions {
    fn default() -> Self {
        Self {
            follow: true,
            since: Since::Start,
            tail_lines: Some(1000),
            previous: false,
        }
    }
}

impl LogOptions {
    fn follows(&self) -> bool {
        self.follow && !self.previous
    }
}

/// One log line as the API returned it, with the timestamp split off.
#[derive(Clone, Debug, PartialEq)]
pub struct RawLine {
    pub pod: String,
    pub container: String,
    pub timestamp: Option<Timestamp>,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum StreamEvent {
    /// Lines in order (the initial backlog merged by timestamp, then live lines).
    Lines(Vec<RawLine>),
    /// A pod started streaming. `initial`: it was there when the view opened.
    PodJoined {
        pod: String,
        containers: Vec<String>,
        initial: bool,
    },
    /// A pod was deleted (or left the selector).
    PodGone(String),
    /// A container's (re)connection is streaming.
    Connected {
        pod: String,
        container: String,
    },
    /// A container's stream broke; it reconnects after a backoff.
    Reconnecting {
        pod: String,
        container: String,
        error: Option<String>,
    },
    /// A container's log ended for good (its pod finished).
    Ended {
        pod: String,
        container: String,
        reason: String,
    },
    /// Every stream finished (not following).
    Done,
    Error(String),
}

const BACKOFF_START: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(30);
/// How long the initial merge waits for slow containers before emitting what it has.
const BACKLOG_TIMEOUT: Duration = Duration::from_secs(15);
/// Lines per [`StreamEvent::Lines`] batch when emitting a merged backlog.
const BATCH: usize = 5000;

/// Splits the RFC3339 timestamp the API prefixes each line with (`timestamps=true`) off the
/// text. Lines without one (or from a server that ignored the flag) keep their full text.
pub fn split_timestamp(line: &str) -> (Option<Timestamp>, &str) {
    if let Some((prefix, rest)) = line.split_once(' ')
        && prefix.len() >= 20
        && prefix.as_bytes()[4] == b'-'
        && let Ok(timestamp) = prefix.parse::<Timestamp>()
    {
        return (Some(timestamp), rest);
    }
    (None, line)
}

/// Container names of a pod, grouped by kind, in spec order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PodContainers {
    pub regular: Vec<String>,
    pub init: Vec<String>,
    pub ephemeral: Vec<String>,
}

impl PodContainers {
    pub fn of(pod: &Pod) -> Self {
        let Some(spec) = &pod.spec else {
            return Self::default();
        };
        Self {
            regular: spec.containers.iter().map(|c| c.name.clone()).collect(),
            init: spec
                .init_containers
                .iter()
                .flatten()
                .map(|c| c.name.clone())
                .collect(),
            ephemeral: spec
                .ephemeral_containers
                .iter()
                .flatten()
                .map(|c| c.name.clone())
                .collect(),
        }
    }

    /// The containers `filter` selects.
    pub fn select(&self, filter: &ContainerFilter) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        if filter.init {
            names.extend(self.init.iter().cloned());
        }
        names.extend(self.regular.iter().cloned());
        if filter.ephemeral {
            names.extend(self.ephemeral.iter().cloned());
        }
        match &filter.only {
            Some(only) => {
                let all = self.all();
                if all.iter().any(|n| n == only) {
                    vec![only.clone()]
                } else {
                    Vec::new()
                }
            }
            None => names,
        }
    }

    pub fn all(&self) -> Vec<String> {
        self.init
            .iter()
            .chain(&self.regular)
            .chain(&self.ephemeral)
            .cloned()
            .collect()
    }
}

/// Whether `container` of `pod` has started (running now or ran before), so a log request
/// won't be rejected with "container is waiting to start".
fn has_started(pod: &Pod, container: &str) -> bool {
    let Some(status) = &pod.status else {
        return false;
    };
    status
        .container_statuses
        .iter()
        .flatten()
        .chain(status.init_container_statuses.iter().flatten())
        .chain(status.ephemeral_container_statuses.iter().flatten())
        .find(|s| s.name == container)
        .is_some_and(|s| {
            let started = |state: Option<&k8s_openapi::api::core::v1::ContainerState>| {
                state.is_some_and(|st| st.running.is_some() || st.terminated.is_some())
            };
            started(s.state.as_ref()) || started(s.last_state.as_ref())
        })
}

/// Why a container's log won't produce more lines, if it won't: the pod finished, or the
/// container terminated and won't restart.
fn finished_reason(pod: &Pod, container: &str) -> Option<String> {
    let status = pod.status.as_ref()?;
    let phase = status.phase.as_deref().unwrap_or_default();
    let terminated = status
        .container_statuses
        .iter()
        .flatten()
        .chain(status.init_container_statuses.iter().flatten())
        .chain(status.ephemeral_container_statuses.iter().flatten())
        .find(|s| s.name == container)
        .and_then(|s| s.state.as_ref()?.terminated.as_ref());
    let restart_never =
        pod.spec.as_ref().and_then(|s| s.restart_policy.as_deref()) == Some("Never");
    let is_init = pod
        .spec
        .as_ref()
        .and_then(|s| s.init_containers.as_ref())
        .is_some_and(|c| c.iter().any(|c| c.name == container));
    let is_ephemeral = pod
        .spec
        .as_ref()
        .and_then(|s| s.ephemeral_containers.as_ref())
        .is_some_and(|c| c.iter().any(|c| c.name == container));
    match terminated {
        Some(t) if phase == "Succeeded" || phase == "Failed" || restart_never || is_ephemeral => {
            Some(format!("exited with code {}", t.exit_code))
        }
        // Init containers that completed successfully never run again.
        Some(t) if is_init && t.exit_code == 0 => Some("init container completed".into()),
        _ if phase == "Succeeded" || phase == "Failed" => Some(format!("pod {phase}")),
        _ => None,
    }
}

/// Streams `source` until the returned future is dropped (or the receiver of `tx` is gone).
/// Returns after [`StreamEvent::Done`] when not following.
pub async fn run(
    client: kube::Client,
    namespace: String,
    source: LogSource,
    containers: ContainerFilter,
    options: LogOptions,
    tx: mpsc::UnboundedSender<StreamEvent>,
) {
    let api: Api<Pod> = Api::namespaced(client, &namespace);
    match source {
        LogSource::Pod { pod } => {
            // Following a pod that isn't there (yet, or between a delete and its StatefulSet
            // recreating it): wait for it.
            let object = loop {
                match api.get_opt(&pod).await {
                    Ok(Some(object)) => break object,
                    Ok(None) if options.follows() => {
                        tokio::time::sleep(POLL).await;
                        if tx.is_closed() {
                            return;
                        }
                    }
                    Ok(None) => {
                        tx.unbounded_send(StreamEvent::Error(format!("pod {pod} not found")))
                            .ok();
                        return;
                    }
                    Err(err) => {
                        tx.unbounded_send(StreamEvent::Error(err.to_string())).ok();
                        return;
                    }
                }
            };
            let names = PodContainers::of(&object).select(&containers);
            if names.is_empty() {
                let message = match &containers.only {
                    Some(only) => format!("pod {pod} has no container {only}"),
                    None => format!("pod {pod} has no containers"),
                };
                tx.unbounded_send(StreamEvent::Error(message)).ok();
                return;
            }
            tx.unbounded_send(StreamEvent::PodJoined {
                pod: pod.clone(),
                containers: names.clone(),
                initial: true,
            })
            .ok();
            let mut merge = Merge::new(tx.clone());
            let mut guards = Vec::new();
            for (ix, container) in names.into_iter().enumerate() {
                let backlog = merge.add();
                guards.push(spawn_container(
                    api.clone(),
                    pod.clone(),
                    container,
                    options.clone(),
                    Some(backlog),
                    merge.flushed(),
                    tx.clone(),
                    // One pod by name: follow a pod recreated under it (a StatefulSet's).
                    Role::Pod { lead: ix == 0 },
                ));
            }
            merge.run().await;
            if !options.follows() {
                // Every container returned right after delivering its backlog.
                tx.unbounded_send(StreamEvent::Done).ok();
                return;
            }
            std::future::pending::<()>().await;
            drop(guards);
        }
        LogSource::Selector { label_selector } => {
            selector_loop(api, label_selector, containers, options, tx).await;
        }
    }
}

/// Watches the pods of `label_selector`, starting a stream for every selected container once
/// it has started and stopping them when the pod goes away.
async fn selector_loop(
    api: Api<Pod>,
    label_selector: String,
    filter: ContainerFilter,
    options: LogOptions,
    tx: mpsc::UnboundedSender<StreamEvent>,
) {
    let config = watcher::Config::default().labels(&label_selector);
    let mut events = std::pin::pin!(watcher(api.clone(), config).default_backoff());
    let mut pods = PodStreams {
        api,
        filter,
        options,
        tx: tx.clone(),
        streams: HashMap::new(),
        uids: HashMap::new(),
    };
    // The initial listing merges its backlogs; pods that join later stream directly.
    let mut initial = Some(Merge::new(tx.clone()));
    let mut listing: HashSet<String> = HashSet::new();

    while let Some(event) = events.next().await {
        match event {
            Ok(watcher::Event::Init) => listing.clear(),
            Ok(watcher::Event::InitApply(pod)) => {
                if let Some(name) = &pod.metadata.name {
                    listing.insert(name.clone());
                }
                pods.apply(&pod, initial.as_mut());
            }
            Ok(watcher::Event::InitDone) => {
                // Pods deleted while the watch was reconnecting.
                let gone: Vec<String> = pods
                    .streams
                    .keys()
                    .filter(|name| !listing.contains(*name))
                    .cloned()
                    .collect();
                for name in gone {
                    pods.remove(&name);
                }
                if let Some(merge) = initial.take() {
                    merge.run().await;
                    if !pods.options.follows() {
                        tx.unbounded_send(StreamEvent::Done).ok();
                        return;
                    }
                }
            }
            Ok(watcher::Event::Apply(pod)) => pods.apply(&pod, None),
            Ok(watcher::Event::Delete(pod)) => {
                if let Some(name) = &pod.metadata.name {
                    pods.remove(name);
                }
            }
            Err(err) => {
                tx.unbounded_send(StreamEvent::Error(err.to_string())).ok();
            }
        }
        if tx.is_closed() {
            return;
        }
    }
}

/// The container streams of a selector source, by pod and container. Dropping a guard aborts
/// its stream.
struct PodStreams {
    api: Api<Pod>,
    filter: ContainerFilter,
    options: LogOptions,
    tx: mpsc::UnboundedSender<StreamEvent>,
    streams: HashMap<String, HashMap<String, TaskGuard>>,
    /// The uid of the pod instance each name streams: a pod recreated under its name while
    /// the watch was relisting (no `Delete` seen) gets new streams.
    uids: HashMap<String, String>,
}

impl PodStreams {
    /// Starts streams for the pod's selected containers that have started and aren't streaming
    /// yet. `merge`: part of the initial listing, whose backlogs are merged.
    fn apply(&mut self, pod: &Pod, mut merge: Option<&mut Merge>) {
        let Some(name) = pod.metadata.name.clone() else {
            return;
        };
        let uid = pod.metadata.uid.clone().unwrap_or_default();
        if self
            .uids
            .get(&name)
            .is_some_and(|known| *known != uid && !uid.is_empty())
        {
            self.remove(&name);
        }
        if pod.metadata.deletion_timestamp.is_some() && !self.streams.contains_key(&name) {
            return;
        }
        let wanted = PodContainers::of(pod).select(&self.filter);
        let joined = !self.streams.contains_key(&name);
        self.uids.insert(name.clone(), uid);
        let running = self.streams.entry(name.clone()).or_default();
        for container in &wanted {
            if running.contains_key(container) || !has_started(pod, container) {
                continue;
            }
            let backlog = merge.as_deref_mut().map(Merge::add);
            let flushed = merge.as_deref().map(Merge::flushed).unwrap_or_else(ready);
            running.insert(
                container.clone(),
                spawn_container(
                    self.api.clone(),
                    name.clone(),
                    container.clone(),
                    self.options.clone(),
                    backlog,
                    flushed,
                    self.tx.clone(),
                    // The pod watch starts streams for a recreated pod.
                    Role::Selector,
                ),
            );
        }
        if joined {
            self.tx
                .unbounded_send(StreamEvent::PodJoined {
                    pod: name,
                    containers: wanted,
                    initial: merge.is_some(),
                })
                .ok();
        }
    }

    fn remove(&mut self, name: &str) {
        self.uids.remove(name);
        if self.streams.remove(name).is_some() {
            self.tx
                .unbounded_send(StreamEvent::PodGone(name.to_string()))
                .ok();
        }
    }
}

/// A receiver that is already "flushed" (no initial merge to wait for).
fn ready() -> watch::Receiver<bool> {
    watch::channel(true).1
}

/// Collects the initial backlog of several containers and emits it merged by timestamp.
struct Merge {
    tx: mpsc::UnboundedSender<StreamEvent>,
    backlogs: Vec<oneshot::Receiver<Vec<RawLine>>>,
    flushed_tx: watch::Sender<bool>,
    flushed_rx: watch::Receiver<bool>,
}

impl Merge {
    fn new(tx: mpsc::UnboundedSender<StreamEvent>) -> Self {
        let (flushed_tx, flushed_rx) = watch::channel(false);
        Self {
            tx,
            backlogs: Vec::new(),
            flushed_tx,
            flushed_rx,
        }
    }

    fn add(&mut self) -> oneshot::Sender<Vec<RawLine>> {
        let (tx, rx) = oneshot::channel();
        self.backlogs.push(rx);
        tx
    }

    /// Resolves once the merged backlog was emitted; containers start following after that.
    fn flushed(&self) -> watch::Receiver<bool> {
        self.flushed_rx.clone()
    }

    /// Waits for every backlog (or [`BACKLOG_TIMEOUT`]), emits the ones that arrived merged
    /// and lets the containers follow. A late backlog is sent on its own by its container.
    async fn run(self) {
        let deadline = tokio::time::Instant::now() + BACKLOG_TIMEOUT;
        let mut backlogs: Vec<Vec<RawLine>> = Vec::new();
        for backlog in self.backlogs {
            if let Ok(Ok(lines)) = tokio::time::timeout_at(deadline, backlog).await {
                backlogs.push(lines);
            }
        }
        let merged = merge_by_time(backlogs);
        for chunk in merged.chunks(BATCH) {
            if self
                .tx
                .unbounded_send(StreamEvent::Lines(chunk.to_vec()))
                .is_err()
            {
                break;
            }
        }
        self.flushed_tx.send(true).ok();
    }
}

/// Merges per-container line lists (each already in order) by timestamp. Lines without a
/// timestamp keep their position relative to their neighbors in the same list.
pub fn merge_by_time(lists: Vec<Vec<RawLine>>) -> Vec<RawLine> {
    let total = lists.iter().map(Vec::len).sum();
    let mut out = Vec::with_capacity(total);
    let mut iters: Vec<std::iter::Peekable<std::vec::IntoIter<RawLine>>> = lists
        .into_iter()
        .map(|l| l.into_iter().peekable())
        .collect();
    loop {
        let mut best: Option<(usize, Option<Timestamp>)> = None;
        for (ix, iter) in iters.iter_mut().enumerate() {
            let Some(line) = iter.peek() else { continue };
            let better = match (&best, line.timestamp) {
                (None, _) => true,
                // Untimed lines go out as soon as they are at the head of their list.
                (_, None) => true,
                (Some((_, None)), _) => false,
                (Some((_, Some(best_ts))), Some(ts)) => ts < *best_ts,
            };
            if better {
                best = Some((ix, line.timestamp));
                if line.timestamp.is_none() {
                    break;
                }
            }
        }
        let Some((ix, _)) = best else { break };
        if let Some(line) = iters[ix].next() {
            out.push(line);
        }
    }
    out
}

/// What a container task does when its pod goes away or is recreated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    /// Part of a selector source: the pod watch announces pods and starts streams for a
    /// recreated one, so the task just ends.
    Selector,
    /// Part of a single-pod source: follow a pod recreated under the name. `lead`: this
    /// container announces the pod leaving and rejoining (one marker per pod, not per
    /// container).
    Pod { lead: bool },
}

impl Role {
    fn follows_name(self) -> bool {
        matches!(self, Role::Pod { .. })
    }

    fn announces(self) -> bool {
        self == Role::Pod { lead: true }
    }
}

/// Aborts its task when dropped.
struct TaskGuard(tokio::task::JoinHandle<()>);

impl Drop for TaskGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_container(
    api: Api<Pod>,
    pod: String,
    container: String,
    options: LogOptions,
    backlog: Option<oneshot::Sender<Vec<RawLine>>>,
    flushed: watch::Receiver<bool>,
    tx: mpsc::UnboundedSender<StreamEvent>,
    role: Role,
) -> TaskGuard {
    TaskGuard(tokio::spawn(container_task(
        api, pod, container, options, backlog, flushed, tx, role,
    )))
}

/// Tracks the last delivered timestamp so a reconnect (which can only ask for whole seconds)
/// skips lines already shown.
#[derive(Default)]
struct Resume {
    last: Option<Timestamp>,
    /// Lines delivered with exactly `last`.
    at_last: usize,
}

impl Resume {
    fn record(&mut self, timestamp: Option<Timestamp>) {
        let Some(ts) = timestamp else { return };
        if self.last == Some(ts) {
            self.at_last += 1;
        } else if self.last.is_none_or(|last| ts > last) {
            self.last = Some(ts);
            self.at_last = 1;
        }
    }

    /// Whether a line from a resumed stream was already delivered.
    fn is_duplicate(&self, timestamp: Option<Timestamp>, seen_at_last: &mut usize) -> bool {
        let (Some(last), Some(ts)) = (self.last, timestamp) else {
            return false;
        };
        if ts < last {
            return true;
        }
        if ts == last && *seen_at_last < self.at_last {
            *seen_at_last += 1;
            return true;
        }
        false
    }
}

/// Longest line text kept; the rest of a longer line is dropped (a runaway line must not
/// exhaust memory or stall the UI).
const MAX_LINE_BYTES: usize = 64 * 1024;
/// Cap on one non-follow fetch (backlog or full download), enforced by the API server.
const MAX_FETCH_BYTES: i64 = 64 * 1024 * 1024;

/// Cuts `text` to at most `max` bytes on a char boundary, marking the cut.
fn truncate_text(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{} … [line truncated]", &text[..end])
}

/// Reads up to and including the next `\n` into `buf`, keeping at most `max` bytes of it and
/// discarding the rest of an overlong line. Returns the bytes consumed (0 at EOF).
async fn read_line_capped<R: futures::AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max: usize,
) -> std::io::Result<usize> {
    let mut consumed = 0;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(consumed);
        }
        let (used, done) = match available.iter().position(|b| *b == b'\n') {
            Some(i) => (i + 1, true),
            None => (available.len(), false),
        };
        let room = max.saturating_sub(buf.len());
        buf.extend_from_slice(&available[..used.min(room)]);
        reader.consume_unpin(used);
        consumed += used;
        if done {
            return Ok(consumed);
        }
    }
}

fn parse_line(pod: &str, container: &str, bytes: &[u8]) -> RawLine {
    let text = String::from_utf8_lossy(bytes);
    let text = text.trim_end_matches(['\n', '\r']);
    let (timestamp, text) = split_timestamp(text);
    RawLine {
        pod: pod.to_string(),
        container: container.to_string(),
        timestamp,
        text: truncate_text(text, MAX_LINE_BYTES),
    }
}

fn params(container: &str, options: &LogOptions, follow: bool) -> LogParams {
    LogParams {
        follow,
        container: Some(container.to_string()),
        timestamps: true,
        previous: options.previous,
        tail_lines: options.tail_lines,
        limit_bytes: (!follow).then_some(MAX_FETCH_BYTES),
        since_seconds: match options.since {
            Since::Seconds(s) => Some(s),
            _ => None,
        },
        since_time: match options.since {
            Since::Time(t) => Some(t),
            _ => None,
        },
        ..Default::default()
    }
}

/// Fetches a finished (non-follow) log in one request. Read as bytes: kube's `Api::logs` fails
/// the whole log when a single line isn't UTF-8.
async fn fetch(
    api: &Api<Pod>,
    pod: &str,
    container: &str,
    params: &LogParams,
) -> kube::Result<Vec<RawLine>> {
    let stream = api.log_stream(pod, params).await?;
    let mut stream = std::pin::pin!(stream);
    let mut lines = Vec::new();
    let mut buf = Vec::new();
    while read_line_capped(&mut stream, &mut buf, MAX_LINE_BYTES + 64)
        .await
        .map_err(kube::Error::ReadEvents)?
        > 0
    {
        lines.push(parse_line(pod, container, &buf));
        buf.clear();
    }
    Ok(lines)
}

/// One container: the initial backlog (merged by the caller when `backlog` is set), then the
/// live stream with reconnects.
#[allow(clippy::too_many_arguments)]
async fn container_task(
    api: Api<Pod>,
    pod: String,
    container: String,
    options: LogOptions,
    backlog: Option<oneshot::Sender<Vec<RawLine>>>,
    mut flushed: watch::Receiver<bool>,
    tx: mpsc::UnboundedSender<StreamEvent>,
    role: Role,
) {
    let follow_name = role.follows_name();
    let mut resume = Resume::default();
    let mut first = true;
    if let Some(backlog) = backlog {
        let lines = match fetch(&api, &pod, &container, &params(&container, &options, false)).await
        {
            Ok(lines) => lines,
            Err(err) => {
                tx.unbounded_send(StreamEvent::Reconnecting {
                    pod: pod.clone(),
                    container: container.clone(),
                    error: Some(err.to_string()),
                })
                .ok();
                Vec::new()
            }
        };
        for line in &lines {
            resume.record(line.timestamp);
        }
        first = false;
        // Too late for the merge (it timed out): send the lines on their own, since `resume`
        // already skips them when following.
        if let Err(lines) = backlog.send(lines) {
            tx.unbounded_send(StreamEvent::Lines(lines)).ok();
        }
        if !options.follows() {
            return;
        }
        // Live lines must come after the merged backlog.
        if flushed.wait_for(|done| *done).await.is_err() {
            return;
        }
    } else if !options.follows() {
        match fetch(&api, &pod, &container, &params(&container, &options, false)).await {
            Ok(lines) => {
                tx.unbounded_send(StreamEvent::Lines(lines)).ok();
            }
            Err(err) => {
                tx.unbounded_send(StreamEvent::Error(err.to_string())).ok();
            }
        }
        return;
    }

    let mut backoff = BACKOFF_START;
    // The pod instance being followed (its uid) and how often its container had restarted.
    let mut instance: Option<(String, i32)> = None;
    // A connection ended (or failed): the next one is a reconnect.
    let mut retry = false;
    let mut gone = false;
    let mut ended = false;
    loop {
        // Where is the container now? A pod recreated under the same name (a StatefulSet's)
        // is a new instance: its log starts over.
        let mut restarts = 0;
        match api.get_opt(&pod).await {
            Ok(None) => {
                if !gone {
                    gone = true;
                    if role.announces()
                        && tx
                            .unbounded_send(StreamEvent::PodGone(pod.clone()))
                            .is_err()
                    {
                        return;
                    }
                }
                if !follow_name {
                    return;
                }
                tokio::time::sleep(POLL).await;
                continue;
            }
            Ok(Some(object)) => {
                let uid = object.metadata.uid.clone().unwrap_or_default();
                restarts = restart_count(&object, &container);
                let replaced = instance.as_ref().is_some_and(|(old, _)| *old != uid);
                if replaced || gone {
                    if !follow_name {
                        return;
                    }
                    if !PodContainers::of(&object).all().contains(&container) {
                        tx.unbounded_send(StreamEvent::Ended {
                            pod: pod.clone(),
                            container: container.clone(),
                            reason: "is not in the new pod".into(),
                        })
                        .ok();
                        return;
                    }
                    resume = Resume::default();
                    first = true;
                    retry = false;
                    backoff = BACKOFF_START;
                    if role.announces()
                        && tx
                            .unbounded_send(StreamEvent::PodJoined {
                                pod: pod.clone(),
                                containers: vec![container.clone()],
                                initial: false,
                            })
                            .is_err()
                    {
                        return;
                    }
                    gone = false;
                    ended = false;
                }
                instance = Some((uid, restarts));
                if let Some(reason) = finished_reason(&object, &container) {
                    // Nothing more comes from this instance; a replacement may.
                    if !ended && (retry || !first) {
                        ended = true;
                        tx.unbounded_send(StreamEvent::Ended {
                            pod: pod.clone(),
                            container: container.clone(),
                            reason,
                        })
                        .ok();
                    }
                    if ended {
                        if !follow_name {
                            return;
                        }
                        tokio::time::sleep(POLL_FINISHED).await;
                        continue;
                    }
                }
                if !has_started(&object, &container) {
                    // Still being created: wait without growing the backoff.
                    tokio::time::sleep(POLL).await;
                    if tx.is_closed() {
                        return;
                    }
                    continue;
                }
            }
            Err(_) => {}
        }
        if retry {
            tokio::time::sleep(backoff).await;
        }

        let mut request = params(&container, &options, true);
        if !first {
            request.tail_lines = None;
            request.since_seconds = None;
            request.since_time = resume.last;
            if resume.last.is_none() {
                // Nothing delivered yet: don't replay a long history on every retry.
                request.tail_lines = options.tail_lines;
            }
        }
        first = false;
        let mut received = false;
        let mut error = None;
        match api.log_stream(&pod, &request).await {
            Ok(stream) => {
                tx.unbounded_send(StreamEvent::Connected {
                    pod: pod.clone(),
                    container: container.clone(),
                })
                .ok();
                let mut stream = std::pin::pin!(stream);
                let mut buf = Vec::new();
                let mut seen_at_last = 0;
                let mut silent = Duration::ZERO;
                loop {
                    // A partial line stays in `buf` across a timeout.
                    let read = tokio::time::timeout(
                        IDLE_CHECK,
                        read_line_capped(&mut stream, &mut buf, MAX_LINE_BYTES + 64),
                    )
                    .await;
                    match read {
                        Err(_) => {
                            // Quiet: a hung connection to a replaced pod (or a dead node)
                            // never ends by itself.
                            silent += IDLE_CHECK;
                            // A lookup that hangs counts as the same instance, like a failed one.
                            let same = tokio::time::timeout(
                                IDLE_CHECK,
                                same_instance(&api, &pod, &container, instance.as_ref()),
                            )
                            .await
                            .unwrap_or(true);
                            if silent >= IDLE_RECONNECT || !same {
                                break;
                            }
                        }
                        Ok(Ok(0)) => break,
                        Ok(Ok(_)) => {
                            silent = Duration::ZERO;
                            let line = parse_line(&pod, &container, &buf);
                            buf.clear();
                            if resume.is_duplicate(line.timestamp, &mut seen_at_last) {
                                continue;
                            }
                            received = true;
                            resume.record(line.timestamp);
                            if tx.unbounded_send(StreamEvent::Lines(vec![line])).is_err() {
                                return;
                            }
                        }
                        Ok(Err(err)) => {
                            error = Some(err.to_string());
                            break;
                        }
                    }
                }
            }
            Err(err) => error = Some(err.to_string()),
        }
        if tx.is_closed() {
            return;
        }

        // Did the stream end because the pod finished, restarted or went away? The next
        // round looks; only a plain outage is announced as reconnecting.
        let reconnecting = match api.get_opt(&pod).await {
            Ok(Some(object)) => {
                let uid = object.metadata.uid.clone().unwrap_or_default();
                instance.as_ref().is_some_and(|(old, _)| *old == uid)
                    && finished_reason(&object, &container).is_none()
                    && restart_count(&object, &container) == restarts
            }
            Ok(None) => false,
            Err(_) => true,
        };
        if reconnecting
            && tx
                .unbounded_send(StreamEvent::Reconnecting {
                    pod: pod.clone(),
                    container: container.clone(),
                    error,
                })
                .is_err()
        {
            return;
        }
        // Only reset the backoff after a connection delivered data: one that opens and ends
        // right away (a restarting container) keeps backing off.
        backoff = if received || !reconnecting {
            BACKOFF_START
        } else {
            (backoff * 2).min(BACKOFF_MAX)
        };
        retry = true;
    }
}

/// How often a followed pod that is gone or still starting is looked up.
const POLL: Duration = Duration::from_secs(2);
/// How often a finished pod is looked up for a replacement under its name.
const POLL_FINISHED: Duration = Duration::from_secs(5);
/// A stream quiet this long checks that its pod instance is still the one it follows.
const IDLE_CHECK: Duration = Duration::from_secs(30);
/// A stream quiet this long reconnects anyway (lines already shown are skipped).
const IDLE_RECONNECT: Duration = Duration::from_secs(300);

/// Restarts of `container` (0 when unknown).
fn restart_count(pod: &Pod, container: &str) -> i32 {
    pod.status
        .as_ref()
        .into_iter()
        .flat_map(|s| {
            s.container_statuses
                .iter()
                .flatten()
                .chain(s.init_container_statuses.iter().flatten())
                .chain(s.ephemeral_container_statuses.iter().flatten())
        })
        .find(|s| s.name == container)
        .map_or(0, |s| s.restart_count)
}

/// The pod still exists as the instance a stream follows and its container hasn't restarted.
/// A failed lookup counts as the same (don't drop a working stream over an API hiccup).
async fn same_instance(
    api: &Api<Pod>,
    pod: &str,
    container: &str,
    instance: Option<&(String, i32)>,
) -> bool {
    let Some((uid, restarts)) = instance else {
        return true;
    };
    match api.get_opt(pod).await {
        Ok(Some(object)) => {
            object.metadata.uid.as_deref() == Some(uid.as_str())
                && restart_count(&object, container) == *restarts
        }
        Ok(None) => false,
        Err(_) => true,
    }
}

/// Fetches the complete log of `targets` (`(pod, container)` pairs) without following,
/// merged by timestamp, for "Download full log".
pub async fn fetch_all(
    client: kube::Client,
    namespace: String,
    targets: Vec<(String, String)>,
    previous: bool,
) -> anyhow::Result<Vec<RawLine>> {
    let api: Api<Pod> = Api::namespaced(client, &namespace);
    let options = LogOptions {
        follow: false,
        since: Since::Start,
        tail_lines: None,
        previous,
    };
    let requests = targets.iter().map(|(pod, container)| {
        let api = api.clone();
        let request = params(container, &options, false);
        async move { fetch(&api, pod, container, &request).await }
    });
    let mut lists = Vec::new();
    for result in futures::future::join_all(requests).await {
        lists.push(result?);
    }
    Ok(merge_by_time(lists))
}

/// The last `lines` lines of one container (`previous`: of its crashed instance), without
/// following; for previews such as the inspector's crash card.
pub async fn fetch_tail(
    client: kube::Client,
    namespace: String,
    pod: String,
    container: String,
    previous: bool,
    lines: i64,
) -> anyhow::Result<Vec<RawLine>> {
    let api: Api<Pod> = Api::namespaced(client, &namespace);
    let options = LogOptions {
        follow: false,
        since: Since::Start,
        tail_lines: Some(lines),
        previous,
    };
    Ok(fetch(&api, &pod, &container, &params(&container, &options, false)).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(pod: &str, ts: Option<&str>, text: &str) -> RawLine {
        RawLine {
            pod: pod.into(),
            container: "c".into(),
            timestamp: ts.map(|t| t.parse().unwrap()),
            text: text.into(),
        }
    }

    #[test]
    fn truncates_long_lines_on_a_char_boundary() {
        let long = "é".repeat(MAX_LINE_BYTES);
        let raw = parse_line("p", "c", long.as_bytes());
        assert!(raw.text.len() < MAX_LINE_BYTES + 32);
        assert!(raw.text.ends_with("[line truncated]"));
        assert_eq!(parse_line("p", "c", b"short\n").text, "short");
    }

    #[test]
    fn capped_reader_drops_the_tail_of_a_long_line() {
        let data = format!("{}\nnext\n", "x".repeat(1000));
        let mut reader = futures::io::BufReader::with_capacity(16, data.as_bytes());
        let mut buf = Vec::new();
        let n = futures::executor::block_on(read_line_capped(&mut reader, &mut buf, 100)).unwrap();
        assert_eq!(n, 1001);
        assert_eq!(buf.len(), 100);
        buf.clear();
        futures::executor::block_on(read_line_capped(&mut reader, &mut buf, 100)).unwrap();
        assert_eq!(buf, b"next\n");
    }

    #[test]
    fn splits_the_api_timestamp() {
        let (ts, text) = split_timestamp("2026-09-25T10:42:17.902123456Z {\"level\":\"info\"}");
        assert_eq!(
            ts.unwrap().to_string(),
            "2026-09-25T10:42:17.902123456Z".to_string()
        );
        assert_eq!(text, "{\"level\":\"info\"}");
        let (ts, text) = split_timestamp("ERROR: no timestamp here");
        assert!(ts.is_none());
        assert_eq!(text, "ERROR: no timestamp here");
    }

    #[test]
    fn merges_backlogs_by_time() {
        let a = vec![
            line("a", Some("2026-01-01T00:00:01Z"), "a1"),
            line("a", Some("2026-01-01T00:00:03Z"), "a3"),
        ];
        let b = vec![
            line("b", Some("2026-01-01T00:00:02Z"), "b2"),
            line("b", Some("2026-01-01T00:00:04Z"), "b4"),
        ];
        let c = vec![line("c", Some("2026-01-01T00:00:00Z"), "c0")];
        let merged: Vec<String> = merge_by_time(vec![a, b, c])
            .into_iter()
            .map(|l| l.text)
            .collect();
        assert_eq!(merged, ["c0", "a1", "b2", "a3", "b4"]);
    }

    #[test]
    fn untimed_lines_keep_their_place() {
        let a = vec![
            line("a", Some("2026-01-01T00:00:05Z"), "a5"),
            line("a", None, "a-cont"),
        ];
        let b = vec![line("b", Some("2026-01-01T00:00:06Z"), "b6")];
        let merged: Vec<String> = merge_by_time(vec![a, b])
            .into_iter()
            .map(|l| l.text)
            .collect();
        assert_eq!(merged, ["a5", "a-cont", "b6"]);
    }

    #[test]
    fn resume_skips_lines_already_delivered() {
        let mut resume = Resume::default();
        let t1: Timestamp = "2026-01-01T00:00:01.5Z".parse().unwrap();
        let t2: Timestamp = "2026-01-01T00:00:02Z".parse().unwrap();
        resume.record(Some(t1));
        resume.record(Some(t2));
        resume.record(Some(t2));
        let mut seen = 0;
        // The reconnect replays the whole second: t1 and both t2 lines are old.
        assert!(resume.is_duplicate(Some(t1), &mut seen));
        assert!(resume.is_duplicate(Some(t2), &mut seen));
        assert!(resume.is_duplicate(Some(t2), &mut seen));
        // A third line at t2 is new.
        assert!(!resume.is_duplicate(Some(t2), &mut seen));
        assert!(!resume.is_duplicate(None, &mut seen));
    }

    fn pod(value: serde_json::Value) -> Pod {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn selects_containers() {
        let p = pod(serde_json::json!({
            "spec": {
                "containers": [{"name": "app"}, {"name": "sidecar"}],
                "initContainers": [{"name": "migrate"}],
                "ephemeralContainers": [{"name": "debugger"}]
            }
        }));
        let containers = PodContainers::of(&p);
        assert_eq!(
            containers.select(&ContainerFilter::default()),
            ["app", "sidecar"]
        );
        assert_eq!(
            containers.select(&ContainerFilter {
                init: true,
                ephemeral: true,
                ..Default::default()
            }),
            ["migrate", "app", "sidecar", "debugger"]
        );
        assert_eq!(
            containers.select(&ContainerFilter {
                only: Some("debugger".into()),
                ..Default::default()
            }),
            ["debugger"]
        );
        assert!(
            containers
                .select(&ContainerFilter {
                    only: Some("nope".into()),
                    ..Default::default()
                })
                .is_empty()
        );
    }

    #[test]
    fn started_and_finished_containers() {
        let running = pod(serde_json::json!({
            "spec": {"containers": [{"name": "app"}]},
            "status": {"phase": "Running", "containerStatuses": [
                {"name": "app", "ready": true, "restartCount": 0, "image": "x", "imageID": "",
                 "state": {"running": {}}}
            ]}
        }));
        assert!(has_started(&running, "app"));
        assert_eq!(finished_reason(&running, "app"), None);

        let waiting = pod(serde_json::json!({
            "spec": {"containers": [{"name": "app"}]},
            "status": {"phase": "Pending", "containerStatuses": [
                {"name": "app", "ready": false, "restartCount": 0, "image": "x", "imageID": "",
                 "state": {"waiting": {"reason": "ContainerCreating"}}}
            ]}
        }));
        assert!(!has_started(&waiting, "app"));

        let done = pod(serde_json::json!({
            "spec": {"containers": [{"name": "app"}], "restartPolicy": "Never"},
            "status": {"phase": "Succeeded", "containerStatuses": [
                {"name": "app", "ready": false, "restartCount": 0, "image": "x", "imageID": "",
                 "state": {"terminated": {"exitCode": 0}}}
            ]}
        }));
        assert!(has_started(&done, "app"));
        assert_eq!(
            finished_reason(&done, "app").as_deref(),
            Some("exited with code 0")
        );

        // A crashlooping container (restartPolicy Always) isn't finished.
        let crashing = pod(serde_json::json!({
            "spec": {"containers": [{"name": "app"}]},
            "status": {"phase": "Running", "containerStatuses": [
                {"name": "app", "ready": false, "restartCount": 3, "image": "x", "imageID": "",
                 "state": {"terminated": {"exitCode": 1}}}
            ]}
        }));
        assert_eq!(finished_reason(&crashing, "app"), None);
    }

    /// Serves `body` as the answer to one request.
    async fn serve_once(body: &'static [u8]) -> kube::Client {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                socket.read_buf(&mut request).await.unwrap();
            }
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            socket.write_all(head.as_bytes()).await.unwrap();
            socket.write_all(body).await.unwrap();
        });
        kube::Client::try_from(kube::Config::new(url.parse().unwrap())).unwrap()
    }

    #[tokio::test]
    async fn a_finished_log_with_invalid_utf8_is_read() {
        let client = serve_once(
            b"2026-07-10T10:00:00Z caf\xe9 opened\n\
              2026-07-10T10:00:01Z \xff\xfe\x00\r\n\
              \n\
              2026-07-10T10:00:02Z last, no newline",
        )
        .await;
        let lines = fetch_all(
            client,
            "shop".into(),
            vec![("web".into(), "app".into())],
            false,
        )
        .await
        .unwrap();
        let texts: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "caf\u{fffd} opened",
                "\u{fffd}\u{fffd}\0",
                "",
                "last, no newline"
            ]
        );
        assert!(lines[0].timestamp.is_some());
    }
}
