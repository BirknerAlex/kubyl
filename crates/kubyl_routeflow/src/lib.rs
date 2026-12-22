//! Route flow (phase 29): the graph from a client through Ingress and Gateway API routes,
//! Services and workloads down to the Pods, with the certificates that terminate TLS and, when
//! the controller exports them, traffic numbers.
//!
//! The graph is built from the explorer's cached objects (Secrets by metadata only; a TLS
//! Secret's public `tls.crt` is read once and only derived fields are kept); the logic is in
//! `kubyl_routeflow_core`. This crate is the tab, the sidebar row and the actions.

pub mod view;

use std::sync::Arc;

use gpui::{App, AppContext as _, actions};
use kubyl_core::actions::OpenView;
use kubyl_core::{
    ActionRegistry, ActionSpec, ClusterId, Gvr, ResourceRef, ViewKind, ViewRegistry, ViewRequest,
};
use kubyl_explorer::catalog::{self, ViewRow};
use kubyl_resources::ResourceSelection;
use kubyl_routeflow_core::settings::RouteflowSettings;
use kubyl_routeflow_core::{Start, api_resource, kind_of_resource};
use kubyl_ui::IconName;

pub use kubyl_routeflow_core as core;

actions!(
    routeflow,
    [
        /// Opens the route flow of the selected Ingress, Gateway, route, Service or workload.
        OpenRouteflow,
        /// Opens the route flow of the whole cluster.
        OpenClusterRouteflow,
    ]
);

/// The view id of the tab.
pub const VIEW_KIND: &str = "routeflow";

/// Registers settings, the view, the actions and the sidebar row.
///
/// Must run after `kubyl_kube::init` and `kubyl_explorer::init`.
pub fn init(cx: &mut App) {
    kubyl_settings::Settings::register::<RouteflowSettings>(cx);
    view::init(cx);
    ViewRegistry::register_single_instance(cx, ViewKind::Custom(VIEW_KIND.into()));
    ViewRegistry::register(
        cx,
        ViewKind::Custom(VIEW_KIND.into()),
        |request, window, cx| {
            let target = request.target.clone()?;
            let mut start = start_of(&target);
            // The sidebar row opens the cluster; the tab follows the namespace picked in the
            // sidebar (it can show every namespace from there).
            // (only the namespace of that cluster: the one of another cluster isn't wanted here)
            let active = kubyl_core::ActiveContext::global(cx);
            if start == Start::Namespace(None)
                && target.gvr.resource.is_empty()
                && active
                    .cluster
                    .as_ref()
                    .is_some_and(|c| c.id == target.cluster)
                && let Some(ns) = active.namespace.as_ref()
            {
                start = Start::Namespace(Some(ns.to_string()));
            }
            let cluster = target.cluster;
            Some(Box::new(cx.new(|cx| {
                view::RouteflowView::new(cluster, start, window, cx)
            })))
        },
    );
    catalog::register_view_row(
        cx,
        ViewRow {
            id: "routeflow",
            after: "network_flows",
            label: "Route flow",
            icon: IconName::Route,
            kind: ViewKind::Custom(VIEW_KIND.into()),
            visible: Some(Arc::new(|_: &ClusterId, cx: &App| {
                !cx.has_global::<kubyl_settings::Settings>()
                    || kubyl_settings::Settings::get::<RouteflowSettings>(cx).sidebar
            })),
            badge: None,
        },
    );
    init_actions(cx);
}

/// The marker resource of a request that wants every namespace, as opposed to the sidebar row's
/// (empty) one, which follows the picked namespace.
const ALL_NAMESPACES: &str = "*";

/// What the tab starts from: the named object, else the namespace (or the cluster).
pub fn start_of(target: &ResourceRef) -> Start {
    match (
        &target.name,
        kind_of_resource(&target.gvr.group, &target.gvr.resource),
    ) {
        (Some(name), Some(kind)) => Start::Object {
            kind: kind.to_string(),
            namespace: target.namespace.clone(),
            name: name.clone(),
        },
        _ => Start::Namespace(target.namespace.clone()),
    }
}

/// The request that opens `start` in `cluster`.
pub fn target_of(cluster: &ClusterId, start: &Start) -> ResourceRef {
    match start {
        Start::Object {
            kind,
            namespace,
            name,
        } => {
            let (group, resource) =
                api_resource(kind).unwrap_or(("networking.k8s.io", "ingresses"));
            ResourceRef::object(
                cluster.clone(),
                Gvr::new(group, "", resource),
                namespace.clone(),
                name.clone(),
            )
        }
        // The shape of the sidebar row's request, so the open tab is found again.
        // The sidebar row asks for the cluster with no resource at all and follows the
        // namespace picked there; a tab that was cluster-wide on purpose says so with `*`, so a
        // restored one keeps every namespace.
        Start::Namespace(Some(namespace)) => ResourceRef::list(
            cluster.clone(),
            Gvr::new("", "", ""),
            Some(namespace.clone()),
        ),
        Start::Namespace(None) => {
            ResourceRef::list(cluster.clone(), Gvr::new("", "", ALL_NAMESPACES), None)
        }
    }
}

fn open(request: ViewRequest, cx: &mut App) {
    // Deferred: the action runs while the dispatching window is being updated.
    cx.defer(move |cx| {
        if let Some(window) = cx.active_window().or_else(|| cx.windows().first().copied()) {
            window
                .update(cx, |_, window, cx| {
                    window.dispatch_action(Box::new(OpenView(request)), cx)
                })
                .ok();
        }
    });
}

fn init_actions(cx: &mut App) {
    ActionRegistry::register(
        cx,
        ActionSpec::new("Resource: Route flow", OpenRouteflow)
            .hint("Route flow")
            .in_context("ResourceList")
            .available_when(|target, _| {
                kind_of_resource(&target.gvr.group, &target.gvr.resource).is_some()
            }),
    );
    cx.on_action(|_: &OpenRouteflow, cx| {
        let Some(primary) = ResourceSelection::global(cx).primary().cloned() else {
            return;
        };
        let target = primary.target;
        if kind_of_resource(&target.gvr.group, &target.gvr.resource).is_none() {
            return;
        }
        open(
            ViewRequest::for_resource(ViewKind::Custom(VIEW_KIND.into()), target),
            cx,
        );
    });
    ActionRegistry::register(
        cx,
        ActionSpec::new("Route flow: Open", OpenClusterRouteflow).hint("Route flow"),
    );
    cx.on_action(|_: &OpenClusterRouteflow, cx| {
        let Some(cluster) = kubyl_core::ActiveContext::global(cx)
            .cluster
            .as_ref()
            .map(|c| c.id.clone())
        else {
            return;
        };
        let namespace = kubyl_core::ActiveContext::global(cx)
            .namespace
            .as_ref()
            .map(|n| n.to_string());
        let target = target_of(&cluster, &Start::Namespace(namespace));
        open(
            ViewRequest::for_resource(ViewKind::Custom(VIEW_KIND.into()), target),
            cx,
        );
    });
}
