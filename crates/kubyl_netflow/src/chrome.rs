//! Network flows across Kubyl: the sidebar row under every cluster, the namespace entry of
//! favorites, and the "Network flows" details section of pods, workloads, Services and
//! namespaces (it reads the streams an open view runs; it never starts one).

use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AnyView, App, AppContext as _, Context, IntoElement, Render, Task, Window, div, prelude::*,
};
use kubyl_core::{ChromeRegistry, ClusterId, DetailsSection, ResourceRef, ViewKind};
use kubyl_explorer::catalog::{self, NamespaceView, ViewRow};
use kubyl_ui::{ActiveColors, Button, IconName, Section, card, h_flex, u};

use crate::filter::FlowFilter;
use crate::service::FlowService;
use crate::settings::NetflowSettings;
use crate::view::{self, Pending, Tab, widgets};

pub(crate) fn init(cx: &mut App) {
    catalog::register_view_row(
        cx,
        ViewRow {
            id: "network_flows",
            after: "events",
            label: "Network flows",
            icon: IconName::Waypoints,
            kind: ViewKind::Custom(view::VIEW_KIND.into()),
            visible: Some(Arc::new(|_: &ClusterId, cx: &App| {
                !cx.has_global::<kubyl_settings::Settings>()
                    || kubyl_settings::Settings::get::<NetflowSettings>(cx).sidebar
            })),
            badge: None,
        },
    );
    catalog::register_namespace_view(
        cx,
        NamespaceView {
            label: "Open Namespace Network Flows",
            kind: ViewKind::Custom(view::VIEW_KIND.into()),
        },
    );
    ChromeRegistry::add_details_section(cx, FlowsDetails);
}

const DETAIL_KINDS: &[&str] = &[
    "Pod",
    "Deployment",
    "StatefulSet",
    "DaemonSet",
    "ReplicaSet",
    "Job",
    "Service",
    "Namespace",
];

struct FlowsDetails;

impl DetailsSection for FlowsDetails {
    fn id(&self) -> &'static str {
        "network_flows"
    }

    fn order(&self) -> i32 {
        // After alerts, before the charts.
        60
    }

    fn build(&self, target: &ResourceRef, kind: &str, cx: &mut App) -> Option<AnyView> {
        if !DETAIL_KINDS.contains(&kind) {
            return None;
        }
        FlowService::global(cx)?;
        let query = crate::actions::query_for(target)?;
        let filter = FlowFilter::parse(&query).ok()?;
        let cluster = target.cluster.clone();
        Some(
            cx.new(|cx| FlowsSection::new(cluster, query, filter, cx))
                .into(),
        )
    }
}

/// What the open streams hold about an object.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Summary {
    flows: usize,
    blocked: usize,
}

struct FlowsSection {
    cluster: ClusterId,
    query: String,
    filter: FlowFilter,
    summary: Option<Summary>,
    _ticker: Task<()>,
}

impl FlowsSection {
    fn new(cluster: ClusterId, query: String, filter: FlowFilter, cx: &mut Context<Self>) -> Self {
        let ticker = cx.spawn(async move |this, cx| {
            loop {
                if this.update(cx, |this, cx| this.recount(cx)).is_err() {
                    break;
                }
                cx.background_executor().timer(Duration::from_secs(2)).await;
            }
        });
        Self {
            cluster,
            query,
            filter,
            summary: None,
            _ticker: ticker,
        }
    }

    fn recount(&mut self, cx: &mut Context<Self>) {
        let Some(service) = FlowService::global(cx) else {
            return;
        };
        let service = service.read(cx);
        let mut summary: Option<Summary> = None;
        // The widest stream holds the most; streams overlap, so take the best one.
        for stream in service.streams(&self.cluster) {
            let mut here = Summary::default();
            for (_, flow) in stream.buffer.since(0) {
                if self.filter.matches(flow) {
                    here.flows += 1;
                    here.blocked += usize::from(flow.verdict.blocked());
                }
            }
            if summary.is_none_or(|s| here.flows > s.flows) {
                summary = Some(here);
            }
        }
        if summary != self.summary {
            self.summary = summary;
            cx.notify();
        }
    }
}

impl Render for FlowsSection {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let (text, blocked) = match self.summary {
            Some(summary) if summary.flows > 0 => (
                format!(
                    "{} in the open Network flows view",
                    widgets::plural(summary.flows, "flow", "flows")
                ),
                (summary.blocked > 0)
                    .then(|| format!(" · {} blocked", widgets::count(summary.blocked))),
            ),
            Some(_) => ("No flows in the open Network flows view.".into(), None),
            None => (
                "See this object's traffic, the policies that allow or block it and its peers."
                    .into(),
                None,
            ),
        };
        let cluster = self.cluster.clone();
        let query = self.query.clone();
        // Like the other details sections: the label outside (sentence case), the body in a
        // card.
        div().mx(u(12.0)).mt(u(12.0)).child(
            Section::new("details-network-flows", "Network flows").child(
                card(&colors)
                    .px(u(12.0))
                    .py(u(10.0))
                    .gap(u(8.0))
                    .child(
                        h_flex()
                            .flex_wrap()
                            .text_size(u(12.0))
                            .text_color(colors.text_muted)
                            // Shrinks to the card and wraps (a narrow dock cut it off).
                            .child(div().min_w_0().child(text))
                            .when_some(blocked, |this, blocked| {
                                this.child(div().flex_none().text_color(colors.red).child(blocked))
                            }),
                    )
                    .child(
                        h_flex().child(
                            Button::new("details-show-flows")
                                .small()
                                .icon(IconName::Waypoints)
                                .label("Show network flows")
                                .on_click(move |_, window, cx| {
                                    cx.stop_propagation();
                                    view::open(
                                        &cluster,
                                        None,
                                        Pending {
                                            tab: Some(Tab::Flows),
                                            query: Some(query.clone()),
                                        },
                                        window,
                                        cx,
                                    )
                                }),
                        ),
                    ),
            ),
        )
    }
}
