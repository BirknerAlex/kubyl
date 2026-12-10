//! The flow table (board 18): newest first, a row per flow (or aggregated record), the details
//! pane beside it.

use std::ops::Range;

use gpui::{
    AnyElement, ClickEvent, Context, FontWeight, IntoElement, SharedString, Window, div,
    prelude::*, uniform_list,
};
use kubyl_core::Tone;
use kubyl_core::{ColumnDef, ColumnWidth};
use kubyl_ui::{
    ActiveColors, Colors, EmptyState, Icon, IconName, StatusPill, fonts, h_flex, sizes,
    truncate_middle, u, v_flex,
};

use super::{NetworkFlowsView, details, widgets};
use crate::model::{Endpoint, EndpointKind, Flow};
use crate::service::{FlowService, FlowState};

const ROW_HEIGHT: f32 = sizes::TABLE_ROW;

/// The table's columns fitted into `width` (unscaled px, 0 when not measured yet): the flex
/// minimums shrink together when they don't fit, so the last column never gets cut off.
fn columns(bytes: bool, narrow: bool, policy: bool, width: f32) -> Vec<ColumnDef> {
    let mut columns = base_columns(bytes, narrow, policy);
    let fixed: f32 = columns
        .iter()
        .map(|c| match c.width {
            ColumnWidth::Fixed(w) => w,
            ColumnWidth::Flex { .. } => 0.0,
        })
        .sum();
    let mins: f32 = columns
        .iter()
        .map(|c| match c.width {
            ColumnWidth::Flex { min, .. } => min,
            ColumnWidth::Fixed(_) => 0.0,
        })
        .sum();
    let room = width - 2.0 * PAD_X - fixed;
    if width > 0.0 && mins > 0.0 && room < mins {
        let scale = (room / mins).max(0.3);
        for column in &mut columns {
            if let ColumnWidth::Flex { min, .. } = &mut column.width {
                *min *= scale;
            }
        }
    }
    columns
}

/// The row's horizontal padding.
const PAD_X: f32 = 14.0;
/// A cell's right padding.
const CELL_PAD: f32 = 10.0;
/// The advance of an 11.5 px mono glyph.
const MONO_CHAR: f32 = 7.0;

/// How many chars an endpoint (`namespace/pod`) gets in the Source column, from the column's
/// share of `width` (unscaled px; 0: not measured yet).
fn endpoint_chars(columns: &[ColumnDef], width: f32) -> usize {
    if width <= 0.0 {
        return NAME_CHARS;
    }
    let (fixed, weights) = columns.iter().fold((0.0, 0.0), |(f, w), c| match c.width {
        ColumnWidth::Fixed(px) => (f + px, w),
        ColumnWidth::Flex { weight, .. } => (f, w + weight),
    });
    let Some(source) = columns.iter().find(|c| c.id.as_ref() == "source") else {
        return NAME_CHARS;
    };
    let ColumnWidth::Flex { weight, min } = source.width else {
        return NAME_CHARS;
    };
    let room = (width - 2.0 * PAD_X - fixed).max(0.0);
    let column = (room * weight / weights.max(0.01)).max(min);
    // An icon (world, host) takes about two chars; keep one char of slack.
    (((column - CELL_PAD) / MONO_CHAR).floor() as usize).saturating_sub(1)
}

/// The table's columns; `narrow` (a split pane) drops the direction and tightens the rest.
/// `policy`: some row names a policy (the column is left out when every cell would be empty).
fn base_columns(bytes: bool, narrow: bool, policy: bool) -> Vec<ColumnDef> {
    let flex = |weight: f32, min: f32| ColumnWidth::Flex { weight, min };
    let m = |wide: f32, tight: f32| if narrow { tight } else { wide };
    // Room for an aggregate's interval (`14:02:45–03:00`).
    let mut columns = vec![ColumnDef::new(
        "time",
        "Time",
        ColumnWidth::Fixed(m(112.0, 108.0)),
    )];
    if !narrow {
        columns.push(ColumnDef::new("dir", "Dir", ColumnWidth::Fixed(36.0)));
    }
    columns.extend([
        ColumnDef::new("source", "Source", flex(1.3, m(130.0, 84.0))),
        ColumnDef::new("destination", "Destination", flex(1.3, m(130.0, 84.0))),
        ColumnDef::new(
            "protocol",
            if narrow { "Port" } else { "Protocol · port" },
            flex(1.05, m(100.0, 58.0)),
        ),
        ColumnDef::new("verdict", "Verdict", ColumnWidth::Fixed(m(92.0, 84.0))),
    ]);
    if policy {
        columns.push(ColumnDef::new(
            "policy",
            "Policy",
            flex(1.0, m(110.0, 80.0)),
        ));
    }
    if bytes {
        columns.push(ColumnDef::new(
            "bytes",
            "Bytes",
            ColumnWidth::Fixed(m(70.0, 64.0)),
        ));
    }
    columns
}

fn cell(def: &ColumnDef) -> gpui::Div {
    let cell = div().min_w_0().overflow_hidden().pr(u(CELL_PAD));
    match def.width {
        ColumnWidth::Fixed(width) => cell.flex_none().w(u(width)),
        ColumnWidth::Flex { weight, min } => {
            cell.flex_basis(u(0.0)).flex_grow(weight).min_w(u(min))
        }
    }
}

fn header(columns: &[ColumnDef], colors: &Colors) -> AnyElement {
    h_flex()
        .flex_none()
        .h(u(sizes::TABLE_HEADER))
        .px(u(PAD_X))
        .border_b_1()
        .border_color(colors.border_variant)
        .text_size(u(11.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(colors.text_faint)
        .whitespace_nowrap()
        .overflow_hidden()
        .children(columns.iter().map(|def| {
            let title = def.title.clone();
            cell(def)
                .when(def.id.as_ref() == "bytes", |c| c.flex().justify_end())
                .child(div().truncate().child(title))
        }))
        .into_any_element()
}

/// `payments/checkout-api-…`, `🌐 api.bank.example.com`, `🖥 ip-10-0-12-41`.
/// `narrow`: the namespace gives way before the name (else the name is cut first). `chars`:
/// room for the whole cell; the name is cut in the middle to fit next to its namespace, so the
/// pod's suffix stays visible.
pub(super) fn endpoint_cell(
    endpoint: &Endpoint,
    narrow: bool,
    chars: usize,
    colors: &Colors,
) -> AnyElement {
    let icon = match endpoint.kind {
        EndpointKind::World => Some(IconName::Globe),
        EndpointKind::Host | EndpointKind::RemoteNode | EndpointKind::KubeApiServer => {
            Some(IconName::Server)
        }
        _ => None,
    };
    let (namespace, name) = match (&endpoint.namespace, endpoint.kind) {
        (Some(ns), EndpointKind::Service) => (
            Some(ns.to_string()),
            endpoint.service.as_deref().unwrap_or("?").to_string(),
        ),
        (Some(ns), _) => (
            Some(ns.to_string()),
            endpoint
                .pod
                .as_deref()
                .or(endpoint.workload.as_ref().map(|w| w.name.as_ref()))
                .unwrap_or("?")
                .to_string(),
        ),
        (None, _) => (None, endpoint.label()),
    };
    let icon_chars = if icon.is_some() { 2 } else { 0 };
    let namespace_chars = namespace.as_ref().map_or(0, |ns| {
        let full = ns.chars().count() + 1;
        // A narrow pane cuts the namespace down to a few chars first.
        if narrow { full.min(5) } else { full }
    });
    let name_chars = chars
        .saturating_sub(icon_chars + namespace_chars)
        .max(NAME_CHARS_MIN);
    h_flex()
        .min_w_0()
        .gap(u(5.0))
        .font_family(fonts::MONO)
        .text_size(u(11.5))
        .when_some(icon, |this, icon| {
            this.child(Icon::new(icon).size(12.0).color(colors.text_dim))
        })
        .child(
            div()
                .min_w_0()
                .overflow_hidden()
                .when_some(namespace, |this, ns| {
                    let mut namespace = div().text_color(colors.text_dim).child(format!("{ns}/"));
                    if narrow {
                        namespace = namespace.min_w(u(24.0)).truncate();
                        namespace.style().flex_shrink = Some(8.0);
                    } else {
                        namespace = namespace.flex_none();
                    }
                    this.child(namespace)
                })
                .flex()
                .child(name_part(&name, name_chars)),
        )
        .into_any_element()
}

/// Workload and pod names differ at the end: cut in the middle to `max` chars. The end
/// ellipsis only shows when the estimate was too generous (never a hard clip).
fn name_part(name: &str, max: usize) -> AnyElement {
    div()
        .min_w_0()
        .truncate()
        .child(truncate_middle(name, max))
        .into_any_element()
}

/// The endpoint's room before the table is measured.
const NAME_CHARS: usize = 30;
/// A name keeps at least this many chars (start, `…`, the pod's suffix).
const NAME_CHARS_MIN: usize = 9;

/// Whether any shown flow names a policy (else the Policy column stays out).
fn has_policies(view: &NetworkFlowsView, cx: &gpui::App) -> bool {
    let Some(service) = FlowService::global(cx) else {
        return false;
    };
    let service = service.read(cx);
    let Some(stream) = service.stream(&view.cluster, &view.pushed) else {
        return false;
    };
    view.rows.shown.iter().any(|seq| {
        stream.buffer.get(*seq).is_some_and(|flow| {
            !matches!(
                flow.policies.summary(flow.verdict),
                crate::model::PolicySummary::None
            )
        })
    })
}

/// What a row shows besides its flow: how many flows it stands for and the endpoint room.
#[derive(Clone, Copy)]
struct RowInfo {
    flows: u32,
    chars: usize,
    narrow: bool,
}

fn render_cell(
    flow: &Flow,
    column: &str,
    today: jiff::civil::Date,
    info: RowInfo,
    colors: &Colors,
) -> AnyElement {
    let narrow = info.narrow;
    match column {
        // A folded row (identical flows in one second) shows the second and `×N`.
        "time" if info.flows > 1 => h_flex()
            .min_w_0()
            .gap(u(5.0))
            .font_family(fonts::MONO)
            .text_size(u(11.5))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(colors.text_muted)
                    .child(widgets::clock_seconds(flow.time, today)),
            )
            .child(
                div()
                    .flex_none()
                    .text_color(colors.text_dim)
                    .child(format!("×{}", info.flows)),
            )
            .into_any_element(),
        "time" => div()
            .truncate()
            .font_family(fonts::MONO)
            .text_size(u(11.5))
            .text_color(colors.text_muted)
            .child(match flow.start {
                // Aggregated records (Whisker, NetObserv) cover an interval.
                Some(start) if start < flow.time => widgets::interval(start, flow.time, today),
                _ => widgets::clock(flow.time, today),
            })
            .into_any_element(),
        "dir" => div()
            .text_size(u(11.5))
            .text_color(colors.text_dim)
            .child(flow.direction.label())
            .into_any_element(),
        "source" => endpoint_cell(&flow.source, narrow, info.chars, colors),
        "destination" => endpoint_cell(&flow.destination, narrow, info.chars, colors),
        "protocol" => div()
            .truncate()
            .text_size(u(12.0))
            .when(flow.l7.is_some(), |this| {
                this.font_family(fonts::MONO).text_size(u(11.5))
            })
            .child(flow.protocol_label())
            .into_any_element(),
        // The verdict's own color (orange errors, purple audits have no tone).
        "verdict" => StatusPill::new(flow.verdict.label(), Tone::Neutral)
            .color(widgets::verdict_color(flow.verdict, colors))
            .into_any_element(),
        "policy" => widgets::policy_cell(&flow.policies.summary(flow.verdict), colors),
        "bytes" => div()
            .flex()
            .justify_end()
            .font_family(fonts::MONO)
            .text_size(u(11.5))
            .text_color(colors.text_dim)
            .child(flow.bytes.map(widgets::bytes).unwrap_or_else(|| "—".into()))
            .into_any_element(),
        _ => div().into_any_element(),
    }
}

impl NetworkFlowsView {
    fn render_rows(
        &mut self,
        range: Range<usize>,
        bytes: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let colors = cx.colors().clone();
        let narrow = self.narrow;
        let columns = columns(bytes, narrow, self.policy_column, self.table_width);
        let chars = endpoint_chars(&columns, self.table_width);
        let today = jiff::Timestamp::now()
            .to_zoned(jiff::tz::TimeZone::system())
            .date();
        let Some(service) = FlowService::global(cx) else {
            return Vec::new();
        };
        #[allow(clippy::type_complexity)]
        let flows: Vec<(usize, u64, Option<std::sync::Arc<Flow>>)> = {
            let service = service.read(cx);
            let stream = service.stream(&self.cluster, &self.pushed);
            range
                .filter_map(|index| {
                    let seq = self.row_seq(index)?;
                    Some((index, seq, stream.and_then(|s| s.buffer.get(seq).cloned())))
                })
                .collect()
        };
        flows
            .into_iter()
            .map(|(index, seq, flow)| {
                let selected = self.selected == Some(seq);
                let row = h_flex()
                    .id(("flow-row", index))
                    .relative()
                    .w_full()
                    .h(u(ROW_HEIGHT))
                    .px(u(PAD_X))
                    .border_b_1()
                    .border_color(colors.row_border)
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_size(u(sizes::UI_FONT))
                    .text_color(colors.text);
                let Some(flow) = flow else {
                    return row.into_any_element();
                };
                // Red/yellow stays on the verdict: no row tint.
                let info = RowInfo {
                    flows: self.row_flows(index),
                    chars,
                    narrow,
                };
                let hover = colors.hover;
                row.map(|this| {
                    if selected {
                        this.bg(colors.accent_soft).child(
                            div()
                                .absolute()
                                .left_0()
                                .top_0()
                                .bottom_0()
                                .w(u(2.0))
                                .bg(colors.accent),
                        )
                    } else {
                        this.hover(move |s| s.bg(hover))
                    }
                })
                .children(columns.iter().map(|def| {
                    cell(def).child(render_cell(&flow, def.id.as_ref(), today, info, &colors))
                }))
                .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                    this.focus.focus(window, cx);
                    this.select_seq(Some(seq), cx);
                    if event.click_count() == 2 {
                        this.set_details_open(true, cx);
                    }
                }))
                .into_any_element()
            })
            .collect()
    }
}

/// The Flows tab below the filter bar.
pub(super) fn render(
    view: &mut NetworkFlowsView,
    state: &FlowState,
    window: &mut Window,
    cx: &mut Context<NetworkFlowsView>,
) -> AnyElement {
    let colors = cx.colors().clone();
    let capabilities = match state {
        FlowState::Ready { capabilities, .. } => capabilities.clone(),
        _ => Default::default(),
    };
    // Back at the top: what waited joins.
    if !view.rows.pending.is_empty() && view.following() {
        view.rows.resume();
    }
    view.update_order(cx);
    view.policy_column = has_policies(view, cx);
    // The table's width: the view's (in unscaled px) without the details pane.
    let scale = f32::from(window.rem_size()) / 16.0;
    let details = view.details_open && view.selected.is_some();
    view.table_width = (view.measured_width() / scale.max(0.1)
        - if details { details::WIDTH } else { 0.0 })
    .max(0.0);
    let status = super::stream_status(view, cx);
    let caught_up = status.as_ref().is_some_and(|(_, _, c)| *c);
    let notice = no_single_flows(state, &capabilities, &colors);
    let body = if view.rows.shown.is_empty() {
        let message: SharedString = if view.scanning {
            "Filtering…".into()
        } else if !capabilities.single_flows {
            "".into()
        } else if !caught_up && view.rows.pending.is_empty() {
            "Loading flows…".into()
        } else if !view.rows.pending.is_empty() {
            "New flows arrived: they show when you scroll to the top or resume.".into()
        } else if view.effective_filter().is_empty() {
            "No flows yet.".into()
        } else {
            "No flows match the filter.".into()
        };
        EmptyState::new(message).into_any_element()
    } else {
        let columns = columns(
            capabilities.bytes,
            view.narrow,
            view.policy_column,
            view.table_width,
        );
        let bytes = capabilities.bytes;
        let waiting = view.rows.pending.len();
        let banner = (waiting > 0 && !view.paused).then(|| {
            let weak = cx.entity().downgrade();
            h_flex()
                .id("flows-new-above")
                .flex_none()
                .justify_center()
                .h(u(24.0))
                .gap(u(6.0))
                .bg(colors.chip_selected_background)
                .text_color(colors.chip_selected_text)
                .text_size(u(12.0))
                .cursor_pointer()
                .child(
                    Icon::new(IconName::ArrowUp)
                        .size(12.0)
                        .color(colors.chip_selected_text),
                )
                .child(format!(
                    "{} · show the newest",
                    widgets::plural(waiting, "new flow", "new flows")
                ))
                .on_click(move |_, _, cx| {
                    weak.update(cx, |this, cx| this.show_newest(cx)).ok();
                })
        });
        v_flex()
            .flex_1()
            .min_h_0()
            .child(header(&columns, &colors))
            .children(banner)
            .child(
                uniform_list(
                    "flow-rows",
                    view.row_count(),
                    cx.processor(move |this, range: Range<usize>, _, cx| {
                        this.render_rows(range, bytes, cx)
                    }),
                )
                .flex_1()
                .track_scroll(&view.scroll),
            )
            .into_any_element()
    };
    let details = (view.details_open)
        .then(|| view.selected_flow(cx))
        .flatten()
        .map(|flow| details::render(view, &flow, state, window, cx));
    v_flex()
        .size_full()
        .children(notice)
        .child(
            div()
                .key_context(super::LIST_CONTEXT)
                .track_focus(&view.focus)
                .flex()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .child(v_flex().flex_1().min_w_0().h_full().child(body))
                .children(details),
        )
        .into_any_element()
}

/// Why a backend's Flows tab stays empty (NetObserv without Loki), above the table and the
/// topology.
pub(super) fn no_single_flows(
    state: &FlowState,
    capabilities: &crate::provider::Capabilities,
    colors: &Colors,
) -> Option<AnyElement> {
    (!capabilities.single_flows).then(|| {
        let reason = match state {
            FlowState::Ready { status, .. } => status.notes.join(" "),
            _ => String::new(),
        };
        h_flex()
            .flex_none()
            .items_start()
            .gap(u(10.0))
            .px(u(14.0))
            .py(u(10.0))
            .border_b_1()
            .border_color(colors.border_variant)
            .bg(colors.yellow.opacity(0.06))
            .text_size(u(12.5))
            .child(Icon::new(IconName::Info).size(14.0).color(colors.yellow))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(u(2.0))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("No single flows here"))
                    .child(div().text_color(colors.text_muted).child(
                        match reason.strip_prefix("No single flows: ").unwrap_or(&reason) {
                            "" => "This backend doesn't keep single flows Kubyl can read. The topology comes from its metrics.".to_string(),
                            reason => widgets::capitalize(reason),
                        },
                    )),
            )
            .into_any_element()
    })
}
