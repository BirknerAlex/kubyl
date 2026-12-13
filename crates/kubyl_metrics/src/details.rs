//! The "Metrics" section of the details (pods, nodes, namespaces, workloads, PVCs): small charts
//! of network, disk and health series from Prometheus, with a hover crosshair and the latest
//! values in each panel's header. Registered as a `DetailsSection`.
//!
//! Panels with a [`Limit`] draw it as a dashed red line once usage comes near it: the summed
//! limits of a workload's or namespace's running pods (kube-state-metrics) on CPU and memory,
//! and 100 % on "Closest to limit".

use std::time::Duration;

use gpui::{
    AnyView, App, AppContext as _, Context, Entity, Global, IntoElement, Render, SharedString,
    Subscription, Task, Window, div, prelude::*,
};
use kubyl_charts::data::{LIMIT_WARN, limit_share, peak_share, share_percent};
use kubyl_charts::{
    ChartData, ChartKind, LineChart, Reference, Series, TimeRange, TimeRangePicker, limit_color,
    limit_share_color, series_color,
};
use kubyl_core::{ClusterId, DetailsSection, ResourceRef};
use kubyl_ui::{ActiveColors, Colors, Section, card, fonts, h_flex, u, v_flex};

use crate::panels::{self, Limit, PanelDef};
use crate::queries::LIMITS_METRIC;
use crate::service::{MetricsService, RangeKey, RangeState, Source};

/// How long an object must stay selected before its charts are fetched.
const SETTLE: Duration = Duration::from_millis(400);

/// The time range of every Metrics section (one choice for all objects).
#[derive(Clone, Copy, Default)]
struct DetailsRange(TimeRange);

impl Global for DetailsRange {}

pub struct MetricsDetails;

impl DetailsSection for MetricsDetails {
    fn id(&self) -> &'static str {
        "metrics"
    }

    fn order(&self) -> i32 {
        100
    }

    fn build(&self, target: &ResourceRef, kind: &str, cx: &mut App) -> Option<AnyView> {
        let (panels, filters) = panels::for_object(target, kind)?;
        MetricsService::global(cx)?;
        let cluster = target.cluster.clone();
        Some(
            cx.new(|cx| MetricsSection::new(cluster, panels, filters, cx))
                .into(),
        )
    }
}

struct Panel {
    def: &'static PanelDef,
    chart: Entity<LineChart>,
    latest: Vec<Option<f64>>,
    /// Series that came back empty on "Closest to limit" while another has data: that resource
    /// has no limit, which the header says instead of `—`.
    no_limit: Vec<bool>,
    /// A queried limit, for the header.
    limit: Option<HeaderLimit>,
}

/// `lim 4 · 30%` in a panel header.
#[derive(Clone, Copy)]
struct HeaderLimit {
    /// The newest limit.
    value: f64,
    /// Of the line (drawn only once usage comes near it).
    color: gpui::Hsla,
    drawn: bool,
    /// The newest usage as a share of it.
    share: Option<f64>,
}

/// What one refresh computed for a panel.
struct Update {
    data: ChartData,
    placeholder: SharedString,
    latest: Vec<Option<f64>>,
    no_limit: Vec<bool>,
    limit: Option<HeaderLimit>,
}

pub struct MetricsSection {
    cluster: ClusterId,
    filters: Vec<(String, String)>,
    panels: Vec<Panel>,
    /// Shown long enough to fetch for (see [`SETTLE`]).
    settled: bool,
    _ticker: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl MetricsSection {
    fn new(
        cluster: ClusterId,
        defs: &'static [PanelDef],
        filters: Vec<(String, String)>,
        cx: &mut Context<Self>,
    ) -> Self {
        let panels = defs
            .iter()
            .map(|def| Panel {
                def,
                chart: cx.new(|_| {
                    let chart = LineChart::new(ChartKind::Line, move |v| def.unit.format(v))
                        .with_height(56.0)
                        .compact();
                    if def.unit.binary() {
                        chart.binary_scale()
                    } else {
                        chart
                    }
                }),
                latest: vec![None; def.series.len()],
                no_limit: vec![false; def.series.len()],
                limit: None,
            })
            .collect();
        let mut subscriptions =
            vec![cx.observe_global::<DetailsRange>(|this, cx| this.refresh(cx))];
        if let Some(service) = MetricsService::global(cx) {
            subscriptions.push(cx.observe(&service, |this, _, cx| this.refresh(cx)));
        }
        // Asks for the data only once the selection has settled (arrowing through a list
        // builds a section per row), then keeps asking (the cache drops what nobody reads).
        let ticker = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SETTLE).await;
            loop {
                if this
                    .update(cx, |this, cx| {
                        this.settled = true;
                        this.refresh(cx)
                    })
                    .is_err()
                {
                    break;
                }
                cx.background_executor().timer(Duration::from_secs(5)).await;
            }
        });
        Self {
            cluster,
            filters,
            panels,
            settled: false,
            _ticker: ticker,
            _subscriptions: subscriptions,
        }
    }

    fn range(cx: &App) -> TimeRange {
        cx.try_global::<DetailsRange>()
            .copied()
            .unwrap_or_default()
            .0
    }

    /// Reads (and so requests) every visible panel's series and pushes them into the charts.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        if !self.settled {
            return;
        }
        let Some(service) = MetricsService::global(cx) else {
            return;
        };
        let range = Self::range(cx);
        let colors = cx.colors().clone();
        let filters: Vec<(&str, &str)> = self
            .filters
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let updates: Vec<Option<Update>> = {
            let service = service.read(cx);
            let key = |query: &'static str| {
                filters
                    .iter()
                    .fold(RangeKey::new(query, range), |key, (label, value)| {
                        key.filter(label, value)
                    })
            };
            self.panels
                .iter()
                .map(|panel| {
                    if !service.has_metric(&self.cluster, panel.def.needs) {
                        return None;
                    }
                    let shares = matches!(panel.def.limit, Some(Limit::Constant(_)));
                    // One grid for every series (the first answer's, from the usage queries)
                    // and the limit line: each result keeps its own window until its refresh
                    // lands, and one that lags would draw its samples late.
                    let states: Vec<RangeState> = panel
                        .def
                        .series
                        .iter()
                        .map(|def| service.range(&self.cluster, &key(def.query)))
                        .collect();
                    let window = states.iter().find_map(|state| match state {
                        RangeState::Ready(result) => Some((result.start, result.end, result.step)),
                        _ => None,
                    });
                    let times = states
                        .iter()
                        .find_map(|state| match state {
                            RangeState::Ready(result) => Some(result.times()),
                            _ => None,
                        })
                        .unwrap_or_default();
                    let mut series = Vec::new();
                    let mut latest = Vec::new();
                    let mut placeholder = SharedString::from(panel.def.empty);
                    for (i, (def, state)) in panel.def.series.iter().zip(&states).enumerate() {
                        let values = match (state, window) {
                            (RangeState::Ready(result), Some((start, end, step))) => {
                                result.total_on(start, end, step)
                            }
                            (RangeState::Failed(err), _) => {
                                placeholder = err.clone();
                                Vec::new()
                            }
                            (RangeState::Loading, _) => {
                                placeholder = "Loading…".into();
                                Vec::new()
                            }
                            _ => Vec::new(),
                        };
                        latest.push(values.iter().rev().find_map(|v| *v));
                        series.push(Series::new(
                            def.name,
                            def.name,
                            series_color(i, &colors),
                            values,
                        ));
                    }
                    // A queried limit is fetched on its own: while it loads, fails or is missing
                    // (no kube-state-metrics, or an unlimited container), the panel just has no
                    // line.
                    let queried_limit = |query: &'static str| {
                        let (start, end, step) = window?;
                        if !service.has_metric(&self.cluster, LIMITS_METRIC) {
                            return None;
                        }
                        match service.range(&self.cluster, &key(query)) {
                            RangeState::Ready(result) => Some(result.total_on(start, end, step))
                                .filter(|v| v.iter().any(Option::is_some)),
                            _ => None,
                        }
                    };
                    // On "Closest to limit", a resource whose limit query has no samples has no
                    // limit: leave it off the chart (and its tooltip). A limited resource whose
                    // usage is missing stays, as "—".
                    let no_limit: Vec<bool> = panel
                        .def
                        .series
                        .iter()
                        .map(|def| {
                            shares
                                && window.is_some()
                                && def.limit.is_some_and(|query| {
                                    service.has_metric(&self.cluster, LIMITS_METRIC)
                                        && matches!(
                                            service.range(&self.cluster, &key(query)),
                                            RangeState::Ready(result)
                                                if result.total().iter().all(Option::is_none)
                                        )
                                })
                        })
                        .collect();
                    let series: Vec<Series> = series
                        .into_iter()
                        .zip(&no_limit)
                        .filter(|(_, skip)| !**skip)
                        .map(|(s, _)| s)
                        .collect();
                    let limit_values = match panel.def.limit {
                        Some(Limit::Constant(value)) => Some(vec![Some(value); times.len()]),
                        Some(Limit::Query(query)) => queried_limit(query),
                        None => None,
                    };
                    // Usage per sample (the highest series), against the limit at that sample.
                    let usage: Vec<Option<f64>> = (0..times.len())
                        .map(|i| {
                            series
                                .iter()
                                .filter_map(|s| s.values.get(i).copied().flatten())
                                .reduce(f64::max)
                        })
                        .collect();
                    let mut header_limit = None;
                    let references = limit_values
                        .map(|values| {
                            let color = limit_color(peak_share(&usage, &values), &colors);
                            let reference = Reference::new("limit", color, values.clone());
                            if shares {
                                // 100 %: always on the axis, and the series already read as
                                // shares of it.
                                return vec![reference.always().unlisted()];
                            }
                            // The newest usage against the limit of that same sample; without a
                            // limit then (an unlimited pod joined), the header names none.
                            header_limit = match usage.iter().rposition(Option::is_some) {
                                Some(at) => {
                                    values.get(at).copied().flatten().map(|value| HeaderLimit {
                                        value,
                                        color,
                                        drawn: reference.shown(&usage),
                                        share: usage[at].and_then(|used| limit_share(used, value)),
                                    })
                                }
                                None => reference.last().map(|value| HeaderLimit {
                                    value,
                                    color,
                                    drawn: false,
                                    share: None,
                                }),
                            };
                            vec![reference]
                        })
                        .unwrap_or_default();
                    Some(Update {
                        data: ChartData {
                            times,
                            series,
                            references,
                        },
                        placeholder,
                        latest,
                        no_limit,
                        limit: header_limit,
                    })
                })
                .collect()
        };
        for (panel, update) in self.panels.iter_mut().zip(updates) {
            let Some(update) = update else {
                continue;
            };
            panel.latest = update.latest;
            panel.no_limit = update.no_limit;
            panel.limit = update.limit;
            panel.chart.update(cx, |chart, cx| {
                chart.set_placeholder(update.placeholder, cx);
                chart.set_data(update.data, cx);
            });
        }
        cx.notify();
    }

    fn panel(&self, panel: &Panel, colors: &Colors) -> impl IntoElement {
        let def = panel.def;
        let shares = matches!(def.limit, Some(Limit::Constant(_)));
        let values = def
            .series
            .iter()
            .zip(&panel.latest)
            .enumerate()
            .map(|(i, (s, value))| {
                let no_limit = panel.no_limit.get(i).copied().unwrap_or(false);
                // Shares of a limit warn like the pod Usage section (amber from 80 %).
                let color = match value {
                    Some(v) if shares && share_percent(*v) >= LIMIT_WARN * 100.0 => {
                        limit_share_color(*v, colors)
                    }
                    _ if no_limit => colors.text_dim,
                    _ => colors.text,
                };
                h_flex()
                    .gap(u(4.0))
                    .child(div().w(u(8.0)).h(u(2.0)).bg(series_color(i, colors)))
                    .when(!s.short.is_empty(), |this| {
                        this.child(div().text_color(colors.text_dim).child(s.short))
                    })
                    .child(div().text_color(color).child(match value {
                        Some(v) => def.unit.format(*v),
                        None if no_limit => "no limit".into(),
                        None => "—".into(),
                    }))
            });
        // `lim 4 · 30%` after the values, with the line's dashed swatch once it's drawn.
        let limit = panel.limit.map(|limit| {
            h_flex()
                .gap(u(4.0))
                .when(limit.drawn, |this| {
                    this.child(
                        h_flex()
                            .w(u(8.0))
                            .gap(u(1.0))
                            .child(div().w(u(3.5)).h(u(1.0)).bg(limit.color))
                            .child(div().w(u(3.5)).h(u(1.0)).bg(limit.color)),
                    )
                })
                .child(div().text_color(colors.text_dim).child("lim"))
                .child(
                    div()
                        .text_color(colors.text_muted)
                        .child(def.unit.format(limit.value)),
                )
                .when_some(limit.share, |this, share| {
                    this.child(
                        div()
                            .text_color(limit_share_color(share, colors))
                            .child(format!("· {:.0}%", share_percent(share))),
                    )
                })
        });
        v_flex()
            .gap(u(2.0))
            .child(
                h_flex()
                    .flex_wrap()
                    .justify_between()
                    .gap_x(u(8.0))
                    .gap_y(u(2.0))
                    .child(
                        div()
                            .flex_none()
                            .text_size(u(12.0))
                            .text_color(colors.text_muted)
                            .child(def.title),
                    )
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap(u(8.0))
                            .font_family(fonts::MONO)
                            .text_size(u(11.5))
                            .children(values)
                            .children(limit),
                    ),
            )
            .child(panel.chart.clone())
    }
}

impl Render for MetricsSection {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let range = Self::range(cx);
        let service = MetricsService::global(cx);
        let source = service
            .as_ref()
            .map(|s| s.read(cx).source(&self.cluster))
            .unwrap_or(Source::Unknown);
        let visible: Vec<&Panel> = match &service {
            Some(service) => self
                .panels
                .iter()
                .filter(|p| service.read(cx).has_metric(&self.cluster, p.def.needs))
                .collect(),
            None => Vec::new(),
        };
        let hint: Option<SharedString> = match &source {
            Source::Prometheus { .. } if visible.is_empty() => Some(
                "This Prometheus has none of the series these charts use (cAdvisor, node-exporter, kubelet volume stats)."
                    .into(),
            ),
            Source::Prometheus { .. } => None,
            Source::MetricsServer { .. } | Source::None { .. } => {
                Some("Network, disk and pressure charts need Prometheus.".into())
            }
            Source::Unknown | Source::Detecting => Some("Looking for Prometheus…".into()),
        };
        let range_picker = source.has_history().then(|| {
            TimeRangePicker::new("details-range", range)
                .compact()
                .on_change(|range, _, cx| cx.set_global(DetailsRange(range)))
        });
        let charts = source.has_history() && !visible.is_empty();
        // Like the other details sections: the label outside, the charts in a card; with no
        // charts, one inline text-3 line.
        div().mx(u(12.0)).mt(u(12.0)).child(
            Section::new("details-metrics", "Metrics")
                .count(format!("last {}", range.label()))
                .when_some(range_picker, |this, picker| this.trailing(picker))
                .when_some(hint, |this, hint| {
                    this.child(
                        div()
                            .px(u(4.0))
                            .text_size(u(12.0))
                            .text_color(colors.text_faint)
                            .child(hint),
                    )
                })
                .when(charts, |this| {
                    this.child(
                        card(&colors)
                            .px(u(12.0))
                            .py(u(10.0))
                            .gap(u(10.0))
                            .children(visible.iter().map(|p| self.panel(p, &colors))),
                    )
                }),
        )
    }
}
