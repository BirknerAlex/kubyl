//! The details of one object: the right dock panel (follows the list selection) and the
//! Details / Describe tabs.
//!
//! Summary: status pills (with +/− scaling for Deployments, StatefulSets and ReplicaSets),
//! owner chain, containers and ports (pods; ports forward with one click), usage, labels,
//! annotations,
//! conditions, related objects (selector → pods, Service → Endpoints, PVC → PV, Ingress →
//! Services/Secrets), kind-specific sections (Deployment rollout history, Node capacity and
//! taints) and recent events. Describe: `kubectl describe`-like text with events. YAML, Logs,
//! Terminal and Files are other crates' views, built through the [`ViewRegistry`].
//!
//! Related stores (events, pods, owners…) are acquired only after the selection has been
//! stable for [`SETTLE`], so scrolling through thousands of rows doesn't start watches.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AnyElement, AnyView, App, AppContext as _, ClipboardItem, Context, ElementId, Entity,
    FocusHandle, Focusable, FontWeight, Hsla, IntoElement, Render, SharedString, Subscription,
    Task, Window, div, prelude::*,
};
use kubyl_charts::data::{limit_share, share_percent};
use kubyl_charts::{Sparkline, limit_color, limit_share_color};
use kubyl_core::actions::{ForwardPort, OpenView, StopForward};
use kubyl_core::forwards::ActiveForwards;
use kubyl_core::{
    ActiveView, ChromeRegistry, ClusterCaps, ClusterId, DockPanel, DockPosition, Gvr, Inspector,
    Notification, NotificationCenter, ResourceRef, TabHandle, TabView, Tone, ViewKind,
    ViewRegistry, ViewRequest,
};
use kubyl_kube::ConnectionManager;
use kubyl_resources::columns::{
    event_message, event_time, job_status, job_tone, node_roles, node_status, pod_status,
    status_tone,
};
use kubyl_resources::format::{
    array_at, format_bytes, format_cpu, human_duration, int_at, map_pairs, object_age,
    parse_quantity, seconds_since, str_at, timestamp,
};
use kubyl_resources::metrics::{Metrics, SourceStatus};
use kubyl_resources::route;
use kubyl_resources::{
    ResourceSelection, ResourceStore, ResourceStores, StoreHandle, StoreKey, object_key,
};
use kubyl_ui::{
    ActiveColors, Button, Chip, Colors, EmptyState, Icon, IconButton, IconName, IssueCard, KvList,
    Pill, QuickAction, Selectable, SelectionScope, StatusDot, StatusPill, UnderlineTab, fonts,
    h_flex, kv_text, quick_actions, tone_color, truncate_middle, u, underline_tabs, v_flex,
};
use serde_json::Value;

use crate::catalog;
use crate::dialogs::{self, ConfirmSpec};

mod admission;
mod data;
mod devices;
mod gateway;
mod jobs;
mod parts;
mod routes;
mod views;
mod vpa;

/// How long the selection must stay put before related objects are loaded.
const SETTLE: Duration = Duration::from_millis(250);
/// Clicks on +/− within this time become one scale request.
const SCALE_DEBOUNCE: Duration = Duration::from_millis(350);
/// Kinds with a `scale` subresource that the summary scales with +/−.
const SCALABLE: &[&str] = &["deployments", "statefulsets", "replicasets"];

/// What the details show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub cluster: ClusterId,
    pub gvr: Gvr,
    pub kind: String,
    pub namespace: Option<String>,
    pub name: String,
}

impl Target {
    fn from_ref(target: &ResourceRef, kind: String) -> Option<Self> {
        Some(Self {
            cluster: target.cluster.clone(),
            gvr: target.gvr.clone(),
            kind,
            namespace: target.namespace.clone(),
            name: target.name.clone()?,
        })
    }

    fn key(&self) -> kubyl_resources::ObjectKey {
        object_key(self.namespace.as_deref(), &self.name)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mode {
    Summary,
    Describe,
    /// Every event about the object, newest first (the Overview shows the last few).
    Events,
    /// Inline YAML editor sub-tab (built on demand via [`ViewRegistry`]).
    Yaml,
    /// Inline logs sub-tab (built on demand via [`ViewRegistry`]).
    Logs,
    /// Inline exec terminal sub-tab (built on demand via [`ViewRegistry`]).
    Terminal,
    /// Inline file browser sub-tab (built on demand via [`ViewRegistry`]).
    Files,
}

/// Maps an extra sub-tab to the [`ViewKind`] it builds through the shared [`ViewRegistry`].
/// `Summary`/`Describe` aren't served this way, so they return `None`.
fn extra_view_kind(mode: Mode) -> Option<ViewKind> {
    match mode {
        Mode::Yaml => Some(ViewKind::Yaml),
        Mode::Logs => Some(ViewKind::Logs),
        Mode::Terminal => Some(ViewKind::Terminal),
        Mode::Files => Some(ViewKind::Files),
        Mode::Summary | Mode::Describe | Mode::Events => None,
    }
}

/// Mirrors `kubyl_logs::logs_applicable` (`ShowLogs`): pods, and the workloads and Services
/// whose pod selector logs can follow.
fn logs_applicable(resource: &str) -> bool {
    matches!(
        resource,
        "pods"
            | "deployments"
            | "statefulsets"
            | "daemonsets"
            | "replicasets"
            | "jobs"
            | "services"
    )
}

/// Mirrors `kubyl_terminal`'s `ShowShell`/`NodeShell` availability: pods and nodes on a
/// non-read-only cluster (a node shell here waits for its own "Start Node Shell" confirmation
/// instead of the `Node: Shell…` action's dialog).
fn terminal_applicable(resource: &str, caps: &ClusterCaps) -> bool {
    matches!(resource, "pods" | "nodes") && !caps.read_only
}

/// Mirrors `kubyl_files`'s "Pod: Browse Files": pods on a non-read-only cluster.
fn files_applicable(resource: &str, caps: &ClusterCaps) -> bool {
    resource == "pods" && !caps.read_only
}

/// A scale request from the summary's +/− buttons, until the object shows it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct PendingScale {
    replicas: i64,
}

/// One row of a Ports list.
struct PortRow {
    port: u16,
    /// `8080/TCP → 8080` or `8080/TCP`.
    label: String,
    /// The port name and, for pods, the container.
    detail: String,
    tcp: bool,
}

/// A cached extra sub-tab view, built once per target so switching tabs doesn't rebuild or
/// reconnect the underlying kube watch/exec/log-stream.
struct ExtraTab {
    handle: Box<dyn TabHandle>,
    _subscription: Subscription,
}

/// Stores for related objects, acquired once the selection settles.
#[derive(Default)]
struct Related {
    events: Option<StoreHandle>,
    pods: Option<StoreHandle>,
    replica_sets: Option<StoreHandle>,
    /// A CronJob's Jobs (its pods are in `pods`).
    jobs: Option<StoreHandle>,
    endpoints: Option<StoreHandle>,
    volume: Option<StoreHandle>,
    /// A Route's backends: the namespace's Services and the backends' EndpointSlices.
    services: Option<StoreHandle>,
    endpoint_slices: Option<StoreHandle>,
    /// Stores of owners, one per level of the chain.
    owners: Vec<StoreHandle>,
    /// Stores the resource-view sections use (phase 24), by name: `claims`, `slices`,
    /// `bindings`, `routes:HTTPRoute`…
    named: HashMap<String, StoreHandle>,
    /// Values the sections derive from named stores, with the generations they were built from
    /// (`DetailsContent::derived`).
    derived: views::Derived,
    /// What the resource-view watches were started for (`views::views_inputs`), once loaded.
    views_inputs: Option<String>,
    _observers: Vec<Subscription>,
}

/// The shared details renderer.
pub struct DetailsContent {
    target: Option<Target>,
    mode: Mode,
    object: Option<Arc<Value>>,
    /// The object no longer exists.
    gone: bool,
    source: Option<Entity<ResourceStore>>,
    /// The store the list passed in (`source` may be a watch of the object itself instead).
    given: Option<Entity<ResourceStore>>,
    own: Option<StoreHandle>,
    related: Related,
    settle: Option<Task<()>>,
    _source_observer: Option<Subscription>,
    /// Cached Yaml/Logs/Terminal sub-tab views, built lazily and kept until the target changes.
    extra: HashMap<Mode, ExtraTab>,
    /// Secret `data`/`stringData` keys whose decoded value is currently revealed.
    revealed: std::collections::HashSet<String>,
    /// ConfigMap and Secret data: decoded model, collapsed/expanded keys, key filter.
    data: data::DataUi,
    scale_pending: Option<PendingScale>,
    scale_task: Option<Task<()>>,
    _forwards_observer: Subscription,
    _metrics_observer: Subscription,
    /// Sections other crates contribute (`ChromeRegistry::add_details_section`), built once per
    /// target.
    sections: Option<(Target, Vec<AnyView>)>,
    /// The last lines of the crashed container's previous instance, for the crash card.
    previous_tail: Option<PreviousTail>,
}

/// The crash card's log excerpt, per pod, container and restart count (a new crash fetches
/// again).
struct PreviousTail {
    key: (ClusterId, String, String, String, i64),
    /// `None` while loading or when the fetch failed (the card keeps the status message).
    lines: Option<Vec<String>>,
    _task: Option<Task<()>>,
}

/// Lines of the previous instance the crash card shows.
const PREVIOUS_TAIL_LINES: i64 = 5;

impl DetailsContent {
    fn new(mode: Mode, cx: &mut Context<Self>) -> Self {
        Self {
            target: None,
            mode,
            object: None,
            gone: false,
            source: None,
            given: None,
            own: None,
            related: Related::default(),
            settle: None,
            _source_observer: None,
            extra: HashMap::new(),
            revealed: std::collections::HashSet::new(),
            data: data::DataUi::default(),
            scale_pending: None,
            scale_task: None,
            // Port rows show running forwards.
            _forwards_observer: cx.observe_global::<ActiveForwards>(|_, cx| cx.notify()),
            // Usage numbers and sparklines.
            _metrics_observer: cx.observe_global::<Metrics>(|_, cx| cx.notify()),
            sections: None,
            previous_tail: None,
        }
    }

    /// Shows `target`. `object`/`store` come from the list when available; otherwise the view
    /// watches the object itself.
    fn set_target(
        &mut self,
        target: Option<Target>,
        object: Option<Arc<Value>>,
        store: Option<Entity<ResourceStore>>,
        cx: &mut Context<Self>,
    ) {
        if target == self.target && store == self.given {
            // With a watch of the object itself (ConfigMaps, Secrets: their list is metadata
            // only), keep its full object; the list's copy would hide the data again.
            if object.is_some() && (self.own.is_none() || self.object.is_none()) {
                self.object = object;
            }
            return;
        }
        let same_object = target == self.target;
        self.target = target.clone();
        self.object = object;
        self.gone = false;
        if !same_object {
            self.related = Related::default();
            self.extra.clear();
            self.sections = None;
            self.revealed.clear();
            self.reset_data();
            self.scale_pending = None;
            // A scale that is waiting to be sent or running still goes out for the old target.
            if let Some(task) = self.scale_task.take() {
                task.detach();
            }
            // Fall back to Summary if the new target doesn't offer the sub-tab that was open
            // (e.g. navigating from a Pod's Terminal tab to a ConfigMap).
            let mode_valid = match (&target, self.mode) {
                (_, Mode::Summary | Mode::Describe | Mode::Events | Mode::Yaml) => target.is_some(),
                (None, _) => false,
                (Some(t), Mode::Logs) => logs_applicable(&t.gvr.resource),
                (Some(t), Mode::Terminal | Mode::Files) => {
                    let caps = ConnectionManager::try_global(cx)
                        .map(|m| m.read(cx).caps(&t.cluster))
                        .unwrap_or_default();
                    match self.mode {
                        Mode::Files => files_applicable(&t.gvr.resource, &caps),
                        _ => terminal_applicable(&t.gvr.resource, &caps),
                    }
                }
            };
            if !mode_valid {
                self.mode = Mode::Summary;
            }
        }
        self.own = None;
        self._source_observer = None;
        self.given = store.clone();
        self.source = store.clone();
        let Some(target) = target else {
            self.settle = None;
            cx.notify();
            return;
        };
        let store = match store {
            Some(store) => store,
            None => self.watch_object(&target, cx),
        };
        self.observe_source(store.clone(), cx);
        if self.object.is_none() {
            self.object = store.read(cx).get(&target.key()).cloned();
        }
        if !same_object {
            self.settle = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SETTLE).await;
                this.update(cx, |this, cx| this.load_related(cx)).ok();
            }));
        }
        cx.notify();
    }

    /// Watches the shown object by itself (full, by name).
    fn watch_object(&mut self, target: &Target, cx: &mut Context<Self>) -> Entity<ResourceStore> {
        let key = StoreKey::new(
            target.cluster.clone(),
            target.gvr.clone(),
            target.namespace.clone(),
        )
        .fields(format!("metadata.name={}", target.name));
        let handle = ResourceStores::acquire(cx, key);
        let entity = handle.entity().clone();
        self.own = Some(handle);
        entity
    }

    /// Follows the object in `store`.
    fn observe_source(&mut self, store: Entity<ResourceStore>, cx: &mut Context<Self>) {
        self.source = Some(store.clone());
        self._source_observer = Some(cx.observe(&store, |this, store, cx| {
            let Some(target) = &this.target else {
                return;
            };
            let store = store.read(cx);
            match store.get(&target.key()) {
                Some(object) => {
                    this.object = Some(object.clone());
                    this.gone = false;
                }
                None if store.status().is_ready() => this.gone = true,
                None => {}
            }
            this.refresh_views_related(cx);
            cx.notify();
        }));
    }

    /// Sections from other crates for `target` (built when the target changes).
    fn contributed_sections(&mut self, target: &Target, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if self.sections.as_ref().map(|(t, _)| t) != Some(target) {
            let reference = ResourceRef::object(
                target.cluster.clone(),
                target.gvr.clone(),
                target.namespace.clone(),
                target.name.clone(),
            );
            let builders: Vec<_> = ChromeRegistry::global(cx).details_sections().to_vec();
            let views = builders
                .iter()
                .filter_map(|section| section.build(&reference, &target.kind, cx))
                .collect();
            self.sections = Some((target.clone(), views));
        }
        self.sections
            .as_ref()
            .map(|(_, views)| views.iter().map(|v| v.clone().into_any_element()).collect())
            .unwrap_or_default()
    }

    fn set_mode(&mut self, mode: Mode, cx: &mut Context<Self>) {
        self.mode = mode;
        cx.notify();
    }

    /// Builds (or returns the cached) view for an extra sub-tab (Yaml/Logs/Terminal), via the
    /// shared [`ViewRegistry`] rather than dispatching [`OpenView`] (which would open a
    /// separate top-level pane tab instead of rendering inline here).
    fn ensure_extra_view(
        &mut self,
        mode: Mode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyView> {
        if let Some(existing) = self.extra.get(&mode) {
            return Some(existing.handle.to_any_view());
        }
        let kind = extra_view_kind(mode)?;
        let target = self.target.as_ref()?;
        let reference = ResourceRef::object(
            target.cluster.clone(),
            target.gvr.clone(),
            target.namespace.clone(),
            target.name.clone(),
        );
        let request = ViewRequest::for_resource(kind, reference);
        let handle = ViewRegistry::build(&request, window, cx)?;
        let weak = cx.entity().downgrade();
        let subscription = handle.observe(
            cx,
            Box::new(move |cx| {
                weak.update(cx, |_, cx| cx.notify()).ok();
            }),
        );
        let view = handle.to_any_view();
        self.extra.insert(
            mode,
            ExtraTab {
                handle,
                _subscription: subscription,
            },
        );
        Some(view)
    }

    fn observe_store(&mut self, handle: &StoreHandle, cx: &mut Context<Self>) {
        self.related
            ._observers
            .push(cx.observe(handle.entity(), |_, _, cx| cx.notify()));
    }

    fn acquire(&mut self, key: StoreKey, cx: &mut Context<Self>) -> StoreHandle {
        let handle = ResourceStores::acquire(cx, key);
        self.observe_store(&handle, cx);
        handle
    }

    /// Acquires the stores for related objects of the current target.
    fn load_related(&mut self, cx: &mut Context<Self>) {
        let (Some(target), Some(object)) = (self.target.clone(), self.object.clone()) else {
            return;
        };
        let cluster = target.cluster.clone();
        let ns = target.namespace.clone();
        let core = |resource: &str| Gvr::new("", "v1", resource);

        // Lists of kinds without a column provider (ConfigMaps) watch metadata only: the Data
        // section needs the whole object, so watch it by itself once the selection settled.
        if matches!(target.kind.as_str(), "ConfigMap" | "Secret")
            && self.own.is_none()
            && self
                .source
                .as_ref()
                .is_some_and(|s| s.read(cx).key().mode == kubyl_resources::StoreMode::Metadata)
        {
            let store = self.watch_object(&target, cx);
            if let Some(object) = store.read(cx).get(&target.key()).cloned() {
                self.object = Some(object);
            }
            self.observe_source(store, cx);
        }

        // Events about the object.
        let events = match &ns {
            Some(ns) => StoreKey::new(cluster.clone(), core("events"), Some(ns.clone())).fields(
                format!("involvedObject.uid={}", str_at(&object, "/metadata/uid")),
            ),
            None => StoreKey::new(cluster.clone(), core("events"), None).fields(format!(
                "involvedObject.kind={},involvedObject.name={}",
                target.kind, target.name
            )),
        };
        self.related.events = Some(self.acquire(events, cx));

        // Pods selected by the object.
        if selector_of(&target.kind, &object).is_some()
            && let Some(ns) = &ns
        {
            let pods = StoreKey::new(cluster.clone(), core("pods"), Some(ns.clone()));
            self.related.pods = Some(self.acquire(pods, cx));
        }
        match target.kind.as_str() {
            "Deployment" => {
                let key = StoreKey::new(
                    cluster.clone(),
                    Gvr::new("apps", "v1", "replicasets"),
                    ns.clone(),
                );
                self.related.replica_sets = Some(self.acquire(key, cx));
            }
            "CronJob" => {
                let key =
                    StoreKey::new(cluster.clone(), Gvr::new("batch", "v1", "jobs"), ns.clone());
                self.related.jobs = Some(self.acquire(key, cx));
                if let Some(ns) = &ns {
                    let pods = StoreKey::new(cluster.clone(), core("pods"), Some(ns.clone()));
                    self.related.pods = Some(self.acquire(pods, cx));
                }
            }
            "Service" => {
                let key = StoreKey::new(cluster.clone(), core("endpoints"), ns.clone())
                    .fields(format!("metadata.name={}", target.name));
                self.related.endpoints = Some(self.acquire(key, cx));
            }
            // Backend Services → their EndpointSlices and pods.
            "Route" if target.gvr.group == route::GROUP => {
                let services: Vec<String> = route::Route::parse(&object)
                    .services()
                    .map(|b| b.name.clone())
                    .collect();
                if let Some(ns) = &ns
                    && !services.is_empty()
                {
                    let key = StoreKey::new(cluster.clone(), core("services"), Some(ns.clone()));
                    self.related.services = Some(self.acquire(key, cx));
                    let key = StoreKey::new(
                        cluster.clone(),
                        Gvr::new("discovery.k8s.io", "v1", "endpointslices"),
                        Some(ns.clone()),
                    )
                    .labels(format!(
                        "kubernetes.io/service-name in ({})",
                        services.join(",")
                    ));
                    self.related.endpoint_slices = Some(self.acquire(key, cx));
                    let pods = StoreKey::new(cluster.clone(), core("pods"), Some(ns.clone()));
                    self.related.pods = Some(self.acquire(pods, cx));
                }
            }
            // Who uses them ("Used by").
            "ConfigMap" | "Secret" => {
                if let Some(ns) = &ns {
                    let pods = StoreKey::new(cluster.clone(), core("pods"), Some(ns.clone()));
                    self.related.pods = Some(self.acquire(pods, cx));
                }
            }
            "PersistentVolumeClaim" => {
                let volume = str_at(&object, "/spec/volumeName");
                if !volume.is_empty() {
                    let key = StoreKey::new(cluster.clone(), core("persistentvolumes"), None)
                        .fields(format!("metadata.name={volume}"));
                    self.related.volume = Some(self.acquire(key, cx));
                }
                // The pods using the claim.
                if let Some(ns) = &ns {
                    let pods = StoreKey::new(cluster.clone(), core("pods"), Some(ns.clone()));
                    self.related.pods = Some(self.acquire(pods, cx));
                }
            }
            _ => {}
        }
        self.load_views_related(&target, &object, cx);
        self.load_owner_level(0, cx);
        cx.notify();
    }

    /// Watches the owner at `level` of the chain (metadata only) to find the next owner.
    fn load_owner_level(&mut self, level: usize, cx: &mut Context<Self>) {
        if level >= 3 {
            return;
        }
        let chain = self.owner_chain(cx);
        let Some(owner) = chain.get(level) else {
            return;
        };
        let Some(gvr) = owner.gvr.clone() else {
            return;
        };
        let Some(target) = &self.target else {
            return;
        };
        let key = StoreKey::new(target.cluster.clone(), gvr, target.namespace.clone()).metadata();
        let handle = ResourceStores::acquire(cx, key);
        self.related
            ._observers
            .push(cx.observe(handle.entity(), move |this, _, cx| {
                if this.related.owners.len() == level + 1 {
                    this.load_owner_level(level + 1, cx);
                }
                cx.notify();
            }));
        self.related.owners.push(handle);
    }

    /// The owner chain from the direct owner upwards: `[ReplicaSet x, Deployment y]`.
    fn owner_chain(&self, cx: &App) -> Vec<Owner> {
        let Some(object) = &self.object else {
            return Vec::new();
        };
        let Some(target) = &self.target else {
            return Vec::new();
        };
        let discovery =
            ConnectionManager::try_global(cx).and_then(|m| m.read(cx).discovery(&target.cluster));
        let mut chain = Vec::new();
        let mut current = object.clone();
        for level in 0..3 {
            let Some(reference) = array_at(&current, "/metadata/ownerReferences")
                .iter()
                .find(|o| o["controller"].as_bool() == Some(true))
                .or_else(|| array_at(&current, "/metadata/ownerReferences").first())
                .cloned()
            else {
                break;
            };
            let kind = str_at(&reference, "/kind").to_string();
            let name = str_at(&reference, "/name").to_string();
            let (group, version) = match str_at(&reference, "/apiVersion").split_once('/') {
                Some((g, v)) => (g.to_string(), v.to_string()),
                None => (String::new(), str_at(&reference, "/apiVersion").to_string()),
            };
            let gvr = discovery.as_ref().and_then(|d| {
                d.by_gvk(&kubyl_core::Gvk::new(
                    group.clone(),
                    version.clone(),
                    kind.clone(),
                ))
                .map(|r| r.gvr.clone())
            });
            chain.push(Owner {
                kind,
                name: name.clone(),
                gvr: gvr.clone(),
            });
            let next = self.related.owners.get(level).and_then(|store| {
                store
                    .read(cx)
                    .get(&object_key(target.namespace.as_deref(), &name))
                    .cloned()
            });
            match next {
                Some(next) => current = next,
                None => break,
            }
        }
        chain
    }

    fn title(&self) -> SharedString {
        match &self.target {
            Some(target) => format!("{} details", target.kind).into(),
            None => "Details".into(),
        }
    }
}

#[derive(Clone, Debug)]
struct Owner {
    kind: String,
    name: String,
    gvr: Option<Gvr>,
}

/// The label selector of workloads and Services (`matchLabels` only for Services).
fn selector_of(kind: &str, object: &Value) -> Option<Vec<(String, String)>> {
    let map = match kind {
        "Service" => object.pointer("/spec/selector"),
        "Deployment" | "StatefulSet" | "DaemonSet" | "ReplicaSet" | "Job" => {
            object.pointer("/spec/selector/matchLabels")
        }
        _ => None,
    }?;
    let pairs: Vec<(String, String)> = map
        .as_object()?
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string()))
        .collect();
    (!pairs.is_empty()).then_some(pairs)
}

/// Whether `pod` mounts the claim `claim`: by name, or as a generic ephemeral volume (whose
/// claim is named `<pod>-<volume>`).
fn uses_claim(pod: &Value, claim: &str) -> bool {
    let pod_name = str_at(pod, "/metadata/name");
    array_at(pod, "/spec/volumes").iter().any(|volume| {
        volume
            .pointer("/persistentVolumeClaim/claimName")
            .and_then(Value::as_str)
            == Some(claim)
            || (volume.get("ephemeral").is_some()
                && claim
                    .strip_prefix(pod_name)
                    .and_then(|rest| rest.strip_prefix('-'))
                    == Some(str_at(volume, "/name")))
    })
}

fn matches_selector(object: &Value, selector: &[(String, String)]) -> bool {
    let labels = &object["metadata"]["labels"];
    selector
        .iter()
        .all(|(k, v)| labels[k.as_str()].as_str() == Some(v.as_str()))
}

fn open_details(target: ResourceRef, window: &mut Window, cx: &mut App) {
    window.dispatch_action(
        Box::new(OpenView(ViewRequest::for_resource(
            ViewKind::Details,
            target,
        ))),
        cx,
    );
}

// ----- Rendering -----

/// The label width of the details' key/value lists.
const KV_LABEL: f32 = 104.0;

/// A titled group of the details (`.grp-t` + `.card`): [`kubyl_ui::Section`] (the label
/// outside, sentence case, `Title · count`) with the children in a padded card, or as they are
/// for [`bare_section`].
#[derive(IntoElement)]
pub(crate) struct DetailSection {
    id: SharedString,
    title: SharedString,
    count: Option<SharedString>,
    trailing: Option<AnyElement>,
    padded: bool,
    children: Vec<AnyElement>,
}

impl DetailSection {
    /// An element after the label (a source, a link).
    pub(crate) fn trailing(mut self, element: impl IntoElement) -> Self {
        self.trailing = Some(element.into_any_element());
        self
    }
}

impl ParentElement for DetailSection {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for DetailSection {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.colors();
        let selector = self.id.clone();
        let mut section = kubyl_ui::Section::new("section", self.title);
        if let Some(count) = self.count {
            section = section.count(count);
        }
        if let Some(trailing) = self.trailing {
            section = section.trailing(trailing);
        }
        let section = if self.padded {
            section.child(
                kubyl_ui::card(colors)
                    .px(u(12.0))
                    .py(u(10.0))
                    .gap(u(8.0))
                    .text_size(u(12.0))
                    .children(self.children),
            )
        } else {
            section.children(self.children)
        };
        div()
            .id(self.id)
            .debug_selector(move || selector.to_string())
            .mx(u(12.0))
            .mt(u(12.0))
            .child(section)
    }
}

/// A group whose children go into one padded card. `Pods · 3` puts `3` after the label.
pub(crate) fn section(title: impl Into<SharedString>, _: &Colors) -> DetailSection {
    new_section(title.into(), true)
}

/// A group whose children bring their own card (a [`KvList`], a list of rows).
pub(crate) fn bare_section(title: impl Into<SharedString>) -> DetailSection {
    new_section(title.into(), false)
}

fn new_section(title: SharedString, padded: bool) -> DetailSection {
    let (title, count) = match title.split_once(" · ") {
        Some((title, count)) => (
            SharedString::from(title.to_string()),
            Some(SharedString::from(count.to_string())),
        ),
        None => (title, None),
    };
    DetailSection {
        // The element id scopes the selectable text inside; it ignores the count.
        id: SharedString::from(format!("section-{title}")),
        title,
        count,
        trailing: None,
        padded,
        children: Vec::new(),
    }
}

/// Key/value rows of plain text in a card.
fn kv(rows: Vec<(&'static str, String)>) -> KvList {
    rows.into_iter()
        .enumerate()
        .fold(KvList::new().label_width(KV_LABEL), |list, (ix, (k, v))| {
            list.row(
                k,
                kv_text(ElementId::NamedInteger("kv-value".into(), ix as u64), v),
            )
        })
}

/// A value followed by a dimmed tail, as one selectable run.
fn dim_tail(id: impl Into<ElementId>, head: String, tail: String, colors: &Colors) -> Selectable {
    let split = head.len();
    let text = format!("{head}{tail}");
    let run = Selectable::new(id, text.clone());
    if tail.is_empty() {
        return run;
    }
    run.highlights(vec![(
        split..text.len(),
        gpui::HighlightStyle {
            color: Some(colors.text_dim),
            ..Default::default()
        },
    )])
}

/// [`dim_tail`] plus a colored suffix (the share of a limit).
fn usage_tail(
    id: impl Into<ElementId>,
    head: String,
    tail: String,
    suffix: Option<(String, Hsla)>,
    colors: &Colors,
) -> Selectable {
    let Some((suffix, color)) = suffix else {
        return dim_tail(id, head, tail, colors);
    };
    let split = head.len();
    let suffix_at = split + tail.len();
    let text = format!("{head}{tail}{suffix}");
    let style = |color| gpui::HighlightStyle {
        color: Some(color),
        ..Default::default()
    };
    let mut highlights = Vec::new();
    if !tail.is_empty() {
        highlights.push((split..suffix_at, style(colors.text_dim)));
    }
    highlights.push((suffix_at..text.len(), style(color)));
    Selectable::new(id, text).highlights(highlights)
}

fn chips(items: Vec<String>, mono: bool) -> impl IntoElement {
    h_flex()
        .flex_wrap()
        .gap(u(4.0))
        .children(items.into_iter().enumerate().map(move |(ix, item)| {
            let chip =
                Chip::new(item).selectable_as(ElementId::NamedInteger("chip".into(), ix as u64));
            if mono { chip.mono() } else { chip }
        }))
}

fn link(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    target: ResourceRef,
    colors: &Colors,
) -> impl IntoElement {
    let id: SharedString = id.into();
    div()
        .id(id)
        .cursor_pointer()
        .text_color(colors.accent)
        .hover(|s| s.underline())
        .child(Selectable::new("link", label.into()))
        // A drag over the text selects it instead of opening the object.
        .on_click(move |_, window, cx| {
            if !kubyl_ui::has_text_selection(window, cx) {
                open_details(target.clone(), window, cx)
            }
        })
}

/// A small bordered button for detail rows.
fn row_button(id: impl Into<SharedString>, icon: IconName, label: &'static str) -> Button {
    Button::new(ElementId::Name(id.into()))
        .small()
        .icon(icon)
        .label(label)
}

fn protocol(port: &Value) -> &str {
    match str_at(port, "/protocol") {
        "" => "TCP",
        p => p,
    }
}

/// Container ports of a pod, per container.
fn pod_ports(pod: &Value) -> Vec<PortRow> {
    let mut rows = Vec::new();
    for container in array_at(pod, "/spec/containers") {
        for port in array_at(container, "/ports") {
            let number = int_at(port, "/containerPort");
            let Ok(number) = u16::try_from(number) else {
                continue;
            };
            let name = str_at(port, "/name");
            let container = str_at(container, "/name");
            rows.push(PortRow {
                port: number,
                label: format!("{number}/{}", protocol(port)),
                detail: if name.is_empty() {
                    container.to_string()
                } else {
                    format!("{name} · {container}")
                },
                tcp: protocol(port) == "TCP",
            });
        }
    }
    rows
}

/// A Service's ports: `8080/TCP → 8080`.
fn service_ports(svc: &Value) -> Vec<PortRow> {
    array_at(svc, "/spec/ports")
        .iter()
        .filter_map(|port| {
            let number = u16::try_from(int_at(port, "/port")).ok()?;
            let target = port["targetPort"]
                .as_str()
                .map(String::from)
                .unwrap_or_else(|| match &port["targetPort"] {
                    Value::Null => number.to_string(),
                    other => other.to_string(),
                });
            Some(PortRow {
                port: number,
                label: format!("{number}/{} → {target}", protocol(port)),
                detail: str_at(port, "/name").to_string(),
                tcp: protocol(port) == "TCP",
            })
        })
        .collect()
}

/// Placeholder shown for a masked Secret value, conceptually like `kubyl_yaml::render::MASK`
/// (not imported: replicating a one-line constant isn't worth a cross-crate dependency).
const SECRET_MASK: &str = "••••••••";

fn container_state(status: Option<&Value>, now: jiff::Timestamp) -> (String, Tone) {
    let Some(status) = status else {
        return ("waiting".into(), Tone::Warning);
    };
    if let Some(running) = status.pointer("/state/running") {
        let since = timestamp(str_at(running, "/startedAt"))
            .map(|t| format!(" · {}", human_duration(seconds_since(t, now))))
            .unwrap_or_default();
        let tone = if status["ready"].as_bool() == Some(true) {
            Tone::Good
        } else {
            Tone::Warning
        };
        return (format!("running{since}"), tone);
    }
    if let Some(waiting) = status.pointer("/state/waiting") {
        let reason = str_at(waiting, "/reason");
        return (reason.to_string(), status_tone(reason));
    }
    if let Some(terminated) = status.pointer("/state/terminated") {
        // Between two restarts of a crash loop: the same state the header and table show.
        if crash_issue(status) == Some(CrashIssue::Crashing)
            && terminated["exitCode"].as_i64().is_some_and(|c| c != 0)
        {
            return ("CrashLoopBackOff".into(), Tone::Bad);
        }
        let reason = str_at(terminated, "/reason");
        let tone = if terminated["exitCode"].as_i64() == Some(0) {
            Tone::Muted
        } else {
            Tone::Bad
        };
        return (format!("terminated · {reason}"), tone);
    }
    ("unknown".into(), Tone::Neutral)
}

impl DetailsContent {
    /// The quick actions under the header (`.actions`): Logs, Shell and Forward as the kind and
    /// cluster allow, then "More" with the rest (Files, Restart, Scale…, Delete…). Views of the
    /// object (Overview, YAML, Describe) are the tabs below, never tiles.
    fn render_actions(
        &self,
        target: &Target,
        show_logs: bool,
        show_terminal: bool,
        show_files: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.colors().clone();
        let mut tiles: Vec<AnyElement> = Vec::new();
        // A pod none of whose containers ever ran has no logs and nothing to exec into.
        let not_started = target.kind == "Pod" && self.object.as_deref().is_some_and(never_started);
        let mode_tile = |id: &'static str, icon: IconName, label: &'static str, mode: Mode| {
            let tile = QuickAction::new(id, icon, label);
            if not_started {
                tile.disabled_reason("Container hasn't started")
            } else {
                tile.on_click(cx.listener(move |this, _, _, cx| this.set_mode(mode, cx)))
            }
            .into_any_element()
        };
        if show_logs {
            tiles.push(mode_tile("action-logs", IconName::File, "Logs", Mode::Logs));
        }
        if show_terminal {
            tiles.push(mode_tile(
                "action-shell",
                IconName::Terminal,
                "Shell",
                Mode::Terminal,
            ));
        }
        if let Some(forward) = self.forward_action(target, cx) {
            tiles.push(forward.into_any_element());
        }
        if let Some(more) = self.more_tile(target, show_files, &colors, cx) {
            tiles.push(more);
        }
        // Fewer tiles keep the width of a 4-column grid.
        let spacers = 4usize.saturating_sub(tiles.len());
        quick_actions()
            .flex_none()
            .px(u(16.0))
            .pb(u(12.0))
            .children(tiles)
            .children((0..spacers).map(|_| div().flex_1()))
            .into_any_element()
    }

    /// The "More" tile: a menu of the object's other actions. They act on the selection, so
    /// picking one selects this object first (a pinned panel or a Details tab may show another).
    fn more_tile(
        &self,
        target: &Target,
        show_files: bool,
        colors: &Colors,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        use gpui_component::button::ButtonVariants as _;
        use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};

        let caps = ConnectionManager::try_global(cx)
            .map(|m| m.read(cx).caps(&target.cluster))
            .unwrap_or_default();
        let reference = ResourceRef::object(
            target.cluster.clone(),
            target.gvr.clone(),
            target.namespace.clone(),
            target.name.clone(),
        );
        let actions = if self.gone {
            Vec::new()
        } else {
            crate::actions::inspector_actions(&reference, &caps)
        };
        if actions.is_empty() && !show_files {
            return None;
        }
        let selection = ResourceSelection {
            items: vec![kubyl_resources::Selected {
                target: reference,
                kind: target.kind.clone(),
                object: self.object.clone(),
                store: self.source.clone(),
            }],
            caps,
        };
        let weak = cx.entity().downgrade();
        let hover = colors.hover;
        let tile = v_flex()
            .w_full()
            .h(u(50.0))
            .items_center()
            .justify_center()
            .gap(u(4.0))
            .rounded(u(kubyl_ui::sizes::RADIUS_CARD))
            .bg(colors.surface)
            .border_1()
            .border_color(colors.border_variant)
            .text_size(u(11.0))
            .text_color(colors.text_muted)
            .hover(move |s| s.bg(hover))
            .child(Icon::new(IconName::Ellipsis).size(15.0).color(colors.text))
            .child(div().truncate().child("More"));
        let menu = gpui_component::button::Button::new("action-more")
            .ghost()
            .p_0()
            .w_full()
            .h(u(50.0))
            .child(tile)
            .dropdown_menu(move |mut menu, _, _| {
                if show_files {
                    let weak = weak.clone();
                    menu = menu.item(PopupMenuItem::new("Files").on_click(move |_, _, cx| {
                        weak.update(cx, |this, cx| this.set_mode(Mode::Files, cx))
                            .ok();
                    }));
                    if !actions.is_empty() {
                        menu = menu.separator();
                    }
                }
                let mut destructive_started = false;
                for (label, destructive, action) in &actions {
                    if *destructive && !destructive_started {
                        destructive_started = true;
                        menu = menu.separator();
                    }
                    let action = action.boxed_clone();
                    let selection = selection.clone();
                    menu = menu.item(PopupMenuItem::new(label.clone()).on_click(
                        move |_, window, cx| {
                            ResourceSelection::set(cx, selection.clone());
                            window.dispatch_action(action.boxed_clone(), cx);
                        },
                    ));
                }
                menu
            });
        Some(div().flex_1().min_w_0().child(menu).into_any_element())
    }

    /// Forwards the first TCP port of a Pod or Service (what its Ports row's Forward does);
    /// disabled while that port is already forwarded.
    fn forward_action(&self, target: &Target, cx: &App) -> Option<QuickAction> {
        let ports = match (target.kind.as_str(), &self.object) {
            ("Pod", Some(object)) => pod_ports(object),
            ("Service", Some(object)) => service_ports(object),
            _ => return None,
        };
        let port = ports.into_iter().find(|p| p.tcp)?.port;
        let read_only = ConnectionManager::try_global(cx)
            .map(|m| m.read(cx).caps(&target.cluster))
            .unwrap_or_default()
            .read_only;
        if read_only || self.gone {
            return None;
        }
        let reference = ResourceRef::object(
            target.cluster.clone(),
            target.gvr.clone(),
            target.namespace.clone(),
            target.name.clone(),
        );
        let running = ActiveForwards::find(cx, &reference, port).is_some();
        Some(
            QuickAction::new("action-forward", IconName::Link, "Forward")
                .disabled(running)
                .on_click(move |_, window, cx| {
                    window.dispatch_action(
                        Box::new(ForwardPort {
                            target: reference.clone(),
                            port,
                        }),
                        cx,
                    )
                }),
        )
    }

    /// The inspector header (`.ih`): kind · namespace, the name (mono, wrapping anywhere), then
    /// the state pills (with +/− scaling for Deployments, StatefulSets and ReplicaSets).
    fn render_header(
        &mut self,
        object: &Value,
        target: &Target,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.colors().clone();
        let now = jiff::Timestamp::now();
        let mut pills = h_flex().flex_wrap().items_center().gap(u(5.0));
        // IP and age: one quiet meta line after the pills, not pills of their own.
        let mut meta: Vec<String> = Vec::new();
        if self.gone {
            pills = pills.child(Pill::new("Deleted", Tone::Bad));
        }
        match target.kind.as_str() {
            "Pod" => {
                let (reason, tone) = header_pod_status(object);
                pills = pills.child(Pill::new(reason, tone));
                if let Some(qos) = object.pointer("/status/qosClass").and_then(Value::as_str) {
                    pills = pills.child(Pill::neutral(qos.to_string()));
                }
                if let Some(ip) = object
                    .pointer("/status/podIP")
                    .and_then(Value::as_str)
                    .filter(|ip| !ip.is_empty())
                {
                    meta.push(ip.to_string());
                }
            }
            "Node" => {
                let status = node_status(object);
                let tone = if status.starts_with("Ready") {
                    Tone::Good
                } else {
                    Tone::Bad
                };
                pills = pills.child(Pill::new(status, tone));
                for role in node_roles(object) {
                    pills = pills.child(Pill::neutral(role));
                }
            }
            "Job" => {
                let status = job_status(object);
                pills = pills.child(Pill::new(status, job_tone(status)));
            }
            "Deployment" | "StatefulSet" | "ReplicaSet" => {
                let ready = int_at(object, "/status/readyReplicas");
                let desired = int_at(object, "/spec/replicas");
                if self.scale_pending.is_some_and(|p| p.replicas == desired) {
                    self.scale_pending = None;
                }
                // Fully ready is the normal state: a quiet pill; short of it, a warning.
                let label = format!("{ready}/{desired} ready");
                pills = pills.child(if ready >= desired {
                    Pill::neutral(label)
                } else {
                    Pill::new(label, Tone::Warning)
                });
                if self.can_scale(target, cx) {
                    pills = pills.child(
                        h_flex()
                            .gap(u(3.0))
                            .child(
                                IconButton::new("scale-down", IconName::Minus)
                                    .icon_size(12.0)
                                    .tooltip("Scale down by one")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.scale_by(-1, window, cx)
                                    })),
                            )
                            .child(
                                IconButton::new("scale-up", IconName::Plus)
                                    .icon_size(12.0)
                                    .tooltip("Scale up by one")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.scale_by(1, window, cx)
                                    })),
                            ),
                    );
                }
                if let Some(pending) = self.scale_pending {
                    pills = pills.child(
                        Pill::new(format!("scaling to {}", pending.replicas), Tone::Info)
                            .color(colors.accent),
                    );
                }
            }
            "ConfigMap" | "Secret" => {
                let secret = target.kind == "Secret";
                if secret && let Some(kind) = object.get("type").and_then(Value::as_str) {
                    pills = pills.child(Pill::neutral(kind.to_string()));
                }
                for chip in self.data_chips(object, secret) {
                    pills = pills.child(Pill::neutral(chip));
                }
                if object.get("immutable").and_then(Value::as_bool) == Some(true) {
                    pills = pills.child(Pill::new("immutable", Tone::Warning).icon(IconName::Lock));
                }
            }
            "Route" if target.gvr.group == route::GROUP => {
                pills = routes::route_pills(&route::Route::parse(object), pills);
            }
            _ => {
                if let Some((label, tone)) = views::header_state(target, object) {
                    pills = pills.child(Pill::new(label, tone));
                } else if let Some(phase) = object.pointer("/status/phase").and_then(Value::as_str)
                {
                    pills = pills.child(Pill::new(phase.to_string(), status_tone(phase)));
                }
                for chip in views::header_chips(target, object) {
                    pills = pills.child(Pill::neutral(chip));
                }
            }
        }
        meta.push(object_age(object, now));
        pills = pills.child(
            div()
                .min_w_0()
                .truncate()
                .text_size(u(11.5))
                .text_color(colors.text_faint)
                .child(Selectable::new("header-meta", meta.join(" · "))),
        );
        let icon = catalog::icon_for(&target.gvr.group, &target.gvr.resource);
        let kind_line = match &target.namespace {
            Some(ns) => format!("{} · {ns}", target.kind),
            None => target.kind.clone(),
        };
        v_flex()
            .flex_none()
            .pl(u(16.0))
            // Room for the dock's pin button.
            .pr(u(34.0))
            .pt(u(14.0))
            .pb(u(12.0))
            .child(
                h_flex()
                    .gap(u(6.0))
                    .text_size(u(11.0))
                    .text_color(colors.text_faint)
                    .child(Icon::new(icon).size(12.0).color(colors.text_faint))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .child(Selectable::new("kind-line", kind_line)),
                    ),
            )
            .child(
                div()
                    .mt(u(6.0))
                    .mb(u(8.0))
                    .font_family(fonts::MONO)
                    .text_size(u(14.0))
                    .line_height(u(18.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if self.gone {
                        colors.text_dim
                    } else {
                        colors.text
                    })
                    .child(Selectable::new("name", target.name.clone())),
            )
            .child(pills)
            .into_any_element()
    }

    fn render_summary(
        &mut self,
        object: &Value,
        target: &Target,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let colors = cx.colors().clone();
        let mut out: Vec<AnyElement> = Vec::new();

        // A pod the scheduler can't place, or a container that crashes or can't start, comes
        // first (`.issue`).
        if target.kind == "Pod"
            && let Some(issue) = pending_issue(object).or_else(|| {
                self.container_issue(array_at(object, "/status/containerStatuses"), target, cx)
            })
        {
            out.push(
                div()
                    .mx(u(12.0))
                    .mt(u(12.0))
                    .child(issue)
                    .into_any_element(),
            );
        }

        // Ownership: the owner chain on one line, mono like the node, top owner first: it
        // names its kind, the rest are known from it (`StatefulSet db › …`). Names truncate in
        // the middle; the last segment (what tells siblings apart) stays whole. A Deployment's
        // ReplicaSet is an implementation detail (its hash says nothing): the row shows the
        // Deployment alone (`Deployment payment-gateway`).
        let mut chain = self.owner_chain(cx);
        drop_deployment_replica_set(&mut chain);
        let mut ownership = KvList::new().label_width(KV_LABEL);
        if !chain.is_empty() {
            let mut row = h_flex()
                .min_w_0()
                .overflow_hidden()
                .gap(u(4.0))
                .whitespace_nowrap()
                .font_family(fonts::MONO)
                .text_size(u(11.5));
            let mut parent: Option<&str> = None;
            let last = chain.len() - 1;
            for (ix, owner) in chain.iter().rev().enumerate() {
                if ix > 0 {
                    row = row.child(div().flex_none().text_color(colors.text_faint).child("›"));
                } else {
                    row = row.child(
                        div()
                            .flex_none()
                            .font_family(fonts::UI)
                            .text_size(u(11.5))
                            .text_color(colors.text_dim)
                            .child(owner.kind.clone()),
                    );
                }
                // A generated name repeats its parent's: show only the suffix.
                let short = parent
                    .and_then(|p| owner.name.strip_prefix(p))
                    .and_then(|rest| rest.strip_prefix('-'))
                    .filter(|rest| !rest.is_empty())
                    .unwrap_or(&owner.name);
                let label = truncate_middle(short, if ix == last { 40 } else { 24 });
                let id = SharedString::from(format!("owner-{ix}"));
                row = row.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .when(ix == last, |this| this.flex_none())
                        .child(match &owner.gvr {
                            Some(gvr) => {
                                let reference = ResourceRef::object(
                                    target.cluster.clone(),
                                    gvr.clone(),
                                    target.namespace.clone(),
                                    owner.name.clone(),
                                );
                                link(id, label, reference, &colors).into_any_element()
                            }
                            None => Selectable::new(id, label).into_any_element(),
                        }),
                );
                parent = Some(&owner.name);
            }
            ownership = ownership.row("Owner", row);
        }
        if target.kind == "Pod"
            && let Some(node) = object.pointer("/spec/nodeName").and_then(Value::as_str)
        {
            let reference = ResourceRef::object(
                target.cluster.clone(),
                Gvr::new("", "v1", "nodes"),
                None,
                node.to_string(),
            );
            ownership = ownership.row(
                "Node",
                div()
                    .min_w_0()
                    .truncate()
                    .font_family(fonts::MONO)
                    .text_size(u(11.5))
                    .child(link("node", node.to_string(), reference, &colors)),
            );
        }
        if !ownership.is_empty() {
            out.push(
                bare_section("Ownership")
                    .child(ownership)
                    .into_any_element(),
            );
        }

        match target.kind.as_str() {
            "Pod" => out.extend(self.render_pod(object, target, &colors, cx)),
            "Deployment" => out.extend(self.render_deployment(object, target, &colors, cx)),
            "CronJob" => out.extend(self.render_cronjob(object, target, &colors, cx)),
            "Node" => out.extend(self.render_node(object, &colors, cx)),
            "Service" => out.extend(self.render_service(object, target, &colors, cx)),
            "PersistentVolumeClaim" => out.extend(self.render_pvc(object, target, &colors, cx)),
            "Ingress" => out.extend(self.render_ingress(object, target, &colors)),
            "Route" if target.gvr.group == route::GROUP => {
                out.extend(self.render_route(object, target, &colors, cx));
            }
            "ConfigMap" | "Secret" => {
                let secret = target.kind == "Secret";
                out.extend(self.render_data(object, target, secret, &colors, cx));
                let source = if secret {
                    data::Source::Secret
                } else {
                    data::Source::ConfigMap
                };
                out.extend(self.render_used_by(target, source, &colors, cx));
            }
            _ => {}
        }
        out.extend(self.render_views(object, target, &colors, cx));
        out.extend(self.contributed_sections(target, cx));

        // Pods selected by workloads (not Deployments: their pods show via ReplicaSets too),
        // and the pods using a claim.
        type PodFilter = Box<dyn Fn(&Value) -> bool>;
        let pod_filter: Option<(PodFilter, &str)> = match target.kind.as_str() {
            "PersistentVolumeClaim" => {
                let claim = target.name.to_string();
                Some((
                    Box::new(move |pod| uses_claim(pod, &claim)),
                    "No pod uses this claim.",
                ))
            }
            // The pods behind a Route's backend Services.
            "Route" if target.gvr.group == route::GROUP => {
                let selectors = self.route_selectors(object, cx);
                (!selectors.is_empty()).then(|| {
                    let filter: PodFilter =
                        Box::new(move |pod| selectors.iter().any(|s| matches_selector(pod, s)));
                    (filter, "No pods match the backend Services' selectors.")
                })
            }
            kind => selector_of(kind, object).map(|selector| {
                let filter: PodFilter = Box::new(move |pod| matches_selector(pod, &selector));
                (filter, "No pods match the selector.")
            }),
        };
        if let (Some((filter, empty)), Some(pods), Some(ns)) = (
            pod_filter,
            self.related.pods.as_ref(),
            target.namespace.clone(),
        ) {
            let store = pods.read(cx);
            let mut matching: Vec<&Arc<Value>> =
                store.objects().values().filter(|p| filter(p)).collect();
            matching.sort_by(|a, b| str_at(a, "/metadata/name").cmp(str_at(b, "/metadata/name")));
            let mut list = v_flex().gap(u(4.0)).text_size(u(12.0));
            for (ix, pod) in matching.iter().take(12).enumerate() {
                let status = pod_status(pod);
                let name = str_at(pod, "/metadata/name").to_string();
                let reference = ResourceRef::object(
                    target.cluster.clone(),
                    Gvr::new("", "v1", "pods"),
                    Some(ns.clone()),
                    name.clone(),
                );
                list = list.child(
                    h_flex()
                        .gap(u(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(fonts::MONO)
                                .text_size(u(11.5))
                                .child(link(
                                    SharedString::from(format!("pod-{ix}")),
                                    name,
                                    reference,
                                    &colors,
                                )),
                        )
                        // Dot and state; a good state stays quiet.
                        .child(
                            div().flex_none().max_w(u(160.0)).child(
                                StatusPill::new(status.reason.clone(), status.tone())
                                    .selectable_as(SharedString::from(format!("pod-{ix}-status"))),
                            ),
                        ),
                );
            }
            if matching.len() > 12 {
                list = list.child(
                    div()
                        .text_color(colors.text_dim)
                        .child(format!("… {} more", matching.len() - 12)),
                );
            }
            if matching.is_empty() {
                list = list.child(div().text_color(colors.text_dim).child(empty));
            }
            out.push(
                section(format!("Pods · {}", matching.len()), &colors)
                    .child(list)
                    .into_any_element(),
            );
        }

        // Labels, annotations, conditions.
        let labels = map_pairs(object.pointer("/metadata/labels"));
        if !labels.is_empty() {
            out.push(
                section("Labels", &colors)
                    .child(chips(labels, true))
                    .into_any_element(),
            );
        }
        let annotations: Vec<String> = map_pairs(object.pointer("/metadata/annotations"))
            .into_iter()
            .filter(|a| !a.starts_with("kubectl.kubernetes.io/last-applied-configuration"))
            .map(|a| {
                if a.chars().count() > 60 {
                    format!("{}…", a.chars().take(60).collect::<String>())
                } else {
                    a
                }
            })
            .collect();
        if !annotations.is_empty() {
            out.push(
                section(format!("Annotations · {}", annotations.len()), &colors)
                    .child(chips(annotations.into_iter().take(8).collect(), true))
                    .into_any_element(),
            );
        }
        let conditions = array_at(object, "/status/conditions");
        if !conditions.is_empty() {
            let mut grid = h_flex().flex_wrap().gap(u(4.0)).text_size(u(12.0));
            for (ix, condition) in conditions.iter().enumerate() {
                let ok = str_at(condition, "/status") == "True";
                let kind = str_at(condition, "/type").to_string();
                // Node pressure conditions and a claim's `Unused` are healthy when False.
                let negative = (target.kind == "Node" && kind != "Ready")
                    || (target.kind == "PersistentVolumeClaim" && kind == "Unused");
                let healthy = if negative { !ok } else { ok };
                grid = grid.child(
                    h_flex()
                        .w(u(150.0))
                        .gap(u(6.0))
                        .child(
                            Icon::new(if healthy {
                                IconName::CircleCheck
                            } else {
                                IconName::CircleX
                            })
                            .size(12.0)
                            .color(if healthy {
                                colors.green
                            } else {
                                colors.red
                            }),
                        )
                        .child(div().truncate().child(Selectable::new(
                            SharedString::from(format!("condition-{ix}")),
                            kind,
                        ))),
                );
            }
            out.push(
                section("Conditions", &colors)
                    .child(grid)
                    .into_any_element(),
            );
        }

        // Recent events (all of them on the Events tab).
        out.extend(self.render_events(Some(6), &colors, cx));
        out
    }

    /// The events about the object, newest first: `limit` of them (the Overview), or all.
    fn render_events(&self, limit: Option<usize>, colors: &Colors, cx: &App) -> Option<AnyElement> {
        let now = jiff::Timestamp::now();
        let store = self.related.events.as_ref()?.read(cx);
        let mut events: Vec<&Arc<Value>> = store.objects().values().collect();
        if events.is_empty() {
            return None;
        }
        events.sort_by_key(|e| std::cmp::Reverse(event_time(e)));
        let total = events.len();
        let mut list = v_flex().gap(u(6.0)).text_size(u(12.0));
        for (ix, event) in events.iter().take(limit.unwrap_or(usize::MAX)).enumerate() {
            let warning = str_at(event, "/type") == "Warning";
            let age = event_time(event)
                .map(|t| human_duration(seconds_since(t, now)))
                .unwrap_or_default();
            list = list.child(
                v_flex()
                    .child(
                        h_flex()
                            .gap(u(6.0))
                            .child(StatusDot::new(if warning {
                                colors.yellow
                            } else {
                                colors.text_dim
                            }))
                            .child(
                                div()
                                    .text_color(if warning { colors.yellow } else { colors.text })
                                    .child(Selectable::new(
                                        SharedString::from(format!("event-{ix}-reason")),
                                        str_at(event, "/reason").to_string(),
                                    )),
                            )
                            .child(div().flex_1())
                            .child(
                                div()
                                    .text_color(colors.text_dim)
                                    .font_family(fonts::MONO)
                                    .text_size(u(11.0))
                                    .child(Selectable::new(
                                        SharedString::from(format!("event-{ix}-age")),
                                        age,
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .pl(u(13.0))
                            .text_color(colors.text_muted)
                            .child(Selectable::new(
                                SharedString::from(format!("event-{ix}-message")),
                                event_message(event).to_string(),
                            )),
                    ),
            );
        }
        // The Events tab counts them all; the Overview's few need no count.
        let title = match limit {
            Some(_) => "Events".to_string(),
            None => format!("Events · {total}"),
        };
        Some(section(title, colors).child(list).into_any_element())
    }

    fn render_pod(
        &self,
        pod: &Value,
        _: &Target,
        colors: &Colors,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let now = jiff::Timestamp::now();
        let mut out = Vec::new();
        let statuses = array_at(pod, "/status/containerStatuses");
        let containers = array_at(pod, "/spec/containers");
        let last = containers.len().saturating_sub(1);
        let mut list = kubyl_ui::card(colors);
        for (ix, container) in containers.iter().enumerate() {
            let name = str_at(container, "/name");
            let status = statuses.iter().find(|s| str_at(s, "/name") == name);
            let (state, tone) = container_state(status, now);
            // The icon takes the tone only for problems; the state pill says the rest.
            let color = match tone {
                Tone::Bad | Tone::Warning => tone_color(tone, colors),
                _ => colors.text_faint,
            };
            let resources: Vec<String> = ["requests", "limits"]
                .iter()
                .filter_map(|kind| {
                    let cpu = str_at(container, &format!("/resources/{kind}/cpu"));
                    let memory = str_at(container, &format!("/resources/{kind}/memory"));
                    (!cpu.is_empty() || !memory.is_empty()).then(|| {
                        format!(
                            "{} {}",
                            &kind[..3],
                            [cpu, memory]
                                .iter()
                                .filter(|v| !v.is_empty())
                                .cloned()
                                .collect::<Vec<_>>()
                                .join(" / ")
                        )
                    })
                })
                .collect();
            let probes: Vec<&str> = [
                ("livenessProbe", "liveness"),
                ("readinessProbe", "readiness"),
                ("startupProbe", "startup"),
            ]
            .iter()
            .filter(|(key, _)| container.get(*key).is_some())
            .map(|(_, label)| *label)
            .collect();
            let restarts = status
                .map(|s| int_at(s, "/restartCount"))
                .unwrap_or_default();
            let mut parts = resources;
            if !probes.is_empty() {
                parts.push(format!("probes: {}", probes.join(", ")));
            }
            if restarts > 0 {
                parts.push(format!("{restarts} restarts"));
            }
            // `.ctr`: icon, name and the state at the right; the image and the facts under it.
            list = list.child(
                v_flex()
                    .px(u(11.0))
                    .py(u(10.0))
                    .gap(u(3.0))
                    .when(ix < last, |this| {
                        this.border_b_1().border_color(colors.border_variant)
                    })
                    .child(
                        h_flex()
                            .gap(u(7.0))
                            .child(Icon::new(IconName::Box).size(13.0).color(color))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(u(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(Selectable::new(
                                        SharedString::from(format!("container-{ix}")),
                                        name.to_string(),
                                    )),
                            )
                            .child(
                                div()
                                    .ml_auto()
                                    .flex_none()
                                    .max_w(u(180.0))
                                    .pl(u(8.0))
                                    .text_size(u(11.5))
                                    .child(StatusPill::new(state, tone).selectable_as(
                                        SharedString::from(format!("container-{ix}-state")),
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .pl(u(20.0))
                            .truncate()
                            .font_family(fonts::MONO)
                            .text_size(u(11.0))
                            .text_color(colors.text_faint)
                            .child(Selectable::new(
                                SharedString::from(format!("container-{ix}-image")),
                                str_at(container, "/image").to_string(),
                            )),
                    )
                    .when(!parts.is_empty(), |this| {
                        this.child(
                            div()
                                .pl(u(20.0))
                                .text_size(u(11.5))
                                .text_color(colors.text_dim)
                                .child(Selectable::new(
                                    SharedString::from(format!("container-{ix}-resources")),
                                    parts.join(" · "),
                                )),
                        )
                    }),
            );
        }
        out.push(
            bare_section(format!("Containers · {}", containers.len()))
                .child(list)
                .into_any_element(),
        );
        let ports = pod_ports(pod);
        if !ports.is_empty() {
            out.push(
                section("Ports", colors)
                    .child(self.port_list(ports, colors, cx))
                    .into_any_element(),
            );
        }

        out.push(self.render_pod_usage(pod, colors, cx));
        out
    }

    /// The first container that keeps crashing or can't start, as an issue card with its
    /// restarts, the last exit and the message, and a way to its logs. It stays while the
    /// container restarted after a failed exit, whatever its current state (`Running`, `Error`
    /// or back-off), so it doesn't flicker between crash and restart.
    fn container_issue(
        &mut self,
        statuses: &[Value],
        target: &Target,
        cx: &mut Context<Self>,
    ) -> Option<IssueCard> {
        let (status, issue) = statuses
            .iter()
            .find_map(|status| crash_issue(status).map(|issue| (status, issue)))?;
        let name = str_at(status, "/name").to_string();
        let restarts = int_at(status, "/restartCount");
        let last = status.pointer("/lastState/terminated");
        let title = match issue {
            CrashIssue::Crashing => format!("Container “{name}” keeps crashing"),
            CrashIssue::CantStart(reason) => format!("Container “{name}” can't start: {reason}"),
        };
        // One fact per line: a joined line wraps with a dangling separator in a narrow dock.
        let facts = crash_facts(status, issue);
        // The previous instance's last lines say more than the back-off event text; until they
        // load (or when there are none), its exit message or the waiting message.
        let tail = (last.is_some() && restarts > 0)
            .then(|| self.previous_tail(target, &name, restarts, cx))
            .flatten();
        let message = tail.or_else(|| {
            last.map(|l| str_at(l, "/message"))
                .filter(|m| !m.is_empty())
                .or_else(|| {
                    status
                        .pointer("/state/waiting/message")
                        .and_then(Value::as_str)
                        .filter(|m| !m.is_empty())
                })
                .map(|m| m.trim_end().to_string())
        });
        let tone = match issue {
            CrashIssue::Crashing => Tone::Bad,
            CrashIssue::CantStart(reason) if status_tone(reason) == Tone::Bad => Tone::Bad,
            CrashIssue::CantStart(_) => Tone::Warning,
        };
        let mut card = IssueCard::new(title).tone(tone).text(facts.join("\n"));
        if let Some(message) = message {
            card = card.message(message);
        }
        if last.is_some() && restarts > 0 {
            // The logs sub-tab, switched to the crashed instance of this container.
            let reference = ResourceRef::object(
                target.cluster.clone(),
                target.gvr.clone(),
                target.namespace.clone(),
                target.name.clone(),
            );
            card = card
                .action(
                    Button::new("issue-previous-logs")
                        .small()
                        .primary()
                        .icon(IconName::File)
                        .label("Previous logs")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            crate::log_request::request_previous_logs(
                                reference.clone(),
                                Some(name.clone()),
                                cx,
                            );
                            this.set_mode(Mode::Logs, cx);
                        })),
                )
                .action(
                    Button::new("issue-logs")
                        .small()
                        .label("Logs")
                        .on_click(cx.listener(|this, _, _, cx| this.set_mode(Mode::Logs, cx))),
                );
        } else {
            card = card.action(
                Button::new("issue-logs")
                    .small()
                    .primary()
                    .icon(IconName::File)
                    .label("Logs")
                    .on_click(cx.listener(|this, _, _, cx| this.set_mode(Mode::Logs, cx))),
            );
        }
        Some(card)
    }

    /// The last lines of `container`'s previous instance, fetched once per restart off the UI
    /// thread; `None` until they arrive or when there are none.
    fn previous_tail(
        &mut self,
        target: &Target,
        container: &str,
        restarts: i64,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let namespace = target.namespace.clone()?;
        let key = (
            target.cluster.clone(),
            namespace.clone(),
            target.name.clone(),
            container.to_string(),
            restarts,
        );
        if let Some(tail) = self.previous_tail.as_ref().filter(|t| t.key == key) {
            return tail
                .lines
                .as_ref()
                .filter(|lines| !lines.is_empty())
                .map(|lines| lines.join("\n"));
        }
        let client = ConnectionManager::try_global(cx)?
            .read(cx)
            .client(&target.cluster)?;
        let pod = target.name.clone();
        let container = container.to_string();
        let fetch = kubyl_core::spawn_kube(cx, async move {
            kubyl_logs_core::stream::fetch_tail(
                client,
                namespace,
                pod,
                container,
                true,
                PREVIOUS_TAIL_LINES,
            )
            .await
        });
        let task_key = key.clone();
        let task = cx.spawn(async move |this, cx| {
            let lines = fetch.await.ok().map(|lines| {
                lines
                    .into_iter()
                    .map(|line| line.text.trim_end().to_string())
                    // The kubelet answers with its own error text when the old log is gone
                    // (rotated, container removed): that isn't the container's output.
                    .filter(|line| !is_kubelet_log_error(line))
                    .collect::<Vec<_>>()
            });
            this.update(cx, |this, cx| {
                if let Some(tail) = this.previous_tail.as_mut().filter(|t| t.key == task_key) {
                    tail.lines = lines;
                    cx.notify();
                }
            })
            .ok();
        });
        self.previous_tail = Some(PreviousTail {
            key,
            lines: None,
            _task: Some(task),
        });
        None
    }

    fn render_deployment(
        &self,
        d: &Value,
        target: &Target,
        colors: &Colors,
        cx: &App,
    ) -> Vec<AnyElement> {
        let strategy = match str_at(d, "/spec/strategy/type") {
            "" => "RollingUpdate",
            s => s,
        };
        let mut rows = vec![
            (
                "Replicas",
                format!(
                    "{} desired · {} updated · {} available",
                    int_at(d, "/spec/replicas"),
                    int_at(d, "/status/updatedReplicas"),
                    int_at(d, "/status/availableReplicas")
                ),
            ),
            ("Strategy", strategy.to_string()),
        ];
        if strategy == "RollingUpdate" {
            let value = |p: &str| {
                d.pointer(p)
                    .map(|v| v.as_str().map(String::from).unwrap_or(v.to_string()))
                    .unwrap_or_else(|| "25%".into())
            };
            rows.push((
                "Surge / unavail.",
                format!(
                    "{} / {}",
                    value("/spec/strategy/rollingUpdate/maxSurge"),
                    value("/spec/strategy/rollingUpdate/maxUnavailable")
                ),
            ));
        }
        if d.pointer("/spec/paused").and_then(Value::as_bool) == Some(true) {
            rows.push(("Rollout", "paused".into()));
        }
        let mut out = vec![
            bare_section("Deployment")
                .child(kv(rows))
                .into_any_element(),
        ];
        if let Some(store) = &self.related.replica_sets {
            let uid = str_at(d, "/metadata/uid");
            let current = str_at(
                d,
                "/metadata/annotations/deployment.kubernetes.io~1revision",
            );
            let mut revisions: Vec<&Arc<Value>> = store
                .read(cx)
                .objects()
                .values()
                .filter(|rs| {
                    array_at(rs, "/metadata/ownerReferences")
                        .iter()
                        .any(|o| str_at(o, "/uid") == uid)
                })
                .collect();
            let revision = |rs: &Value| -> i64 {
                str_at(
                    rs,
                    "/metadata/annotations/deployment.kubernetes.io~1revision",
                )
                .parse()
                .unwrap_or_default()
            };
            revisions.sort_by_key(|rs| std::cmp::Reverse(revision(rs)));
            let mut list = v_flex().gap(u(4.0)).text_size(u(12.0));
            for (ix, rs) in revisions.iter().take(8).enumerate() {
                let number = revision(rs);
                let is_current = number.to_string() == current;
                let images: Vec<&str> = array_at(rs, "/spec/template/spec/containers")
                    .iter()
                    .map(|c| str_at(c, "/image"))
                    .collect();
                let name = str_at(rs, "/metadata/name").to_string();
                let reference = ResourceRef::object(
                    target.cluster.clone(),
                    Gvr::new("apps", "v1", "replicasets"),
                    target.namespace.clone(),
                    name.clone(),
                );
                list = list.child(
                    h_flex()
                        .gap(u(8.0))
                        .child(
                            div()
                                .w(u(34.0))
                                .font_family(fonts::MONO)
                                .text_color(if is_current {
                                    colors.green
                                } else {
                                    colors.text_dim
                                })
                                .child(Selectable::new(
                                    SharedString::from(format!("rs-{ix}-revision")),
                                    format!("#{number}"),
                                )),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(div().font_family(fonts::MONO).text_size(u(11.5)).child(
                                    link(
                                        SharedString::from(format!("rs-{ix}")),
                                        name,
                                        reference,
                                        colors,
                                    ),
                                ))
                                .child(
                                    div()
                                        .truncate()
                                        .font_family(fonts::MONO)
                                        .text_size(u(11.0))
                                        .text_color(colors.text_dim)
                                        .child(Selectable::new(
                                            SharedString::from(format!("rs-{ix}-images")),
                                            images.join(", "),
                                        )),
                                ),
                        )
                        .child(div().text_color(colors.text_dim).child(Selectable::new(
                            SharedString::from(format!("rs-{ix}-ready")),
                            format!(
                                "{}/{}",
                                int_at(rs, "/status/readyReplicas"),
                                int_at(rs, "/spec/replicas")
                            ),
                        ))),
                );
            }
            if !revisions.is_empty() {
                out.push(
                    section("Rollout history", colors)
                        .child(list)
                        .into_any_element(),
                );
            }
        }
        out
    }

    /// Usage of the pod (board 1): current CPU and memory against requests and limits, with
    /// sparklines when the provider has history.
    fn render_pod_usage(&self, pod: &Value, colors: &Colors, cx: &App) -> AnyElement {
        let Some(target) = self.target.as_ref() else {
            return div().into_any_element();
        };
        let namespace = target.namespace.as_deref().unwrap_or_default();
        let provider = Metrics::provider(cx);
        let status = provider
            .as_ref()
            .map(|p| p.source_status(&target.cluster, cx));
        let (usage, history) = match &provider {
            Some(p) => (
                p.pod_usage(&target.cluster, namespace, &target.name, cx),
                p.pod_history(&target.cluster, namespace, &target.name, cx),
            ),
            None => (None, None),
        };
        let request =
            |resource: &str| kubyl_resources::metrics::pod_resource(pod, "requests", resource);
        // What caps the pod (native sidecars, in-place resizes and pod-level limits included).
        let limit = |resource: &str| kubyl_resources::metrics::pod_limit(pod, resource);
        // `USAGE · LAST 1H · Prometheus`
        let mut title = "Usage".to_string();
        if let Some(window) = history
            .as_ref()
            .map(|h| h.window.clone())
            .filter(|w| !w.is_empty())
        {
            title.push_str(&format!(" · {window}"));
        }
        let source = history
            .as_ref()
            .map(|h| h.source.clone())
            .or_else(|| match &status {
                Some(SourceStatus::Ready(label)) => Some(label.clone()),
                _ => None,
            });
        let body = match (usage, &status) {
            (Some(usage), _) => {
                // `184m / req 100m · lim 500m · 37%`; with a limit, the sparkline draws it once
                // usage comes near (dashed red, full red from 80 %), and the share of it turns
                // amber from 80 % and red at the limit.
                let row = |label: &'static str,
                           used: f64,
                           format: fn(f64) -> String,
                           resource_name: &str,
                           samples: Option<Vec<f64>>,
                           color| {
                    let request = request(resource_name);
                    let limit = limit(resource_name);
                    let parts: Vec<String> = [("req", request), ("lim", limit)]
                        .iter()
                        .filter_map(|(short, v)| v.map(|v| format!("{short} {}", format(v))))
                        .collect();
                    let detail = if parts.is_empty() {
                        String::new()
                    } else {
                        format!(" / {}", parts.join(" · "))
                    };
                    let share = limit.and_then(|l| limit_share(used, l)).map(|share| {
                        (
                            format!(" · {:.0}%", share_percent(share)),
                            limit_share_color(share, colors),
                        )
                    });
                    let samples = samples.filter(|s| s.len() >= 2);
                    let peak = samples.iter().flatten().copied().fold(used, f64::max);
                    let line_color = limit_color(limit.and_then(|l| limit_share(peak, l)), colors);
                    v_flex()
                        .gap(u(2.0))
                        .child(
                            h_flex()
                                .justify_between()
                                .text_size(u(12.0))
                                .child(div().text_color(colors.text_muted).child(Selectable::new(
                                    SharedString::from(format!("usage-{label}")),
                                    label,
                                )))
                                .child(h_flex().font_family(fonts::MONO).text_size(u(11.5)).child(
                                    usage_tail(
                                        SharedString::from(format!("usage-{label}-value")),
                                        format(used),
                                        detail,
                                        share,
                                        colors,
                                    ),
                                )),
                        )
                        .when_some(samples, |this, samples| {
                            this.child(
                                Sparkline::new(samples, color)
                                    .height(34.0)
                                    .limit(limit, line_color),
                            )
                        })
                };
                v_flex()
                    .gap(u(10.0))
                    .child(row(
                        "CPU",
                        usage.cpu,
                        format_cpu,
                        "cpu",
                        history.as_ref().map(|h| h.cpu.clone()),
                        colors.accent,
                    ))
                    .child(row(
                        "Memory",
                        usage.memory,
                        format_bytes,
                        "memory",
                        history.as_ref().map(|h| h.memory.clone()),
                        colors.purple,
                    ))
                    .into_any_element()
            }
            (None, status) => {
                let running = str_at(pod, "/status/phase") == "Running";
                let text: SharedString = match status {
                    None => "No metrics provider.".into(),
                    Some(SourceStatus::Detecting) => {
                        "Looking for metrics-server or Prometheus…".into()
                    }
                    Some(SourceStatus::Unavailable(reason)) => reason.clone(),
                    Some(SourceStatus::Ready(_)) if !running => "Not running.".into(),
                    Some(SourceStatus::Ready(_)) => "Waiting for the first sample…".into(),
                };
                // An inline note: one quiet line under the label, no card.
                return bare_section(title)
                    .child(
                        div()
                            .px(u(4.0))
                            .text_size(u(12.0))
                            .text_color(colors.text_faint)
                            .child(text),
                    )
                    .into_any_element();
            }
        };
        section(title, colors)
            .when_some(source, |this, source| this.trailing(source))
            .child(body)
            .into_any_element()
    }

    /// Current usage of a node against its allocatable capacity.
    fn render_node_usage(&self, node: &Value, colors: &Colors, cx: &App) -> Option<AnyElement> {
        let target = self.target.as_ref()?;
        let usage = Metrics::provider(cx)?.node_usage(&target.cluster, &target.name, cx)?;
        let row = |label: &'static str,
                   used: f64,
                   allocatable: Option<f64>,
                   format: fn(f64) -> String| {
            let percent = allocatable
                .filter(|a| *a > 0.0)
                .map(|a| (used / a * 100.0) as f32);
            v_flex()
                .gap(u(3.0))
                .child(
                    h_flex()
                        .justify_between()
                        .text_size(u(12.0))
                        .child(div().text_color(colors.text_muted).child(Selectable::new(
                            SharedString::from(format!("usage-{label}")),
                            label,
                        )))
                        .child({
                            let mut tail = allocatable
                                .map(|a| format!(" / {}", format(a)))
                                .unwrap_or_default();
                            if let Some(p) = percent {
                                tail.push_str(&format!(" · {p:.0}%"));
                            }
                            h_flex()
                                .font_family(fonts::MONO)
                                .text_size(u(11.5))
                                .child(dim_tail(
                                    SharedString::from(format!("usage-{label}-value")),
                                    format(used),
                                    tail,
                                    colors,
                                ))
                        }),
                )
                .when_some(percent, |this, p| this.child(kubyl_ui::ProgressBar::new(p)))
        };
        let allocatable =
            |key: &str| parse_quantity(str_at(node, &format!("/status/allocatable/{key}")));
        Some(
            section("Usage", colors)
                .child(
                    v_flex()
                        .gap(u(10.0))
                        .child(row("CPU", usage.cpu, allocatable("cpu"), format_cpu))
                        .child(row(
                            "Memory",
                            usage.memory,
                            allocatable("memory"),
                            format_bytes,
                        )),
                )
                .into_any_element(),
        )
    }

    fn render_node(&self, node: &Value, colors: &Colors, cx: &App) -> Vec<AnyElement> {
        let quantity = |pointer: &str, cpu: bool| {
            let raw = str_at(node, pointer);
            match parse_quantity(raw) {
                Some(value) if cpu => format_cpu(value),
                Some(value) => format_bytes(value),
                None => raw.to_string(),
            }
        };
        let info = |key: &str| str_at(node, &format!("/status/nodeInfo/{key}")).to_string();
        let rows = vec![
            (
                "CPU",
                format!(
                    "{} allocatable of {}",
                    quantity("/status/allocatable/cpu", true),
                    quantity("/status/capacity/cpu", true)
                ),
            ),
            (
                "Memory",
                format!(
                    "{} allocatable of {}",
                    quantity("/status/allocatable/memory", false),
                    quantity("/status/capacity/memory", false)
                ),
            ),
            (
                "Pods",
                format!("{} allocatable", str_at(node, "/status/allocatable/pods")),
            ),
            ("Kubelet", info("kubeletVersion")),
            ("OS", info("osImage")),
            ("Runtime", info("containerRuntimeVersion")),
        ];
        let mut out: Vec<AnyElement> = self
            .render_node_usage(node, colors, cx)
            .into_iter()
            .collect();
        out.push(bare_section("Capacity").child(kv(rows)).into_any_element());
        let taints: Vec<String> = array_at(node, "/spec/taints")
            .iter()
            .map(|t| match t["value"].as_str() {
                Some(v) => format!("{}={v}:{}", str_at(t, "/key"), str_at(t, "/effect")),
                None => format!("{}:{}", str_at(t, "/key"), str_at(t, "/effect")),
            })
            .collect();
        if !taints.is_empty() {
            out.push(
                section("Taints", colors)
                    .child(chips(taints, true))
                    .into_any_element(),
            );
        }
        let addresses: Vec<(&'static str, String)> = array_at(node, "/status/addresses")
            .iter()
            .map(|a| match str_at(a, "/type") {
                "InternalIP" => ("Internal IP", str_at(a, "/address").to_string()),
                "ExternalIP" => ("External IP", str_at(a, "/address").to_string()),
                "Hostname" => ("Hostname", str_at(a, "/address").to_string()),
                _ => ("Address", str_at(a, "/address").to_string()),
            })
            .collect();
        if !addresses.is_empty() {
            out.push(
                bare_section("Addresses")
                    .child(kv(addresses))
                    .into_any_element(),
            );
        }
        out
    }

    fn render_service(
        &self,
        svc: &Value,
        _: &Target,
        colors: &Colors,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let rows = vec![
            ("Type", str_at(svc, "/spec/type").to_string()),
            ("Cluster IP", str_at(svc, "/spec/clusterIP").to_string()),
        ];
        let ports = service_ports(svc);
        let mut list = kv(rows);
        if !ports.is_empty() {
            list = list.row("Ports", self.port_list(ports, colors, cx));
        }
        let mut out = vec![bare_section("Service").child(list).into_any_element()];
        if let Some(store) = &self.related.endpoints {
            let addresses: Vec<String> = store
                .read(cx)
                .objects()
                .values()
                .flat_map(|e| array_at(e, "/subsets").to_vec())
                .flat_map(|s| {
                    let ports: Vec<i64> = array_at(&s, "/ports")
                        .iter()
                        .map(|p| int_at(p, "/port"))
                        .collect();
                    array_at(&s, "/addresses")
                        .iter()
                        .flat_map(|a| {
                            ports
                                .iter()
                                .map(move |p| format!("{}:{p}", str_at(a, "/ip")))
                        })
                        .collect::<Vec<_>>()
                })
                .collect();
            let body = if addresses.is_empty() {
                div()
                    .text_size(u(12.0))
                    .text_color(colors.yellow)
                    .child("No ready endpoints.")
                    .into_any_element()
            } else {
                chips(addresses, true).into_any_element()
            };
            out.push(section("Endpoints", colors).child(body).into_any_element());
        }
        out
    }

    fn render_pvc(
        &self,
        pvc: &Value,
        target: &Target,
        colors: &Colors,
        cx: &App,
    ) -> Vec<AnyElement> {
        let volume = str_at(pvc, "/spec/volumeName").to_string();
        let mut rows = vec![
            ("Status", str_at(pvc, "/status/phase").to_string()),
            (
                "Capacity",
                str_at(pvc, "/status/capacity/storage").to_string(),
            ),
            (
                "Storage class",
                str_at(pvc, "/spec/storageClassName").to_string(),
            ),
        ];
        if let Some(pv) = self
            .related
            .volume
            .as_ref()
            .and_then(|s| s.read(cx).get(&volume).cloned())
        {
            rows.push((
                "Reclaim policy",
                str_at(&pv, "/spec/persistentVolumeReclaimPolicy").to_string(),
            ));
        }
        let mut list = kv(rows);
        if !volume.is_empty() {
            let reference = ResourceRef::object(
                target.cluster.clone(),
                Gvr::new("", "v1", "persistentvolumes"),
                None,
                volume.clone(),
            );
            list = list.row(
                "Volume",
                div()
                    .min_w_0()
                    .truncate()
                    .font_family(fonts::MONO)
                    .text_size(u(11.5))
                    .child(link("pv", volume, reference, colors)),
            );
        }
        vec![bare_section("Claim").child(list).into_any_element()]
    }

    fn render_ingress(&self, ing: &Value, target: &Target, colors: &Colors) -> Vec<AnyElement> {
        let mut services: Vec<String> = array_at(ing, "/spec/rules")
            .iter()
            .flat_map(|r| array_at(r, "/http/paths").to_vec())
            .filter_map(|p| {
                p.pointer("/backend/service/name")
                    .and_then(Value::as_str)
                    .map(String::from)
            })
            .chain(
                ing.pointer("/spec/defaultBackend/service/name")
                    .and_then(Value::as_str)
                    .map(String::from),
            )
            .collect();
        services.sort();
        services.dedup();
        let secrets: Vec<String> = array_at(ing, "/spec/tls")
            .iter()
            .filter_map(|t| t["secretName"].as_str().map(String::from))
            .collect();
        let mut list = v_flex().gap(u(4.0)).text_size(u(12.0));
        for (ix, service) in services.into_iter().enumerate() {
            let reference = ResourceRef::object(
                target.cluster.clone(),
                Gvr::new("", "v1", "services"),
                target.namespace.clone(),
                service.clone(),
            );
            list = list.child(
                h_flex()
                    .gap(u(6.0))
                    .child(
                        div()
                            .w(u(60.0))
                            .text_color(colors.text_dim)
                            .child("Service"),
                    )
                    .child(link(
                        SharedString::from(format!("svc-{ix}")),
                        service,
                        reference,
                        colors,
                    )),
            );
        }
        for (ix, secret) in secrets.into_iter().enumerate() {
            let reference = ResourceRef::object(
                target.cluster.clone(),
                Gvr::new("", "v1", "secrets"),
                target.namespace.clone(),
                secret.clone(),
            );
            list = list.child(
                h_flex()
                    .gap(u(6.0))
                    .child(div().w(u(60.0)).text_color(colors.text_dim).child("TLS"))
                    .child(link(
                        SharedString::from(format!("secret-{ix}")),
                        secret,
                        reference,
                        colors,
                    )),
            );
        }
        vec![section("Backends", colors).child(list).into_any_element()]
    }

    /// Ports with a one-click forward, or the running forward (open/copy, stop). `label`: the
    /// kv label shown left of the first row (inside a kv section).
    fn port_list(
        &self,
        ports: Vec<PortRow>,
        colors: &Colors,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(target) = &self.target else {
            return div().into_any_element();
        };
        let reference = ResourceRef::object(
            target.cluster.clone(),
            target.gvr.clone(),
            target.namespace.clone(),
            target.name.clone(),
        );
        self.forward_rows(reference, ports, "", colors, cx)
    }

    /// [`Self::port_list`] for the ports of `reference` (the shown object, or e.g. a Route's
    /// backend Service). `id`: a prefix that keeps element ids unique when several lists show.
    fn forward_rows(
        &self,
        reference: ResourceRef,
        ports: Vec<PortRow>,
        id: &str,
        colors: &Colors,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let can_forward = !ConnectionManager::try_global(cx)
            .map(|m| m.read(cx).caps(&reference.cluster))
            .unwrap_or_default()
            .read_only
            && !self.gone;
        let mut list = v_flex().gap(u(5.0)).text_size(u(12.0));
        for (ix, row) in ports.into_iter().enumerate() {
            let forward = ActiveForwards::find(cx, &reference, row.port).cloned();
            let control = if !row.tcp || !can_forward {
                None
            } else if let Some(forward) = forward {
                let id = forward.id;
                let local = forward.local.clone();
                let url = forward.url.clone();
                Some(
                    h_flex()
                        .gap(u(4.0))
                        .child(match local {
                            Some(local) => {
                                let text = url.clone().unwrap_or_else(|| local.clone());
                                div()
                                    .id(SharedString::from(format!("{id}forward-open-{ix}")))
                                    .font_family(fonts::MONO)
                                    .text_size(u(11.5))
                                    .text_color(colors.green)
                                    .cursor_pointer()
                                    .hover(|s| s.underline())
                                    .tooltip(move |window, cx| {
                                        gpui_component::tooltip::Tooltip::new(if url.is_some() {
                                            "Open in the browser"
                                        } else {
                                            "Copy the address"
                                        })
                                        .build(window, cx)
                                    })
                                    .on_click(move |_, _, cx| {
                                        if text.starts_with("http") {
                                            cx.open_url(&text);
                                        } else {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                text.clone(),
                                            ));
                                            NotificationCenter::push(
                                                cx,
                                                Notification::info(format!("Copied {text}")),
                                            );
                                        }
                                    })
                                    .child(format!("→ {local}"))
                                    .into_any_element()
                            }
                            None => div()
                                .text_size(u(11.5))
                                .text_color(colors.text_dim)
                                .child("forwarding…")
                                .into_any_element(),
                        })
                        .child(
                            IconButton::new(
                                SharedString::from(format!("{id}forward-stop-{ix}")),
                                IconName::X,
                            )
                            .icon_size(11.0)
                            .tooltip("Stop the port-forward")
                            .on_click(move |_, window, cx| {
                                window.dispatch_action(Box::new(StopForward(id)), cx)
                            }),
                        )
                        .into_any_element(),
                )
            } else {
                let target = reference.clone();
                let port = row.port;
                Some(
                    row_button(format!("{id}forward-{ix}"), IconName::ArrowRight, "Forward")
                        .tooltip(format!("Forward port {port} to this machine"))
                        .on_click(move |_, window, cx| {
                            window.dispatch_action(
                                Box::new(ForwardPort {
                                    target: target.clone(),
                                    port,
                                }),
                                cx,
                            )
                        })
                        .into_any_element(),
                )
            };
            list = list.child(
                h_flex()
                    .gap(u(8.0))
                    .min_h(u(20.0))
                    .child(
                        div()
                            .flex_none()
                            .font_family(fonts::MONO)
                            .text_size(u(11.5))
                            .text_color(colors.text)
                            .child(Selectable::new(
                                SharedString::from(format!("{id}port-{ix}")),
                                row.label,
                            )),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(colors.text_dim)
                            .child(Selectable::new(
                                SharedString::from(format!("{id}port-{ix}-detail")),
                                row.detail,
                            )),
                    )
                    .children(control),
            );
        }
        list.into_any_element()
    }

    /// The +/− buttons: scalable kinds, a writable cluster, and no known RBAC denial.
    fn can_scale(&self, target: &Target, cx: &App) -> bool {
        if !SCALABLE.contains(&target.gvr.resource.as_str()) || self.gone {
            return false;
        }
        let Some(manager) = ConnectionManager::try_global(cx) else {
            return false;
        };
        let manager = manager.read(cx);
        if manager.caps(&target.cluster).read_only {
            return false;
        }
        let reference = ResourceRef::object(
            target.cluster.clone(),
            target.gvr.clone(),
            target.namespace.clone(),
            target.name.clone(),
        );
        crate::actions::access_for("Workload: Scale…", &reference)
            .is_none_or(|query| manager.cached_can_i(&target.cluster, &query) != Some(false))
    }

    /// +/− one replica. Scaling to 0 asks first (typed on production clusters).
    fn scale_by(&mut self, delta: i64, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(target), Some(object)) = (self.target.clone(), self.object.clone()) else {
            return;
        };
        let current = self
            .scale_pending
            .map(|p| p.replicas)
            .unwrap_or_else(|| int_at(&object, "/spec/replicas"));
        let next = (current + delta).max(0);
        if next == current {
            return;
        }
        if next > 0 {
            self.request_scale_for(target, next, cx);
            return;
        }
        let production = ConnectionManager::try_global(cx)
            .map(|m| m.read(cx).caps(&target.cluster).production)
            .unwrap_or_default();
        let mut spec = ConfirmSpec::new(
            format!("Scale {} {} to 0?", target.kind.to_lowercase(), target.name),
            "Scale to 0",
        );
        spec.lines = vec![
            match &target.namespace {
                Some(ns) => format!("{ns}/{}", target.name),
                None => target.name.clone(),
            }
            .into(),
        ];
        spec.note = Some("All of its pods stop.".into());
        spec.danger = true;
        spec.typed = production.then(|| target.name.clone());
        let weak = cx.weak_entity();
        dialogs::confirm(
            spec,
            // The details may show another object by the time this is confirmed.
            move |_, _, cx| {
                weak.update(cx, |this, cx| this.request_scale_for(target.clone(), 0, cx))
                    .ok();
            },
            window,
            cx,
        );
    }

    /// Shows `replicas` right away and sends it after [`SCALE_DEBOUNCE`], so a few quick clicks
    /// become one request.
    fn request_scale_for(&mut self, target: Target, replicas: i64, cx: &mut Context<Self>) {
        let current = self.target.as_ref() == Some(&target);
        if current {
            self.scale_pending = Some(PendingScale { replicas });
        }
        let reference = ResourceRef::object(
            target.cluster.clone(),
            target.gvr.clone(),
            target.namespace.clone(),
            target.name.clone(),
        );
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SCALE_DEBOUNCE).await;
            let job = cx.update(|cx| {
                let (client, resource) = crate::actions::client_and_resource(cx, &reference)?;
                let (namespace, name) = (reference.namespace.clone(), target.name.clone());
                Some(kubyl_core::spawn_kube(cx, async move {
                    kubyl_resources::ops::scale(client, resource, namespace, name, replicas as u32)
                        .await
                }))
            });
            let result = match job {
                Some(job) => job.await,
                None => Err("the cluster isn't connected".into()),
            };
            this.update(cx, |this, cx| {
                if let Err(err) = result {
                    if this.target.as_ref() == Some(&target) {
                        this.scale_pending = None;
                    }
                    NotificationCenter::push(
                        cx,
                        Notification::error(format!("Scaling {} failed: {err}", target.name)),
                    );
                }
                cx.notify();
            })
            .ok();
        });
        // Another object's scale outlives the change of target, but isn't tracked.
        if current {
            self.scale_task = Some(task);
        } else {
            task.detach();
        }
        cx.notify();
    }

    fn render_describe(&self, object: &Value, target: &Target, cx: &App) -> AnyElement {
        let colors = cx.colors();
        let events: Vec<Value> = self
            .related
            .events
            .as_ref()
            .map(|s| {
                s.read(cx)
                    .objects()
                    .values()
                    .map(|e| (**e).clone())
                    .collect()
            })
            .unwrap_or_default();
        let text = kubyl_resources::describe::describe_as(
            &target.gvr.group,
            &target.kind,
            object,
            &events,
            jiff::Timestamp::now(),
        );
        v_flex()
            .p(u(12.0))
            .font_family(fonts::MONO)
            .text_size(u(12.0))
            .text_color(colors.text)
            .line_height(u(17.0))
            .whitespace_nowrap()
            .child(Selectable::new("describe", text))
            .into_any_element()
    }
}

impl Render for DetailsContent {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = self.render_content(window, cx);
        SelectionScope::new(ElementId::View(cx.entity_id()), content)
    }
}

impl DetailsContent {
    fn render_content(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        // A sub-tab view that asks to close (a terminal whose shell exited) is dropped: opening
        // the sub-tab again starts a new session.
        let closed: Vec<Mode> = self
            .extra
            .iter()
            .filter(|(_, tab)| tab.handle.wants_close(cx))
            .map(|(mode, _)| *mode)
            .collect();
        for mode in closed {
            self.extra.remove(&mode);
            if self.mode == mode {
                self.mode = Mode::Summary;
            }
        }
        let colors = cx.colors().clone();
        let (Some(target), Some(object)) = (self.target.clone(), self.object.clone()) else {
            let message = if self.target.is_some() {
                "Loading…"
            } else {
                "Select a resource to see its details."
            };
            let empty = EmptyState::new(message);
            return match self.target {
                Some(_) => empty.into_any_element(),
                None => empty.icon(IconName::Info).into_any_element(),
            };
        };
        let mode = self.mode;
        let caps = ConnectionManager::try_global(cx)
            .map(|m| m.read(cx).caps(&target.cluster))
            .unwrap_or_default();
        let show_logs = logs_applicable(&target.gvr.resource);
        let show_terminal = terminal_applicable(&target.gvr.resource, &caps);
        let show_files = files_applicable(&target.gvr.resource, &caps);

        if mode == Mode::Summary {
            self.ensure_data_filter(window, cx);
        }
        let body = match mode {
            Mode::Summary => v_flex()
                .pb(u(12.0))
                .children(self.render_summary(&object, &target, cx))
                .into_any_element(),
            Mode::Describe => self.render_describe(&object, &target, cx),
            Mode::Events => match self.render_events(None, &colors, cx) {
                Some(events) => v_flex().pb(u(12.0)).child(events).into_any_element(),
                None => EmptyState::new("No events about this object.").into_any_element(),
            },
            Mode::Yaml | Mode::Logs | Mode::Terminal | Mode::Files => {
                match self.ensure_extra_view(mode, window, cx) {
                    Some(view) => div().size_full().child(view).into_any_element(),
                    None => EmptyState::new("Not available for this resource.").into_any_element(),
                }
            }
        };
        let header = self.render_header(&object, &target, cx);
        let actions = self.render_actions(&target, show_logs, show_terminal, show_files, cx);
        let tab = |id: &'static str, label: &'static str, tab_mode: Mode| {
            UnderlineTab::new(id, label)
                .selected(tab_mode == mode)
                .on_click(cx.listener(move |this, _, _, cx| this.set_mode(tab_mode, cx)))
        };
        // One row of tabs; a narrow dock scrolls it sideways instead of wrapping.
        // Views of the object; Logs, Shell and Files open from the tiles and show as a tab only
        // while open.
        let opened = match mode {
            Mode::Logs => Some(("logs", "Logs")),
            Mode::Terminal => Some(("terminal", "Shell")),
            Mode::Files => Some(("files", "Files")),
            Mode::Summary | Mode::Describe | Mode::Events | Mode::Yaml => None,
        };
        let tabs = underline_tabs(&colors)
            .id("details-tabs")
            .overflow_x_scroll()
            .child(tab("summary", "Overview", Mode::Summary))
            .child(tab("yaml", "YAML", Mode::Yaml))
            .child(tab("events", "Events", Mode::Events))
            .child(tab("describe", "Describe", Mode::Describe))
            .when_some(opened, |this, (id, label)| this.child(tab(id, label, mode)));
        v_flex()
            .size_full()
            .text_size(u(13.0))
            .text_color(colors.text)
            .child(header)
            .child(actions)
            .child(tabs)
            .child(
                div()
                    .id("details-scroll")
                    .flex_1()
                    .min_h_0()
                    .when(
                        matches!(mode, Mode::Summary | Mode::Describe | Mode::Events),
                        |this| this.overflow_y_scroll(),
                    )
                    .when(mode == Mode::Describe, |this| this.overflow_x_scroll())
                    .child(body),
            )
            .into_any_element()
    }
}

// ----- Dock panel -----

/// The right-dock panel: follows [`ResourceSelection`] unless pinned, and shows a view's
/// [`Inspector`] details (a Helm release, a kubeconfig context) while they are set.
pub struct DetailsPanel {
    content: Entity<DetailsContent>,
    pinned: bool,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl DetailsPanel {
    fn new(cx: &mut Context<Self>) -> Self {
        let content = cx.new(|cx| DetailsContent::new(Mode::Summary, cx));
        let subscriptions = vec![
            cx.observe_global::<ResourceSelection>(|this, cx| this.selection_changed(cx)),
            cx.observe(&content, |_, _, cx| cx.notify()),
            cx.observe_global::<Inspector>(|_, cx| cx.notify()),
            cx.observe_global::<ActiveView>(|_, cx| cx.notify()),
        ];
        let mut this = Self {
            content,
            pinned: false,
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        };
        this.selection_changed(cx);
        this
    }

    fn selection_changed(&mut self, cx: &mut Context<Self>) {
        if self.pinned {
            return;
        }
        let selection = ResourceSelection::global(cx).clone();
        let primary = selection.primary().cloned();
        self.content.update(cx, |content, cx| match primary {
            Some(selected) => {
                let target = Target::from_ref(&selected.target, selected.kind.clone());
                content.set_target(target, selected.object.clone(), selected.store.clone(), cx);
            }
            None => content.set_target(None, None, None, cx),
        });
    }
}

impl Focusable for DetailsPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TabView for DetailsPanel {
    fn tab_title(&self, cx: &App) -> SharedString {
        match Inspector::current(cx).filter(|_| !self.pinned) {
            Some(custom) => custom.title.clone(),
            None => self.content.read(cx).title(),
        }
    }

    fn tab_icon(&self, cx: &App) -> Option<SharedString> {
        Inspector::current(cx)
            .filter(|_| !self.pinned)
            .and_then(|custom| custom.icon.clone())
            .or_else(|| Some(IconName::Info.path()))
    }
}

impl Render for DetailsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        // A pinned object stays; otherwise a view's custom details win.
        if let Some(custom) = Inspector::current(cx).filter(|_| !self.pinned) {
            return v_flex()
                .track_focus(&self.focus)
                .size_full()
                .text_size(u(13.0))
                .text_color(colors.text)
                .child(custom.view.clone());
        }
        let has_target = self.content.read(cx).target.is_some();
        v_flex()
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .child(self.content.clone())
            .when(has_target, |this| {
                this.child(
                    div().absolute().top(u(8.0)).right(u(10.0)).child(
                        IconButton::new(
                            "pin-details",
                            if self.pinned {
                                IconName::StarFilled
                            } else {
                                IconName::Star
                            },
                        )
                        .icon_size(13.0)
                        .toggled(self.pinned)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.pinned = !this.pinned;
                            if !this.pinned {
                                this.selection_changed(cx);
                            }
                            cx.notify();
                        })),
                    ),
                )
            })
            .text_color(colors.text)
    }
}

pub struct DetailsDock;

impl DockPanel for DetailsDock {
    fn id(&self) -> &'static str {
        "details"
    }

    fn position(&self) -> DockPosition {
        DockPosition::Right
    }

    fn build(&self, _: &mut Window, cx: &mut App) -> Box<dyn TabHandle> {
        Box::new(cx.new(DetailsPanel::new))
    }
}

// ----- Details / Describe tabs -----

/// A tab showing one object (`ViewKind::Details`, or `describe` for the Describe mode).
pub struct DetailsView {
    target: ResourceRef,
    content: Entity<DetailsContent>,
    mode: Mode,
    focus: FocusHandle,
    _subscription: Subscription,
}

pub fn describe_view_kind() -> ViewKind {
    ViewKind::Custom("describe".into())
}

impl DetailsView {
    pub fn new(target: ResourceRef, mode: Mode, cx: &mut Context<Self>) -> Self {
        let kind = ConnectionManager::try_global(cx)
            .and_then(|m| m.read(cx).discovery(&target.cluster))
            .and_then(|d| {
                kubyl_resources::store::find_resource(&d.resources, &target.gvr)
                    .map(|r| r.gvk.kind.clone())
            })
            .unwrap_or_else(|| kind_guess(&target.gvr.resource));
        let content = cx.new(|cx| {
            let mut content = DetailsContent::new(mode, cx);
            content.set_target(Target::from_ref(&target, kind), None, None, cx);
            content
        });
        let subscription = cx.observe(&content, |_, _, cx| cx.notify());
        Self {
            target,
            content,
            mode,
            focus: cx.focus_handle(),
            _subscription: subscription,
        }
    }
}

/// Kinds whose name isn't the capitalized singular of their plural.
const KNOWN_KINDS: &[(&str, &str)] = &[
    ("configmaps", "ConfigMap"),
    ("persistentvolumeclaims", "PersistentVolumeClaim"),
    ("persistentvolumes", "PersistentVolume"),
    ("serviceaccounts", "ServiceAccount"),
    ("statefulsets", "StatefulSet"),
    ("daemonsets", "DaemonSet"),
    ("replicasets", "ReplicaSet"),
    ("cronjobs", "CronJob"),
    ("storageclasses", "StorageClass"),
    ("endpoints", "Endpoints"),
    ("endpointslices", "EndpointSlice"),
    ("networkpolicies", "NetworkPolicy"),
    ("ingressclasses", "IngressClass"),
    ("priorityclasses", "PriorityClass"),
    ("runtimeclasses", "RuntimeClass"),
    ("resourceclaims", "ResourceClaim"),
    ("resourceclaimtemplates", "ResourceClaimTemplate"),
    ("deviceclasses", "DeviceClass"),
    ("resourceslices", "ResourceSlice"),
    ("validatingadmissionpolicies", "ValidatingAdmissionPolicy"),
    (
        "validatingadmissionpolicybindings",
        "ValidatingAdmissionPolicyBinding",
    ),
    ("mutatingadmissionpolicies", "MutatingAdmissionPolicy"),
    (
        "mutatingadmissionpolicybindings",
        "MutatingAdmissionPolicyBinding",
    ),
    (
        "validatingwebhookconfigurations",
        "ValidatingWebhookConfiguration",
    ),
    (
        "mutatingwebhookconfigurations",
        "MutatingWebhookConfiguration",
    ),
    ("gatewayclasses", "GatewayClass"),
    ("httproutes", "HTTPRoute"),
    ("grpcroutes", "GRPCRoute"),
    ("tlsroutes", "TLSRoute"),
    ("tcproutes", "TCPRoute"),
    ("udproutes", "UDPRoute"),
    ("referencegrants", "ReferenceGrant"),
    ("listenersets", "ListenerSet"),
    ("xlistenersets", "XListenerSet"),
    ("backendtlspolicies", "BackendTLSPolicy"),
    ("devicetaintrules", "DeviceTaintRule"),
    ("verticalpodautoscalers", "VerticalPodAutoscaler"),
];

/// Drops the ReplicaSet between a Deployment and its pods from an owner chain (nearest first).
fn drop_deployment_replica_set(chain: &mut Vec<Owner>) {
    if let [.., rs, top] = chain.as_slice()
        && rs.kind == "ReplicaSet"
        && top.kind == "Deployment"
    {
        chain.remove(chain.len() - 2);
    }
}

/// Why a container gets the crash card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CrashIssue<'a> {
    /// It restarted after a failed exit (or is backing off): shown whatever its current state.
    Crashing,
    /// It waits with a reason other than creating (image pull, config error…).
    CantStart(&'a str),
}

/// Whether a container status earns the crash card: restarts after a non-zero exit, a
/// `CrashLoopBackOff`, or a waiting reason that keeps it from starting.
fn crash_issue(status: &Value) -> Option<CrashIssue<'_>> {
    let waiting = status
        .pointer("/state/waiting/reason")
        .and_then(Value::as_str)
        .unwrap_or("");
    let failed_exit = status
        .pointer("/lastState/terminated/exitCode")
        .and_then(Value::as_i64)
        .is_some_and(|code| code != 0);
    if waiting == "CrashLoopBackOff"
        || (status.pointer("/restartCount").and_then(Value::as_i64) > Some(0) && failed_exit)
    {
        return Some(CrashIssue::Crashing);
    }
    (!matches!(waiting, "" | "ContainerCreating" | "PodInitializing"))
        .then_some(CrashIssue::CantStart(waiting))
}

/// The crash card's facts, one per line: restarts, the last exit, the current state when the
/// title doesn't already say it.
fn crash_facts(status: &Value, issue: CrashIssue<'_>) -> Vec<String> {
    let mut facts = vec![match int_at(status, "/restartCount") {
        1 => "1 restart".to_string(),
        n => format!("{n} restarts"),
    }];
    if let Some(last) = status.pointer("/lastState/terminated") {
        let mut exit = format!("Last exit code {}", int_at(last, "/exitCode"));
        match str_at(last, "/reason") {
            "" => {}
            reason => exit.push_str(&format!(" ({reason})")),
        }
        facts.push(exit);
    }
    let state = current_reason(status);
    let said = match issue {
        // The title says it keeps crashing and the exit line says how it ended: only a
        // waiting reason other than the back-off adds anything.
        CrashIssue::Crashing => {
            state == "CrashLoopBackOff" || status.pointer("/state/terminated").is_some()
        }
        CrashIssue::CantStart(reason) => state == reason,
    };
    if !state.is_empty() && !said {
        facts.push(state.to_string());
    }
    facts
}

/// Whether no container of `pod` has run yet (Pending, image pulls, creating): none is running
/// or has terminated, now or before.
fn never_started(pod: &Value) -> bool {
    array_at(pod, "/status/containerStatuses").iter().all(|c| {
        [
            "/state/running",
            "/state/terminated",
            "/lastState/terminated",
        ]
        .iter()
        .all(|p| c.pointer(p).is_none())
    })
}

/// The header's state for a pod, in step with the crash card: a container's waiting reason
/// first (`CrashLoopBackOff`, `ImagePullBackOff`), then a crash-looping container that is between
/// restarts (kubectl's brief `Error`) as `CrashLoopBackOff`, else the table's status.
fn header_pod_status(pod: &Value) -> (String, Tone) {
    let status = pod_status(pod);
    if status.reason.starts_with("Init:") || status.reason == "Terminating" {
        return (status.reason.clone(), status.tone());
    }
    let containers = array_at(pod, "/status/containerStatuses");
    let waiting = containers.iter().find_map(|c| {
        c.pointer("/state/waiting/reason")
            .and_then(Value::as_str)
            .filter(|r| !matches!(*r, "" | "ContainerCreating" | "PodInitializing"))
    });
    if let Some(reason) = waiting {
        return (reason.to_string(), status_tone(reason));
    }
    let looping = containers.iter().any(|c| {
        c.pointer("/state/terminated").is_some() && crash_issue(c) == Some(CrashIssue::Crashing)
    });
    if looping && str_at(pod, "/spec/restartPolicy") != "Never" {
        return ("CrashLoopBackOff".to_string(), Tone::Bad);
    }
    (status.reason.clone(), status.tone())
}

/// A pod the scheduler can't place (`PodScheduled` false): a warning card with the scheduler's
/// reason and message (`0/2 nodes are available: …`).
fn pending_issue(pod: &Value) -> Option<IssueCard> {
    let (reason, message) = unscheduled(pod)?;
    let title = match reason {
        "" => "Pod isn't scheduled".to_string(),
        reason => format!("Pod isn't scheduled: {reason}"),
    };
    let mut card = IssueCard::new(title)
        .tone(Tone::Warning)
        .text("No node can run it yet; it stays Pending until one can.");
    if !message.is_empty() {
        card = card.message(message.trim_end().to_string());
    }
    Some(card)
}

/// The `PodScheduled` condition's reason and message while a Pending pod isn't scheduled.
fn unscheduled(pod: &Value) -> Option<(&str, &str)> {
    if str_at(pod, "/status/phase") != "Pending" {
        return None;
    }
    array_at(pod, "/status/conditions")
        .iter()
        .find(|c| str_at(c, "/type") == "PodScheduled" && str_at(c, "/status") == "False")
        .map(|c| (str_at(c, "/reason"), str_at(c, "/message")))
}

/// The reason of a container's current state (`CrashLoopBackOff`, `Error`), empty while it runs.
fn current_reason(status: &Value) -> &str {
    ["/state/waiting/reason", "/state/terminated/reason"]
        .iter()
        .find_map(|p| status.pointer(p).and_then(Value::as_str))
        .unwrap_or("")
}

/// `pods` → `Pod`, for tabs opened before discovery finished.
fn kind_guess(resource: &str) -> String {
    if let Some((_, kind)) = KNOWN_KINDS.iter().find(|(r, _)| *r == resource) {
        return kind.to_string();
    }
    let singular = resource
        .strip_suffix("ies")
        .map(|s| format!("{s}y"))
        .or_else(|| resource.strip_suffix("sses").map(|s| format!("{s}ss")))
        .or_else(|| resource.strip_suffix('s').map(String::from))
        .unwrap_or_else(|| resource.to_string());
    let mut chars = singular.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

impl Focusable for DetailsView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TabView for DetailsView {
    fn tab_title(&self, _: &App) -> SharedString {
        let name = self.target.name.clone().unwrap_or_default();
        match self.mode {
            Mode::Describe => format!("{name} · describe").into(),
            // `DetailsView` is only ever constructed with `Summary` or `Describe` (the two
            // top-level entry `ViewKind`s); the extra sub-tabs live inside `DetailsContent`.
            Mode::Summary
            | Mode::Events
            | Mode::Yaml
            | Mode::Logs
            | Mode::Terminal
            | Mode::Files => name.into(),
        }
    }

    fn tab_icon(&self, _: &App) -> Option<SharedString> {
        Some(catalog::icon_for(&self.target.gvr.group, &self.target.gvr.resource).path())
    }

    fn view_request(&self, _: &App) -> Option<ViewRequest> {
        let kind = match self.mode {
            Mode::Describe => describe_view_kind(),
            Mode::Summary
            | Mode::Events
            | Mode::Yaml
            | Mode::Logs
            | Mode::Terminal
            | Mode::Files => ViewKind::Details,
        };
        Some(ViewRequest::for_resource(kind, self.target.clone()))
    }
}

impl Render for DetailsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        v_flex()
            .track_focus(&self.focus)
            .size_full()
            .bg(colors.background)
            .child(div().flex_1().min_h_0().child(self.content.clone()))
    }
}

/// A line the kubelet writes instead of a container's log when it can't read it.
fn is_kubelet_log_error(line: &str) -> bool {
    line.starts_with("unable to retrieve container logs for ")
        || line.starts_with("failed to try resolving symlinks in path ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn owner_row_skips_the_deployment_replica_set() {
        let owner = |kind: &str, name: &str| Owner {
            kind: kind.into(),
            name: name.into(),
            gvr: None,
        };
        let mut chain = vec![
            owner("ReplicaSet", "payment-gateway-7d9f"),
            owner("Deployment", "payment-gateway"),
        ];
        drop_deployment_replica_set(&mut chain);
        assert_eq!(chain.len(), 1);
        assert_eq!(chain[0].kind, "Deployment");
        let mut job = vec![owner("Job", "backup-1"), owner("CronJob", "backup")];
        drop_deployment_replica_set(&mut job);
        assert_eq!(job.len(), 2);
    }

    #[test]
    fn crash_card_stays_across_restarts() {
        let crashed = |state: Value| {
            json!({
                "name": "app",
                "restartCount": 3,
                "state": state,
                "lastState": {"terminated": {"exitCode": 1, "reason": "Error"}},
            })
        };
        // Running again, terminated (`Error`) and backing off all keep the card.
        assert_eq!(
            crash_issue(&crashed(json!({"running": {}}))),
            Some(CrashIssue::Crashing)
        );
        assert_eq!(
            crash_issue(&crashed(
                json!({"terminated": {"exitCode": 1, "reason": "Error"}})
            )),
            Some(CrashIssue::Crashing)
        );
        assert_eq!(
            crash_issue(&crashed(json!({"waiting": {"reason": "CrashLoopBackOff"}}))),
            Some(CrashIssue::Crashing)
        );
        // A clean exit before a restart is no crash.
        let clean = json!({
            "restartCount": 1,
            "state": {"running": {}},
            "lastState": {"terminated": {"exitCode": 0}},
        });
        assert_eq!(crash_issue(&clean), None);
        let pulling =
            json!({"restartCount": 0, "state": {"waiting": {"reason": "ImagePullBackOff"}}});
        assert_eq!(
            crash_issue(&pulling),
            Some(CrashIssue::CantStart("ImagePullBackOff"))
        );
        let creating =
            json!({"restartCount": 0, "state": {"waiting": {"reason": "ContainerCreating"}}});
        assert_eq!(crash_issue(&creating), None);
    }

    #[test]
    fn crash_facts_are_separate_and_skip_what_the_title_says() {
        let status = json!({
            "name": "gateway",
            "restartCount": 48,
            "state": {"waiting": {"reason": "CrashLoopBackOff"}},
            "lastState": {"terminated": {"exitCode": 1, "reason": "Error"}},
        });
        assert_eq!(
            crash_facts(&status, CrashIssue::Crashing),
            vec!["48 restarts", "Last exit code 1 (Error)"]
        );
        let erroring = json!({
            "restartCount": 1,
            "state": {"terminated": {"exitCode": 2, "reason": "Error"}},
            "lastState": {"terminated": {"exitCode": 2}},
        });
        assert_eq!(
            crash_facts(&erroring, CrashIssue::Crashing),
            vec!["1 restart", "Last exit code 2"]
        );
    }

    #[test]
    fn header_state_follows_the_crash_loop() {
        let between = json!({"spec": {"containers": [{"name": "app"}]}, "status": {
            "phase": "Running",
            "containerStatuses": [{
                "name": "app", "restartCount": 5,
                "state": {"terminated": {"exitCode": 1, "reason": "Error"}},
                "lastState": {"terminated": {"exitCode": 1, "reason": "Error"}},
            }],
        }});
        assert_eq!(
            header_pod_status(&between),
            ("CrashLoopBackOff".into(), Tone::Bad)
        );
        let waiting = json!({"spec": {"containers": [{"name": "app"}]}, "status": {
            "phase": "Running",
            "containerStatuses": [{
                "name": "app", "restartCount": 0,
                "state": {"waiting": {"reason": "ImagePullBackOff"}},
            }],
        }});
        assert_eq!(header_pod_status(&waiting).0, "ImagePullBackOff");
        assert!(never_started(&waiting));
        assert!(!never_started(&between));
        let pending = json!({"status": {"phase": "Pending"}});
        assert!(never_started(&pending));
        assert_eq!(header_pod_status(&pending).0, "Pending");
    }

    #[test]
    fn unscheduled_pods_get_the_scheduler_message() {
        let pod = json!({"status": {"phase": "Pending", "conditions": [
            {"type": "PodScheduled", "status": "False", "reason": "Unschedulable",
             "message": "0/2 nodes are available: 1 node(s) didn't match Pod's node affinity."}
        ]}});
        assert_eq!(
            unscheduled(&pod),
            Some((
                "Unschedulable",
                "0/2 nodes are available: 1 node(s) didn't match Pod's node affinity."
            ))
        );
        assert!(pending_issue(&pod).is_some());
        let scheduled = json!({"status": {"phase": "Pending", "conditions": [
            {"type": "PodScheduled", "status": "True"}
        ]}});
        assert_eq!(unscheduled(&scheduled), None);
    }

    // Labels, annotations and the rows of two key/value blocks sit under one parent.
    struct Sections;

    impl Render for Sections {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let colors = cx.colors().clone();
            let rows = |a: &'static str| vec![("Key", a.to_string())];
            div()
                .size_full()
                .child(kubyl_ui::SelectionFrame)
                .child(SelectionScope::new(
                    "scope",
                    v_flex()
                        .child(section("Labels", &colors).child(chips(vec!["l0".into()], true)))
                        .child(
                            section("Annotations", &colors).child(chips(vec!["a0".into()], true)),
                        )
                        .child(bare_section("One").child(kv(rows("v1"))))
                        .child(bare_section("Two").child(kv(rows("v2")))),
                ))
        }
    }

    #[gpui::test]
    fn sections_under_one_parent_are_all_selectable(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            kubyl_ui::Theme::dark().apply(cx);
        });
        let (_, cx) = cx.add_window_view(|window, cx| {
            let view = cx.new(|_| Sections);
            gpui_component::Root::new(view, window, cx)
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
            assert!(kubyl_ui::select_all_in_scope(&"scope".into(), window, cx));
            window.refresh();
            let _ = window.draw(cx);
            assert_eq!(
                kubyl_ui::selected_text(window, cx).as_deref(),
                Some("l0\n\na0\n\nKey v1\n\nKey v2")
            );
        });
    }

    #[test]
    fn logs_and_terminal_applicability_mirrors_context_menu_actions() {
        assert!(logs_applicable("pods"));
        assert!(logs_applicable("deployments"));
        assert!(logs_applicable("statefulsets"));
        assert!(logs_applicable("daemonsets"));
        assert!(logs_applicable("jobs"));
        assert!(logs_applicable("replicasets"));
        assert!(logs_applicable("services"));
        assert!(!logs_applicable("configmaps"));

        let writable = ClusterCaps::default();
        let read_only = ClusterCaps {
            read_only: true,
            ..Default::default()
        };
        assert!(terminal_applicable("pods", &writable));
        assert!(!terminal_applicable("pods", &read_only));
        assert!(terminal_applicable("nodes", &writable));
        assert!(!terminal_applicable("nodes", &read_only));
        assert!(!terminal_applicable("deployments", &writable));
        assert!(files_applicable("pods", &writable));
        assert!(!files_applicable("pods", &read_only));
        assert!(!files_applicable("services", &writable));
    }

    #[test]
    fn pods_using_a_claim() {
        let pod = json!({
            "metadata": {"name": "web-0"},
            "spec": {"volumes": [
                {"name": "config", "configMap": {"name": "web"}},
                {"name": "data", "persistentVolumeClaim": {"claimName": "data-web-0"}},
                {"name": "scratch", "ephemeral": {"volumeClaimTemplate": {}}}
            ]}
        });
        assert!(uses_claim(&pod, "data-web-0"));
        assert!(
            uses_claim(&pod, "web-0-scratch"),
            "generic ephemeral volume"
        );
        assert!(!uses_claim(&pod, "web-0-config"), "not an ephemeral volume");
        assert!(!uses_claim(&pod, "data-web-1"));
        assert!(!uses_claim(
            &json!({"metadata": {"name": "x"}}),
            "data-web-0"
        ));
    }

    #[test]
    fn ports_of_pods_and_services() {
        let pod = json!({"spec": {"containers": [
            {"name": "api", "ports": [
                {"containerPort": 8080, "name": "http"},
                {"containerPort": 53, "protocol": "UDP"}
            ]},
            {"name": "sidecar", "ports": [{"containerPort": 9090}]}
        ]}});
        let ports = pod_ports(&pod);
        assert_eq!(ports.len(), 3);
        assert_eq!((ports[0].port, ports[0].label.as_str()), (8080, "8080/TCP"));
        assert_eq!(ports[0].detail, "http · api");
        assert!(!ports[1].tcp, "UDP ports can't be forwarded");
        assert_eq!(ports[2].detail, "sidecar");

        let svc = json!({"spec": {"ports": [
            {"port": 80, "targetPort": "http", "name": "web"},
            {"port": 5432, "targetPort": 5432},
            {"port": 9000}
        ]}});
        let ports = service_ports(&svc);
        assert_eq!(ports[0].label, "80/TCP → http");
        assert_eq!(ports[0].detail, "web");
        assert_eq!(ports[1].label, "5432/TCP → 5432");
        assert_eq!(ports[2].label, "9000/TCP → 9000");
    }

    #[test]
    fn extra_view_kind_maps_sub_tabs_only() {
        assert_eq!(extra_view_kind(Mode::Yaml), Some(ViewKind::Yaml));
        assert_eq!(extra_view_kind(Mode::Logs), Some(ViewKind::Logs));
        assert_eq!(extra_view_kind(Mode::Terminal), Some(ViewKind::Terminal));
        assert_eq!(extra_view_kind(Mode::Files), Some(ViewKind::Files));
        assert_eq!(extra_view_kind(Mode::Summary), None);
        assert_eq!(extra_view_kind(Mode::Describe), None);
    }

    #[test]
    fn guesses_kinds() {
        assert_eq!(kind_guess("pods"), "Pod");
        assert_eq!(kind_guess("ingresses"), "Ingress");
        assert_eq!(kind_guess("networkpolicies"), "NetworkPolicy");
        assert_eq!(kind_guess("ingressclasses"), "IngressClass");
        assert_eq!(kind_guess("endpoints"), "Endpoints");
        assert_eq!(kind_guess("storageclasses"), "StorageClass");
        assert_eq!(kind_guess("httproutes"), "HTTPRoute");
        assert_eq!(kind_guess("resourceclaims"), "ResourceClaim");
        assert_eq!(kind_guess("backendtlspolicies"), "BackendTLSPolicy");
        assert_eq!(kind_guess("devicetaintrules"), "DeviceTaintRule");
    }

    #[test]
    fn selectors_match_pods() {
        let deployment = json!({"spec": {"selector": {"matchLabels": {"app": "web"}}}});
        let selector = selector_of("Deployment", &deployment).unwrap();
        assert!(matches_selector(
            &json!({"metadata": {"labels": {"app": "web", "x": "y"}}}),
            &selector
        ));
        assert!(!matches_selector(
            &json!({"metadata": {"labels": {"app": "api"}}}),
            &selector
        ));
        assert!(selector_of("ConfigMap", &deployment).is_none());
        let service = json!({"spec": {"selector": {"app": "web"}}});
        assert_eq!(selector_of("Service", &service).unwrap().len(), 1);
    }

    #[gpui::test]
    fn the_panel_shows_custom_details_while_their_tab_is_active(cx: &mut gpui::TestAppContext) {
        struct Releases;
        impl Render for Releases {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
            }
        }
        let dir = tempfile::tempdir().unwrap();
        cx.update(|cx| {
            kubyl_core::init(cx);
            kubyl_settings::init_with_dir(cx, dir.path());
            kubyl_ui::init(cx);
            kubyl_resources::init(cx);
        });
        let scope = ViewRequest::new(ViewKind::Custom("helm".into()));
        let (panel, cx) = cx.add_window_view(|_, cx| DetailsPanel::new(cx));
        let owner = cx.new(|_| Releases);
        owner.update(cx, |_, cx| {
            let view = kubyl_core::inspector::delegate(cx, |_, _, _| div().into_any_element());
            Inspector::show(
                cx,
                kubyl_core::CustomDetails::new("web", view).scope(Some(scope.clone())),
            );
        });
        cx.update(|_, cx| cx.set_global(ActiveView(Some(scope.clone()))));
        cx.run_until_parked();
        cx.update(|_, cx| assert_eq!(panel.read(cx).tab_title(cx), "web"));
        // Another tab: back to the selected object (none here).
        cx.update(|_, cx| cx.set_global(ActiveView(Some(ViewRequest::new(ViewKind::Overview)))));
        cx.update(|_, cx| assert_ne!(panel.read(cx).tab_title(cx), "web"));
        // Its owner closed: gone for good.
        cx.update(|_, cx| cx.set_global(ActiveView(Some(scope.clone()))));
        drop(owner);
        cx.run_until_parked();
        cx.update(|_, cx| assert_ne!(panel.read(cx).tab_title(cx), "web"));
    }

    #[gpui::test]
    fn route_keys_stay_masked_until_revealed(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        cx.update(|cx| {
            kubyl_core::init(cx);
            kubyl_settings::init_with_dir(cx, dir.path());
            kubyl_ui::init(cx);
            kubyl_resources::init(cx);
        });
        let cluster = ClusterId::new("c");
        let gvr = Gvr::new("route.openshift.io", "v1", "routes");
        let key = "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBg\n-----END PRIVATE KEY-----\n";
        let object = json!({"apiVersion": "route.openshift.io/v1", "kind": "Route",
            "metadata": {"name": "secure", "namespace": "shop",
                         "creationTimestamp": "2026-09-26T10:00:00Z"},
            "spec": {"host": "secure.apps.example.com", "to": {"kind": "Service", "name": "api"},
                     "tls": {"termination": "reencrypt", "certificate": "CERT", "key": key}},
            "status": {"ingress": [{"routerName": "default", "host": "secure.apps.example.com",
                "conditions": [{"type": "Admitted", "status": "True"}]}]}});
        let store_key = StoreKey::new(cluster.clone(), gvr.clone(), Some("shop".into()));
        let target = Target {
            cluster,
            gvr,
            kind: "Route".into(),
            namespace: Some("shop".into()),
            name: "secure".into(),
        };
        let (content, cx) = cx.add_window_view(|_, cx| {
            let store = cx.new(|_| ResourceStore::from_objects(store_key, [object]));
            let mut content = DetailsContent::new(Mode::Summary, cx);
            content.set_target(Some(target), None, Some(store), cx);
            content
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("route-key-masked").is_some());
        assert!(cx.debug_bounds("route-key-revealed").is_none());

        // The eye reveals the key; clicking it again masks it.
        let reveal = cx.debug_bounds("route-key-reveal").expect("reveal button");
        cx.simulate_click(reveal.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("route-key-revealed").is_some());
        assert!(cx.debug_bounds("route-key-masked").is_none());
        content.update(cx, |content, _| {
            assert!(content.revealed.contains(routes::KEY_REVEAL));
        });
        let reveal = cx.debug_bounds("route-key-reveal").expect("reveal button");
        cx.simulate_click(reveal.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("route-key-masked").is_some());

        // Another object forgets the reveal.
        content.update(cx, |content, cx| {
            content.revealed.insert(routes::KEY_REVEAL.to_string());
            content.set_target(None, None, None, cx);
            assert!(content.revealed.is_empty());
        });
    }

    /// The section titles a kind's Summary shows for an object (no cluster: only what the
    /// object itself says).
    fn summary_sections(
        cx: &mut gpui::TestAppContext,
        gvr: Gvr,
        kind: &str,
        object: Value,
        expected: &[&str],
    ) {
        let cluster = ClusterId::new("c");
        let namespace = object["metadata"]["namespace"].as_str().map(String::from);
        let name = object["metadata"]["name"].as_str().unwrap().to_string();
        let store_key = StoreKey::new(cluster.clone(), gvr.clone(), namespace.clone());
        let target = Target {
            cluster,
            gvr,
            kind: kind.into(),
            namespace,
            name,
        };
        let (_, cx) = cx.add_window_view(|_, cx| {
            let store = cx.new(|_| ResourceStore::from_objects(store_key, [object]));
            let mut content = DetailsContent::new(Mode::Summary, cx);
            content.set_target(Some(target), None, Some(store), cx);
            content
        });
        cx.run_until_parked();
        for title in expected {
            assert!(
                cx.debug_bounds(Box::leak(format!("section-{title}").into_boxed_str()))
                    .is_some(),
                "{kind}: no {title} section"
            );
        }
    }

    #[gpui::test]
    fn derived_values_are_rebuilt_only_when_their_stores_change(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        cx.update(|cx| {
            kubyl_core::init(cx);
            kubyl_settings::init_with_dir(cx, dir.path());
            kubyl_ui::init(cx);
            kubyl_resources::init(cx);
        });
        let key = StoreKey::new(
            ClusterId::new("c"),
            Gvr::new("resource.k8s.io", "v1", "resourceclaims"),
            None,
        );
        let claim = |name: &str, device: &str| {
            json!({"metadata": {"name": name, "namespace": "ns"},
                "status": {"allocation": {"devices": {"results": [
                    {"driver": "d", "pool": "p", "device": device}]}}}})
        };
        let (content, cx) = cx.add_window_view(|_, cx| DetailsContent::new(Mode::Summary, cx));
        let store = content.update(cx, |content, cx| {
            let store = cx.new(|_| ResourceStore::from_objects(key.clone(), [claim("a", "gpu-0")]));
            content
                .related
                .named
                .insert("claims".into(), StoreHandle::detached(store.clone()));
            store
        });
        let builds = std::rc::Rc::new(std::cell::Cell::new(0));
        let count = |content: &DetailsContent, cx: &App| {
            let builds = builds.clone();
            content.derived("test", &["claims"], cx, move |this| {
                builds.set(builds.get() + 1);
                this.named("claims", cx).len()
            })
        };
        content.update(cx, |content, cx| {
            assert_eq!(*count(content, cx), 1);
            assert_eq!(*count(content, cx), 1);
            let holders = content.holders(cx).expect("the claims loaded");
            assert_eq!(holders.holders("d", "p", "gpu-0"), ["ns/a"]);
        });
        assert_eq!(builds.get(), 1, "a second render reuses the value");
        store.update(cx, |store, cx| {
            let b = claim("b", "gpu-0");
            store.apply(
                vec![kubyl_resources::store::Change::Upsert(
                    kubyl_resources::key_of(&b),
                    Arc::new(b),
                )],
                cx,
            )
        });
        content.update(cx, |content, cx| {
            assert_eq!(*count(content, cx), 2);
            // A device two claims hold lists both.
            let holders = content.holders(cx).unwrap();
            assert_eq!(holders.holders("d", "p", "gpu-0"), ["ns/a", "ns/b"]);
        });
        assert_eq!(builds.get(), 2, "a store change rebuilds it");
    }

    #[gpui::test]
    fn resource_views_show_their_sections(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        cx.update(|cx| {
            kubyl_core::init(cx);
            kubyl_settings::init_with_dir(cx, dir.path());
            kubyl_ui::init(cx);
            kubyl_resources::init(cx);
        });
        let meta = |name: &str, ns: Option<&str>| {
            let mut m = json!({"name": name, "creationTimestamp": "2026-10-07T10:00:00Z"});
            if let Some(ns) = ns {
                m["namespace"] = json!(ns);
            }
            m
        };
        let dra = |r: &str| Gvr::new("resource.k8s.io", "v1", r);
        summary_sections(
            cx,
            dra("resourceclaims"),
            "ResourceClaim",
            json!({"metadata": meta("shared-gpu", Some("ns")),
            "spec": {"devices": {"requests": [{"name": "gpus", "exactly": {"deviceClassName": "gpu.example.com", "count": 2,
                "selectors": [{"cel": {"expression": "device.attributes['gpu.example.com'].model == 'A'"}}]}}]}},
            "status": {"allocation": {"devices": {"results": [{"request": "gpus", "driver": "gpu.example.com", "pool": "w", "device": "gpu-0"}]},
                "nodeSelector": {"nodeSelectorTerms": [{"matchFields": [{"key": "metadata.name", "operator": "In", "values": ["w"]}]}]}},
                "reservedFor": [{"resource": "pods", "name": "gpu-shared"}],
                "devices": [{"driver": "gpu.example.com", "pool": "w", "device": "gpu-0",
                    "conditions": [{"type": "Ready", "status": "True"}], "data": {"model": {"string": "A"}}}]}}),
            &["Requests", "Allocation", "Reserved for", "Device status"],
        );
        summary_sections(
            cx,
            dra("resourceclaimtemplates"),
            "ResourceClaimTemplate",
            json!({"metadata": meta("t", Some("ns")),
            "spec": {"spec": {"devices": {"requests": [{"name": "gpu", "deviceClassName": "gpu.example.com"}]}}}}),
            &["Requests"],
        );
        summary_sections(
            cx,
            dra("deviceclasses"),
            "DeviceClass",
            json!({"metadata": meta("gpu.example.com", None),
            "spec": {"selectors": [{"cel": {"expression": "device.driver == 'gpu.example.com'"}}],
                "config": [{"opaque": {"driver": "gpu.example.com", "parameters": {"a": 1}}}]}}),
            &["Device class", "Selectors", "Config"],
        );
        summary_sections(
            cx,
            dra("resourceslices"),
            "ResourceSlice",
            json!({"metadata": meta("s", None),
            "spec": {"driver": "gpu.example.com", "nodeName": "w", "pool": {"name": "w", "generation": 1, "resourceSliceCount": 1},
                "devices": [{"name": "gpu-0", "basic": {"attributes": {"index": {"int": 0}}, "capacity": {"memory": {"value": "80Gi"}}}}]}}),
            &["Slice", "Devices"],
        );
        summary_sections(
            cx,
            Gvr::new("", "v1", "pods"),
            "Pod",
            json!({"metadata": meta("gpu-shared", Some("ns")),
            "spec": {"containers": [{"name": "ctr", "resources": {"claims": [{"name": "gpus"}]}}],
                "resourceClaims": [{"name": "gpus", "resourceClaimName": "shared-gpu"}]},
            "status": {"phase": "Running"}}),
            &["Containers", "Resource claims"],
        );

        let ar = |r: &str| Gvr::new("admissionregistration.k8s.io", "v1", r);
        summary_sections(
            cx,
            ar("validatingadmissionpolicies"),
            "ValidatingAdmissionPolicy",
            json!({"metadata": meta("p", None),
            "spec": {"matchConstraints": {"resourceRules": [{"apiGroups": ["apps"], "apiVersions": ["v1"], "resources": ["deployments"], "operations": ["CREATE"]}]},
                "matchConditions": [{"name": "c", "expression": "true"}],
                "variables": [{"name": "v", "expression": "1"}],
                "validations": [{"expression": "variables.v < 2", "message": "m"}],
                "auditAnnotations": [{"key": "k", "valueExpression": "'x'"}]}}),
            &[
                "Match constraints",
                "Match conditions",
                "Variables",
                "Validations",
                "Audit annotations",
            ],
        );
        summary_sections(
            cx,
            ar("mutatingadmissionpolicies"),
            "MutatingAdmissionPolicy",
            json!({"metadata": meta("m", None),
            "spec": {"mutations": [{"patchType": "JSONPatch", "jsonPatch": {"expression": "[]"}}]}}),
            &["Mutations"],
        );
        summary_sections(
            cx,
            ar("validatingadmissionpolicybindings"),
            "ValidatingAdmissionPolicyBinding",
            json!({"metadata": meta("b", None),
            "spec": {"policyName": "p", "validationActions": ["Deny"],
                "matchResources": {"namespaceSelector": {"matchLabels": {"a": "b"}}}}}),
            &["Binding", "Matches"],
        );
        summary_sections(
            cx,
            ar("validatingwebhookconfigurations"),
            "ValidatingWebhookConfiguration",
            json!({"metadata": meta("w", None),
            "webhooks": [{"name": "w.example.com", "clientConfig": {"service": {"namespace": "ops", "name": "hook"}},
                "matchConditions": [{"name": "c", "expression": "true"}]}]}),
            &["Webhooks"],
        );

        let gw = |r: &str| Gvr::new("gateway.networking.k8s.io", "v1", r);
        summary_sections(
            cx,
            gw("gateways"),
            "Gateway",
            json!({"metadata": meta("web-gateway", Some("ns")),
            "spec": {"gatewayClassName": "c", "listeners": [{"name": "http", "protocol": "HTTP", "port": 80}]}}),
            &["Gateway", "Listeners"],
        );
        summary_sections(
            cx,
            gw("gatewayclasses"),
            "GatewayClass",
            json!({"metadata": meta("c", None),
            "spec": {"controllerName": "example.com/gw"}}),
            &["Gateway class"],
        );
        summary_sections(
            cx,
            gw("httproutes"),
            "HTTPRoute",
            json!({"kind": "HTTPRoute", "metadata": meta("shop", Some("ns")),
            "spec": {"hostnames": ["shop.example.com"], "parentRefs": [{"name": "web-gateway"}],
                "rules": [{"matches": [{"path": {"value": "/"}}], "backendRefs": [{"name": "web", "port": 80}]}]}}),
            &["Hostnames", "Parents", "Rules"],
        );
        summary_sections(
            cx,
            Gvr::new("discovery.k8s.io", "v1", "endpointslices"),
            "EndpointSlice",
            json!({
            "metadata": {"name": "web-x", "namespace": "ns", "labels": {"kubernetes.io/service-name": "web"}},
            "addressType": "IPv4", "endpoints": [{"addresses": ["10.0.0.1"], "targetRef": {"kind": "Pod", "name": "web-1"}}],
            "ports": [{"port": 80}]}),
            &["Endpoint slice", "Endpoints"],
        );
        summary_sections(
            cx,
            Gvr::new("autoscaling.k8s.io", "v1", "verticalpodautoscalers"),
            "VerticalPodAutoscaler",
            json!({
            "metadata": meta("web", Some("ns")),
            "spec": {"targetRef": {"apiVersion": "apps/v1", "kind": "Deployment", "name": "web"}},
            "status": {"recommendation": {"containerRecommendations": [{"containerName": "nginx", "target": {"cpu": "80m"}}]}}}),
            &["Target", "Recommendations"],
        );
    }

    #[test]
    fn container_states() {
        let now = jiff::Timestamp::now();
        let waiting = json!({"state": {"waiting": {"reason": "CrashLoopBackOff"}}});
        assert_eq!(
            container_state(Some(&waiting), now),
            ("CrashLoopBackOff".into(), Tone::Bad)
        );
        let done = json!({"state": {"terminated": {"reason": "Completed", "exitCode": 0}}});
        assert_eq!(container_state(Some(&done), now).1, Tone::Muted);
    }
}
