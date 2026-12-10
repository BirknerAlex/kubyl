//! What the cluster tree shows: groups (Workloads, Network…) and the kinds in them, plus the
//! custom resources found by discovery, grouped by API group.

use std::collections::BTreeMap;
use std::sync::Arc;

use gpui::{App, BorrowAppContext as _, Global, SharedString};
use kubyl_core::{ClusterId, Gvr, Tone, ViewKind};
use kubyl_kube::discovery::{ApiResourceInfo, Discovery};
use kubyl_ui::IconName;

/// A kind in the curated catalog, by group and plural resource name (the version comes from
/// discovery).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KnownKind {
    pub group: &'static str,
    pub resource: &'static str,
    pub label: &'static str,
    pub icon: IconName,
}

/// A [`KnownKind`] (for [`TreeGroup::kinds`]).
pub const fn k(
    group: &'static str,
    resource: &'static str,
    label: &'static str,
    icon: IconName,
) -> KnownKind {
    KnownKind {
        group,
        resource,
        label,
        icon,
    }
}

/// A non-resource entry (Overview, Installed Operators…), opened as a view of the cluster.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewEntry {
    pub id: &'static str,
    pub label: &'static str,
    pub icon: IconName,
    pub kind: ViewKind,
    /// Only shown when the cluster runs OLM.
    pub needs_olm: bool,
}

/// A group of the cluster tree.
#[derive(Clone, Debug)]
pub struct GroupDef {
    pub id: &'static str,
    pub label: &'static str,
    /// `None`: the group is a single top-level row (Overview, Events).
    pub collapsible: bool,
    pub kinds: &'static [KnownKind],
    pub views: fn() -> Vec<ViewEntry>,
}

fn no_views() -> Vec<ViewEntry> {
    Vec::new()
}

fn overview_views() -> Vec<ViewEntry> {
    vec![ViewEntry {
        id: "overview",
        label: "Overview",
        icon: IconName::Gauge,
        kind: ViewKind::Overview,
        needs_olm: false,
    }]
}

/// The Platform group (mockup 01): Applications (phase 25, the workloads grouped by their
/// labels) next to Flux, Argo CD and Helm, then the operators and cluster updates.
fn administration_views() -> Vec<ViewEntry> {
    vec![
        ViewEntry {
            id: "applications",
            label: "Applications",
            icon: IconName::Blocks,
            kind: ViewKind::Custom("applications".into()),
            needs_olm: false,
        },
        ViewEntry {
            id: "operators",
            label: "Installed operators",
            icon: IconName::Blocks,
            kind: ViewKind::Operators,
            needs_olm: true,
        },
        ViewEntry {
            id: "operatorhub",
            label: "OperatorHub",
            icon: IconName::Store,
            kind: ViewKind::Custom("operatorhub".into()),
            needs_olm: true,
        },
        // Helm doesn't need OLM (phase 12 shows it next to the operators).
        ViewEntry {
            id: "helm",
            label: "Helm releases",
            icon: IconName::Anchor,
            kind: ViewKind::Custom("helm_releases".into()),
            needs_olm: false,
        },
        ViewEntry {
            id: "updates",
            label: "Cluster updates",
            icon: IconName::ArrowUp,
            kind: ViewKind::Updates,
            needs_olm: false,
        },
    ]
}

const EVENTS: &[KnownKind] = &[k("", "events", "Events", IconName::Bell)];

const WORKLOADS: &[KnownKind] = &[
    k("", "pods", "Pods", IconName::Box),
    k("apps", "deployments", "Deployments", IconName::Layers),
    k("apps", "statefulsets", "StatefulSets", IconName::Database),
    k("apps", "daemonsets", "DaemonSets", IconName::Server),
    k("apps", "replicasets", "ReplicaSets", IconName::Copy),
    k("batch", "jobs", "Jobs", IconName::Play),
    k("batch", "cronjobs", "CronJobs", IconName::Clock),
    // The VPA CRD (kubernetes/autoscaler), where installed.
    k(
        "autoscaling.k8s.io",
        "verticalpodautoscalers",
        "VerticalPodAutoscalers",
        IconName::Activity,
    ),
];

const NETWORK: &[KnownKind] = &[
    k("", "services", "Services", IconName::Network),
    k("", "endpoints", "Endpoints", IconName::Link),
    k(
        "discovery.k8s.io",
        "endpointslices",
        "EndpointSlices",
        IconName::GitCommit,
    ),
    k(
        "networking.k8s.io",
        "ingresses",
        "Ingresses",
        IconName::Globe,
    ),
    // OpenShift (and clusters that install its Route API); only where it's served.
    k("route.openshift.io", "routes", "Routes", IconName::Route),
    k(
        "networking.k8s.io",
        "ingressclasses",
        "IngressClasses",
        IconName::Globe,
    ),
    k(
        "networking.k8s.io",
        "networkpolicies",
        "NetworkPolicies",
        IconName::Shield,
    ),
    k(
        "gateway.networking.k8s.io",
        "gateways",
        "Gateways",
        IconName::Globe,
    ),
    k(
        "gateway.networking.k8s.io",
        "httproutes",
        "HTTPRoutes",
        IconName::ArrowRight,
    ),
    k(
        "gateway.networking.k8s.io",
        "gatewayclasses",
        "GatewayClasses",
        IconName::Globe,
    ),
    k(
        "gateway.networking.k8s.io",
        "grpcroutes",
        "GRPCRoutes",
        IconName::ArrowRight,
    ),
    k(
        "gateway.networking.k8s.io",
        "tlsroutes",
        "TLSRoutes",
        IconName::ArrowRight,
    ),
    k(
        "gateway.networking.k8s.io",
        "tcproutes",
        "TCPRoutes",
        IconName::ArrowRight,
    ),
    k(
        "gateway.networking.k8s.io",
        "udproutes",
        "UDPRoutes",
        IconName::ArrowRight,
    ),
    k(
        "gateway.networking.k8s.io",
        "listenersets",
        "ListenerSets",
        IconName::List,
    ),
    // Gateway API before v1.5: the experimental channel's ListenerSet.
    k(
        "gateway.networking.x-k8s.io",
        "xlistenersets",
        "XListenerSets",
        IconName::List,
    ),
    k(
        "gateway.networking.k8s.io",
        "backendtlspolicies",
        "BackendTLSPolicies",
        IconName::Lock,
    ),
    k(
        "gateway.networking.k8s.io",
        "referencegrants",
        "ReferenceGrants",
        IconName::Link,
    ),
];

const CONFIG: &[KnownKind] = &[
    k("", "configmaps", "ConfigMaps", IconName::File),
    k("", "secrets", "Secrets", IconName::Key),
    k("", "resourcequotas", "ResourceQuotas", IconName::Gauge),
    k("", "limitranges", "LimitRanges", IconName::SlidersVertical),
    k(
        "autoscaling",
        "horizontalpodautoscalers",
        "HorizontalPodAutoscalers",
        IconName::Activity,
    ),
    k(
        "policy",
        "poddisruptionbudgets",
        "PodDisruptionBudgets",
        IconName::Shield,
    ),
];

const STORAGE: &[KnownKind] = &[
    k(
        "",
        "persistentvolumeclaims",
        "PersistentVolumeClaims",
        IconName::HardDrive,
    ),
    k(
        "",
        "persistentvolumes",
        "PersistentVolumes",
        IconName::HardDrive,
    ),
    k(
        "storage.k8s.io",
        "storageclasses",
        "StorageClasses",
        IconName::Database,
    ),
    k(
        "storage.k8s.io",
        "volumeattachments",
        "VolumeAttachments",
        IconName::Link,
    ),
    k("storage.k8s.io", "csidrivers", "CSIDrivers", IconName::Cpu),
];

/// Dynamic Resource Allocation (`resource.k8s.io`, Kubernetes 1.34+ as `v1`).
const DEVICES: &[KnownKind] = &[
    k(
        "resource.k8s.io",
        "resourceclaims",
        "ResourceClaims",
        IconName::Cpu,
    ),
    k(
        "resource.k8s.io",
        "resourceclaimtemplates",
        "ResourceClaimTemplates",
        IconName::FilePlus,
    ),
    k(
        "resource.k8s.io",
        "deviceclasses",
        "DeviceClasses",
        IconName::Blocks,
    ),
    k(
        "resource.k8s.io",
        "resourceslices",
        "ResourceSlices",
        IconName::Server,
    ),
    k(
        "resource.k8s.io",
        "devicetaintrules",
        "DeviceTaintRules",
        IconName::TriangleAlert,
    ),
];

const ACCESS: &[KnownKind] = &[
    k("", "serviceaccounts", "ServiceAccounts", IconName::User),
    k(
        "rbac.authorization.k8s.io",
        "roles",
        "Roles",
        IconName::Shield,
    ),
    k(
        "rbac.authorization.k8s.io",
        "rolebindings",
        "RoleBindings",
        IconName::Link,
    ),
    k(
        "rbac.authorization.k8s.io",
        "clusterroles",
        "ClusterRoles",
        IconName::Shield,
    ),
    k(
        "rbac.authorization.k8s.io",
        "clusterrolebindings",
        "ClusterRoleBindings",
        IconName::Link,
    ),
];

const CLUSTER: &[KnownKind] = &[
    k("", "nodes", "Nodes", IconName::Server),
    k("", "namespaces", "Namespaces", IconName::Folder),
    k(
        "apiextensions.k8s.io",
        "customresourcedefinitions",
        "CustomResourceDefinitions",
        IconName::Blocks,
    ),
    k(
        "apiregistration.k8s.io",
        "apiservices",
        "APIServices",
        IconName::Cloud,
    ),
    k(
        "scheduling.k8s.io",
        "priorityclasses",
        "PriorityClasses",
        IconName::ArrowUp,
    ),
    k(
        "node.k8s.io",
        "runtimeclasses",
        "RuntimeClasses",
        IconName::Cpu,
    ),
    k("coordination.k8s.io", "leases", "Leases", IconName::Lock),
    k(
        "admissionregistration.k8s.io",
        "mutatingwebhookconfigurations",
        "MutatingWebhooks",
        IconName::Zap,
    ),
    k(
        "admissionregistration.k8s.io",
        "validatingwebhookconfigurations",
        "ValidatingWebhooks",
        IconName::CircleCheck,
    ),
    k(
        "admissionregistration.k8s.io",
        "validatingadmissionpolicies",
        "ValidatingAdmissionPolicies",
        IconName::Shield,
    ),
    k(
        "admissionregistration.k8s.io",
        "validatingadmissionpolicybindings",
        "ValidatingAdmissionPolicyBindings",
        IconName::Link,
    ),
    k(
        "admissionregistration.k8s.io",
        "mutatingadmissionpolicies",
        "MutatingAdmissionPolicies",
        IconName::Shield,
    ),
    k(
        "admissionregistration.k8s.io",
        "mutatingadmissionpolicybindings",
        "MutatingAdmissionPolicyBindings",
        IconName::Link,
    ),
];

/// Default group order. Ids are what `explorer.group_order` refers to.
pub const GROUPS: &[GroupDef] = &[
    GroupDef {
        id: "overview",
        label: "Overview",
        collapsible: false,
        kinds: &[],
        views: overview_views,
    },
    GroupDef {
        id: "events",
        label: "Events",
        collapsible: false,
        kinds: EVENTS,
        views: no_views,
    },
    GroupDef {
        id: "workloads",
        label: "Workloads",
        collapsible: true,
        kinds: WORKLOADS,
        views: no_views,
    },
    GroupDef {
        id: "network",
        label: "Network",
        collapsible: true,
        kinds: NETWORK,
        views: no_views,
    },
    GroupDef {
        id: "config",
        label: "Config & secrets",
        collapsible: true,
        kinds: CONFIG,
        views: no_views,
    },
    GroupDef {
        id: "storage",
        label: "Storage",
        collapsible: true,
        kinds: STORAGE,
        views: no_views,
    },
    GroupDef {
        id: "devices",
        label: "Device resources",
        collapsible: true,
        kinds: DEVICES,
        views: no_views,
    },
    GroupDef {
        id: "access",
        label: "Access control",
        collapsible: true,
        kinds: ACCESS,
        views: no_views,
    },
    GroupDef {
        id: "cluster",
        label: "Cluster",
        collapsible: true,
        kinds: CLUSTER,
        views: no_views,
    },
    GroupDef {
        id: "administration",
        label: "Platform",
        collapsible: true,
        kinds: &[],
        views: administration_views,
    },
];

/// Id of the Custom Resources group.
pub const CUSTOM: &str = "custom";

/// Groups served by Kubernetes itself; everything else is a custom resource.
const BUILT_IN_GROUPS: &[&str] = &[
    "",
    "admissionregistration.k8s.io",
    "apiextensions.k8s.io",
    "apiregistration.k8s.io",
    "apps",
    "authentication.k8s.io",
    "authorization.k8s.io",
    "autoscaling",
    "batch",
    "certificates.k8s.io",
    "coordination.k8s.io",
    "discovery.k8s.io",
    "events.k8s.io",
    "flowcontrol.apiserver.k8s.io",
    "internal.apiserver.k8s.io",
    "metrics.k8s.io",
    "networking.k8s.io",
    "node.k8s.io",
    "policy",
    "rbac.authorization.k8s.io",
    "resource.k8s.io",
    "scheduling.k8s.io",
    "storage.k8s.io",
    "storagemigration.k8s.io",
];

/// Groups in the user's order, without hidden ones. `custom` is included (last by default).
pub fn ordered_groups(order: &[String], hidden: &[String]) -> Vec<&'static str> {
    ordered_groups_with(order, hidden, &[])
}

/// [`ordered_groups`] with rows other crates add (`(id, after)`: a row follows the group
/// `after` in the default order). Row ids work in `explorer.group_order` and `hidden_groups`.
pub fn ordered_groups_with(
    order: &[String],
    hidden: &[String],
    rows: &[(&'static str, &'static str)],
) -> Vec<&'static str> {
    let mut defaults: Vec<&'static str> = GROUPS.iter().map(|g| g.id).chain([CUSTOM]).collect();
    for (id, after) in rows {
        let at = defaults
            .iter()
            .position(|g| g == after)
            .map_or(defaults.len(), |ix| ix + 1);
        defaults.insert(at, id);
    }
    let mut ids = defaults.clone();
    ids.sort_by_key(|id| {
        order
            .iter()
            .position(|o| o == id)
            .unwrap_or(order.len() + defaults.iter().position(|g| g == id).unwrap_or(99))
    });
    ids.retain(|id| !hidden.iter().any(|h| h == id));
    ids
}

pub fn group(id: &str) -> Option<&'static GroupDef> {
    GROUPS.iter().find(|g| g.id == id)
}

/// A kind the tree shows: resolved against discovery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeKind {
    pub gvr: Gvr,
    pub kind: String,
    pub label: String,
    pub icon: IconName,
    pub namespaced: bool,
    /// The contributed group ([`TreeGroup::id`]) the row belongs to. Its rows open the kind's
    /// own list view ([`kubyl_core::ViewRegistry::list_view`]) instead of the generic table.
    pub via: Option<&'static str>,
}

fn tree_kind(info: &ApiResourceInfo, label: &str, icon: IconName) -> TreeKind {
    TreeKind {
        gvr: info.gvr.clone(),
        kind: info.gvk.kind.clone(),
        label: label.to_string(),
        icon,
        namespaced: info.namespaced,
        via: None,
    }
}

/// Shows extra text on a contributed group's row for a cluster (a version, a state).
pub type GroupBadge = Arc<dyn Fn(&ClusterId, &App) -> Option<SharedString>>;

/// A group another crate adds below a curated group of the cluster tree, e.g. "Argo CD" under
/// Administration. Its kinds are shown when the cluster serves them (the group disappears with
/// its CRDs) and open their registered list view. They stay under Custom Resources too.
#[derive(Clone)]
pub struct TreeGroup {
    /// Unique id, e.g. `argocd`.
    pub id: &'static str,
    /// The curated group it sits in, e.g. `administration`.
    pub parent: &'static str,
    pub label: &'static str,
    pub kinds: Vec<KnownKind>,
    pub badge: Option<GroupBadge>,
}

/// Groups contributed with [`register_tree_group`].
#[derive(Default)]
pub struct TreeGroups(pub Vec<TreeGroup>);

impl Global for TreeGroups {}

/// Adds a group to the cluster tree (from a feature crate's `init`).
pub fn register_tree_group(cx: &mut App, group: TreeGroup) {
    cx.default_global::<TreeGroups>().0.push(group);
}

/// A view row inside a contributed group, e.g. Flux's "Overview" and "Sources" (views over
/// several kinds). It opens `entry.kind` for the cluster like the curated groups' view rows
/// (`ResourceRef::list(cluster, Gvr::new("", "", ""), namespace)`) and shows while `visible`
/// says so (e.g. while the cluster serves one of its kinds).
#[derive(Clone)]
pub struct GroupView {
    /// The [`TreeGroup::id`] it belongs to.
    pub group: &'static str,
    /// Its id must be unique in the tree (`flux-overview`).
    pub entry: ViewEntry,
    /// Shown above the group's kinds (else below them).
    pub before_kinds: bool,
    pub visible: RowVisible,
}

/// Views of contributed groups, from [`register_group_view`].
#[derive(Default)]
pub struct GroupViews(pub Vec<GroupView>);

impl Global for GroupViews {}

/// Adds a view row to a contributed group (from a feature crate's `init`).
pub fn register_group_view(cx: &mut App, view: GroupView) {
    cx.default_global::<GroupViews>().0.push(view);
}

/// The view rows of a contributed group that show for `cluster`, split into those above and
/// below its kinds.
pub fn group_views(group: &str, cluster: &ClusterId, cx: &App) -> (Vec<ViewEntry>, Vec<ViewEntry>) {
    let mut before = Vec::new();
    let mut after = Vec::new();
    for view in cx.try_global::<GroupViews>().into_iter().flat_map(|v| &v.0) {
        if view.group != group || !(view.visible)(cluster, cx) {
            continue;
        }
        if view.before_kinds {
            before.push(view.entry.clone());
        } else {
            after.push(view.entry.clone());
        }
    }
    (before, after)
}

/// Re-renders the tree, e.g. after a group's badge changed.
pub fn tree_groups_changed(cx: &mut App) {
    if cx.has_global::<TreeGroups>() {
        cx.update_global::<TreeGroups, _>(|_, _| {});
    }
}

/// What a view row shows at its end: a count in a tone's color, or a check (all clear).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowBadge {
    Count { text: SharedString, tone: Tone },
    Check,
}

/// Whether a view row shows for a cluster.
pub type RowVisible = Arc<dyn Fn(&ClusterId, &App) -> bool>;
/// A view row's badge for a cluster.
pub type RowBadgeFn = Arc<dyn Fn(&ClusterId, &App) -> Option<RowBadge>>;

/// A top-level row another crate adds under each cluster, e.g. "Alerts" after Overview. It
/// opens `kind` for the cluster (`ResourceRef::list(cluster, Gvr::new("", "", ""), None)`),
/// follows `explorer.group_order` and `hidden_groups` under its `id`, and shows while
/// `visible` says so.
#[derive(Clone)]
pub struct ViewRow {
    pub id: &'static str,
    /// The group it follows in the default order (`overview`).
    pub after: &'static str,
    pub label: &'static str,
    pub icon: IconName,
    pub kind: ViewKind,
    pub visible: Option<RowVisible>,
    pub badge: Option<RowBadgeFn>,
}

impl std::fmt::Debug for ViewRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ViewRow")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl PartialEq for ViewRow {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

/// A marker at the end of a cluster's root row, before its connection status (e.g. a red
/// siren while a critical alert fires). Visible while the cluster is collapsed.
#[derive(Clone, Debug, PartialEq)]
pub struct RootMarker {
    pub icon: IconName,
    pub tone: Tone,
    pub tooltip: SharedString,
}

/// A crate's root markers for a cluster.
pub type RootMarkerFn = Arc<dyn Fn(&ClusterId, &App) -> Option<RootMarker>>;

/// A namespace-scoped entry another crate adds to the menu of favorite namespaces, next to
/// "Open Namespace Overview": opens `kind` for the favorite's cluster with its namespace as the
/// request's namespace (phase 16: "Open Namespace Network Flows").
#[derive(Clone, Debug, PartialEq)]
pub struct NamespaceView {
    pub label: &'static str,
    pub kind: ViewKind,
}

/// How many things a view has (a count at the end of its row, like the kinds'), for a cluster.
pub type ViewCountFn = Arc<dyn Fn(&ClusterId, &App) -> Option<usize>>;

/// View rows and root markers other crates added.
#[derive(Default)]
pub struct ViewRows {
    /// Counts of view entries inside groups (`ViewEntry::id`), e.g. Platform's Applications.
    pub counts: Vec<(&'static str, ViewCountFn)>,
    pub rows: Vec<ViewRow>,
    pub markers: Vec<RootMarkerFn>,
    pub namespace_views: Vec<NamespaceView>,
}

impl Global for ViewRows {}

/// Adds a top-level row under every cluster (from a feature crate's `init`).
pub fn register_view_row(cx: &mut App, row: ViewRow) {
    cx.default_global::<ViewRows>().rows.push(row);
}

/// Adds a count to the row of a view entry of a group (`ViewEntry::id`).
pub fn register_view_count(cx: &mut App, id: &'static str, count: ViewCountFn) {
    cx.default_global::<ViewRows>().counts.push((id, count));
}

/// The count of a view entry's row for `cluster`, if one was registered and has a value.
pub fn view_count(id: &str, cluster: &ClusterId, cx: &App) -> Option<usize> {
    cx.try_global::<ViewRows>()?
        .counts
        .iter()
        .find(|(entry, _)| *entry == id)
        .and_then(|(_, count)| count(cluster, cx))
}

/// Adds a marker to the cluster root rows.
pub fn register_root_marker(
    cx: &mut App,
    marker: impl Fn(&ClusterId, &App) -> Option<RootMarker> + 'static,
) {
    cx.default_global::<ViewRows>()
        .markers
        .push(Arc::new(marker));
}

/// Adds an entry to the menu of favorite namespaces (from a feature crate's `init`).
pub fn register_namespace_view(cx: &mut App, view: NamespaceView) {
    cx.default_global::<ViewRows>().namespace_views.push(view);
}

/// The namespace entries other crates added.
pub fn namespace_views(cx: &App) -> Vec<NamespaceView> {
    cx.try_global::<ViewRows>()
        .map(|r| r.namespace_views.clone())
        .unwrap_or_default()
}

/// Re-renders the tree after badges, visibility or markers changed.
pub fn view_rows_changed(cx: &mut App) {
    if cx.has_global::<ViewRows>() {
        cx.update_global::<ViewRows, _>(|_, _| {});
    }
}

/// The rows other crates added.
pub fn view_rows(cx: &App) -> Vec<ViewRow> {
    cx.try_global::<ViewRows>()
        .map(|r| r.rows.clone())
        .unwrap_or_default()
}

/// The markers of a cluster's root row.
pub fn root_markers(cluster: &ClusterId, cx: &App) -> Vec<RootMarker> {
    let Some(rows) = cx.try_global::<ViewRows>() else {
        return Vec::new();
    };
    rows.markers.iter().filter_map(|m| m(cluster, cx)).collect()
}

/// The contributed groups below `parent`.
pub fn contributed_groups(parent: &str, cx: &App) -> Vec<TreeGroup> {
    cx.try_global::<TreeGroups>()
        .map(|g| g.0.iter().filter(|g| g.parent == parent).cloned().collect())
        .unwrap_or_default()
}

/// The kinds of a contributed group that the cluster serves.
pub fn contributed_kinds(group: &TreeGroup, discovery: &Discovery) -> Vec<TreeKind> {
    group
        .kinds
        .iter()
        .filter_map(|known| {
            find(discovery, known.group, known.resource).map(|info| TreeKind {
                via: Some(group.id),
                ..tree_kind(info, known.label, known.icon)
            })
        })
        .collect()
}

/// The preferred, listable resource for a group and plural name.
pub fn find<'a>(
    discovery: &'a Discovery,
    group: &str,
    resource: &str,
) -> Option<&'a ApiResourceInfo> {
    discovery
        .preferred()
        .find(|r| r.gvr.group == group && r.gvr.resource == resource && r.is_listable())
}

/// The kinds of a curated group that the cluster serves.
pub fn group_kinds(def: &GroupDef, discovery: &Discovery) -> Vec<TreeKind> {
    def.kinds
        .iter()
        .filter_map(|known| {
            find(discovery, known.group, known.resource)
                .map(|info| tree_kind(info, known.label, known.icon))
        })
        .collect()
}

/// A label for a discovered kind: `CertificateRequests` from kind `CertificateRequest` and
/// plural `certificaterequests`.
pub fn plural_label(kind: &str, plural: &str) -> String {
    // Keep the kind's capitalization for the part it shares with the plural
    // (`NetworkPolic` + `ies`).
    let common = kind
        .bytes()
        .zip(plural.bytes())
        .take_while(|(a, b)| a.is_ascii() && a.to_ascii_lowercase() == *b)
        .count();
    if common > 0 && kind.is_char_boundary(common) && plural.is_char_boundary(common) {
        format!("{}{}", &kind[..common], &plural[common..])
    } else {
        let mut chars = plural.chars();
        chars
            .next()
            .map(|c| c.to_uppercase().chain(chars).collect())
            .unwrap_or_default()
    }
}

/// Custom resources by API group (sorted), excluding kinds the curated groups already show.
pub fn custom_groups(discovery: &Discovery) -> BTreeMap<String, Vec<TreeKind>> {
    let curated: Vec<(&str, &str)> = GROUPS
        .iter()
        .flat_map(|g| g.kinds.iter().map(|k| (k.group, k.resource)))
        .collect();
    let mut groups: BTreeMap<String, Vec<TreeKind>> = BTreeMap::new();
    for info in discovery.preferred().filter(|r| r.is_listable()) {
        let group = info.gvr.group.as_str();
        if BUILT_IN_GROUPS.contains(&group)
            || curated.contains(&(group, info.gvr.resource.as_str()))
            || info.gvr.resource.contains('/')
        {
            continue;
        }
        let label = plural_label(&info.gvk.kind, &info.gvr.resource);
        groups
            .entry(group.to_string())
            .or_default()
            .push(tree_kind(info, &label, IconName::File));
    }
    for kinds in groups.values_mut() {
        kinds.sort_by(|a, b| a.label.cmp(&b.label));
    }
    groups
}

/// Icon for a kind anywhere in the UI (tabs, details, favorites).
pub fn icon_for(group: &str, resource: &str) -> IconName {
    GROUPS
        .iter()
        .flat_map(|g| g.kinds.iter())
        .find(|k| k.group == group && k.resource == resource)
        .map(|k| k.icon)
        .unwrap_or(IconName::File)
}

/// Short names Kubyl adds to discovery's for the palette (`:claims`, `:vap`…). `:rc` stays
/// ReplicationController's.
const EXTRA_SHORT_NAMES: &[(&str, &str, &[&str])] = &[
    ("resource.k8s.io", "resourceclaims", &["claims", "claim"]),
    (
        "resource.k8s.io",
        "resourceclaimtemplates",
        &["claimtemplates"],
    ),
    ("resource.k8s.io", "deviceclasses", &["deviceclass"]),
    ("resource.k8s.io", "resourceslices", &["slices", "slice"]),
    (
        "admissionregistration.k8s.io",
        "validatingadmissionpolicies",
        &["vap"],
    ),
    (
        "admissionregistration.k8s.io",
        "validatingadmissionpolicybindings",
        &["vapb"],
    ),
    (
        "admissionregistration.k8s.io",
        "mutatingadmissionpolicies",
        &["map"],
    ),
    (
        "admissionregistration.k8s.io",
        "mutatingadmissionpolicybindings",
        &["mapb"],
    ),
    ("discovery.k8s.io", "endpointslices", &["eps"]),
    ("autoscaling.k8s.io", "verticalpodautoscalers", &["vpa"]),
];

/// Discovery's short names of a kind plus the ones Kubyl adds.
pub fn short_names(group: &str, resource: &str, served: &[String]) -> Vec<String> {
    let mut names = served.to_vec();
    let extra = EXTRA_SHORT_NAMES
        .iter()
        .filter(|(g, r, _)| *g == group && *r == resource)
        .flat_map(|(_, _, names)| names.iter());
    for name in extra {
        if !names.iter().any(|n| n == name) {
            names.push(name.to_string());
        }
    }
    names
}

/// Display label for a kind (`Pods`, `Certificates`).
pub fn label_for(group: &str, resource: &str, kind: Option<&str>) -> String {
    GROUPS
        .iter()
        .flat_map(|g| g.kinds.iter())
        .find(|k| k.group == group && k.resource == resource)
        .map(|k| k.label.to_string())
        .unwrap_or_else(|| match kind {
            Some(kind) => plural_label(kind, resource),
            None => plural_label("", resource),
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use kubyl_core::Gvk;

    fn resource(group: &str, kind: &str, plural: &str) -> ApiResourceInfo {
        ApiResourceInfo {
            gvk: Gvk::new(group, "v1", kind),
            gvr: Gvr::new(group, "v1", plural),
            singular: kind.to_lowercase(),
            namespaced: true,
            verbs: vec!["list".into(), "watch".into()],
            short_names: vec![],
            categories: vec![],
            subresources: vec![],
            preferred: true,
        }
    }

    #[test]
    fn view_rows_follow_their_group_and_the_configured_order() {
        let rows = [("alerts", "overview")];
        let ids = ordered_groups_with(&[], &[], &rows);
        assert_eq!(&ids[..3], ["overview", "alerts", "events"]);
        let ids = ordered_groups_with(&["alerts".into()], &[], &rows);
        assert_eq!(ids[0], "alerts");
        let ids = ordered_groups_with(&[], &["alerts".into()], &rows);
        assert!(!ids.contains(&"alerts"));
        assert_eq!(ordered_groups(&[], &[]).len(), GROUPS.len() + 1);
    }

    #[test]
    fn groups_follow_the_configured_order() {
        let ids = ordered_groups(&["custom".into(), "workloads".into()], &["storage".into()]);
        assert_eq!(&ids[..3], ["custom", "workloads", "overview"]);
        assert!(!ids.contains(&"storage"));
        assert_eq!(ids.len(), GROUPS.len());
    }

    #[test]
    fn custom_resources_are_grouped_by_api_group() {
        let discovery = Discovery {
            groups: vec![],
            resources: vec![
                resource("", "Pod", "pods"),
                resource("cert-manager.io", "Certificate", "certificates"),
                resource(
                    "cert-manager.io",
                    "CertificateRequest",
                    "certificaterequests",
                ),
                resource("cert-manager.io", "Issuer", "issuers"),
                resource("gateway.networking.k8s.io", "Gateway", "gateways"),
                resource("gateway.networking.k8s.io", "GRPCRoute", "grpcroutes"),
            ],
            aggregated: true,
        };
        let groups = custom_groups(&discovery);
        let labels: Vec<_> = groups["cert-manager.io"]
            .iter()
            .map(|k| k.label.as_str())
            .collect();
        assert_eq!(labels, ["CertificateRequests", "Certificates", "Issuers"]);
        // The Gateway API is curated under Network: no longer a custom resource.
        assert!(!groups.contains_key("gateway.networking.k8s.io"));
        assert!(!groups.contains_key(""));
        let workloads = group_kinds(group("workloads").unwrap(), &discovery);
        assert_eq!(workloads.len(), 1);
        assert_eq!(workloads[0].label, "Pods");
    }

    #[test]
    fn routes_show_under_network_only_where_served() {
        let network = group("network").unwrap();
        let labels = |discovery: &Discovery| -> Vec<String> {
            group_kinds(network, discovery)
                .into_iter()
                .map(|k| k.label)
                .collect()
        };
        let mut discovery = Discovery {
            groups: vec![],
            resources: vec![
                resource("", "Service", "services"),
                resource("networking.k8s.io", "Ingress", "ingresses"),
                resource("networking.k8s.io", "IngressClass", "ingressclasses"),
            ],
            aggregated: true,
        };
        assert_eq!(
            labels(&discovery),
            ["Services", "Ingresses", "IngressClasses"]
        );

        // OpenShift: right after Ingresses, and no longer a custom resource.
        discovery
            .resources
            .push(resource("route.openshift.io", "Route", "routes"));
        discovery
            .resources
            .push(resource("route.openshift.io", "Route", "routes/status"));
        assert_eq!(
            labels(&discovery),
            ["Services", "Ingresses", "Routes", "IngressClasses"]
        );
        let routes = group_kinds(network, &discovery)
            .into_iter()
            .find(|k| k.label == "Routes")
            .unwrap();
        assert_eq!(routes.kind, "Route");
        assert_eq!(routes.icon, IconName::Route);
        assert!(!custom_groups(&discovery).contains_key("route.openshift.io"));
        assert_eq!(icon_for("route.openshift.io", "routes"), IconName::Route);
        assert_eq!(label_for("route.openshift.io", "routes", None), "Routes");
    }

    #[test]
    fn phase_24_kinds_show_where_they_belong_only_where_served() {
        let labels = |id: &str, discovery: &Discovery| -> Vec<String> {
            group_kinds(group(id).unwrap(), discovery)
                .into_iter()
                .map(|k| k.label)
                .collect()
        };
        let mut discovery = Discovery {
            groups: vec![],
            resources: vec![
                resource("", "Pod", "pods"),
                resource("", "Service", "services"),
                resource(
                    "admissionregistration.k8s.io",
                    "ValidatingWebhookConfiguration",
                    "validatingwebhookconfigurations",
                ),
            ],
            aggregated: true,
        };
        // Nothing served: no Device Resources group, nothing added elsewhere.
        assert!(labels("devices", &discovery).is_empty());
        assert_eq!(labels("workloads", &discovery), ["Pods"]);
        assert_eq!(labels("cluster", &discovery), ["ValidatingWebhooks"]);

        discovery.resources.extend([
            resource("resource.k8s.io", "ResourceClaim", "resourceclaims"),
            resource("resource.k8s.io", "DeviceClass", "deviceclasses"),
            resource("resource.k8s.io", "ResourceSlice", "resourceslices"),
            resource(
                "resource.k8s.io",
                "ResourceClaimTemplate",
                "resourceclaimtemplates",
            ),
            resource(
                "admissionregistration.k8s.io",
                "ValidatingAdmissionPolicy",
                "validatingadmissionpolicies",
            ),
            resource(
                "admissionregistration.k8s.io",
                "ValidatingAdmissionPolicyBinding",
                "validatingadmissionpolicybindings",
            ),
            resource("discovery.k8s.io", "EndpointSlice", "endpointslices"),
            resource(
                "autoscaling.k8s.io",
                "VerticalPodAutoscaler",
                "verticalpodautoscalers",
            ),
            resource(
                "autoscaling.k8s.io",
                "VerticalPodAutoscalerCheckpoint",
                "verticalpodautoscalercheckpoints",
            ),
            resource("gateway.networking.k8s.io", "Gateway", "gateways"),
            resource("gateway.networking.k8s.io", "TLSRoute", "tlsroutes"),
            resource(
                "gateway.networking.x-k8s.io",
                "XListenerSet",
                "xlistenersets",
            ),
            resource(
                "gateway.networking.x-k8s.io",
                "XBackendTrafficPolicy",
                "xbackendtrafficpolicies",
            ),
        ]);
        assert_eq!(
            labels("devices", &discovery),
            [
                "ResourceClaims",
                "ResourceClaimTemplates",
                "DeviceClasses",
                "ResourceSlices"
            ]
        );
        assert_eq!(
            labels("workloads", &discovery),
            ["Pods", "VerticalPodAutoscalers"]
        );
        assert_eq!(
            labels("network", &discovery),
            [
                "Services",
                "EndpointSlices",
                "Gateways",
                "TLSRoutes",
                "XListenerSets"
            ]
        );
        assert_eq!(
            labels("cluster", &discovery),
            [
                "ValidatingWebhooks",
                "ValidatingAdmissionPolicies",
                "ValidatingAdmissionPolicyBindings"
            ]
        );
        let custom = custom_groups(&discovery);
        // VPA checkpoints and the other experimental kinds stay custom resources.
        let names = |group: &str| -> Vec<String> {
            custom[group].iter().map(|k| k.label.clone()).collect()
        };
        assert_eq!(
            names("autoscaling.k8s.io"),
            ["VerticalPodAutoscalerCheckpoints"]
        );
        assert_eq!(
            names("gateway.networking.x-k8s.io"),
            ["XBackendTrafficPolicies"]
        );
        assert!(!custom.contains_key("resource.k8s.io"));
        assert_eq!(icon_for("resource.k8s.io", "resourceclaims"), IconName::Cpu);
        assert_eq!(
            label_for(
                "admissionregistration.k8s.io",
                "mutatingadmissionpolicies",
                None
            ),
            "MutatingAdmissionPolicies"
        );
        // The group sits after Storage by default.
        let ids = ordered_groups(&[], &[]);
        let storage = ids.iter().position(|id| *id == "storage").unwrap();
        assert_eq!(ids[storage + 1], "devices");
    }

    #[test]
    fn short_names_add_to_discovery() {
        assert_eq!(
            short_names("resource.k8s.io", "resourceclaims", &[]),
            ["claims", "claim"]
        );
        assert_eq!(
            short_names(
                "autoscaling.k8s.io",
                "verticalpodautoscalers",
                &["vpa".into()]
            ),
            ["vpa"]
        );
        assert_eq!(
            short_names("", "replicationcontrollers", &["rc".into()]),
            ["rc"]
        );
        // No kind of phase 24 takes `rc`.
        assert!(
            EXTRA_SHORT_NAMES
                .iter()
                .all(|(_, _, names)| !names.contains(&"rc"))
        );
    }

    #[test]
    fn contributed_groups_show_served_kinds_only() {
        let group = TreeGroup {
            id: "argocd",
            parent: "administration",
            label: "Argo CD",
            kinds: vec![
                k(
                    "argoproj.io",
                    "applications",
                    "Applications",
                    IconName::Layers,
                ),
                k("argoproj.io", "appprojects", "Projects", IconName::Folder),
            ],
            badge: None,
        };
        let mut discovery = Discovery {
            groups: vec![],
            resources: vec![resource("argoproj.io", "Application", "applications")],
            aggregated: true,
        };
        let kinds = contributed_kinds(&group, &discovery);
        assert_eq!(kinds.len(), 1);
        assert_eq!(kinds[0].label, "Applications");
        assert_eq!(kinds[0].via, Some("argocd"));
        // Still a custom resource.
        assert!(custom_groups(&discovery).contains_key("argoproj.io"));
        discovery.resources.clear();
        assert!(contributed_kinds(&group, &discovery).is_empty());
    }

    #[test]
    fn labels() {
        assert_eq!(
            plural_label("NetworkPolicy", "networkpolicies"),
            "NetworkPolicies"
        );
        assert_eq!(plural_label("Endpoints", "endpoints"), "Endpoints");
        assert_eq!(label_for("", "pods", None), "Pods");
        assert_eq!(label_for("x.io", "widgets", Some("Widget")), "Widgets");
    }

    #[gpui::test]
    fn namespace_views_are_listed_in_registration_order(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            assert!(namespace_views(cx).is_empty());
            register_namespace_view(
                cx,
                NamespaceView {
                    label: "Open Namespace Network Flows",
                    kind: ViewKind::Custom("network_flows".into()),
                },
            );
            register_namespace_view(
                cx,
                NamespaceView {
                    label: "Open Namespace Alerts",
                    kind: ViewKind::Custom("alerts".into()),
                },
            );
            let labels: Vec<&str> = namespace_views(cx).iter().map(|v| v.label).collect();
            assert_eq!(
                labels,
                ["Open Namespace Network Flows", "Open Namespace Alerts"]
            );
        });
    }
}
