//! `ViewKind::Logs`: the log view (board 2 · Live logs).
//!
//! Streams through [`crate::stream`] into a ring buffer and renders the lines that pass the
//! level, field and search filters in a variable-height [`gpui::list`] (wrapped lines and pretty
//! JSON span several rows) that follows the tail. The layout follows mockup 05:
//!
//! 1. a filter bar: pod chips (click to hide a pod's lines), level chips with counts, search
//!    (text or regex, case, filter to matches, "2 of 27"), field filters added by clicking JSON
//!    keys, the container and since menus;
//! 2. the volume histogram (errors in red, the rows in view highlighted, click to jump);
//! 3. the lines; 4. a footer with the stream status, the Follow / Timestamps / Wrap / Previous /
//!    JSON toggles, pause and export.
//!
//! Filtering is incremental: `visible` (level + field filters) and `rendered` (plus "filter to
//! matches") are seq lists maintained per pushed/evicted line, and the list state is spliced to
//! match, so a 100k-line buffer never rescans on new data.

use std::cell::Cell;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, FocusHandle, Focusable,
    FollowMode, FontWeight, HighlightStyle, Hsla, InteractiveText, IntoElement, KeyBinding,
    ListAlignment, ListOffset, ListState, MouseButton, MouseDownEvent, MouseMoveEvent, ScrollEvent,
    SharedString, StyledText, Subscription, Task, Window, actions, canvas, div, list, prelude::*,
    px, relative,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use jiff::tz::TimeZone;
use k8s_openapi::api::apps::v1::{DaemonSet, Deployment, ReplicaSet, StatefulSet};
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{Pod, Service};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector;
use kube::Api;
use kube::api::ListParams;
use kubyl_core::{
    ActionRegistry, ActionSpec, ClusterId, Notification, NotificationCenter, ResourceRef, TabView,
    Tone, ViewRequest,
};
use kubyl_explorer::log_request::PendingPreviousLogs;
use kubyl_kube::{ConnectionEvent, ConnectionManager};
use kubyl_resources::{ResourceStores, StoreHandle, StoreKey};
use kubyl_settings::Settings;
use kubyl_ui::{
    ActiveColors, Button, Chip, Colors, EmptyState, FilterChip, Icon, IconButton, IconName,
    LiveIndicator, dropdown_button, fonts, h_flex, sizes, truncate_middle, u, v_flex, view_bar,
    vsep,
};
use kubyl_ui_core::Rgb;

use crate::ansi::{AnsiColor, AnsiSpan};
use crate::histogram::Histogram;
use crate::json::{self, FieldFilter, Token};
use crate::level::{LogLevel, detect_level, is_continuation};
use crate::line::{LogLine, color_index, pod_color, short_pod_name};
use crate::ring::LogRingBuffer;
use crate::search::{MatchCursor, Search};
use crate::sessions::{SessionId, SessionKind, SessionRegistry};
use crate::settings::LogsSettings;
use crate::stream::{
    self, ContainerFilter, LogOptions, LogSource, PodContainers, RawLine, Since, StreamEvent,
};

/// Key context of the whole view (toolbars, search input and lines).
pub(crate) const CONTEXT: &str = "LogsView";
/// Key context of the lines list; single-letter keys live here so typing in the search input
/// doesn't trigger them.
pub(crate) const LIST_CONTEXT: &str = "LogList";

actions!(
    logs,
    [
        /// Freezes the view; the buffer keeps filling and a counter shows new lines.
        TogglePause,
        /// Scrolls to the newest line and follows again.
        JumpToBottom,
        JumpToTop,
        ToggleWrap,
        ToggleTimestamps,
        /// Streams new lines (`kubectl logs -f`).
        ToggleFollow,
        /// Shows the previous instance of each container (`--previous`).
        TogglePrevious,
        /// Raw → inline `key=value` → pretty JSON.
        CycleJson,
        ToggleRegex,
        ToggleCase,
        /// Shows only the lines that match the search.
        FilterToMatches,
        NextMatch,
        PreviousMatch,
        FocusSearch,
        FocusLines,
        ClearSelection,
        /// Copies the selected lines (or the current match).
        CopySelection,
        /// Asks the agent about the selected lines (or the current match).
        AskAgentAboutSelection,
        /// Copies every line passing the filters.
        CopyVisible,
        /// Saves the lines passing the filters to a file.
        DownloadVisible,
        /// Saves the complete log of every streamed container to a file.
        DownloadFull,
        /// Removes the level, field and search filters.
        ClearFilters,
        /// Reconnects every stream from scratch.
        Restart,
    ]
);

/// Registers the log view's actions (palette, with keys in the view's contexts).
pub(crate) fn init(cx: &mut App) {
    let list = Some(LIST_CONTEXT);
    let view = Some(CONTEXT);
    let search = format!("{CONTEXT} > Input");
    cx.bind_keys([
        KeyBinding::new("space", TogglePause, list),
        KeyBinding::new("f", ToggleFollow, list),
        KeyBinding::new("w", ToggleWrap, list),
        KeyBinding::new("t", ToggleTimestamps, list),
        KeyBinding::new("p", TogglePrevious, list),
        KeyBinding::new("shift-j", CycleJson, list),
        KeyBinding::new("m", FilterToMatches, list),
        KeyBinding::new("n", NextMatch, list),
        KeyBinding::new("shift-n", PreviousMatch, list),
        KeyBinding::new("/", FocusSearch, list),
        KeyBinding::new("end", JumpToBottom, list),
        KeyBinding::new("shift-g", JumpToBottom, list),
        KeyBinding::new("home", JumpToTop, list),
        KeyBinding::new("g g", JumpToTop, list),
        KeyBinding::new("escape", ClearSelection, list),
        kubyl_core::keys::binding("secondary-c", CopySelection, list, cx),
        KeyBinding::new("shift-a", AskAgentAboutSelection, list),
        kubyl_core::keys::binding("secondary-f", FocusSearch, view, cx),
        kubyl_core::keys::binding("secondary-shift-c", CopyVisible, view, cx),
        kubyl_core::keys::binding("secondary-s", DownloadVisible, view, cx),
        kubyl_core::keys::binding("secondary-shift-s", DownloadFull, view, cx),
        kubyl_core::keys::binding("alt-secondary-x", ToggleRegex, view, cx),
        kubyl_core::keys::binding("alt-secondary-c", ToggleCase, view, cx),
        kubyl_core::keys::binding("secondary-r", Restart, view, cx),
        KeyBinding::new("escape", FocusLines, Some(&search)),
    ]);
    let specs = [
        ActionSpec::new("Logs: Pause or Resume", TogglePause),
        ActionSpec::new("Logs: Jump to Newest Line", JumpToBottom),
        ActionSpec::new("Logs: Jump to Oldest Line", JumpToTop),
        ActionSpec::new("Logs: Toggle Follow", ToggleFollow),
        ActionSpec::new("Logs: Toggle Timestamps", ToggleTimestamps),
        ActionSpec::new("Logs: Toggle Wrap", ToggleWrap),
        ActionSpec::new("Logs: Toggle Previous Container", TogglePrevious),
        ActionSpec::new("Logs: Cycle JSON (raw, inline, pretty)", CycleJson),
        ActionSpec::new("Logs: Toggle Regex Search", ToggleRegex),
        ActionSpec::new("Logs: Toggle Case-Sensitive Search", ToggleCase),
        ActionSpec::new("Logs: Filter to Matches", FilterToMatches),
        ActionSpec::new("Logs: Next Match", NextMatch),
        ActionSpec::new("Logs: Previous Match", PreviousMatch),
        ActionSpec::new("Logs: Search", FocusSearch),
        ActionSpec::new("Logs: Copy Selected Lines", CopySelection),
        ActionSpec::new(
            "Logs: Ask Agent About Selected Lines",
            AskAgentAboutSelection,
        ),
        ActionSpec::new("Logs: Copy Visible Lines", CopyVisible),
        ActionSpec::new("Logs: Download Visible Lines…", DownloadVisible),
        ActionSpec::new("Logs: Download Full Log…", DownloadFull),
        ActionSpec::new("Logs: Clear Filters", ClearFilters),
        ActionSpec::new("Logs: Restart Stream", Restart),
    ];
    for mut spec in specs {
        // Listed in the palette whenever a log view has focus; keys are bound above.
        spec.context = view.map(SharedString::new_static);
        ActionRegistry::register(cx, spec);
    }
}

/// How JSON lines are shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JsonMode {
    Raw,
    /// `key=value` on one line, keys highlighted and clickable.
    Inline,
    /// Indented over several lines, keys highlighted and clickable.
    Pretty,
}

impl JsonMode {
    fn next(self) -> Self {
        match self {
            JsonMode::Raw => JsonMode::Inline,
            JsonMode::Inline => JsonMode::Pretty,
            JsonMode::Pretty => JsonMode::Raw,
        }
    }

    fn label(self) -> &'static str {
        match self {
            JsonMode::Raw => "Raw",
            JsonMode::Inline => "Inline",
            JsonMode::Pretty => "Pretty",
        }
    }
}

/// Where the stream starts: the last `n` lines, the last minutes, a point in time, or
/// everything.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SinceChoice {
    Tail(i64),
    Minutes(i64),
    Time(jiff::Timestamp),
    Everything,
}

impl SinceChoice {
    const MENU: [SinceChoice; 9] = [
        SinceChoice::Tail(100),
        SinceChoice::Tail(1000),
        SinceChoice::Tail(10_000),
        SinceChoice::Minutes(5),
        SinceChoice::Minutes(15),
        SinceChoice::Minutes(60),
        SinceChoice::Minutes(6 * 60),
        SinceChoice::Minutes(24 * 60),
        SinceChoice::Everything,
    ];

    /// The toolbar button: `last 1,000`, `since 15m`, `since 6h`, `everything`.
    pub fn label(self) -> String {
        match self {
            SinceChoice::Tail(n) => format!("last {}", thousands(n as u64)),
            SinceChoice::Minutes(m) if m >= 60 && m % 60 == 0 => format!("since {}h", m / 60),
            SinceChoice::Minutes(m) => format!("since {m}m"),
            SinceChoice::Time(t) => {
                let tz = TimeZone::system();
                let at = t.to_zoned(tz.clone());
                let today = jiff::Timestamp::now().to_zoned(tz).date();
                if at.date() == today {
                    format!("since {}", at.strftime("%H:%M"))
                } else {
                    format!("since {}", at.strftime("%m-%d %H:%M"))
                }
            }
            SinceChoice::Everything => "everything".into(),
        }
    }

    fn menu_label(self) -> String {
        match self {
            SinceChoice::Tail(n) => format!("Last {} lines", thousands(n as u64)),
            SinceChoice::Minutes(m) if m >= 60 && m % 60 == 0 => {
                format!("Last {} hour{}", m / 60, if m == 60 { "" } else { "s" })
            }
            SinceChoice::Minutes(m) => format!("Last {m} minutes"),
            SinceChoice::Time(_) => self.label(),
            SinceChoice::Everything => "Everything".into(),
        }
    }

    /// The stream options for this choice.
    pub fn options(self, follow: bool, previous: bool) -> LogOptions {
        let (since, tail_lines) = match self {
            SinceChoice::Tail(n) => (Since::Start, Some(n)),
            SinceChoice::Minutes(m) => (Since::Seconds(m * 60), None),
            SinceChoice::Time(t) => (Since::Time(t), None),
            SinceChoice::Everything => (Since::Start, None),
        };
        LogOptions {
            follow,
            since,
            tail_lines,
            previous,
        }
    }
}

/// Parses "since a time" input in the local time zone: `10:42`, `10:42:05`,
/// `2026-09-25 10:42` or an RFC 3339 timestamp.
pub fn parse_since_time(input: &str, tz: &TimeZone) -> Result<jiff::Timestamp, String> {
    let input = input.trim();
    if let Ok(timestamp) = input.parse::<jiff::Timestamp>() {
        return Ok(timestamp);
    }
    if let Ok(datetime) = input.parse::<jiff::civil::DateTime>() {
        return datetime
            .to_zoned(tz.clone())
            .map(|z| z.timestamp())
            .map_err(|e| e.to_string());
    }
    if let Ok(time) = input.parse::<jiff::civil::Time>() {
        let now = jiff::Timestamp::now().to_zoned(tz.clone());
        let mut at = now
            .date()
            .to_datetime(time)
            .to_zoned(tz.clone())
            .map_err(|e| e.to_string())?;
        // A time later than now means yesterday.
        if at.timestamp() > now.timestamp() {
            at = at.yesterday().map_err(|e| e.to_string())?;
        }
        return Ok(at.timestamp());
    }
    Err(format!(
        "{input:?} isn't a time (try 10:42 or 2026-09-25 10:42)"
    ))
}

/// `1284` → `1,284`.
pub fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[derive(Clone, Debug, PartialEq)]
enum Phase {
    NotConnected,
    Resolving,
    Streaming,
    /// Not following: everything was delivered.
    Done,
    /// Stopped from the Active Sessions panel.
    Stopped,
    Failed(String),
}

struct PodChip {
    name: SharedString,
    color_index: u8,
    gone: bool,
}

/// Most chips of deleted pods kept; with pod churn (rollouts, CronJobs) older ones drop off.
const MAX_GONE_CHIPS: usize = 20;

/// Drops the oldest gone chips beyond [`MAX_GONE_CHIPS`].
fn prune_gone_chips(pods: &mut Vec<PodChip>) {
    let mut excess = pods
        .iter()
        .filter(|p| p.gone)
        .count()
        .saturating_sub(MAX_GONE_CHIPS);
    pods.retain(|p| {
        if p.gone && excess > 0 {
            excess -= 1;
            false
        } else {
            true
        }
    });
}

/// Lines per second over the last few seconds.
#[derive(Default)]
struct RateMeter {
    samples: VecDeque<(Instant, usize)>,
}

impl RateMeter {
    const WINDOW: Duration = Duration::from_secs(5);

    fn add(&mut self, now: Instant, lines: usize) {
        self.samples.push_back((now, lines));
        self.trim(now);
    }

    fn trim(&mut self, now: Instant) {
        while let Some((at, _)) = self.samples.front() {
            if now.duration_since(*at) > Self::WINDOW {
                self.samples.pop_front();
            } else {
                break;
            }
        }
    }

    fn per_second(&mut self, now: Instant) -> f64 {
        self.trim(now);
        let total: usize = self.samples.iter().map(|(_, n)| n).sum();
        total as f64 / Self::WINDOW.as_secs_f64()
    }
}

/// What the resolve step learned about the source.
struct Resolved {
    source: LogSource,
    /// Container names across the source's pods, for the container menu.
    containers: PodContainers,
}

pub struct LogsView {
    focus: FocusHandle,
    list_focus: FocusHandle,
    request: ViewRequest,
    target: ResourceRef,
    /// `deployment`, `pod`… (singular, lowercase).
    kind: String,
    // Source and options.
    source: Option<LogSource>,
    containers: PodContainers,
    container_filter: ContainerFilter,
    since: SinceChoice,
    follow: bool,
    previous: bool,
    show_timestamps: bool,
    wrap: bool,
    /// How far messages are scrolled to the left while lines don't wrap (pixels).
    h_scroll: f32,
    /// Characters of the longest shown line: the horizontal range.
    longest: usize,
    /// `longest` may be too long (its line was evicted, paused or filtered out): recount.
    longest_stale: bool,
    /// Widths of the message column and of the list, measured while painting.
    message_width: Rc<Cell<f32>>,
    track_width: Rc<Cell<f32>>,
    /// A drag of the horizontal scrollbar: mouse x and scroll when it started.
    h_drag: Option<(f32, f32)>,
    json_mode: JsonMode,
    time_zone: TimeZone,
    // Lines and filters.
    ring: LogRingBuffer,
    pods: Vec<PodChip>,
    active_levels: [bool; LogLevel::ALL.len()],
    field_filters: Vec<FieldFilter>,
    /// Pods whose lines are hidden (their chip was clicked off).
    hidden_pods: HashSet<SharedString>,
    /// The volume histogram of the lines passing the filters, and what it was built from.
    histogram: Option<Histogram>,
    histogram_key: Option<(Option<u64>, Option<u64>, usize)>,
    histogram_at: Option<Instant>,
    histogram_scheduled: bool,
    _histogram_task: Option<Task<()>>,
    /// Per-level line counts over the whole buffer, kept incrementally.
    level_counts: [usize; LogLevel::ALL.len()],
    /// The last detected level per pod and container: stack-trace lines take it over.
    last_levels: HashMap<(SharedString, SharedString), LogLevel>,
    /// Seqs of lines passing the level and field filters, in ring order.
    visible: VecDeque<u64>,
    /// `visible` narrowed by "filter to matches": the rows of the list.
    rendered: VecDeque<u64>,
    /// Rows added to / evicted from `rendered` since the list state was last spliced.
    pending_appended: usize,
    pending_evicted: usize,
    // Search.
    search_input: Entity<InputState>,
    search: Option<Search>,
    search_error: Option<String>,
    search_regex: bool,
    search_case_sensitive: bool,
    filter_to_matches: bool,
    cursor: MatchCursor,
    // List.
    list_state: ListState,
    /// The rows while paused.
    frozen: Option<Vec<u64>>,
    /// The newest line when the view was paused: filter changes while paused show lines up
    /// to here.
    pause_limit: Option<u64>,
    paused_new_lines: u64,
    /// Selected lines: `(anchor, head)` seqs.
    selection: Option<(u64, u64)>,
    // Status.
    phase: Phase,
    last_error: Option<String>,
    reconnecting: HashSet<(SharedString, SharedString)>,
    /// The last "reconnecting" marker and its container: a repeat right after it counts up
    /// (`×3`) instead of adding a line.
    last_reconnect: Option<(u64, (SharedString, SharedString))>,
    /// How often a marker repeated, by seq (shown as `×N`).
    marker_repeats: HashMap<u64, usize>,
    rate: RateMeter,
    session_id: Option<SessionId>,
    session_status: Option<(SharedString, Tone)>,
    session_updated: Option<Instant>,
    /// Waits for the cluster to connect (a tab restored at startup).
    connect_subscription: Option<Subscription>,
    /// A Pod target's own watch (shared with the inspector's): says why it has no logs yet.
    pod_watch: Option<(StoreHandle, Subscription)>,
    _stream_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

/// A search for the next log view of a target ([`crate::open_filtered`]).
#[derive(Default)]
pub(crate) struct PendingSearch(pub Option<SearchRequest>);

#[derive(Clone)]
pub(crate) struct SearchRequest {
    pub target: ResourceRef,
    pub query: String,
    pub regex: bool,
    pub at: Instant,
}

impl gpui::Global for PendingSearch {}

/// How long a pending search waits for its view.
const PENDING_SEARCH_TTL: Duration = Duration::from_secs(5);

impl LogsView {
    pub fn new(target: Option<ResourceRef>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let has_target = target.is_some();
        let target = target.unwrap_or_else(|| {
            ResourceRef::object(
                ClusterId::new(""),
                kubyl_core::Gvr::new("", "v1", "pods"),
                None,
                String::new(),
            )
        });
        let kind = kind_label(&target.gvr.resource);
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        let settings = Settings::get::<LogsSettings>(cx).clone();
        let mut subscriptions = vec![cx.subscribe_in(
            &search_input,
            window,
            |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    let text = input.read(cx).value().to_string();
                    this.set_query(text, cx);
                }
                InputEvent::PressEnter { shift, .. } => {
                    if *shift {
                        this.go_to_match(false, window, cx);
                    } else {
                        this.go_to_match(true, window, cx);
                    }
                }
                _ => {}
            },
        )];
        subscriptions.push(cx.on_release(|this, cx| {
            // The tab was closed: drop the session row too (the stream task stops when `this`
            // is dropped, since only this view holds it).
            if let Some(id) = this.session_id.take() {
                SessionRegistry::remove(cx, id);
            }
        }));

        let list_state = ListState::new(0, ListAlignment::Top, px(1000.0));
        if settings.follow {
            list_state.set_follow_mode(FollowMode::Tail);
        }
        let mut this = Self {
            focus: cx.focus_handle(),
            list_focus: cx.focus_handle(),
            request: ViewRequest::for_resource(kubyl_core::ViewKind::Logs, target.clone()),
            target,
            kind,
            source: None,
            containers: PodContainers::default(),
            container_filter: ContainerFilter::default(),
            since: SinceChoice::Tail(settings.tail_lines.max(1)),
            follow: settings.follow,
            previous: false,
            show_timestamps: settings.timestamps,
            wrap: settings.wrap,
            h_scroll: 0.0,
            longest: 0,
            longest_stale: false,
            message_width: Rc::new(Cell::new(0.0)),
            track_width: Rc::new(Cell::new(0.0)),
            h_drag: None,
            json_mode: JsonMode::Raw,
            time_zone: TimeZone::system(),
            ring: LogRingBuffer::new(settings.ring_buffer_lines),
            pods: Vec::new(),
            active_levels: [true; LogLevel::ALL.len()],
            field_filters: Vec::new(),
            hidden_pods: HashSet::new(),
            histogram: None,
            histogram_key: None,
            histogram_at: None,
            histogram_scheduled: false,
            _histogram_task: None,
            level_counts: [0; LogLevel::ALL.len()],
            last_levels: HashMap::new(),
            visible: VecDeque::new(),
            rendered: VecDeque::new(),
            pending_appended: 0,
            pending_evicted: 0,
            search_input,
            search: None,
            search_error: None,
            search_regex: false,
            search_case_sensitive: false,
            filter_to_matches: false,
            cursor: MatchCursor::default(),
            list_state,
            frozen: None,
            pause_limit: None,
            paused_new_lines: 0,
            selection: None,
            phase: Phase::Resolving,
            last_error: None,
            reconnecting: HashSet::new(),
            last_reconnect: None,
            marker_repeats: HashMap::new(),
            rate: RateMeter::default(),
            session_id: None,
            session_status: None,
            session_updated: None,
            connect_subscription: None,
            pod_watch: None,
            _stream_task: None,
            _subscriptions: subscriptions,
        };
        if has_target && this.target.gvr.resource == "pods" {
            this.watch_pod(cx);
        }
        if has_target {
            this.take_previous_request(cx);
            this.start(cx);
        } else {
            this.phase = Phase::Failed("nothing to show".into());
        }
        this.take_pending_search(window, cx);
        // `logs.ansi_colors` applies to open views.
        this._subscriptions
            .push(cx.observe_global::<Settings>(|_, cx| cx.notify()));
        // An open view switches when asked for the previous instance (the crash card).
        this._subscriptions
            .push(cx.observe_global::<PendingPreviousLogs>(|this, cx| {
                if this.take_previous_request(cx) {
                    this.restart(cx);
                }
            }));
        this
    }

    /// Watches the target pod (one object, by field selector) for its scheduling and
    /// container states.
    fn watch_pod(&mut self, cx: &mut Context<Self>) {
        let Some(name) = self.target.name.clone() else {
            return;
        };
        let key = StoreKey::new(
            self.target.cluster.clone(),
            self.target.gvr.clone(),
            self.target.namespace.clone(),
        )
        .fields(format!("metadata.name={name}"));
        let handle = ResourceStores::acquire(cx, key);
        let subscription = cx.observe(handle.entity(), |_, _, cx| cx.notify());
        self.pod_watch = Some((handle, subscription));
    }

    /// Why the target pod's containers (the picked one) have no logs yet: `(reason, message)`
    /// while it isn't scheduled or its containers wait and never ran, and no line arrived.
    fn not_started(&self, cx: &App) -> Option<(String, String)> {
        if !self.ring.is_empty() {
            return None;
        }
        let pod = self.target_pod(cx)?;
        crate::waiting::not_started(&pod, self.container_filter.only.as_deref())
    }

    /// Whether the target pod's container (the picked one) is in `CrashLoopBackOff` while its
    /// live stream is followed: the stream is down until the next restart.
    fn backing_off(&self, cx: &App) -> bool {
        !self.previous
            && self.target_pod(cx).is_some_and(|pod| {
                crate::waiting::backing_off(&pod, self.container_filter.only.as_deref())
            })
    }

    /// The target pod, when the view watches one.
    fn target_pod(&self, cx: &App) -> Option<std::sync::Arc<serde_json::Value>> {
        let (handle, _) = self.pod_watch.as_ref()?;
        handle
            .read(cx)
            .get(&kubyl_resources::object_key(
                self.target.namespace.as_deref(),
                self.target.name.as_deref().unwrap_or_default(),
            ))
            .cloned()
    }

    /// Applies a request for the previous instance ([`crate::open_previous`]); whether it
    /// changed the options.
    fn take_previous_request(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(request) = kubyl_explorer::log_request::take_previous_logs(&self.target, cx)
        else {
            return false;
        };
        let before = (self.previous, self.container_filter.clone());
        self.previous = true;
        if let Some(container) = request.container {
            self.container_filter.only = Some(container);
        }
        (self.previous, self.container_filter.clone()) != before
    }

    /// Applies a search that [`crate::open_filtered`] left for this view: the query, with only
    /// matching lines shown.
    fn take_pending_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = cx.try_global::<PendingSearch>() else {
            return;
        };
        let Some(request) = pending.0.clone() else {
            return;
        };
        if request.target != self.target {
            return;
        }
        cx.set_global(PendingSearch(None));
        // A request whose tab never opened (an existing tab was focused instead) goes stale.
        if request.at.elapsed() > PENDING_SEARCH_TTL {
            return;
        }
        let query = request.query;
        self.search_input
            .update(cx, |input, cx| input.set_value(query.clone(), window, cx));
        self.search_regex = request.regex;
        self.filter_to_matches = true;
        self.set_query(query, cx);
        self.rebuild_rendered();
    }

    fn is_selector_source(&self) -> bool {
        matches!(self.source, Some(LogSource::Selector { .. }))
    }

    // ----- Streaming -----

    fn options(&self) -> LogOptions {
        self.since.options(self.follow, self.previous)
    }

    /// Drops the lines and every derived structure (before a restart with new options).
    fn clear_lines(&mut self, cx: &mut Context<Self>) {
        let capacity = Settings::get::<LogsSettings>(cx).ring_buffer_lines;
        self.ring = LogRingBuffer::new(capacity);
        self.level_counts = [0; LogLevel::ALL.len()];
        self.last_levels.clear();
        self.visible.clear();
        self.rendered.clear();
        self.pending_appended = 0;
        self.pending_evicted = 0;
        self.cursor = MatchCursor::default();
        self.frozen = None;
        self.pause_limit = None;
        self.paused_new_lines = 0;
        self.selection = None;
        self.reconnecting.clear();
        self.last_reconnect = None;
        self.marker_repeats.clear();
        self.last_error = None;
        self.rate = RateMeter::default();
        self.pods.clear();
        self.longest = 0;
        self.longest_stale = false;
        self.h_scroll = 0.0;
        self.list_state.reset(0);
        if self.follow {
            self.list_state.set_follow_mode(FollowMode::Tail);
        }
    }

    /// Stops the current stream and starts again with the current options.
    fn restart(&mut self, cx: &mut Context<Self>) {
        self._stream_task = None;
        self.clear_lines(cx);
        self.start(cx);
        cx.notify();
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        let Some(client) = ConnectionManager::global(cx)
            .read(cx)
            .client(&self.target.cluster)
        else {
            self.phase = Phase::NotConnected;
            self.wait_for_cluster(cx);
            return;
        };
        self.connect_subscription = None;
        self.phase = Phase::Resolving;
        let namespace = self.target.namespace.clone().unwrap_or_default();
        let resource = self.target.gvr.resource.clone();
        let name = self.target.name.clone().unwrap_or_default();
        let known = self.source.clone();
        let options = self.options();
        let filter = self.container_filter.clone();
        self.ensure_session(cx);

        let (tx, mut rx) = mpsc::unbounded();
        let resolve_client = client.clone();
        let resolve_namespace = namespace.clone();
        let resolve_task = known.is_none().then(|| {
            kubyl_core::spawn_kube(cx, async move {
                resolve(resolve_client, &resolve_namespace, &resource, &name).await
            })
        });
        self._stream_task = Some(cx.spawn(async move |this, cx| {
            let source = match resolve_task {
                None => known.expect("known when not resolving"),
                Some(task) => match task.await {
                    Ok(resolved) => {
                        let source = resolved.source.clone();
                        let alive = this
                            .update(cx, |this, cx| this.set_resolved(resolved, cx))
                            .is_ok();
                        if !alive {
                            return;
                        }
                        source
                    }
                    Err(err) => {
                        this.update(cx, |this, cx| {
                            this.phase = Phase::Failed(format!("{err:#}"));
                            this.update_session(true, cx);
                            cx.notify();
                        })
                        .ok();
                        return;
                    }
                },
            };
            // Kept alive for as long as this loop runs; dropping it aborts the stream.
            let _run = cx.update(|cx| {
                kubyl_core::spawn_kube(cx, async move {
                    stream::run(client, namespace, source, filter, options, tx).await
                })
            });
            if this
                .update(cx, |this, cx| {
                    this.phase = Phase::Streaming;
                    cx.notify();
                })
                .is_err()
            {
                return;
            }
            while let Some(first) = rx.next().await {
                let mut batch = vec![first];
                while let Ok(event) = rx.try_recv() {
                    batch.push(event);
                    if batch.len() > 2000 {
                        break;
                    }
                }
                if this
                    .update(cx, |this, cx| this.apply_events(batch, cx))
                    .is_err()
                {
                    return;
                }
                // Batches updates at ~60 Hz so high-volume streams don't re-render per line.
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
            }
        }));
    }

    /// Connects the cluster (a tab restored at startup opens before it) and starts streaming
    /// once it is up.
    fn wait_for_cluster(&mut self, cx: &mut Context<Self>) {
        if self.connect_subscription.is_some() {
            return;
        }
        let manager = ConnectionManager::global(cx);
        let cluster = self.target.cluster.clone();
        manager.update(cx, |manager, cx| manager.ensure_connected(&cluster, cx));
        self.connect_subscription = Some(cx.subscribe(
            &manager,
            move |this, manager, event: &ConnectionEvent, cx| {
                if let ConnectionEvent::StateChanged(id) = event
                    && *id == cluster
                    && manager.read(cx).state(id).is_connected()
                    && this.phase == Phase::NotConnected
                {
                    this.start(cx);
                    cx.notify();
                }
            },
        ));
    }

    fn set_resolved(&mut self, resolved: Resolved, cx: &mut Context<Self>) {
        self.source = Some(resolved.source);
        self.containers = resolved.containers;
        cx.notify();
    }

    fn set_selector(&mut self, selector: String, cx: &mut Context<Self>) {
        if selector.is_empty() || !self.is_selector_source() {
            return;
        }
        if self.source
            == Some(LogSource::Selector {
                label_selector: selector.clone(),
            })
        {
            return;
        }
        self.source = Some(LogSource::Selector {
            label_selector: selector,
        });
        self.restart(cx);
    }

    fn ensure_session(&mut self, cx: &mut Context<Self>) {
        if self.session_id.is_some() {
            return;
        }
        let weak = cx.weak_entity();
        let title = format!(
            "logs · {}/{}",
            self.kind,
            self.target.name.clone().unwrap_or_default()
        );
        let subtitle: SharedString = self.target.namespace.clone().unwrap_or_default().into();
        let id = SessionRegistry::add(
            cx,
            SessionKind::Logs,
            title,
            subtitle,
            "connecting…",
            Tone::Info,
            move |cx| {
                // Dropping the stream task drops the Tokio task it holds (the task-drop rule).
                weak.update(cx, |this, cx| {
                    this._stream_task = None;
                    this.session_id = None;
                    this.session_status = None;
                    this.phase = Phase::Stopped;
                    cx.notify();
                })
                .ok();
            },
        );
        self.session_id = Some(id);
    }

    /// Pushes the status to the Active Sessions row when it changed (at most once a second
    /// for rate-only changes, unless `force`).
    fn update_session(&mut self, force: bool, cx: &mut Context<Self>) {
        let Some(id) = self.session_id else { return };
        let now = Instant::now();
        let (label, tone) = self.status_line(now);
        let status = (label, tone);
        let tone_changed = self.session_status.as_ref().map(|s| s.1) != Some(tone);
        let due = self
            .session_updated
            .is_none_or(|at| now.duration_since(at) >= Duration::from_secs(1));
        if self.session_status.as_ref() != Some(&status) && (force || tone_changed || due) {
            SessionRegistry::set_status(cx, id, status.0.clone(), status.1);
            self.session_status = Some(status);
            self.session_updated = Some(now);
        }
    }

    /// `streaming · 3 pods · 1,284 lines · 42/s` and its tone.
    fn status_line(&mut self, now: Instant) -> (SharedString, Tone) {
        let pods = self.pods.iter().filter(|p| !p.gone).count();
        let pods = match pods {
            1 => "1 pod".to_string(),
            n => format!("{n} pods"),
        };
        let lines = format!("{} lines", thousands(self.ring.len() as u64));
        let (state, tone) = match &self.phase {
            Phase::NotConnected => ("not connected".to_string(), Tone::Muted),
            Phase::Resolving => ("connecting…".to_string(), Tone::Info),
            Phase::Stopped => ("stopped".to_string(), Tone::Muted),
            Phase::Failed(err) => (format!("error: {err}"), Tone::Bad),
            Phase::Done => ("complete".to_string(), Tone::Muted),
            Phase::Streaming if !self.reconnecting.is_empty() => (
                format!("{} reconnecting", self.reconnecting.len()),
                Tone::Warning,
            ),
            Phase::Streaming if !self.follow || self.previous => {
                ("loading".to_string(), Tone::Info)
            }
            Phase::Streaming => ("streaming".to_string(), Tone::Good),
        };
        let mut parts = vec![state, pods, lines];
        if matches!(self.phase, Phase::Streaming) && self.follow && !self.previous {
            parts.push(format!("{:.0}/s", self.rate.per_second(now)));
        }
        if self.ring.evicted() > 0 {
            parts.push(format!("{} dropped", thousands(self.ring.evicted())));
        }
        (parts.join(" · ").into(), tone)
    }

    fn apply_events(&mut self, events: Vec<StreamEvent>, cx: &mut Context<Self>) {
        let backing_off = self.backing_off(cx);
        let mut appended = 0usize;
        let mut force_session = false;
        for event in events {
            match event {
                StreamEvent::Lines(lines) => {
                    appended += lines.len();
                    for line in lines {
                        self.push_raw(line);
                    }
                }
                StreamEvent::PodJoined {
                    pod,
                    containers,
                    initial,
                } => {
                    let pod: SharedString = pod.into();
                    match self.pods.iter_mut().find(|p| p.name == pod) {
                        Some(chip) => chip.gone = false,
                        None => self.pods.push(PodChip {
                            color_index: color_index(&pod),
                            name: pod.clone(),
                            gone: false,
                        }),
                    }
                    for container in containers {
                        if !self.containers.all().contains(&container) {
                            self.containers.regular.push(container);
                        }
                    }
                    if !initial {
                        self.push_marker(pod.clone(), format!("── {pod} joined ──"));
                    }
                    force_session = true;
                }
                StreamEvent::PodGone(pod) => {
                    let pod: SharedString = pod.into();
                    if let Some(chip) = self.pods.iter_mut().find(|p| p.name == pod) {
                        chip.gone = true;
                    }
                    prune_gone_chips(&mut self.pods);
                    self.reconnecting.retain(|(p, _)| p != &pod);
                    self.push_marker(pod.clone(), format!("── {pod} deleted ──"));
                    force_session = true;
                }
                StreamEvent::Connected { pod, container } => {
                    self.reconnecting.remove(&(pod.into(), container.into()));
                    force_session = true;
                }
                StreamEvent::Reconnecting {
                    pod,
                    container,
                    error,
                } => {
                    let key: (SharedString, SharedString) = (pod.into(), container.into());
                    // One marker per outage, not one per retry.
                    if self.reconnecting.insert(key.clone()) {
                        let last_seq = self
                            .ring
                            .len()
                            .checked_sub(1)
                            .and_then(|ix| self.ring.get(ix))
                            .map(|line| line.seq);
                        match &self.last_reconnect {
                            // Nothing since the last outage of this container: count it.
                            Some((seq, last)) if Some(*seq) == last_seq && *last == key => {
                                *self.marker_repeats.entry(*seq).or_insert(1) += 1;
                            }
                            _ => {
                                let text = if backing_off {
                                    format!("── {}/{} restarting (back-off) ──", key.0, key.1)
                                } else {
                                    let reason =
                                        error.map(|e| format!(": {e}")).unwrap_or_default();
                                    format!("── {}/{} reconnecting{reason} ──", key.0, key.1)
                                };
                                self.push_marker(key.0.clone(), text);
                                let seq = self.ring.get(self.ring.len() - 1).map(|l| l.seq);
                                self.last_reconnect = seq.map(|seq| (seq, key.clone()));
                            }
                        }
                    }
                    force_session = true;
                }
                StreamEvent::Ended {
                    pod,
                    container,
                    reason,
                } => {
                    let pod: SharedString = pod.into();
                    self.reconnecting
                        .remove(&(pod.clone(), container.clone().into()));
                    self.push_marker(pod.clone(), format!("── {pod}/{container} {reason} ──"));
                    force_session = true;
                }
                StreamEvent::Done => {
                    self.phase = Phase::Done;
                    force_session = true;
                }
                StreamEvent::Error(message) => {
                    self.last_error = Some(message);
                }
            }
        }
        if appended > 0 {
            self.rate.add(Instant::now(), appended);
        }
        if self.frozen.is_some() {
            self.paused_new_lines += appended as u64;
        }
        self.sync_list();
        self.update_session(force_session, cx);
        cx.notify();
    }

    fn push_raw(&mut self, raw: RawLine) {
        let pod: SharedString = raw.pod.into();
        let container: SharedString = raw.container.into();
        let level = match detect_level(&raw.text) {
            // A stack trace belongs to the line before it (ERROR filters keep the trace).
            LogLevel::Unknown if is_continuation(&raw.text) => self
                .last_levels
                .get(&(pod.clone(), container.clone()))
                .copied()
                .unwrap_or(LogLevel::Unknown),
            level => {
                self.last_levels
                    .insert((pod.clone(), container.clone()), level);
                level
            }
        };
        let search_match = self.search.as_ref().is_some_and(|s| s.matches(&raw.text));
        let passes_fields = !self.hidden_pods.contains(&pod)
            && self.field_filters.iter().all(|f| f.matches(&raw.text));
        let (timestamp, text, spans) = (raw.timestamp, raw.text, raw.spans);
        let (seq, evicted) = self.ring.push_with(|seq| LogLine {
            spans,
            ..LogLine::with_level(seq, pod, container, timestamp, text, level)
        });
        self.level_counts[level_index(level)] += 1;
        self.after_push(evicted);
        if self.active_levels[level_index(level)] && passes_fields {
            self.add_visible(seq, search_match);
        }
    }

    fn push_marker(&mut self, pod: SharedString, message: String) {
        let (seq, evicted) = self
            .ring
            .push_with(|seq| LogLine::marker(seq, pod, SharedString::default(), message));
        self.after_push(evicted);
        self.add_visible(seq, false);
    }

    /// Keeps the derived structures in sync with a line the ring evicted.
    fn after_push(&mut self, evicted: Option<LogLine>) {
        let Some(evicted) = evicted else { return };
        self.marker_repeats.remove(&evicted.seq);
        if !evicted.marker {
            self.level_counts[level_index(evicted.level)] -= 1;
        }
        if self.visible.front() == Some(&evicted.seq) {
            self.visible.pop_front();
        }
        if self.rendered.front() == Some(&evicted.seq) {
            if evicted.text.chars().count() >= self.longest {
                self.longest_stale = true;
            }
            self.rendered.pop_front();
            self.pending_evicted += 1;
        }
        self.cursor.remove_front_if(evicted.seq);
        if let Some((anchor, head)) = self.selection {
            let front = evicted.seq + 1;
            if anchor.max(head) < front {
                self.selection = None;
            } else {
                self.selection = Some((anchor.max(front), head.max(front)));
            }
        }
    }

    fn add_visible(&mut self, seq: u64, search_match: bool) {
        self.visible.push_back(seq);
        if search_match {
            self.cursor.push_back(seq);
        }
        let restrict = self.filter_to_matches && self.search.is_some();
        if !restrict || search_match {
            // While paused, new rows aren't shown.
            if self.frozen.is_none()
                && let Some(line) = self.ring.get_by_seq(seq)
            {
                self.longest = self.longest.max(line.text.chars().count());
            }
            self.rendered.push_back(seq);
            self.pending_appended += 1;
        }
    }

    /// Splices the list state to match `rendered` after a batch (unless paused).
    fn sync_list(&mut self) {
        let (appended, evicted) = (self.pending_appended, self.pending_evicted);
        self.pending_appended = 0;
        self.pending_evicted = 0;
        if self.frozen.is_some() {
            return;
        }
        let old = self.list_state.item_count();
        // Rows can be added and evicted within one batch; only rows the list knew about are
        // removed from its front.
        let evict_old = evicted.min(old);
        let evict_new = evicted - evict_old;
        if evict_old > 0 {
            self.list_state.splice(0..evict_old, 0);
        }
        let add = appended.saturating_sub(evict_new);
        let count = self.list_state.item_count();
        if add > 0 {
            self.list_state.splice(count..count, add);
        }
        if self.list_state.item_count() != self.rendered.len() {
            // Shouldn't happen; recover rather than render wrong rows.
            self.list_state.reset(self.rendered.len());
        }
    }

    // ----- Filters -----

    fn set_query(&mut self, query: String, cx: &mut Context<Self>) {
        self.search_error = None;
        if query.is_empty() {
            self.search = None;
        } else {
            match Search::new(&query, self.search_regex, self.search_case_sensitive) {
                Ok(search) => self.search = Some(search),
                Err(err) => {
                    self.search = None;
                    self.search_error = Some(err);
                }
            }
        }
        self.rebuild_matches();
        if self.filter_to_matches {
            self.rebuild_rendered();
        }
        cx.notify();
    }

    fn refresh_query(&mut self, cx: &mut Context<Self>) {
        let text = self.search_input.read(cx).value().to_string();
        self.set_query(text, cx);
    }

    /// Recomputes the match set from `visible` (the query or a filter changed).
    fn rebuild_matches(&mut self) {
        let matches = match &self.search {
            Some(search) => self
                .visible
                .iter()
                .filter_map(|&seq| self.ring.get_by_seq(seq))
                .filter(|l| !l.marker && search.matches(&l.text))
                .map(|l| l.seq)
                .collect(),
            None => Vec::new(),
        };
        self.cursor.set_matches(matches);
    }

    /// Recomputes `rendered` from `visible` and resets the list, keeping the top row in view.
    fn rebuild_rendered(&mut self) {
        let top_seq = self.top_seq();
        self.rendered = if self.filter_to_matches
            && let Some(search) = &self.search
        {
            self.visible
                .iter()
                .copied()
                .filter(|&seq| {
                    self.ring
                        .get_by_seq(seq)
                        .is_some_and(|l| !l.marker && search.matches(&l.text))
                })
                .collect()
        } else {
            self.visible.clone()
        };
        self.longest_stale = true;
        self.pending_appended = 0;
        self.pending_evicted = 0;
        if self.frozen.is_some() {
            // Paused: filter the paused lines again, but keep newer ones out.
            let last = self.pause_limit;
            let rows: Vec<u64> = self
                .rendered
                .iter()
                .copied()
                .filter(|seq| last.is_some_and(|last| *seq <= last))
                .collect();
            self.list_state.reset(rows.len());
            self.frozen = Some(rows);
            return;
        }
        self.list_state.reset(self.rendered.len());
        if self.follow && !self.previous {
            self.list_state.set_follow_mode(FollowMode::Tail);
        } else if let Some(seq) = top_seq {
            let ix = match self.rendered.binary_search(&seq) {
                Ok(ix) | Err(ix) => ix,
            };
            self.list_state.scroll_to(ListOffset {
                item_ix: ix,
                offset_in_item: px(0.0),
            });
        }
    }

    /// Recomputes `visible` (levels or field filters changed), then matches and rows.
    fn rebuild_visible(&mut self) {
        self.visible = self
            .ring
            .iter()
            .filter(|line| {
                line.marker
                    || (self.active_levels[level_index(line.level)]
                        && !self.hidden_pods.contains(&line.pod)
                        && self.field_filters.iter().all(|f| f.matches(&line.text)))
            })
            .map(|line| line.seq)
            .collect();
        self.rebuild_matches();
        self.rebuild_rendered();
    }

    fn top_seq(&self) -> Option<u64> {
        let ix = self.list_state.logical_scroll_top().item_ix;
        self.row_seq(ix)
    }

    fn toggle_level(&mut self, level: LogLevel, cx: &mut Context<Self>) {
        self.active_levels[level_index(level)] ^= true;
        self.rebuild_visible();
        cx.notify();
    }

    fn toggle_pod(&mut self, pod: &SharedString, cx: &mut Context<Self>) {
        if !self.hidden_pods.remove(pod) {
            self.hidden_pods.insert(pod.clone());
        }
        self.rebuild_visible();
        cx.notify();
    }

    fn add_field_filter(&mut self, filter: FieldFilter, cx: &mut Context<Self>) {
        if !self.field_filters.contains(&filter) {
            self.field_filters.push(filter);
            self.rebuild_visible();
            cx.notify();
        }
    }

    fn remove_field_filter(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.field_filters.len() {
            self.field_filters.remove(ix);
            self.rebuild_visible();
            cx.notify();
        }
    }

    fn clear_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.active_levels = [true; LogLevel::ALL.len()];
        self.field_filters.clear();
        self.hidden_pods.clear();
        self.filter_to_matches = false;
        self.search_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.search = None;
        self.rebuild_visible();
        cx.notify();
    }

    // ----- Navigation, pause, selection -----

    fn row_count(&self) -> usize {
        self.frozen
            .as_ref()
            .map_or(self.rendered.len(), |rows| rows.len())
    }

    fn row_seq(&self, ix: usize) -> Option<u64> {
        match &self.frozen {
            Some(rows) => rows.get(ix).copied(),
            None => self.rendered.get(ix).copied(),
        }
    }

    fn row_of_seq(&self, seq: u64) -> Option<usize> {
        match &self.frozen {
            Some(rows) => rows.binary_search(&seq).ok(),
            None => self.rendered.binary_search(&seq).ok(),
        }
    }

    fn go_to_match(&mut self, forward: bool, _: &mut Window, cx: &mut Context<Self>) {
        let seq = if forward {
            self.cursor.go_next()
        } else {
            self.cursor.go_prev()
        };
        if let Some(seq) = seq
            && let Some(ix) = self.row_of_seq(seq)
        {
            self.list_state.pause_following_tail();
            self.list_state.scroll_to_reveal_item(ix);
        }
        cx.notify();
    }

    fn toggle_pause(&mut self, cx: &mut Context<Self>) {
        self.longest_stale = true;
        if self.frozen.take().is_some() {
            self.pause_limit = None;
            self.paused_new_lines = 0;
            self.list_state.reset(self.rendered.len());
            if self.follow {
                self.list_state.set_follow_mode(FollowMode::Tail);
            }
        } else {
            self.frozen = Some(self.rendered.iter().copied().collect());
            self.pause_limit = self.ring.iter().last().map(|line| line.seq);
        }
        cx.notify();
    }

    fn jump_to_bottom(&mut self, cx: &mut Context<Self>) {
        if self.frozen.is_some() {
            self.toggle_pause(cx);
        }
        self.list_state.scroll_to_end();
        if self.follow {
            self.list_state.set_follow_mode(FollowMode::Tail);
        }
        cx.notify();
    }

    fn jump_to_top(&mut self, cx: &mut Context<Self>) {
        self.list_state.pause_following_tail();
        self.list_state.scroll_to(ListOffset {
            item_ix: 0,
            offset_in_item: px(0.0),
        });
        cx.notify();
    }

    fn select_row(&mut self, seq: u64, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.selection = match (extend, self.selection) {
            (true, Some((anchor, _))) => Some((anchor, seq)),
            _ => Some((seq, seq)),
        };
        self.list_focus.focus(window, cx);
        cx.notify();
    }

    fn is_selected(&self, seq: u64) -> bool {
        self.selection
            .is_some_and(|(a, b)| (a.min(b)..=a.max(b)).contains(&seq))
    }

    /// Whether lines come from several pods (show the pod column) or containers.
    fn multi_pod(&self) -> bool {
        self.pods.len() > 1 || self.is_selector_source()
    }

    fn multi_container(&self) -> bool {
        self.containers.select(&self.container_filter).len() > 1
    }

    /// A line as text for copy and download: `[timestamp] [pod/container] text`.
    fn line_text(&self, line: &LogLine) -> String {
        let mut out = String::new();
        if let Some(ts) = line.timestamp
            && self.show_timestamps
        {
            out.push_str(&ts.to_string());
            out.push(' ');
        }
        if !line.marker && (self.multi_pod() || self.multi_container()) {
            out.push_str(&line.pod);
            if !line.container.is_empty() {
                out.push('/');
                out.push_str(&line.container);
            }
            out.push(' ');
        }
        out.push_str(&line.text);
        out
    }

    fn copy_selection(&mut self, cx: &mut Context<Self>) {
        let text = self.selected_text();
        if text.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    /// Sends the selected lines (or the current one) to the agent panel (`kubyl_agent`).
    fn ask_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.selected_text();
        if text.is_empty() {
            return;
        }
        let lines = text.lines().count();
        let target = &self.target;
        let object = match (&target.namespace, &target.name) {
            (Some(ns), Some(name)) => format!("{ns}/{name}"),
            (None, Some(name)) => name.clone(),
            _ => target.gvr.resource.clone(),
        };
        let label = if lines == 1 {
            format!("1 log line of {object}")
        } else {
            format!("{lines} log lines of {object}")
        };
        let uri = format!(
            "kubyl://{}/logs/{}/{}",
            target.cluster, target.gvr.resource, object
        );
        window.dispatch_action(
            Box::new(kubyl_core::actions::AskAgent {
                cluster: target.cluster.clone(),
                label,
                uri,
                text: format!("Log lines of {} {object}:\n{text}", target.gvr.resource),
            }),
            cx,
        );
    }

    /// The selected lines (or the current line) as shown, joined by newlines.
    fn selected_text(&self) -> String {
        let seqs: Vec<u64> = match self.selection {
            Some((a, b)) => {
                let range = a.min(b)..=a.max(b);
                (0..self.row_count())
                    .filter_map(|ix| self.row_seq(ix))
                    .filter(|seq| range.contains(seq))
                    .collect()
            }
            None => self.cursor.current_line().into_iter().collect(),
        };
        seqs.iter()
            .filter_map(|&seq| self.ring.get_by_seq(seq))
            .map(|line| self.line_text(line))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn visible_text(&self) -> String {
        (0..self.row_count())
            .filter_map(|ix| self.row_seq(ix))
            .filter_map(|seq| self.ring.get_by_seq(seq))
            .map(|line| self.line_text(line))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn file_name(&self) -> String {
        let name = self.target.name.clone().unwrap_or_else(|| "logs".into());
        format!("{name}.log")
    }

    /// Asks for a path and writes `contents` (produced on the background executor) there.
    fn save(&mut self, contents: Task<Result<String, String>>, cx: &mut Context<Self>) {
        let directory = dirs::download_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("."));
        let path = cx.prompt_for_new_path(&directory, Some(&self.file_name()));
        cx.spawn(async move |_, cx| {
            let Ok(Ok(Some(path))) = path.await else {
                return;
            };
            let result = match contents.await {
                Ok(text) => {
                    let lines = text.lines().count();
                    let target = path.clone();
                    cx.background_executor()
                        .spawn(async move { std::fs::write(&target, text) })
                        .await
                        .map(|_| lines)
                        .map_err(|e| e.to_string())
                }
                Err(err) => Err(err),
            };
            cx.update(|cx| {
                let notification = match result {
                    Ok(lines) => Notification::success(format!(
                        "Saved {} lines to {}",
                        thousands(lines as u64),
                        path.display()
                    )),
                    Err(err) => Notification::error(format!("Couldn't save the log: {err}")),
                };
                NotificationCenter::push(cx, notification);
            });
        })
        .detach();
    }

    fn download_visible(&mut self, cx: &mut Context<Self>) {
        let text = self.visible_text();
        self.save(Task::ready(Ok(text)), cx);
    }

    fn download_full(&mut self, cx: &mut Context<Self>) {
        let Some(client) = ConnectionManager::global(cx)
            .read(cx)
            .client(&self.target.cluster)
        else {
            NotificationCenter::push(cx, Notification::error("The cluster isn't connected."));
            return;
        };
        let containers = self.containers.select(&self.container_filter);
        let targets: Vec<(String, String)> = self
            .pods
            .iter()
            .filter(|p| !p.gone)
            .flat_map(|p| {
                containers
                    .iter()
                    .map(move |c| (p.name.to_string(), c.clone()))
            })
            .collect();
        if targets.is_empty() {
            NotificationCenter::push(cx, Notification::warning("No streams to download."));
            return;
        }
        let namespace = self.target.namespace.clone().unwrap_or_default();
        let previous = self.previous;
        let prefix = targets.len() > 1;
        let task = kubyl_core::spawn_kube(cx, async move {
            let lines = stream::fetch_all(client, namespace, targets, previous)
                .await
                .map_err(|e| format!("{e:#}"))?;
            Ok(lines
                .into_iter()
                .map(|l| {
                    let ts = l.timestamp.map(|t| format!("{t} ")).unwrap_or_default();
                    if prefix {
                        format!("{ts}{}/{} {}", l.pod, l.container, l.text)
                    } else {
                        format!("{ts}{}", l.text)
                    }
                })
                .collect::<Vec<_>>()
                .join("\n"))
        });
        self.save(task, cx);
    }

    fn set_option(&mut self, change: impl FnOnce(&mut Self), cx: &mut Context<Self>) {
        let before = (self.options(), self.container_filter.clone());
        change(self);
        if (self.options(), self.container_filter.clone()) != before {
            self.restart(cx);
        } else {
            cx.notify();
        }
    }

    fn toggle_follow(&mut self, cx: &mut Context<Self>) {
        self.set_option(|this| this.follow = !this.follow, cx);
        if self.follow {
            self.list_state.set_follow_mode(FollowMode::Tail);
        } else {
            self.list_state.set_follow_mode(FollowMode::Normal);
        }
    }

    fn set_json_mode(&mut self, mode: JsonMode, cx: &mut Context<Self>) {
        self.json_mode = mode;
        self.list_state.remeasure();
        cx.notify();
    }

    /// Lines are cut at the view's edge: messages scroll sideways instead.
    fn scrolls_horizontally(&self) -> bool {
        !self.wrap && self.json_mode != JsonMode::Pretty
    }

    /// Recounts the longest shown line (the paused rows while paused) once it may be stale.
    fn refresh_longest(&mut self) {
        if !self.longest_stale {
            return;
        }
        self.longest_stale = false;
        let lengths = |seqs: &mut dyn Iterator<Item = &u64>| {
            seqs.filter_map(|&seq| self.ring.get_by_seq(seq))
                .map(|l| l.text.chars().count())
                .max()
                .unwrap_or(0)
        };
        self.longest = match &self.frozen {
            Some(rows) => lengths(&mut rows.iter()),
            None => lengths(&mut self.rendered.iter()),
        };
    }

    /// How far the longest line can scroll: until its end is in view.
    fn max_h_scroll(&self, window: &Window) -> f32 {
        let size = u(12.0).to_pixels(window.rem_size());
        let text = window.text_system();
        let char_width = text
            .advance(text.resolve_font(&gpui::font(fonts::MONO)), size, 'm')
            .map(|advance| f32::from(advance.width))
            .unwrap_or(7.2);
        (self.longest as f32 * char_width - self.message_width.get() + 16.0).max(0.0)
    }

    fn set_h_scroll(&mut self, scroll: f32, window: &Window, cx: &mut Context<Self>) {
        let scroll = scroll.clamp(0.0, self.max_h_scroll(window));
        if scroll != self.h_scroll {
            self.h_scroll = scroll;
            cx.notify();
        }
    }

    fn scroll_sideways(
        &mut self,
        event: &ScrollEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.scrolls_horizontally() {
            return;
        }
        let dx = f32::from(event.delta.pixel_delta(px(20.0)).x);
        if dx != 0.0 {
            self.set_h_scroll(self.h_scroll - dx, window, cx);
        }
    }

    fn drag_h_scrollbar(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((start_x, start_scroll)) = self.h_drag else {
            return;
        };
        let max = self.max_h_scroll(window);
        let track = self.track_width.get();
        let thumb = track * thumb_share(self.message_width.get(), max);
        if track - thumb <= 0.0 {
            return;
        }
        let moved = f32::from(event.position.x) - start_x;
        self.set_h_scroll(start_scroll + moved * max / (track - thumb), window, cx);
    }

    /// The horizontal scrollbar under the lines, while one of them is wider than the view.
    fn render_h_scrollbar(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.scrolls_horizontally() {
            return None;
        }
        // Nothing to scroll (no line wider than the column, or an empty list): no bar. The
        // range keeps 16 px of slack past the longest line.
        let max = self.max_h_scroll(window);
        if self.longest == 0 || self.message_width.get() <= 0.0 || max <= 16.0 {
            return None;
        }
        let colors = cx.colors();
        let share = thumb_share(self.message_width.get(), max);
        let position = (1.0 - share) * (self.h_scroll / max);
        let track_width = self.track_width.clone();
        Some(
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom_0()
                .h(u(10.0))
                .px(u(2.0))
                .py(u(2.0))
                .child(
                    div()
                        .relative()
                        .size_full()
                        .child(
                            canvas(
                                move |bounds, _, _| track_width.set(f32::from(bounds.size.width)),
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .size_full(),
                        )
                        .child(
                            div()
                                .id("log-h-thumb")
                                .absolute()
                                .top_0()
                                .bottom_0()
                                .left(relative(position))
                                .w(relative(share))
                                .rounded(u(3.0))
                                .bg(colors.text_faint.opacity(if self.h_drag.is_some() {
                                    0.7
                                } else {
                                    0.45
                                }))
                                .hover(|s| s.bg(colors.text_faint.opacity(0.7)))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, event: &MouseDownEvent, _, cx| {
                                        cx.stop_propagation();
                                        this.h_drag =
                                            Some((f32::from(event.position.x), this.h_scroll));
                                        cx.notify();
                                    }),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    fn toggle_wrap(&mut self, cx: &mut Context<Self>) {
        self.wrap = !self.wrap;
        self.h_scroll = 0.0;
        self.list_state.remeasure();
        cx.notify();
    }

    fn toggle_timestamps(&mut self, cx: &mut Context<Self>) {
        self.show_timestamps = !self.show_timestamps;
        self.list_state.remeasure();
        cx.notify();
    }

    // ----- Rendering -----

    fn render_row(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.colors().clone();
        let Some(seq) = self.row_seq(ix) else {
            return div().into_any_element();
        };
        let Some(line) = self.ring.get_by_seq(seq) else {
            // Evicted while paused.
            return div()
                .pl(u(EDGE))
                .h(u(24.0))
                .text_color(colors.text_faint)
                .child("… dropped from the buffer")
                .into_any_element();
        };
        let current_match = self.cursor.current_line() == Some(seq);
        let selected = self.is_selected(seq);
        // Selected rows and the current match carry a 2 px accent bar at the left (`.lr.cur`).
        let bar = selected || current_match;
        let row = h_flex()
            .id(("log-line", seq as usize))
            .w_full()
            .items_start()
            .gap(u(8.0))
            .pr(u(18.0))
            .map(|this| {
                if bar {
                    this.pl(u(EDGE - 2.0))
                        .border_l_2()
                        .border_color(colors.accent)
                } else {
                    this.pl(u(EDGE))
                }
            })
            .font_family(fonts::MONO)
            .text_size(u(12.0))
            .line_height(u(24.0))
            .hover(|s| s.bg(colors.hover))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.select_row(seq, event.modifiers.shift, window, cx)
                }),
            );
        if line.marker {
            let repeats = self.marker_repeats.get(&seq).copied().unwrap_or(1);
            return row
                .text_color(colors.text_faint)
                .italic()
                .when(selected, |this| this.bg(colors.accent_soft))
                .child(line.text.clone())
                .when(repeats > 1, |this| {
                    this.child(div().flex_none().child(format!("×{repeats}")))
                })
                .into_any_element();
        }
        let is_error = matches!(line.level, LogLevel::Error | LogLevel::Fatal);
        let pod_label = self.pod_label(line, &colors);
        let message = self.render_message(line, current_match, is_error, &colors, window, cx);
        row.when(is_error && !selected, |this| this.bg(colors.red_soft))
            .when(selected, |this| this.bg(colors.accent_soft))
            .when(self.show_timestamps, |this| {
                this.child(
                    div()
                        .flex_none()
                        .min_w(u(96.0))
                        .text_color(colors.text_faint)
                        .child(self.format_time(line)),
                )
            })
            .children(pod_label)
            .child(
                div()
                    .flex_none()
                    .w(u(48.0))
                    .text_size(u(10.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(level_color(line.level, &colors))
                    // `INFO starting` already says it: no second `INFO` (the column stays
                    // for alignment).
                    .when(
                        line.level != LogLevel::Unknown
                            && !starts_with_level(&line.text, line.level),
                        |this| this.child(line.level.label()),
                    ),
            )
            .child(message)
            .into_any_element()
    }

    fn format_time(&self, line: &LogLine) -> String {
        match line.timestamp {
            Some(ts) => ts
                .to_zoned(self.time_zone.clone())
                .strftime("%H:%M:%S%.3f")
                .to_string(),
            None => " ".repeat(12),
        }
    }

    fn pod_label(&self, line: &LogLine, colors: &Colors) -> Option<AnyElement> {
        let multi_pod = self.multi_pod();
        let multi_container = self.multi_container();
        if !multi_pod && !multi_container {
            return None;
        }
        let gone = self.pods.iter().any(|p| p.gone && p.name == line.pod);
        let (label, color) = if multi_pod {
            let mut label = short_pod_name(&line.pod).to_string();
            if multi_container {
                label.push('/');
                label.push_str(&line.container);
            }
            (label, pod_color(line.pod_color_index, colors))
        } else {
            (
                line.container.to_string(),
                pod_color(color_index(&line.container), colors),
            )
        };
        Some(
            h_flex()
                .flex_none()
                .min_w(u(66.0))
                .max_w(u(220.0))
                .gap(u(7.0))
                .text_color(color)
                .when(gone, |this| this.line_through().opacity(0.6))
                .child(
                    div()
                        .flex_none()
                        .w(u(3.0))
                        .h(u(9.0))
                        .rounded(u(2.0))
                        .bg(color),
                )
                .child(div().min_w_0().truncate().child(label))
                .into_any_element(),
        )
    }

    /// The colors the program gave the line, unless `logs.ansi_colors` is off.
    fn own_highlights(
        &self,
        line: &LogLine,
        colors: &Colors,
        cx: &App,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        if line.spans.is_empty() || !Settings::get::<LogsSettings>(cx).ansi_colors {
            return Vec::new();
        }
        ansi_highlights(&line.spans, colors)
    }

    fn render_message(
        &self,
        line: &LogLine,
        current_match: bool,
        is_error: bool,
        colors: &Colors,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let rendered = match self.json_mode {
            JsonMode::Raw => None,
            JsonMode::Inline => json::parse_object(&line.text).map(|v| json::inline(&v)),
            JsonMode::Pretty => json::parse_object(&line.text).map(|v| json::pretty(&v)),
        };
        let (text, mut highlights, fields) = match rendered {
            Some(rendered) => {
                let highlights: Vec<(Range<usize>, HighlightStyle)> = rendered
                    .tokens
                    .iter()
                    .map(|(range, token)| (range.clone(), token_style(*token, colors)))
                    .collect();
                (rendered.text, highlights, rendered.fields)
            }
            None => (
                line.text.clone(),
                self.own_highlights(line, colors, cx),
                Vec::new(),
            ),
        };
        if let Some(search) = &self.search {
            // `mark` / `mark.cur`: a soft amber tint, the current match solid.
            let style = if current_match {
                HighlightStyle {
                    background_color: Some(colors.yellow),
                    color: Some(dark_ink(colors)),
                    ..Default::default()
                }
            } else {
                HighlightStyle {
                    background_color: Some(colors.yellow.opacity(0.28)),
                    ..Default::default()
                }
            };
            let matches = search.ranges(&text).into_iter().map(|r| (r, style));
            highlights = gpui::combine_highlights(highlights, matches).collect();
        }
        let pretty = !fields.is_empty() && self.json_mode == JsonMode::Pretty;
        let styled = StyledText::new(text).with_highlights(highlights);
        let sideways = self.scrolls_horizontally();
        let base = div()
            .flex_1()
            .min_w_0()
            .text_color(if is_error {
                colors.text
            } else {
                colors.text_muted
            })
            .when(pretty, |this| {
                // Expanded JSON sits in a recessed block (`.lr.json .lm`).
                this.my(u(3.0))
                    .px(u(10.0))
                    .py(u(5.0))
                    .rounded(u(sizes::RADIUS))
                    .bg(colors.background.opacity(0.55))
                    .border_1()
                    .border_color(colors.border_variant)
                    .text_size(u(11.5))
                    .line_height(u(19.0))
            })
            .map(|this| {
                if sideways {
                    this.relative().whitespace_nowrap().overflow_hidden()
                } else {
                    this.whitespace_normal()
                }
            });
        let content = if fields.is_empty() {
            styled.into_any_element()
        } else {
            let ranges: Vec<Range<usize>> = fields.iter().map(|(r, _)| r.clone()).collect();
            let filters: Vec<FieldFilter> = fields.into_iter().map(|(_, f)| f).collect();
            let weak = cx.weak_entity();
            InteractiveText::new(("log-message", line.seq as usize), styled)
                .on_click(ranges, move |ix, _, cx| {
                    if let Some(filter) = filters.get(ix).cloned() {
                        weak.update(cx, |this, cx| this.add_field_filter(filter, cx))
                            .ok();
                    }
                })
                .into_any_element()
        };
        if !sideways {
            return base.child(content).into_any_element();
        }
        // The column's width sets how far the longest line scrolls.
        let message_width = self.message_width.clone();
        base.child(
            canvas(
                move |bounds, _, _| message_width.set(f32::from(bounds.size.width)),
                |_, _, _, _| {},
            )
            .absolute()
            .size_full(),
        )
        .child(div().ml(px(-self.h_scroll)).child(content))
        .into_any_element()
    }

    /// The controls above the stream and in the footer: the filter bar's pod chips and menus,
    /// and the footer's JSON and export menus.
    fn render_controls(&mut self, cx: &mut Context<Self>) -> Controls {
        let colors = cx.colors().clone();
        let weak = cx.weak_entity();
        let shown = 6;
        let pod_chips: Vec<AnyElement> = self
            .pods
            .iter()
            .take(shown)
            .enumerate()
            .map(|(ix, pod)| {
                let color = pod_color(pod.color_index, &colors);
                let hidden = self.hidden_pods.contains(&pod.name);
                let name = pod.name.clone();
                // Pods are shown unless hidden: a plain chip with the pod's color, dimmed when
                // hidden or deleted. The wrapper carries the tooltip and the mono font.
                div()
                    .id(("log-pod-tip", ix))
                    .flex_none()
                    .font_family(fonts::MONO)
                    .when(pod.gone, |this| this.opacity(0.6))
                    .when(hidden, |this| this.opacity(0.55))
                    .child(
                        FilterChip::new(("log-pod", ix), short_pod_name(&pod.name).to_string())
                            .dot(if hidden { colors.text_faint } else { color })
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.toggle_pod(&name, cx)),
                            ),
                    )
                    .tooltip({
                        let tip: SharedString = format!(
                            "{}{}\nClick to {} its lines",
                            pod.name,
                            if pod.gone { " (deleted)" } else { "" },
                            if hidden { "show" } else { "hide" }
                        )
                        .into();
                        move |window, cx| {
                            gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                        }
                    })
                    .into_any_element()
            })
            .collect();
        let more = self.pods.len().saturating_sub(shown);
        // One pod's logs: its chip would only repeat the tab title and take the bar's room.
        let (pod_chips, more) = if self.target.gvr.resource == "pods" {
            (Vec::new(), 0)
        } else {
            (pod_chips, more)
        };

        // Container menu.
        // Long container names end in "…" in the middle: the picker never outgrows the bar.
        let container_label: SharedString = match &self.container_filter.only {
            Some(only) => truncate_middle(only, 18),
            None if self.containers.regular.len() == 1 && !self.container_filter.init => {
                truncate_middle(&self.containers.regular[0], 18)
            }
            None => "All containers".into(),
        };
        let containers = self.containers.clone();
        let filter = self.container_filter.clone();
        let selector = match &self.source {
            Some(LogSource::Selector { label_selector }) => Some(label_selector.clone()),
            _ => None,
        };
        let menu_weak = weak.clone();
        let container_menu = dropdown_button(
            "log-containers",
            container_label,
            Some(IconName::Box),
            &colors,
        )
        .flex_none()
        .dropdown_menu(move |menu, _, _| {
            let mut menu = menu.max_h(px(420.0)).scrollable(true);
            let item = |label: String, checked: bool, change: ContainerFilter| {
                let weak = menu_weak.clone();
                PopupMenuItem::new(label)
                    .checked(checked)
                    .on_click(move |_, _, cx| {
                        let change = change.clone();
                        weak.update(cx, |this, cx| {
                            this.set_option(|this| this.container_filter = change, cx)
                        })
                        .ok();
                    })
            };
            menu = menu.item(item(
                "All containers".into(),
                filter.only.is_none(),
                ContainerFilter {
                    only: None,
                    ..filter.clone()
                },
            ));
            menu = menu.separator();
            for name in &containers.regular {
                menu = menu.item(item(
                    name.clone(),
                    filter.only.as_deref() == Some(name),
                    ContainerFilter {
                        only: Some(name.clone()),
                        ..filter.clone()
                    },
                ));
            }
            if !containers.init.is_empty() {
                menu = menu.separator().label("Init containers");
                for name in &containers.init {
                    menu = menu.item(item(
                        name.clone(),
                        filter.only.as_deref() == Some(name),
                        ContainerFilter {
                            only: Some(name.clone()),
                            ..filter.clone()
                        },
                    ));
                }
            }
            if !containers.ephemeral.is_empty() {
                menu = menu.separator().label("Ephemeral containers");
                for name in &containers.ephemeral {
                    menu = menu.item(item(
                        name.clone(),
                        filter.only.as_deref() == Some(name),
                        ContainerFilter {
                            only: Some(name.clone()),
                            ..filter.clone()
                        },
                    ));
                }
            }
            if let Some(selector) = selector.clone() {
                let weak = menu_weak.clone();
                menu = menu.separator().item(
                    PopupMenuItem::new(format!("Label selector: {selector}…")).on_click(
                        move |_, window, cx| {
                            let weak = weak.clone();
                            kubyl_explorer::dialogs::prompt_text(
                                "Stream the pods of a label selector".into(),
                                "Label selector",
                                selector.clone(),
                                move |text, _, cx| {
                                    weak.update(cx, |this, cx| this.set_selector(text, cx)).ok();
                                },
                                window,
                                cx,
                            );
                        },
                    ),
                );
            }
            menu.separator()
                .item(item(
                    "Include init containers".into(),
                    filter.init,
                    ContainerFilter {
                        init: !filter.init,
                        ..filter.clone()
                    },
                ))
                .item(item(
                    "Include ephemeral containers".into(),
                    filter.ephemeral,
                    ContainerFilter {
                        ephemeral: !filter.ephemeral,
                        ..filter.clone()
                    },
                ))
        });

        // Since menu.
        let since = self.since;
        let since_weak = weak.clone();
        let since_menu =
            dropdown_button("log-since", since.label(), Some(IconName::Clock), &colors)
                .flex_none()
                .dropdown_menu(move |menu, _, _| {
                    let mut menu = menu;
                    for (i, choice) in SinceChoice::MENU.into_iter().enumerate() {
                        if i == 3 || i == 8 {
                            menu = menu.separator();
                        }
                        let weak = since_weak.clone();
                        menu = menu.item(
                            PopupMenuItem::new(choice.menu_label())
                                .checked(choice == since)
                                .on_click(move |_, _, cx| {
                                    weak.update(cx, |this, cx| {
                                        this.set_option(|this| this.since = choice, cx)
                                    })
                                    .ok();
                                }),
                        );
                    }
                    let weak = since_weak.clone();
                    let checked = matches!(since, SinceChoice::Time(_));
                    let label = if checked {
                        format!("{}…", since.label().replacen("since", "Since", 1))
                    } else {
                        "Since a time…".to_string()
                    };
                    menu.item(PopupMenuItem::new(label).checked(checked).on_click(
                        move |_, window, cx| {
                            let weak = weak.clone();
                            let tz = TimeZone::system();
                            let hour_ago = jiff::Timestamp::now()
                                .checked_sub(jiff::SignedDuration::from_hours(1))
                                .unwrap_or_else(|_| jiff::Timestamp::now())
                                .to_zoned(tz.clone())
                                .strftime("%Y-%m-%d %H:%M")
                                .to_string();
                            kubyl_explorer::dialogs::prompt_text(
                                "Stream logs since".into(),
                                "Local time (10:42, 2026-09-25 10:42 or RFC 3339)",
                                hour_ago,
                                move |text, _, cx| match parse_since_time(&text, &tz) {
                                    Ok(at) => {
                                        weak.update(cx, |this, cx| {
                                            this.set_option(
                                                |this| this.since = SinceChoice::Time(at),
                                                cx,
                                            )
                                        })
                                        .ok();
                                    }
                                    Err(err) => {
                                        NotificationCenter::push(cx, Notification::error(err));
                                    }
                                },
                                window,
                                cx,
                            );
                        },
                    ))
                });

        // JSON menu.
        let json_mode = self.json_mode;
        let json_weak = weak.clone();
        let json_menu = dropdown_button(
            "log-json",
            match json_mode {
                JsonMode::Raw => "JSON",
                JsonMode::Inline => "JSON: inline",
                JsonMode::Pretty => "JSON: pretty",
            },
            Some(IconName::Code),
            &colors,
        )
        .flex_none()
        .dropdown_menu(move |menu, _, _| {
            let mut menu = menu;
            for mode in [JsonMode::Raw, JsonMode::Inline, JsonMode::Pretty] {
                let weak = json_weak.clone();
                menu = menu.item(
                    PopupMenuItem::new(mode.label())
                        .checked(mode == json_mode)
                        .on_click(move |_, _, cx| {
                            weak.update(cx, |this, cx| this.set_json_mode(mode, cx))
                                .ok();
                        }),
                );
            }
            menu
        });

        let download_weak = weak.clone();
        let download = dropdown_button("log-download", "Export", Some(IconName::Download), &colors)
            .flex_none()
            .dropdown_menu(move |menu, _, _| {
                let visible = download_weak.clone();
                let full = download_weak.clone();
                menu.item(PopupMenuItem::new("Download visible lines…").on_click(
                    move |_, _, cx| {
                        visible
                            .update(cx, |this, cx| this.download_visible(cx))
                            .ok();
                    },
                ))
                .item(
                    PopupMenuItem::new("Download full log…").on_click(move |_, _, cx| {
                        full.update(cx, |this, cx| this.download_full(cx)).ok();
                    }),
                )
            });

        Controls {
            pod_chips,
            more_pods: more,
            container_menu: container_menu.into_any_element(),
            since_menu: since_menu.into_any_element(),
            json_menu: json_menu.into_any_element(),
            download: download.into_any_element(),
        }
    }

    /// The filter bar (mockup 05): pod chips, level chips, search, field filters, container and
    /// since menus.
    fn render_filter_bar(
        &mut self,
        pod_chips: Vec<AnyElement>,
        more_pods: usize,
        container_menu: AnyElement,
        since_menu: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.colors().clone();
        let counts = self.level_counts;
        let match_label: Option<SharedString> = match (&self.search, &self.search_error) {
            (_, Some(_)) => Some("invalid".into()),
            (Some(_), None) => Some(match self.cursor.position() {
                Some(pos) => format!("{pos} of {}", thousands(self.cursor.count() as u64)).into(),
                None => "no matches".into(),
            }),
            (None, None) => None,
        };
        // The search shrinks first; the pickers after it keep their size.
        let search_box = h_flex()
            .flex_1()
            .min_w(u(120.0))
            .h(u(sizes::CONTROL))
            .px(u(8.0))
            .gap(u(6.0))
            .rounded(u(sizes::RADIUS))
            .bg(colors.surface)
            .border_1()
            .border_color(if self.search_error.is_some() {
                colors.red
            } else {
                colors.border_variant
            })
            .text_color(colors.text_faint)
            .child(Icon::new(IconName::Search).size(12.0))
            .child(
                // Room for the placeholder: the toggles never squeeze it to "Searc".
                div()
                    .flex_1()
                    .min_w(u(48.0))
                    .text_size(u(12.5))
                    .text_color(colors.text)
                    .child(Input::new(&self.search_input).appearance(false)),
            )
            .when_some(match_label, |this, label| {
                this.child(
                    div()
                        .flex_none()
                        .text_size(u(11.5))
                        .text_color(if self.search_error.is_some() {
                            colors.red
                        } else {
                            colors.text_faint
                        })
                        .child(label),
                )
            })
            .child(
                kbd_toggle("log-regex", ".*", self.search_regex, &colors).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.search_regex = !this.search_regex;
                        this.refresh_query(cx);
                    },
                )),
            )
            .child(
                kbd_toggle("log-case", "Aa", self.search_case_sensitive, &colors).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.search_case_sensitive = !this.search_case_sensitive;
                        this.refresh_query(cx);
                    }),
                ),
            )
            .child(
                IconButton::new("log-filter-matches", IconName::Funnel)
                    .icon_size(12.0)
                    .toggled(self.filter_to_matches)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.filter_to_matches = !this.filter_to_matches;
                        this.rebuild_rendered();
                        cx.notify();
                    })),
            );

        let level_chips: Vec<AnyElement> = LogLevel::ALL
            .iter()
            .copied()
            .filter(|level| {
                counts[level_index(*level)] > 0
                    || matches!(
                        level,
                        LogLevel::Error | LogLevel::Warn | LogLevel::Info | LogLevel::Debug
                    )
            })
            .map(|level| {
                let idx = level_index(level);
                let count = counts[idx];
                let active = self.active_levels[idx];
                // Errors and warnings tint their chip while it's off and has lines: those lines
                // are hidden.
                let alert = match level {
                    LogLevel::Error | LogLevel::Fatal => Some(colors.red),
                    LogLevel::Warn => Some(colors.yellow),
                    _ => None,
                }
                .filter(|_| count > 0);
                // On: filled. Off: outlined and dimmed, unless it hides errors or warnings.
                FilterChip::new(("log-level", idx), level_name(level))
                    .dot(level_color(level, &colors))
                    .count(thousands(count as u64))
                    .alert(alert)
                    .selected(active)
                    .dimmed(!active && alert.is_none())
                    .tooltip(if active {
                        "Shown: click to hide these lines"
                    } else {
                        "Hidden: click to show these lines"
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_level(level, cx)))
                    .into_any_element()
            })
            .collect();

        let field_chips: Vec<AnyElement> = self
            .field_filters
            .iter()
            .enumerate()
            .map(|(ix, filter)| {
                div()
                    .id(("log-field", ix))
                    .flex_none()
                    .cursor_pointer()
                    .child(Chip::new(filter.label()).mono().removable())
                    .on_click(cx.listener(move |this, _, _, cx| this.remove_field_filter(ix, cx)))
                    .into_any_element()
            })
            .collect();

        // One row: chips │ search (flex) │ field filters, container and since menus.
        view_bar()
            .when(!pod_chips.is_empty(), |this| {
                this.children(pod_chips)
                    .when(more_pods > 0, |this| {
                        this.child(
                            div()
                                .flex_none()
                                .text_size(u(12.0))
                                .text_color(colors.text_faint)
                                .child(format!("+{more_pods}")),
                        )
                    })
                    .child(vsep(&colors))
            })
            .children(level_chips)
            .child(vsep(&colors))
            .child(search_box)
            .children(field_chips)
            .child(container_menu)
            .child(since_menu)
            .into_any_element()
    }

    /// Recomputes the histogram of the lines passing the filters at most every 250 ms.
    fn refresh_histogram(&mut self, cx: &mut Context<Self>) {
        let key = (
            self.visible.front().copied(),
            self.visible.back().copied(),
            self.visible.len(),
        );
        if self.histogram_key == Some(key) {
            return;
        }
        let due = self
            .histogram_at
            .is_none_or(|at| at.elapsed() >= HISTOGRAM_INTERVAL);
        if !due {
            if !self.histogram_scheduled {
                self.histogram_scheduled = true;
                self._histogram_task = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(HISTOGRAM_INTERVAL).await;
                    this.update(cx, |this, cx| {
                        this.histogram_scheduled = false;
                        cx.notify();
                    })
                    .ok();
                }));
            }
            return;
        }
        self.histogram_key = Some(key);
        self.histogram_at = Some(Instant::now());
        let ring = &self.ring;
        let lines = self
            .visible
            .iter()
            .filter_map(|&seq| ring.get_by_seq(seq))
            .filter(|line| !line.marker)
            .map(|line| {
                (
                    line.timestamp,
                    matches!(line.level, LogLevel::Error | LogLevel::Fatal),
                )
            });
        self.histogram = Histogram::build(lines, HISTOGRAM_BARS);
    }

    /// The first row at or after `ts`.
    fn row_at_time(&self, ts: jiff::Timestamp) -> usize {
        let (mut lo, mut hi) = (0, self.row_count());
        while lo < hi {
            let mid = (lo + hi) / 2;
            let before = self
                .row_seq(mid)
                .and_then(|seq| self.ring.get_by_seq(seq))
                .and_then(|line| line.timestamp)
                .is_none_or(|at| at < ts);
            if before {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }

    fn jump_to_time(&mut self, ts: jiff::Timestamp, cx: &mut Context<Self>) {
        let ix = self.row_at_time(ts).min(self.row_count().saturating_sub(1));
        self.list_state.pause_following_tail();
        self.list_state.scroll_to(ListOffset {
            item_ix: ix,
            offset_in_item: px(0.0),
        });
        cx.notify();
    }

    /// The buckets of the rows in view, to highlight them.
    fn visible_buckets(&self, histogram: &Histogram) -> Option<Range<usize>> {
        let count = self.row_count();
        if count == 0 {
            return None;
        }
        let top = self.list_state.logical_scroll_top().item_ix.min(count - 1);
        let mut bottom = top;
        while bottom + 1 < count
            && bottom < top + 400
            && self.list_state.item_is_below_viewport(bottom + 1) == Some(false)
        {
            bottom += 1;
        }
        let time = |ix: usize| {
            self.row_seq(ix)
                .and_then(|seq| self.ring.get_by_seq(seq))
                .and_then(|line| line.timestamp)
        };
        let (first, last) = (time(top)?, time(bottom)?);
        Some(histogram.bucket_of(first)..histogram.bucket_of(last) + 1)
    }

    /// Volume over time (mockup 05 `.hist`): errors in red on top, the rows in view highlighted,
    /// a click scrolls there.
    fn render_histogram(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.refresh_histogram(cx);
        let histogram = self.histogram.clone()?;
        let colors = cx.colors().clone();
        let peak = histogram.peak() as f32;
        let in_view = self.visible_buckets(&histogram).unwrap_or(0..0);
        const HEIGHT: f32 = 44.0;
        let bars = histogram.buckets.iter().enumerate().map(|(ix, bucket)| {
            let total = bucket.lines as f32 / peak * HEIGHT;
            let errors = if bucket.errors > 0 {
                (bucket.errors as f32 / peak * HEIGHT).max(3.0)
            } else {
                0.0
            };
            let rest = if bucket.lines > 0 {
                (total - errors).max(2.0)
            } else {
                0.0
            };
            let highlighted = in_view.contains(&ix);
            let at = histogram.bucket_start(ix);
            v_flex()
                .id(("log-hist", ix))
                .flex_1()
                .h_full()
                .justify_end()
                .gap(px(1.0))
                .cursor_pointer()
                .hover(|s| s.opacity(0.8))
                .when(errors > 0.0, |this| {
                    this.child(div().h(u(errors)).rounded_t(u(2.0)).bg(colors.red))
                })
                .when(rest > 0.0, |this| {
                    this.child(div().h(u(rest)).rounded_t(u(2.0)).bg(if highlighted {
                        colors.accent.opacity(0.45)
                    } else {
                        colors.border
                    }))
                })
                .on_click(cx.listener(move |this, _, _, cx| this.jump_to_time(at, cx)))
        });
        let span = histogram.end.duration_since(histogram.start);
        let pattern = if span.as_secs() < 300 {
            "%H:%M:%S"
        } else {
            "%H:%M"
        };
        let label = |ts: jiff::Timestamp| {
            ts.to_zoned(self.time_zone.clone())
                .strftime(pattern)
                .to_string()
        };
        let live = self.follow && !self.previous && matches!(self.phase, Phase::Streaming);
        let n = histogram.buckets.len();
        let mut axis: Vec<String> = [0, n / 3, n * 2 / 3]
            .into_iter()
            .map(|ix| label(histogram.bucket_start(ix)))
            .collect();
        axis.push(if live {
            "now".into()
        } else {
            label(histogram.end)
        });
        Some(
            v_flex()
                .flex_none()
                .ml(u(EDGE))
                .mr(u(14.0))
                .mb(u(8.0))
                .pt(u(8.0))
                .pb(u(4.0))
                .px(u(10.0))
                .rounded(u(sizes::RADIUS_CARD))
                .bg(colors.panel)
                .border_1()
                .border_color(colors.border_variant)
                .child(
                    h_flex()
                        .h(u(HEIGHT))
                        .items_end()
                        .gap(px(2.0))
                        .children(bars),
                )
                .child(
                    h_flex()
                        .mt(u(4.0))
                        .justify_between()
                        .text_size(u(10.5))
                        .text_color(colors.text_faint)
                        .children(axis.into_iter().map(|text| div().child(text))),
                )
                .into_any_element(),
        )
    }

    /// The footer (mockup 05 `.follow`): stream state on the left, view toggles, pause and
    /// export on the right.
    fn render_footer(
        &mut self,
        json_menu: AnyElement,
        download: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.colors().clone();
        let (status, tone) = self.status_line(Instant::now());
        // A container that never started isn't followed: nothing can arrive yet.
        let waiting = self.not_started(cx);
        let (status, tone) = match &waiting {
            Some((reason, _)) => {
                let rest = status.split_once(" · ").map_or("", |(_, rest)| rest);
                (format!("waiting: {reason} · {rest}").into(), Tone::Warning)
            }
            None => (status, tone),
        };
        // A crash-looping container: its stream is down until the next restart; the previous
        // instance says why it crashed.
        let backing_off = waiting.is_none() && self.backing_off(cx);
        let (status, tone): (SharedString, Tone) = if backing_off {
            let rest = status.split_once(" · ").map_or("", |(_, rest)| rest);
            (
                format!("Container is restarting (back-off) · {rest}").into(),
                Tone::Warning,
            )
        } else {
            (status, tone)
        };
        let status_color = kubyl_ui::tone_color(tone, &colors);
        let following = matches!(self.phase, Phase::Streaming)
            && self.follow
            && !self.previous
            && self.reconnecting.is_empty()
            && waiting.is_none()
            && !backing_off;
        let status = match status.strip_prefix("streaming") {
            Some(rest) if following => format!("Following live{rest}"),
            _ => capitalize(&status),
        };
        let source = format!(
            "{} {}",
            capitalize(&self.kind),
            self.target.name.clone().unwrap_or_default()
        );
        let paused = self.frozen.is_some();
        let live = following && !paused;
        // The state keeps its room; after it only the counts (pods, lines, dropped). The rate
        // and the source go to the tooltip, so the line doesn't end in "0/s · Po…".
        let (head, detail) = match status.split_once(" · ") {
            Some((head, rest)) => (
                head.to_string(),
                rest.split(" · ")
                    .filter(|part| !part.ends_with("/s"))
                    .collect::<Vec<_>>()
                    .join(" · "),
            ),
            None => (status.clone(), String::new()),
        };
        let full_status: SharedString = format!("{status} · {source}").into();
        let state = if live && head == "Following live" {
            LiveIndicator::new(true)
                .label("Following live")
                .into_any_element()
        } else {
            h_flex()
                .flex_none()
                .gap(u(6.0))
                .child(kubyl_ui::StatusDot::new(status_color))
                .child(head)
                .into_any_element()
        };
        h_flex()
            .flex_none()
            .h(u(40.0))
            .pl(u(EDGE))
            .pr(u(14.0))
            .gap(u(6.0))
            .border_t_1()
            .border_color(colors.border_variant)
            .child(
                // The state never shrinks; the source after it ellipsizes before the buttons
                // give way.
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(u(6.0))
                    .whitespace_nowrap()
                    .text_size(u(11.5))
                    .text_color(colors.text_dim)
                    .child(div().flex_none().child(state))
                    .child(
                        h_flex()
                            .id("log-status-detail")
                            .flex_1()
                            .min_w_0()
                            .gap(u(6.0))
                            .overflow_hidden()
                            .when(!detail.is_empty(), |this| {
                                this.child(
                                    div().flex_none().text_color(colors.text_faint).child("·"),
                                )
                                .child(div().min_w_0().truncate().child(detail))
                            })
                            .tooltip(move |window, cx| {
                                gpui_component::tooltip::Tooltip::new(full_status.clone())
                                    .build(window, cx)
                            }),
                    )
                    .when(backing_off, |this| {
                        this.child(
                            Button::new("log-previous-instance")
                                .small()
                                .icon(IconName::History)
                                .label("Previous logs")
                                .tooltip("Logs of the instance that crashed")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.set_option(|this| this.previous = true, cx)
                                })),
                        )
                    })
                    .when(paused, |this| {
                        this.child(div().flex_none().text_color(colors.yellow).child(format!(
                            "· paused, +{} new",
                            thousands(self.paused_new_lines)
                        )))
                    }),
            )
            .when(
                matches!(self.phase, Phase::Stopped | Phase::Failed(_) | Phase::Done),
                |this| {
                    this.child(
                        Button::new("log-restart")
                            .small()
                            .icon(IconName::RefreshCw)
                            .label("Restart")
                            .on_click(cx.listener(|this, _, _, cx| this.restart(cx))),
                    )
                },
            )
            .child(
                // Follow and Pause in one: on while new lines scroll in.
                Button::new("log-follow")
                    .ghost()
                    .icon(if live {
                        IconName::Pause
                    } else {
                        IconName::Play
                    })
                    .label(if paused { "Resume" } else { "Follow" })
                    .selected(live)
                    .tooltip(if live {
                        "Pause (Space)"
                    } else {
                        "Follow new lines (F)"
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.frozen.is_some() {
                            this.toggle_pause(cx);
                            if !this.follow {
                                this.toggle_follow(cx);
                            }
                        } else if this.follow && !this.previous {
                            this.toggle_pause(cx);
                        } else {
                            this.toggle_follow(cx);
                        }
                    })),
            )
            .child(
                Button::new("log-timestamps")
                    .ghost()
                    .icon(IconName::Clock)
                    .label("Timestamps")
                    .selected(self.show_timestamps)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_timestamps(cx))),
            )
            .child(
                Button::new("log-wrap")
                    .ghost()
                    .icon(IconName::WrapText)
                    .label("Wrap")
                    .selected(self.wrap)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_wrap(cx))),
            )
            .child(
                Button::new("log-previous")
                    .ghost()
                    .icon(IconName::History)
                    .label("Previous")
                    .selected(self.previous)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_option(|this| this.previous = !this.previous, cx)
                    })),
            )
            .child(vsep(&colors))
            .child(json_menu)
            .child(download)
            .into_any_element()
    }
}

/// The pieces of [`LogsView::render_controls`].
struct Controls {
    pod_chips: Vec<AnyElement>,
    more_pods: usize,
    container_menu: AnyElement,
    since_menu: AnyElement,
    json_menu: AnyElement,
    download: AnyElement,
}

/// The left edge of the filter bar's chips (`view_bar`), the histogram card, the log text and
/// the footer: one x.
const EDGE: f32 = 18.0;

/// Bars in the histogram and how often it's recomputed.
const HISTOGRAM_BARS: usize = 60;
const HISTOGRAM_INTERVAL: Duration = Duration::from_millis(250);

/// Whether `text` begins with its level's word (`INFO starting`, `[warn] disk`, `ERR: x`,
/// `WARNING …`), so the level column doesn't repeat it.
fn starts_with_level(text: &str, level: LogLevel) -> bool {
    let word: String = text
        .trim_start()
        .trim_start_matches(['[', '('])
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect::<String>()
        .to_ascii_uppercase();
    let label = level.label();
    word.len() >= 3 && (word == label || label.starts_with(&word) || word.starts_with(label))
}

/// A level chip's label, in sentence case.
fn level_name(level: LogLevel) -> &'static str {
    match level {
        LogLevel::Trace => "Trace",
        LogLevel::Debug => "Debug",
        LogLevel::Info => "Info",
        LogLevel::Warn => "Warn",
        LogLevel::Error => "Error",
        LogLevel::Fatal => "Fatal",
        LogLevel::Unknown => "Other",
    }
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// Dark text on bright status fills (the Warn chip, the current search match), in both themes.
/// Text on a solid status fill: the dark background in Graphite (light status colors), white
/// in Paper (dark status colors). Both keep 4.5:1.
fn dark_ink(colors: &Colors) -> Hsla {
    if colors.background.l < 0.5 {
        colors.background
    } else {
        colors.on_accent
    }
}

/// `.*` / `Aa` toggles inside the search box (`.kbd`).
fn kbd_toggle(
    id: &'static str,
    label: &'static str,
    on: bool,
    colors: &Colors,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex_none()
        .cursor_pointer()
        .px(u(5.0))
        .rounded(u(4.0))
        .border_1()
        .font_family(fonts::MONO)
        .text_size(u(11.0))
        .line_height(u(15.0))
        .map(|this| {
            if on {
                this.border_color(colors.chip_selected_border)
                    .bg(colors.chip_selected_background)
                    .text_color(colors.chip_selected_text)
            } else {
                this.border_color(colors.border)
                    .bg(colors.kbd_background)
                    .text_color(colors.text_muted)
            }
        })
        .child(label)
}

fn token_style(token: Token, colors: &Colors) -> HighlightStyle {
    let color = match token {
        Token::Key => colors.syntax_key,
        Token::String => colors.syntax_string,
        Token::Number => colors.syntax_number,
        Token::Bool | Token::Null => colors.purple,
        Token::Punctuation => colors.text_dim,
    };
    HighlightStyle {
        color: Some(color),
        ..Default::default()
    }
}

/// The colors the program gave its own output, in the theme's.
fn ansi_highlights(spans: &[AnsiSpan], colors: &Colors) -> Vec<(Range<usize>, HighlightStyle)> {
    spans
        .iter()
        .map(|span| {
            let style = HighlightStyle {
                color: span.color.map(|color| ansi_color(color, colors)),
                font_weight: span.bold.then_some(FontWeight::BOLD),
                ..Default::default()
            };
            (span.range.clone(), style)
        })
        .collect()
}

/// The 16 named colors come from the theme. Exact ones (the 256-color cube, true color) are
/// lifted until they read on the log's background: programs pick them for a dark terminal.
fn ansi_color(color: AnsiColor, colors: &Colors) -> Hsla {
    let (r, g, b) = match color {
        AnsiColor::Indexed(index @ 0..16) => {
            return match index {
                0 | 8 => colors.text_faint,
                1 | 9 => colors.red,
                2 | 10 => colors.green,
                3 | 11 => colors.yellow,
                4 | 12 => colors.accent,
                5 | 13 => colors.purple,
                6 | 14 => colors.cyan,
                _ => colors.text,
            };
        }
        AnsiColor::Indexed(index @ 16..232) => {
            let level = |n: u8| if n == 0 { 0 } else { 55 + 40 * n };
            let index = index - 16;
            (level(index / 36), level(index / 6 % 6), level(index % 6))
        }
        AnsiColor::Indexed(index) => {
            let gray = 8 + 10 * (index - 232);
            (gray, gray, gray)
        }
        AnsiColor::Rgb(r, g, b) => (r, g, b),
    };
    let background: gpui::Rgba = colors.background.into();
    let color = Rgb::new(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0)
        .ensure_contrast(Rgb::new(background.r, background.g, background.b), 4.5);
    gpui::Rgba {
        r: color.r,
        g: color.g,
        b: color.b,
        a: 1.0,
    }
    .into()
}

fn level_color(level: LogLevel, colors: &Colors) -> Hsla {
    match level {
        LogLevel::Error | LogLevel::Fatal => colors.red,
        LogLevel::Warn => colors.yellow,
        LogLevel::Info | LogLevel::Debug | LogLevel::Trace | LogLevel::Unknown => colors.text_faint,
    }
}

fn level_index(level: LogLevel) -> usize {
    LogLevel::ALL.iter().position(|l| *l == level).unwrap_or(0)
}

fn kind_label(resource: &str) -> String {
    match resource {
        "daemonsets" | "statefulsets" | "replicasets" | "deployments" | "jobs" | "pods" => {
            resource.trim_end_matches('s').to_string()
        }
        "services" => "service".into(),
        other => other.trim_end_matches('s').to_string(),
    }
}

/// Resolves a `ResourceRef` into a [`LogSource`]: pods stream themselves, workloads and
/// Services their pod selector. Also collects the container names for the container menu.
async fn resolve(
    client: kube::Client,
    namespace: &str,
    resource: &str,
    name: &str,
) -> anyhow::Result<Resolved> {
    let pods: Api<Pod> = Api::namespaced(client.clone(), namespace);
    if resource == "pods" {
        let pod = pods.get(name).await?;
        return Ok(Resolved {
            source: LogSource::Pod {
                pod: name.to_string(),
            },
            containers: PodContainers::of(&pod),
        });
    }
    let selector = match resource {
        "deployments" => selector_of(
            Api::<Deployment>::namespaced(client, namespace)
                .get(name)
                .await?
                .spec
                .map(|s| s.selector),
        ),
        "statefulsets" => selector_of(
            Api::<StatefulSet>::namespaced(client, namespace)
                .get(name)
                .await?
                .spec
                .map(|s| s.selector),
        ),
        "daemonsets" => selector_of(
            Api::<DaemonSet>::namespaced(client, namespace)
                .get(name)
                .await?
                .spec
                .map(|s| s.selector),
        ),
        "replicasets" => selector_of(
            Api::<ReplicaSet>::namespaced(client, namespace)
                .get(name)
                .await?
                .spec
                .map(|s| s.selector),
        ),
        "jobs" => selector_of(
            Api::<Job>::namespaced(client, namespace)
                .get(name)
                .await?
                .spec
                .and_then(|s| s.selector),
        ),
        "services" => {
            let service = Api::<Service>::namespaced(client, namespace)
                .get(name)
                .await?;
            let labels = service.spec.and_then(|s| s.selector).unwrap_or_default();
            labels
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(",")
        }
        other => anyhow::bail!("logs aren't supported for {other}"),
    };
    if selector.is_empty() {
        // An empty selector lists every pod in the namespace; refuse instead.
        anyhow::bail!("{resource}/{name} has no pod selector");
    }
    let mut containers = PodContainers::default();
    let listed = pods
        .list(&ListParams::default().labels(&selector).limit(20))
        .await?;
    let mut seen = BTreeSet::new();
    for pod in &listed.items {
        let found = PodContainers::of(pod);
        for (from, to) in [
            (found.regular, &mut containers.regular),
            (found.init, &mut containers.init),
            (found.ephemeral, &mut containers.ephemeral),
        ] {
            for name in from {
                if seen.insert(name.clone()) {
                    to.push(name);
                }
            }
        }
    }
    Ok(Resolved {
        source: LogSource::Selector {
            label_selector: selector,
        },
        containers,
    })
}

fn selector_of(selector: Option<LabelSelector>) -> String {
    selector.map(label_selector_to_string).unwrap_or_default()
}

/// Builds the string form of a `LabelSelector` that `kube`'s `ListParams::labels` expects,
/// combining `matchLabels` (`k=v`) with `matchExpressions` (`k in (a,b)`, `k notin (a,b)`, `k`
/// for `Exists`, `!k` for `DoesNotExist`), the same ANDing rules Kubernetes itself uses.
fn label_selector_to_string(selector: LabelSelector) -> String {
    let mut parts = Vec::new();
    if let Some(labels) = selector.match_labels {
        for (key, value) in labels {
            parts.push(format!("{key}={value}"));
        }
    }
    if let Some(expressions) = selector.match_expressions {
        for expr in expressions {
            let key = expr.key;
            match expr.operator.as_str() {
                "In" => {
                    let values = expr.values.unwrap_or_default().join(",");
                    parts.push(format!("{key} in ({values})"));
                }
                "NotIn" => {
                    let values = expr.values.unwrap_or_default().join(",");
                    parts.push(format!("{key} notin ({values})"));
                }
                "Exists" => parts.push(key),
                "DoesNotExist" => parts.push(format!("!{key}")),
                // Unknown operator: skip it rather than build an invalid selector.
                _ => {}
            }
        }
    }
    parts.join(",")
}

impl Focusable for LogsView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.list_focus.clone()
    }
}

impl TabView for LogsView {
    fn tab_title(&self, _: &App) -> SharedString {
        format!("{} · logs", self.target.name.clone().unwrap_or_default()).into()
    }

    fn tab_icon(&self, _: &App) -> Option<SharedString> {
        Some(IconName::List.path())
    }

    fn view_request(&self, _: &App) -> Option<ViewRequest> {
        Some(self.request.clone())
    }
}

impl Render for LogsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        // Filters and evictions can shorten the longest line.
        if self.scrolls_horizontally() {
            self.refresh_longest();
        }
        self.h_scroll = if self.scrolls_horizontally() {
            self.h_scroll.min(self.max_h_scroll(window))
        } else {
            0.0
        };
        let h_scrollbar = self.render_h_scrollbar(window, cx);
        let Controls {
            pod_chips,
            more_pods,
            container_menu,
            since_menu,
            json_menu,
            download,
        } = self.render_controls(cx);
        let filter_bar =
            self.render_filter_bar(pod_chips, more_pods, container_menu, since_menu, cx);
        let histogram = self.render_histogram(cx);
        let footer = self.render_footer(json_menu, download, cx);
        let following = self.list_state.is_following_tail();
        let empty = self.row_count() == 0;
        let not_started = empty.then(|| self.not_started(cx)).flatten();
        let placeholder: Option<SharedString> = empty.then(|| match &self.phase {
            Phase::NotConnected => "The cluster isn't connected.".into(),
            Phase::Resolving => "Connecting…".into(),
            Phase::Failed(err) => format!("Couldn't stream logs: {err}").into(),
            Phase::Stopped => "Stopped.".into(),
            _ if self.ring.is_empty() => "No log lines yet.".into(),
            _ => "No lines match the filters.".into(),
        });

        v_flex()
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .size_full()
            .bg(colors.background)
            .text_color(colors.text)
            .on_action(cx.listener(|this, _: &TogglePause, _, cx| this.toggle_pause(cx)))
            .on_action(cx.listener(|this, _: &JumpToBottom, _, cx| this.jump_to_bottom(cx)))
            .on_action(cx.listener(|this, _: &JumpToTop, _, cx| this.jump_to_top(cx)))
            .on_action(cx.listener(|this, _: &ToggleWrap, _, cx| this.toggle_wrap(cx)))
            .on_action(cx.listener(|this, _: &ToggleTimestamps, _, cx| this.toggle_timestamps(cx)))
            .on_action(cx.listener(|this, _: &ToggleFollow, _, cx| this.toggle_follow(cx)))
            .on_action(cx.listener(|this, _: &TogglePrevious, _, cx| {
                this.set_option(|this| this.previous = !this.previous, cx)
            }))
            .on_action(cx.listener(|this, _: &CycleJson, _, cx| {
                let next = this.json_mode.next();
                this.set_json_mode(next, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleRegex, _, cx| {
                this.search_regex = !this.search_regex;
                this.refresh_query(cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleCase, _, cx| {
                this.search_case_sensitive = !this.search_case_sensitive;
                this.refresh_query(cx);
            }))
            .on_action(cx.listener(|this, _: &FilterToMatches, _, cx| {
                this.filter_to_matches = !this.filter_to_matches;
                this.rebuild_rendered();
                cx.notify();
            }))
            .on_action(
                cx.listener(|this, _: &NextMatch, window, cx| this.go_to_match(true, window, cx)),
            )
            .on_action(cx.listener(|this, _: &PreviousMatch, window, cx| {
                this.go_to_match(false, window, cx)
            }))
            .on_action(cx.listener(|this, _: &FocusSearch, window, cx| {
                this.search_input.update(cx, |input, cx| {
                    input.focus(window, cx);
                    input.select_all(window, cx);
                });
            }))
            .on_action(cx.listener(|this, _: &FocusLines, window, cx| {
                this.list_focus.focus(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ClearSelection, _, cx| {
                this.selection = None;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &CopySelection, _, cx| this.copy_selection(cx)))
            .on_action(cx.listener(|this, _: &AskAgentAboutSelection, window, cx| {
                this.ask_agent(window, cx)
            }))
            .on_action(cx.listener(|this, _: &CopyVisible, _, cx| {
                let text = this.visible_text();
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }))
            .on_action(cx.listener(|this, _: &DownloadVisible, _, cx| this.download_visible(cx)))
            .on_action(cx.listener(|this, _: &DownloadFull, _, cx| this.download_full(cx)))
            .on_action(
                cx.listener(|this, _: &ClearFilters, window, cx| this.clear_filters(window, cx)),
            )
            .on_action(cx.listener(|this, _: &Restart, _, cx| this.restart(cx)))
            .child(filter_bar)
            .children(histogram)
            .child(
                div()
                    .id("log-lines")
                    .key_context(LIST_CONTEXT)
                    .track_focus(&self.list_focus)
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .py(u(6.0))
                    .border_t_1()
                    .border_color(colors.border_variant)
                    .on_scroll(cx.listener(Self::scroll_sideways))
                    .when(self.h_drag.is_some(), |this| {
                        this.on_mouse_move(cx.listener(Self::drag_h_scrollbar))
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.h_drag = None;
                                    cx.notify();
                                }),
                            )
                            .on_mouse_up_out(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.h_drag = None;
                                    cx.notify();
                                }),
                            )
                    })
                    .map(|this| match (not_started, placeholder) {
                        // A container that never ran: why, instead of "No log lines yet".
                        (Some((reason, message)), _) => this.child(
                            div().absolute().inset_0().child(
                                EmptyState::new("Container hasn't started")
                                    .icon(IconName::Clock)
                                    .hint(match message.trim() {
                                        "" => reason,
                                        message => format!("{reason}: {message}"),
                                    }),
                            ),
                        ),
                        (None, Some(message)) => this.child(
                            div()
                                .absolute()
                                .inset_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_color(colors.text_dim)
                                .child(message),
                        ),
                        (None, None) => this,
                    })
                    .child(
                        list(
                            self.list_state.clone(),
                            cx.processor(|this, ix: usize, window, cx| {
                                this.render_row(ix, window, cx)
                            }),
                        )
                        .size_full(),
                    )
                    .children(h_scrollbar)
                    .when(
                        self.follow && !following && !empty && self.frozen.is_none(),
                        |this| {
                            this.child(
                                div().absolute().bottom(u(12.0)).right(u(16.0)).child(
                                    Button::new("log-jump")
                                        .small()
                                        .icon(IconName::ChevronDown)
                                        .label("Jump to newest")
                                        .on_click(
                                            cx.listener(|this, _, _, cx| this.jump_to_bottom(cx)),
                                        ),
                                ),
                            )
                        },
                    ),
            )
            .child(footer)
    }
}

/// The thumb's share of the scrollbar: the visible part of the widest line.
fn thumb_share(visible: f32, max_scroll: f32) -> f32 {
    if visible <= 0.0 {
        return 1.0;
    }
    (visible / (visible + max_scroll)).clamp(0.05, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_word_at_the_start_is_not_repeated() {
        assert!(starts_with_level("INFO starting", LogLevel::Info));
        assert!(starts_with_level("[warn] disk", LogLevel::Warn));
        assert!(starts_with_level("WARNING: low", LogLevel::Warn));
        assert!(starts_with_level("ERR failed", LogLevel::Error));
        assert!(!starts_with_level("starting INFO", LogLevel::Info));
        assert!(!starts_with_level("Interesting", LogLevel::Info));
        assert!(!starts_with_level("{\"level\":\"info\"}", LogLevel::Info));
    }

    #[test]
    fn label_selector_combines_match_labels_and_match_expressions() {
        let selector = LabelSelector {
            match_labels: Some(std::collections::BTreeMap::from([(
                "app".to_string(),
                "web".to_string(),
            )])),
            match_expressions: Some(vec![
                k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelectorRequirement {
                    key: "tier".to_string(),
                    operator: "In".to_string(),
                    values: Some(vec!["frontend".to_string(), "edge".to_string()]),
                },
                k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelectorRequirement {
                    key: "env".to_string(),
                    operator: "NotIn".to_string(),
                    values: Some(vec!["dev".to_string()]),
                },
                k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelectorRequirement {
                    key: "canary".to_string(),
                    operator: "DoesNotExist".to_string(),
                    values: None,
                },
                k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelectorRequirement {
                    key: "region".to_string(),
                    operator: "Exists".to_string(),
                    values: None,
                },
            ]),
        };
        assert_eq!(
            label_selector_to_string(selector),
            "app=web,tier in (frontend,edge),env notin (dev),!canary,region"
        );
    }

    #[test]
    fn label_selector_with_only_match_expressions_is_not_empty() {
        let selector = LabelSelector {
            match_labels: None,
            match_expressions: Some(vec![
                k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelectorRequirement {
                    key: "app".to_string(),
                    operator: "In".to_string(),
                    values: Some(vec!["payments".to_string()]),
                },
            ]),
        };
        assert_eq!(label_selector_to_string(selector), "app in (payments)");
    }

    #[test]
    fn empty_label_selector_yields_empty_string() {
        assert_eq!(label_selector_to_string(LabelSelector::default()), "");
    }

    #[test]
    fn since_choices_map_to_stream_options() {
        let options = SinceChoice::Tail(500).options(true, false);
        assert_eq!(options.tail_lines, Some(500));
        assert_eq!(options.since, Since::Start);
        let options = SinceChoice::Minutes(15).options(true, false);
        assert_eq!(options.since, Since::Seconds(900));
        assert_eq!(options.tail_lines, None);
        assert_eq!(SinceChoice::Minutes(15).label(), "since 15m");
        assert_eq!(SinceChoice::Minutes(360).label(), "since 6h");
        assert_eq!(SinceChoice::Tail(1000).label(), "last 1,000");
        assert_eq!(
            SinceChoice::Everything.options(false, true).tail_lines,
            None
        );
    }

    #[test]
    fn program_colors_read_on_both_themes() {
        for colors in [Colors::graphite(), Colors::paper()] {
            assert_eq!(ansi_color(AnsiColor::Indexed(1), &colors), colors.red);
            assert_eq!(ansi_color(AnsiColor::Indexed(10), &colors), colors.green);
            let background: gpui::Rgba = colors.background.into();
            let background = Rgb::new(background.r, background.g, background.b);
            // Navy, pale yellow and a gray: each unreadable on one of the themes as it is.
            for color in [
                AnsiColor::Indexed(17),
                AnsiColor::Rgb(255, 255, 200),
                AnsiColor::Indexed(238),
            ] {
                let shown: gpui::Rgba = ansi_color(color, &colors).into();
                let contrast = Rgb::new(shown.r, shown.g, shown.b).contrast(background);
                assert!(contrast >= 4.4, "{color:?}: {contrast}");
            }
        }
    }

    #[gpui::test]
    fn ansi_colors_can_be_turned_off(cx: &mut gpui::TestAppContext) {
        let (_dir, window) = open_view(cx);
        window
            .update(cx, |view, _, cx| {
                let (text, spans) = crate::ansi::parse("\x1b[31mERROR\x1b[0m boom");
                let mut line = raw("p", &text);
                line.spans = spans;
                view.apply_events(vec![StreamEvent::Lines(vec![line])], cx);
                let colors = Colors::graphite();
                let highlights = |view: &LogsView, cx: &App| {
                    let line = view.ring.iter().next().unwrap();
                    assert_eq!(line.text, "ERROR boom");
                    view.own_highlights(line, &colors, cx).len()
                };
                assert_eq!(highlights(view, cx), 1);
                Settings::update::<LogsSettings>(cx, |logs| logs.ansi_colors = false);
                assert_eq!(highlights(view, cx), 0);
            })
            .unwrap();
    }

    fn raw(pod: &str, text: &str) -> RawLine {
        RawLine {
            pod: pod.into(),
            container: "app".into(),
            timestamp: None,
            text: text.into(),
            spans: Vec::new(),
        }
    }

    fn open_view(
        cx: &mut gpui::TestAppContext,
    ) -> (tempfile::TempDir, gpui::WindowHandle<LogsView>) {
        let dir = tempfile::tempdir().unwrap();
        cx.update(|cx| {
            kubyl_core::init(cx);
            kubyl_settings::init_with_dir(cx, dir.path());
            kubyl_ui::init(cx);
            Settings::register::<LogsSettings>(cx);
            SessionRegistry::install(cx);
        });
        let window = cx.add_window(|window, cx| LogsView::new(None, window, cx));
        (dir, window)
    }

    #[gpui::test]
    fn filters_search_and_pause_stay_consistent(cx: &mut gpui::TestAppContext) {
        let (_dir, window) = open_view(cx);
        window
            .update(cx, |view, _, cx| {
                view.apply_events(
                    vec![
                        StreamEvent::PodJoined {
                            pod: "web-aaaaa".into(),
                            containers: vec!["app".into()],
                            initial: true,
                        },
                        StreamEvent::Lines(vec![
                            raw("web-aaaaa", "INFO started"),
                            raw("web-bbbbb", "ERROR upstream timeout"),
                            raw("web-aaaaa", "WARN slow"),
                        ]),
                    ],
                    cx,
                );
                assert_eq!(view.rendered.len(), 3);
                assert_eq!(view.list_state.item_count(), 3);
                assert_eq!(view.level_counts[level_index(LogLevel::Error)], 1);

                view.set_query("timeout".into(), cx);
                assert_eq!(view.cursor.count(), 1);
                view.filter_to_matches = true;
                view.rebuild_rendered();
                assert_eq!(view.rendered.len(), 1);
                assert_eq!(view.list_state.item_count(), 1);

                // New lines are filtered incrementally.
                view.apply_events(
                    vec![StreamEvent::Lines(vec![
                        raw("web-bbbbb", "INFO retry after TIMEOUT"),
                        raw("web-bbbbb", "INFO ok"),
                    ])],
                    cx,
                );
                assert_eq!(view.rendered.len(), 2);
                assert_eq!(view.list_state.item_count(), 2);
                assert_eq!(view.cursor.count(), 2);

                view.filter_to_matches = false;
                view.rebuild_rendered();
                assert_eq!(view.rendered.len(), 5);

                view.toggle_level(LogLevel::Info, cx);
                assert_eq!(view.rendered.len(), 2);
                view.toggle_level(LogLevel::Info, cx);

                // Pausing freezes the rows while the buffer keeps filling.
                view.toggle_pause(cx);
                view.apply_events(
                    vec![StreamEvent::Lines(vec![raw("web-aaaaa", "INFO x")])],
                    cx,
                );
                assert_eq!(view.row_count(), 5);
                assert_eq!(view.paused_new_lines, 1);
                // Filters still apply to the paused lines, without letting new ones in.
                view.toggle_level(LogLevel::Info, cx);
                assert_eq!(view.row_count(), 2);
                assert_eq!(view.list_state.item_count(), 2);
                view.toggle_level(LogLevel::Info, cx);
                assert_eq!(view.row_count(), 5);
                view.toggle_pause(cx);
                assert_eq!(view.row_count(), 6);
                assert_eq!(view.list_state.item_count(), 6);

                // A pod leaving marks its chip and adds a marker row.
                view.apply_events(vec![StreamEvent::PodGone("web-aaaaa".into())], cx);
                assert!(
                    view.pods
                        .iter()
                        .any(|p| p.name.as_ref() == "web-aaaaa" && p.gone)
                );
                assert_eq!(view.row_count(), 7);
            })
            .unwrap();
    }

    #[test]
    fn gone_pod_chips_are_bounded() {
        let mut pods: Vec<PodChip> = (0..MAX_GONE_CHIPS + 5)
            .map(|i| PodChip {
                name: format!("old-{i}").into(),
                color_index: 0,
                gone: true,
            })
            .collect();
        pods.push(PodChip {
            name: "live".into(),
            color_index: 0,
            gone: false,
        });
        prune_gone_chips(&mut pods);
        assert_eq!(pods.len(), MAX_GONE_CHIPS + 1);
        assert_eq!(pods[0].name.as_ref(), "old-5");
        assert!(pods.iter().any(|p| p.name.as_ref() == "live"));
    }

    #[gpui::test]
    fn eviction_keeps_counts_and_rows_in_sync(cx: &mut gpui::TestAppContext) {
        let (_dir, window) = open_view(cx);
        window
            .update(cx, |view, _, cx| {
                view.ring = LogRingBuffer::new(5);
                // More lines than the capacity in one batch, then again in small batches.
                let lines: Vec<RawLine> = (0..12)
                    .map(|i| {
                        raw(
                            "p",
                            &format!("{} line {i}", if i % 2 == 0 { "ERROR" } else { "INFO" }),
                        )
                    })
                    .collect();
                view.apply_events(vec![StreamEvent::Lines(lines)], cx);
                assert_eq!(view.ring.len(), 5);
                assert_eq!(view.rendered.len(), 5);
                assert_eq!(view.list_state.item_count(), 5);
                for i in 0..7 {
                    view.apply_events(
                        vec![StreamEvent::Lines(vec![raw("p", &format!("WARN {i}"))])],
                        cx,
                    );
                    assert_eq!(view.list_state.item_count(), view.rendered.len());
                }
                let total: usize = view.level_counts.iter().sum();
                assert_eq!(total, 5);
                assert_eq!(view.level_counts[level_index(LogLevel::Warn)], 5);
                assert_eq!(view.ring.evicted(), 14);
            })
            .unwrap();
    }

    #[gpui::test]
    fn stack_traces_take_the_level_of_their_line(cx: &mut gpui::TestAppContext) {
        let (_dir, window) = open_view(cx);
        window
            .update(cx, |view, _, cx| {
                view.apply_events(
                    vec![StreamEvent::Lines(vec![
                        raw(
                            "kc-0",
                            "2026-09-25 10:25:16,400 ERROR [org.keycloak.Broker] (t-97) failed",
                        ),
                        raw("kc-0", "\tat org.keycloak.Broker.login(Broker.java:120)"),
                        raw(
                            "kc-1",
                            "2026-09-25 10:25:16,401 INFO  [org.keycloak] (t-1) other pod",
                        ),
                        raw("kc-0", "Caused by: java.io.IOException: closed"),
                        raw("kc-0", "\t... 12 more"),
                        raw(
                            "kc-0",
                            "2026-09-25 10:25:17,443 WARN  [org.keycloak.services] (t-97) next",
                        ),
                    ])],
                    cx,
                );
                assert_eq!(view.level_counts[level_index(LogLevel::Error)], 4);
                assert_eq!(view.level_counts[level_index(LogLevel::Info)], 1);
                assert_eq!(view.level_counts[level_index(LogLevel::Warn)], 1);
                assert_eq!(view.level_counts[level_index(LogLevel::Unknown)], 0);
            })
            .unwrap();
    }

    #[gpui::test]
    fn json_fields_filter_lines(cx: &mut gpui::TestAppContext) {
        let (_dir, window) = open_view(cx);
        window
            .update(cx, |view, _, cx| {
                view.apply_events(
                    vec![StreamEvent::Lines(vec![
                        raw("p", r#"{"level":"info","svc":"payments"}"#),
                        raw("p", r#"{"level":"error","svc":"auth"}"#),
                        raw("p", r#"{"level":"info","svc":"payments"}"#),
                    ])],
                    cx,
                );
                view.add_field_filter(
                    FieldFilter {
                        field: "svc".into(),
                        value: "payments".into(),
                    },
                    cx,
                );
                assert_eq!(view.rendered.len(), 2);
                // New lines respect the field filter too.
                view.apply_events(
                    vec![StreamEvent::Lines(vec![raw("p", r#"{"svc":"auth"}"#)])],
                    cx,
                );
                assert_eq!(view.rendered.len(), 2);
                view.remove_field_filter(0, cx);
                assert_eq!(view.rendered.len(), 4);
            })
            .unwrap();
    }

    /// 5,000 lines/s arrive as ~84 lines per 16 ms frame. Ingesting them (level detection,
    /// filters, search, list splicing) must leave most of the frame for rendering, which only
    /// touches the visible rows. Prints the cost; the bound is loose for debug builds.
    #[gpui::test]
    fn five_thousand_lines_per_second_fit_the_frame_budget(cx: &mut gpui::TestAppContext) {
        let (_dir, window) = open_view(cx);
        window
            .update(cx, |view, _, cx| {
                view.set_query("timeout".into(), cx);
                let start = Instant::now();
                let mut n = 0;
                for _frame in 0..60 {
                    let batch: Vec<RawLine> = (0..84)
                        .map(|_| {
                            n += 1;
                            let text = if n % 13 == 0 {
                                "ERROR upstream timeout after 2000ms".to_string()
                            } else {
                                format!(
                                    r#"{{"level":"info","msg":"POST /v1/checkout 200","order":"ord_{n}"}}"#
                                )
                            };
                            RawLine {
                                pod: format!("web-{}", n % 3),
                                container: "api".into(),
                                timestamp: Some(jiff::Timestamp::now()),
                                text,
                                spans: Vec::new(),
                            }
                        })
                        .collect();
                    view.apply_events(vec![StreamEvent::Lines(batch)], cx);
                }
                let elapsed = start.elapsed();
                let per_frame = elapsed / 60;
                println!("5,040 lines in 60 batches: {elapsed:?} total, {per_frame:?} per frame");
                assert_eq!(view.ring.len(), 5040);
                assert_eq!(view.cursor.count(), 5040 / 13);
                assert!(per_frame < Duration::from_millis(16), "{per_frame:?} per frame");
            })
            .unwrap();
    }

    #[test]
    fn times_show_milliseconds() {
        let ts: jiff::Timestamp = "2026-09-25T10:42:17.902123456Z".parse().unwrap();
        assert_eq!(
            ts.to_zoned(TimeZone::UTC)
                .strftime("%H:%M:%S%.3f")
                .to_string(),
            "10:42:17.902"
        );
    }

    #[test]
    fn parses_since_times() {
        let tz = TimeZone::fixed(jiff::tz::offset(2));
        let at = parse_since_time("2026-09-25 10:42", &tz).unwrap();
        assert_eq!(at.to_string(), "2026-09-25T08:42:00Z");
        let at = parse_since_time("2026-09-25T10:42:05Z", &tz).unwrap();
        assert_eq!(at.to_string(), "2026-09-25T10:42:05Z");
        let at = parse_since_time("00:00", &tz).unwrap();
        assert!(at <= jiff::Timestamp::now());
        assert!(parse_since_time("yesterday-ish", &tz).is_err());
        let options = SinceChoice::Time(at).options(true, false);
        assert_eq!(options.since, Since::Time(at));
        assert_eq!(options.tail_lines, None);
    }

    #[test]
    fn thousands_groups_digits() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1284), "1,284");
        assert_eq!(thousands(1_000_000), "1,000,000");
    }

    #[test]
    fn rate_meter_averages_over_its_window() {
        let mut meter = RateMeter::default();
        let start = Instant::now();
        meter.add(start, 100);
        meter.add(start + Duration::from_secs(1), 100);
        assert_eq!(meter.per_second(start + Duration::from_secs(2)), 40.0);
        assert_eq!(meter.per_second(start + Duration::from_secs(10)), 0.0);
    }
}
