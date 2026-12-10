//! A request for the logs view to show a container's previous (crashed) instance.
//!
//! `kubyl_logs` depends on this crate, so the inspector can't call it: it leaves the request
//! here ([`request_previous_logs`]) and the next logs view of the target takes it (a new one
//! when it starts, an open one at once). `kubyl_logs::open_previous` wraps it for other crates.

use std::time::{Duration, Instant};

use gpui::{App, Global};
use kubyl_core::ResourceRef;

/// How long a request waits for its view.
pub const PREVIOUS_LOGS_TTL: Duration = Duration::from_secs(5);

#[derive(Clone, Debug)]
pub struct PreviousLogsRequest {
    pub target: ResourceRef,
    /// Only this container; `None` keeps the view's choice.
    pub container: Option<String>,
    pub at: Instant,
}

/// The pending request (one at a time).
#[derive(Default)]
pub struct PendingPreviousLogs(pub Option<PreviousLogsRequest>);

impl Global for PendingPreviousLogs {}

/// Asks the next logs view of `target` to show the previous instance of `container`.
pub fn request_previous_logs(target: ResourceRef, container: Option<String>, cx: &mut App) {
    cx.set_global(PendingPreviousLogs(Some(PreviousLogsRequest {
        target,
        container,
        at: Instant::now(),
    })));
}

/// Takes the pending request when it is for `target` and still fresh.
pub fn take_previous_logs(target: &ResourceRef, cx: &mut App) -> Option<PreviousLogsRequest> {
    let pending = cx.try_global::<PendingPreviousLogs>()?.0.clone()?;
    if &pending.target != target {
        return None;
    }
    cx.set_global(PendingPreviousLogs(None));
    (pending.at.elapsed() <= PREVIOUS_LOGS_TTL).then_some(pending)
}
