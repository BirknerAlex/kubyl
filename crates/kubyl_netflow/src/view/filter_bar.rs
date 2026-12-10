//! The filter bar (input, completion, scope, term chips, verdict chips) and the header's backend
//! indicator, live state and menus.

use gpui::{
    AnyElement, App, Context, Focusable as _, IntoElement, SharedString, Window, div, prelude::*,
    px,
};
use gpui_component::input::Input;
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use kubyl_ui::{
    ActiveColors, Colors, FilterChip, Icon, IconName, LiveIndicator, dropdown_button, filter_field,
    fonts, h_flex, u, v_flex, vsep,
};

use super::{NetworkFlowsView, verdict_counts, widgets};
use crate::filter::{Field, SeenValues as _};
use crate::model::Verdict;
use crate::provider::BackendKind;
use crate::service::{FlowService, FlowState, StreamStatus};

pub(super) fn render(
    view: &mut NetworkFlowsView,
    state: &FlowState,
    window: &mut Window,
    cx: &mut Context<NetworkFlowsView>,
) -> AnyElement {
    let colors = cx.colors().clone();
    let error = view.parse_error.clone();
    let suggestions = (!view.suggestions.is_empty()
        && view.input.read(cx).focus_handle(cx).is_focused(window))
    // Deferred: painted over the table below.
    .then(|| gpui::deferred(suggestions(view, &colors, cx)).with_priority(1));
    // The filter field (`.q`).
    let focused = view.input.read(cx).focus_handle(cx).is_focused(window);
    // Shrinks first; the short placeholder still fits at the minimum.
    let input = filter_field(focused, &colors)
        .relative()
        .flex_1()
        .min_w(u(140.0))
        .when(error.is_some(), |this| this.border_color(colors.red))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_color(colors.text)
                .child(Input::new(&view.input).appearance(false).text_size(u(12.5))),
        )
        .children(suggestions);
    let single_flows =
        !matches!(state, FlowState::Ready { capabilities, .. } if !capabilities.single_flows);
    // Metrics count bytes, not verdicts.
    let verdicts = if single_flows {
        verdict_chips(view, state, &colors, cx)
    } else {
        Vec::new()
    };
    let separator = (!verdicts.is_empty()).then(|| vsep(&colors));
    // chips │ filter │ scope │ Live: the scope and Live keep their width, Live comes last.
    let top = h_flex()
        .min_w_0()
        .gap(u(6.0))
        .children(verdicts)
        .children(separator)
        .child(input)
        .child(scope_menu(view, &colors, cx))
        .children(live_chip(view, state, &colors, cx));
    let mut chips: Vec<AnyElement> = Vec::new();
    if let Some(error) = &error {
        chips.push(
            h_flex()
                .gap(u(5.0))
                .text_size(u(11.5))
                .text_color(colors.red)
                .child(Icon::new(IconName::CircleX).size(11.0).color(colors.red))
                .child(error.message.clone())
                .into_any_element(),
        );
    } else {
        chips.extend(term_chips(view, state, &colors, cx));
    }
    let matched = view.rows.shown.len() + view.rows.pending.len();
    let shown_count = if view.user_filter.is_empty() || !single_flows {
        None
    } else {
        Some(format!(
            "{} of {}",
            widgets::count(matched),
            widgets::plural(buffered(view, cx), "flow", "flows")
        ))
    };
    let bottom = (!chips.is_empty() || shown_count.is_some()).then(|| {
        h_flex()
            .gap(u(5.0))
            .min_h(u(20.0))
            .overflow_hidden()
            .children(chips)
            .when_some(shown_count, |this, text| {
                this.child(
                    div()
                        .flex_none()
                        .ml(u(4.0))
                        .text_size(u(11.5))
                        .text_color(colors.text_faint)
                        .child(text),
                )
            })
    });
    v_flex()
        .relative()
        .flex_none()
        .px(u(14.0))
        .pb(u(10.0))
        .gap(u(7.0))
        .child(top)
        .children(bottom)
        .into_any_element()
}

/// Flows in the buffer (for "N of M").
fn buffered(view: &NetworkFlowsView, cx: &App) -> usize {
    FlowService::global(cx)
        .and_then(|s| {
            s.read(cx)
                .stream(&view.cluster, &view.pushed)
                .map(|st| st.buffer.len())
        })
        .unwrap_or(0)
}

fn term_chips(
    view: &NetworkFlowsView,
    state: &FlowState,
    colors: &Colors,
    cx: &mut Context<NetworkFlowsView>,
) -> Vec<AnyElement> {
    let backend = match state {
        FlowState::Ready { kind, .. } => Some(*kind),
        _ => None,
    };
    let mut out = Vec::new();
    let terms = view.user_filter.terms.clone();
    for (i, term) in terms.iter().enumerate() {
        let server = view.pushed.terms.contains(term);
        let tooltip: SharedString = match (server, backend) {
            (true, Some(kind)) => {
                format!("{} applies this term itself (server-side)", kind.label()).into()
            }
            _ => "Kubyl applies this term to the flows it holds (client-side)".into(),
        };
        let weak = cx.entity().downgrade();
        let text = term.to_string();
        out.push(
            h_flex()
                .id(("flow-term", i))
                .flex_none()
                .h(u(20.0))
                .px(u(6.0))
                .gap(u(4.0))
                .rounded(u(5.0))
                .bg(colors.accent_soft)
                .font_family(fonts::MONO)
                .text_size(u(11.0))
                .text_color(colors.accent)
                .child(if server {
                    Icon::new(IconName::Zap).size(10.0).color(colors.accent)
                } else {
                    Icon::new(IconName::Funnel)
                        .size(10.0)
                        .color(colors.accent.opacity(0.6))
                })
                .child(text)
                .child(
                    div()
                        .id(("flow-term-remove", i))
                        .cursor_pointer()
                        .child(
                            Icon::new(IconName::X)
                                .size(10.0)
                                .color(colors.accent.opacity(0.7)),
                        )
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            weak.update(cx, |this, cx| {
                                let mut filter = this.user_filter.clone();
                                if i < filter.terms.len() {
                                    filter.terms.remove(i);
                                }
                                this.set_query(filter.canonical(), cx);
                            })
                            .ok();
                        }),
                )
                .tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx)
                })
                .into_any_element(),
        );
    }
    for (i, word) in view.user_filter.words.iter().enumerate() {
        out.push(
            h_flex()
                .id(("flow-word", i))
                .flex_none()
                .h(u(20.0))
                .px(u(6.0))
                .gap(u(4.0))
                .rounded(u(5.0))
                .bg(colors.accent_soft)
                .text_size(u(11.0))
                .text_color(colors.accent)
                .child(
                    Icon::new(IconName::Search)
                        .size(10.0)
                        .color(colors.text_dim),
                )
                .child(format!("\u{201c}{word}\u{201d}"))
                .tooltip(|window, cx| {
                    gpui_component::tooltip::Tooltip::new(
                        "Free text: matched against every field in Kubyl",
                    )
                    .build(window, cx)
                })
                .into_any_element(),
        );
    }
    out
}

fn verdict_chips(
    view: &NetworkFlowsView,
    state: &FlowState,
    colors: &Colors,
    cx: &mut Context<NetworkFlowsView>,
) -> Vec<AnyElement> {
    if !matches!(state, FlowState::Ready { .. }) {
        return Vec::new();
    }
    let selected: Option<Verdict> = view
        .user_filter
        .terms
        .iter()
        .find(|t| t.field == Field::Verdict && t.is_eq())
        .and_then(|t| t.verdicts().and_then(|v| (v.len() == 1).then(|| v[0])));
    let any_verdict = view
        .user_filter
        .terms
        .iter()
        .any(|t| t.field == Field::Verdict);
    let netobserv = matches!(
        state,
        FlowState::Ready {
            kind: BackendKind::NetObserv,
            ..
        }
    );
    // Verdicts the server leaves out have no count here.
    let server = super::rows::SplitFilter::new(&view.pushed);
    let mut chips: Vec<(Option<Verdict>, SharedString, Option<usize>, bool)> = vec![(
        None,
        "All verdicts".into(),
        Some(view.rows.total()),
        !any_verdict,
    )];
    for (verdict, count) in verdict_counts(view) {
        // "No reply" only where it happens (NetObserv) or was seen.
        if verdict == Verdict::NoReply && count == 0 && !netobserv {
            continue;
        }
        let label: SharedString = match verdict {
            Verdict::Forwarded => "Forwarded".into(),
            Verdict::Dropped => "Dropped".into(),
            _ => "No reply".into(),
        };
        let count = server.verdict_ok(verdict).then_some(count);
        chips.push((Some(verdict), label, count, selected == Some(verdict)));
    }
    chips
        .into_iter()
        .map(|(verdict, label, count, on)| {
            let weak = cx.entity().downgrade();
            // Drops stand out (`.chip.err`) until picked.
            let alarm = verdict == Some(Verdict::Dropped) && count.is_some_and(|n| n > 0);
            FilterChip::new(SharedString::from(format!("flow-verdict-{label}")), label)
                .when_some(verdict, |this, v| {
                    this.dot(widgets::verdict_color(v, colors))
                })
                .when_some(count, |this, count| this.count(widgets::count(count)))
                .alert(alarm.then_some(colors.red))
                .selected(on)
                .on_click(move |_, _, cx| {
                    weak.update(cx, |this, cx| {
                        let mut filter = this.user_filter.clone();
                        filter.terms.retain(|t| t.field != Field::Verdict);
                        let mut text = filter.canonical();
                        if let Some(v) = verdict {
                            if !text.is_empty() {
                                text.push(' ');
                            }
                            text.push_str(&format!("verdict={}", v.key()));
                        }
                        this.set_query(text, cx);
                    })
                    .ok();
                })
                .into_any_element()
        })
        .collect()
}

fn suggestions(
    view: &NetworkFlowsView,
    colors: &Colors,
    cx: &mut Context<NetworkFlowsView>,
) -> AnyElement {
    let key = view
        .suggestions
        .first()
        .map(|s| {
            s.text
                .split(['=', '!', '<', '>'])
                .next()
                .unwrap_or_default()
                .to_string()
        })
        .unwrap_or_default();
    let values = view.suggestions.iter().any(|s| !s.text.ends_with('='));
    v_flex()
        .id("flow-suggestions")
        .occlude()
        .absolute()
        .top(u(32.0))
        .left(u(0.0))
        .w(u(320.0))
        .p(u(4.0))
        .rounded(u(7.0))
        .bg(colors.elevated)
        .border_1()
        .border_color(colors.border)
        .shadow_lg()
        .text_size(u(12.0))
        .child(
            div()
                .px(u(8.0))
                .py(u(4.0))
                .text_size(u(11.0))
                .text_color(colors.text_dim)
                .child(if values {
                    format!("{key} · seen in the buffer")
                } else {
                    "fields".to_string()
                }),
        )
        .children(view.suggestions.iter().enumerate().map(|(i, suggestion)| {
            let weak = cx.entity().downgrade();
            let highlighted = i == view.suggestion;
            h_flex()
                .id(("flow-suggestion", i))
                .px(u(8.0))
                .py(u(4.0))
                .gap(u(8.0))
                .rounded(u(4.0))
                .cursor_pointer()
                .when(highlighted, |this| this.bg(colors.chip_selected_background))
                .hover(|s| s.bg(colors.hover))
                .when_some(suggestion.verdict, |this, v| {
                    this.child(
                        div()
                            .size(u(7.0))
                            .rounded_full()
                            .bg(widgets::verdict_color(v, colors)),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(fonts::MONO)
                        .child(suggestion.label.clone()),
                )
                .when_some(suggestion.count, |this, n| {
                    this.child(
                        div()
                            .font_family(fonts::MONO)
                            .text_size(u(11.0))
                            .text_color(colors.text_dim)
                            .child(widgets::count(n as usize)),
                    )
                })
                .on_click(move |_, window, cx| {
                    weak.update(cx, |this, cx| {
                        this.suggestion = i;
                        this.accept_suggestion(window, cx);
                        this.input.read(cx).focus_handle(cx).focus(window, cx);
                    })
                    .ok();
                })
        }))
        .child(
            div()
                .px(u(8.0))
                .pt(u(5.0))
                .mt(u(3.0))
                .border_t_1()
                .border_color(colors.border_variant)
                .text_size(u(11.0))
                .text_color(colors.text_faint)
                .child("tab completes · src. and dst. pick a side"),
        )
        .into_any_element()
}

/// The namespace scope: the whole cluster, the active namespace, or one seen in the flows.
fn scope_menu(
    view: &NetworkFlowsView,
    colors: &Colors,
    cx: &mut Context<NetworkFlowsView>,
) -> AnyElement {
    let current = view.namespace.clone();
    let mut namespaces: Vec<String> = Vec::new();
    let active = kubyl_core::ActiveContext::global(cx);
    if active.cluster.as_ref().map(|c| &c.id) == Some(&view.cluster)
        && let Some(ns) = &active.namespace
    {
        namespaces.push(ns.to_string());
    }
    if let Some(service) = FlowService::global(cx)
        && let Some(stream) = service.read(cx).stream(&view.cluster, &view.pushed)
    {
        for (ns, _) in stream
            .buffer
            .seen()
            .values(Field::Namespace)
            .into_iter()
            .take(12)
        {
            if !namespaces.contains(&ns) {
                namespaces.push(ns);
            }
        }
    }
    let title = current.clone().unwrap_or_else(|| "All namespaces".into());
    let weak = cx.entity().downgrade();
    dropdown_button("flows-scope", title, None, colors)
        .flex_none()
        .dropdown_menu(move |menu, _, _| {
            let pick = |value: Option<String>| {
                let weak = weak.clone();
                move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
                    let value = value.clone();
                    weak.update(cx, |this, cx| {
                        this.namespace = value;
                        this.sync(cx);
                        let _ = window;
                    })
                    .ok();
                }
            };
            let mut menu = menu
                .max_h(px(360.0))
                .scrollable(true)
                .item(
                    PopupMenuItem::new("All namespaces")
                        .checked(current.is_none())
                        .on_click(pick(None)),
                )
                .separator();
            for ns in &namespaces {
                menu = menu.item(
                    PopupMenuItem::new(ns.clone())
                        .checked(current.as_deref() == Some(ns.as_str()))
                        .on_click(pick(Some(ns.clone()))),
                );
            }
            menu
        })
        .into_any_element()
}

/// The flow source in words: `Hubble Relay kube-system/hubble-relay · v1.20.2 · 3/3 nodes`, and
/// how it's reached (for a tooltip).
fn backend_summary(state: &FlowState, colors: &Colors) -> (gpui::Hsla, String, String) {
    match state {
        FlowState::Ready {
            kind,
            status,
            capabilities,
            ..
        } => {
            // Metrics only is what matters there; the endpoint is in the tooltip.
            let mut text = if capabilities.single_flows {
                format!("{} {}", kind.label(), status.endpoint)
            } else {
                format!("{} · metrics only", kind.label())
            };
            if let Some(version) = &status.version {
                text.push_str(&format!(" · v{version}"));
            }
            if let Some((connected, total)) = status.nodes {
                text.push_str(&format!(" · {connected}/{total} nodes"));
            }
            let mut tooltip = format!("{} · {}", status.endpoint, status.via);
            if let Some((held, max)) = status.buffered {
                tooltip.push_str(&format!(
                    "\n{} of {} flows buffered in Relay",
                    widgets::count(held as usize),
                    widgets::count(max as usize)
                ));
            }
            tooltip.push_str(&format!("\nHistory: {}", capabilities.history));
            for note in &status.notes {
                tooltip.push_str(&format!("\n{note}"));
            }
            let color = if status.notes.is_empty() && capabilities.single_flows {
                colors.green
            } else {
                colors.yellow
            };
            (color, text, tooltip)
        }
        FlowState::Connecting { kind, .. } => (
            colors.text_dim,
            format!("{} · connecting…", kind.label()),
            "Connecting to the flow source".into(),
        ),
        FlowState::Failed { kind, error, .. } => {
            let text = match error {
                crate::provider::ProviderError::Forbidden { .. } => {
                    format!("{} · forbidden", kind.label())
                }
                _ => format!("{} · unavailable", kind.label()),
            };
            (colors.red, text, error.to_string())
        }
        FlowState::Detecting => (
            colors.text_dim,
            "Looking for a flow source…".into(),
            "Kubyl looks for Hubble Relay, Calico Whisker and NetObserv".into(),
        ),
        FlowState::NoBackend(_) => (
            colors.text_dim,
            "no flow source".into(),
            "Nothing Kubyl can read flows from".into(),
        ),
        FlowState::Off => (
            colors.text_dim,
            "turned off in settings".into(),
            "netflow.clusters.<cluster>.backend is off".into(),
        ),
        FlowState::NotConnected => (
            colors.text_dim,
            "not connected".into(),
            "The cluster isn't connected".into(),
        ),
    }
}

/// The flow source while it isn't streaming (`Looking for a flow source…`, `Hubble Relay ·
/// unavailable`), with the details in the tooltip. A ready source is named in the Live
/// indicator's tooltip instead, so the bar stays quiet.
pub(super) fn backend_chip(state: &FlowState, colors: &Colors) -> Option<AnyElement> {
    if matches!(state, FlowState::Ready { .. }) {
        return None;
    }
    let (color, text, tooltip) = backend_summary(state, colors);
    let tooltip: SharedString = tooltip.into();
    Some(
        h_flex()
            .id("flows-backend")
            .flex_shrink(1.0)
            .min_w(u(120.0))
            .h(u(22.0))
            .gap(u(6.0))
            .text_size(u(12.0))
            .text_color(if color == colors.red {
                colors.red
            } else {
                colors.text_faint
            })
            .child(Icon::new(IconName::Waypoints).size(11.0).color(color))
            .child(div().min_w_0().truncate().child(text))
            .tooltip(move |window, cx| {
                gpui_component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx)
            })
            .into_any_element(),
    )
}

/// "also: NetObserv", a menu that picks another backend (writes settings).
pub(super) fn other_backends(
    view: &NetworkFlowsView,
    state: &FlowState,
    colors: &Colors,
    _cx: &mut Context<NetworkFlowsView>,
) -> Option<AnyElement> {
    let detection = state.detection()?;
    let current = match state {
        FlowState::Ready { kind, .. }
        | FlowState::Connecting { kind, .. }
        | FlowState::Failed { kind, .. } => Some(*kind),
        _ => None,
    };
    let others: Vec<BackendKind> = detection
        .candidates
        .iter()
        .map(|c| c.kind())
        .filter(|k| Some(*k) != current)
        .collect();
    if others.is_empty() {
        return None;
    }
    let label = format!(
        "also: {}",
        others
            .iter()
            .map(|k| k.label())
            .collect::<Vec<_>>()
            .join(", ")
    );
    let cluster = view.cluster.clone();
    Some(
        dropdown_button("flows-other-backends", label, None, colors)
            .flex_none()
            .dropdown_menu(move |mut menu, _, _| {
                for kind in &others {
                    let cluster = cluster.clone();
                    let kind = *kind;
                    menu = menu.item(
                        PopupMenuItem::new(format!("Use {}", kind.label())).on_click(
                            move |_, _, cx| {
                                FlowService::use_backend(&cluster, kind, cx);
                            },
                        ),
                    );
                }
                menu
            })
            .into_any_element(),
    )
}

/// `● live · 184 flows/s`, `paused · 1,204 new`, `reconnecting…`.
pub(super) fn live_chip(
    view: &NetworkFlowsView,
    state: &FlowState,
    colors: &Colors,
    cx: &mut Context<NetworkFlowsView>,
) -> Option<AnyElement> {
    if !matches!(state, FlowState::Ready { .. }) {
        return None;
    }
    let (status, rate, caught_up) = super::stream_status(view, cx)?;
    let waiting = view.rows.pending.len();
    let (indicator, tooltip): (LiveIndicator, Option<String>) = if view.paused {
        (
            LiveIndicator::new(false).detail(format!("{} new", widgets::count(waiting))),
            None,
        )
    } else if waiting > 0 {
        (
            LiveIndicator::new(true).detail(format!("{} new above", widgets::count(waiting))),
            None,
        )
    } else {
        match status {
            StreamStatus::Starting => (LiveIndicator::new(false).label("Starting…"), None),
            StreamStatus::Retrying(err) => (
                LiveIndicator::new(false).label("Reconnecting…"),
                Some(err.to_string()),
            ),
            StreamStatus::Live if !caught_up => {
                (LiveIndicator::new(false).label("Loading history…"), None)
            }
            StreamStatus::Live => {
                let polled =
                    matches!(state, FlowState::Ready { capabilities, .. } if !capabilities.live);
                let rate = if rate >= 10.0 {
                    format!("{rate:.0}")
                } else {
                    format!("{rate:.1}")
                };
                (
                    LiveIndicator::new(true)
                        .label(if polled { "Polling" } else { "Live" })
                        .detail(format!("{rate} flows/s")),
                    None,
                )
            }
        }
    };
    // The source (`Hubble Relay kube-system/hubble-relay · v1.20.2`) lives in the tooltip.
    let (_, source, via) = backend_summary(state, colors);
    let tooltip = Some(match tooltip {
        Some(error) => format!("{source}\n{via}\n{error}"),
        None => format!("{source}\n{via}"),
    });
    let weak = cx.entity().downgrade();
    let clickable = view.paused || waiting > 0;
    Some(
        div()
            .id("flows-live")
            .flex_none()
            .child(indicator)
            .when(clickable, |this| {
                this.cursor_pointer().on_click(move |_, _, cx| {
                    weak.update(cx, |this, cx| this.show_newest(cx)).ok();
                })
            })
            .when_some(tooltip, |this, tooltip| {
                let tooltip: SharedString = tooltip.into();
                this.tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx)
                })
            })
            .into_any_element(),
    )
}

/// The "…" menu: look again, connect again, copy the filter.
pub(super) fn more_menu(
    view: &NetworkFlowsView,
    colors: &Colors,
    cx: &mut Context<NetworkFlowsView>,
) -> AnyElement {
    let cluster = view.cluster.clone();
    // A narrow pane has no room for the time range in the header: it's here instead.
    let windows = view.narrow.then(|| (view.window, cx.entity().downgrade()));
    let dropped_first = view.dropped_first;
    let order = cx.entity().downgrade();
    dropdown_button("flows-more", "More", None, colors)
        .flex_none()
        .dropdown_menu(move |menu, _, _| {
            let look = cluster.clone();
            let again = cluster.clone();
            let order = order.clone();
            let mut menu = menu
                .item(
                    PopupMenuItem::new("Dropped flows first")
                        .checked(dropped_first)
                        .on_click(move |_, _, cx| {
                            order
                                .update(cx, |this, cx| {
                                    this.dropped_first = !this.dropped_first;
                                    cx.notify();
                                })
                                .ok();
                        }),
                )
                .separator();
            if let Some((current, weak)) = &windows {
                for range in kubyl_charts::TimeRange::ALL {
                    let weak = weak.clone();
                    menu = menu.item(
                        PopupMenuItem::new(format!("Last {}", range.label()))
                            .checked(range == *current)
                            .on_click(move |_, _, cx| {
                                weak.update(cx, |this, cx| this.set_window(range, cx)).ok();
                            }),
                    );
                }
                menu = menu.separator();
            }
            menu.item(PopupMenuItem::new("Look for a flow source again").on_click(
                move |_, _, cx| {
                    if let Some(service) = FlowService::global(cx) {
                        service.update(cx, |s, cx| s.redetect(&look, cx));
                    }
                },
            ))
            .item(
                PopupMenuItem::new("Connect again").on_click(move |_, _, cx| {
                    if let Some(service) = FlowService::global(cx) {
                        service.update(cx, |s, cx| s.reconnect(&again, cx));
                    }
                }),
            )
        })
        .into_any_element()
}
