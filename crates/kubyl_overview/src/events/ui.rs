//! Pieces shared by the Events dock panel and the Events view.

use std::rc::Rc;

use gpui::{AnyElement, App, Entity, FontWeight, IntoElement, Window, div, prelude::*};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use jiff::Timestamp;
use kubyl_core::actions::OpenView;
use kubyl_core::{Tone, ViewKind, ViewRequest};
use kubyl_kube::ConnectionManager;
use kubyl_resources::format::{human_duration, seconds_since};
use kubyl_ui::{
    Colors, FilterChip, Icon, IconButton, IconName, LiveIndicator, StatusPill, dropdown_button,
    fonts, h_flex, sizes, u, v_flex,
};

use super::feed::{EventsFeed, FeedStatus, object_ref};
use super::model::{EventRow, Filter};

/// Called with the chosen type filter (`Some(true)`: warnings only).
pub type OnType = Rc<dyn Fn(Option<bool>, &mut Window, &mut App)>;
/// Called with the chosen namespace (`None`: all).
pub type OnNamespace = Rc<dyn Fn(Option<String>, &mut Window, &mut App)>;

/// `12s`, `4m`, `2d`.
pub fn age(row: &EventRow, now: Timestamp) -> String {
    row.last
        .map(|t| human_duration(seconds_since(t, now)))
        .unwrap_or_default()
}

/// Events sent to the agent at most.
const ASK_ROWS: usize = 60;

/// Asks the agent (phase 21) about the events the filter shows, newest first.
pub fn ask_button(feed: &Entity<EventsFeed>, filter: &Filter, cx: &App) -> impl IntoElement {
    let feed = feed.read(cx);
    let cluster = feed.cluster().cloned();
    let rows: Vec<EventRow> = feed
        .rows()
        .iter()
        .filter(|r| filter.matches(r))
        .take(ASK_ROWS)
        .cloned()
        .collect();
    let namespace = feed.namespace().map(str::to_string);
    div()
        .id("events-ask-tooltip")
        .tooltip(|window, cx| {
            gpui_component::tooltip::Tooltip::new("Ask the agent about these events")
                .build(window, cx)
        })
        .child(
            IconButton::new("events-ask", IconName::Zap)
                .icon_size(12.0)
                .on_click(move |_, window, cx| {
                    let Some(cluster) = cluster.clone() else {
                        return;
                    };
                    let scope = namespace.clone().unwrap_or_else(|| "all namespaces".into());
                    window.dispatch_action(
                        Box::new(kubyl_core::actions::AskAgent {
                            cluster,
                            label: format!("{} events · {scope}", rows.len()),
                            uri: format!("kubyl://events/{scope}"),
                            text: ask_text(&rows, &scope, Timestamp::now()),
                        }),
                        cx,
                    );
                }),
        )
}

/// The events as lines for the agent: age, type, reason, object, count, message.
pub fn ask_text(rows: &[EventRow], scope: &str, now: Timestamp) -> String {
    let mut text = format!("Kubernetes events in {scope}, newest first:\n");
    for row in rows {
        let object = match &row.namespace {
            Some(ns) => format!("{ns}/{}", row.object()),
            None => row.object(),
        };
        text.push_str(&format!(
            "{} ago  {}  {}  {object}  x{}  {}\n",
            age(row, now),
            if row.warning { "Warning" } else { "Normal" },
            row.reason,
            row.count,
            row.message
        ));
    }
    if rows.is_empty() {
        text.push_str("(none)\n");
    }
    text
}

/// `● Live`, `● Paused · 3 new`, `Loading…`; a red status pill when the stream is down.
pub fn live_indicator(status: &FeedStatus) -> AnyElement {
    match status {
        FeedStatus::Live => LiveIndicator::new(true).into_any_element(),
        FeedStatus::Paused { new: 0 } => LiveIndicator::new(false).into_any_element(),
        FeedStatus::Paused { new } => LiveIndicator::new(false)
            .detail(format!("{new} new"))
            .into_any_element(),
        FeedStatus::Loading => LiveIndicator::new(false)
            .label("Loading…")
            .into_any_element(),
        FeedStatus::NoCluster => LiveIndicator::new(false)
            .label("No cluster")
            .into_any_element(),
        FeedStatus::Forbidden => StatusPill::new("Forbidden", Tone::Bad).into_any_element(),
        FeedStatus::Error(_) => StatusPill::new("Reconnecting", Tone::Bad).into_any_element(),
    }
}

/// The pause/resume button.
pub fn pause_button(feed: &Entity<EventsFeed>, cx: &App) -> impl IntoElement {
    let paused = feed.read(cx).is_paused();
    let feed = feed.clone();
    IconButton::new(
        "events-pause",
        if paused {
            IconName::Play
        } else {
            IconName::Pause
        },
    )
    .icon_size(12.0)
    .toggled(paused)
    .on_click(move |_, _, cx| feed.update(cx, |feed, cx| feed.set_paused(!paused, cx)))
}

/// `Warning 23` · `Normal 212` filter chips. Clicking one shows only that type; clicking it
/// again shows both.
pub fn type_chips(
    rows: &[EventRow],
    filter: &Filter,
    on_change: OnType,
    colors: &Colors,
) -> impl IntoElement {
    let (warnings, normals) = super::model::counts(rows);
    let chip = |id: &'static str, label: &'static str, count: usize, value: bool, alert| {
        let selected = filter.warnings == Some(value);
        // Zero-count chips hide unless selected (one rule in every view bar).
        if count == 0 && !selected {
            return None;
        }
        let on_change = on_change.clone();
        Some(
            FilterChip::new(id, label)
                .count(count)
                .alert(alert)
                .selected(selected)
                .on_click(move |_, window, cx| {
                    on_change((!selected).then_some(value), window, cx);
                }),
        )
    };
    h_flex()
        .flex_none()
        .gap(u(6.0))
        .children(chip(
            "chip-warnings",
            "Warning",
            warnings,
            true,
            (warnings > 0).then_some(colors.yellow),
        ))
        .children(chip("chip-normal", "Normal", normals, false, None))
}

/// The namespace picker's label length; longer names end in `…`.
const PICKER_CHARS: usize = 18;

/// `text` cut to `max_chars`, ending in `…`.
fn truncate_end(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// `payments/payment-gat…8557-7rmb6`: cut in the middle to the row's width, so the end (where
/// generated names differ) stays visible. One `…`, right against both halves.
pub fn middle_truncated(text: &str) -> gpui::Div {
    div()
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis_middle()
        .child(text.to_string())
}

/// `All namespaces ⌄`: picks the namespace of the stream.
pub fn namespace_chip(
    feed: &Entity<EventsFeed>,
    on_pick: OnNamespace,
    colors: &Colors,
    cx: &App,
) -> impl IntoElement {
    let feed = feed.read(cx);
    let current = feed.namespace().map(str::to_string);
    let available = feed
        .cluster()
        .and_then(|c| ConnectionManager::try_global(cx).map(|m| m.read(cx).namespaces(c).names))
        .unwrap_or_default();
    let label = match &current {
        Some(namespace) => truncate_end(namespace, PICKER_CHARS),
        None => "All namespaces".into(),
    };
    dropdown_button("events-namespace", label, None, colors)
        .flex_none()
        .dropdown_menu(move |menu, _, _| {
            let mut menu = menu.max_h(gpui::px(420.0)).scrollable(true);
            let pick = on_pick.clone();
            menu = menu
                .item(
                    PopupMenuItem::new("All namespaces")
                        .checked(current.is_none())
                        .on_click(move |_, window, cx| pick(None, window, cx)),
                )
                .separator();
            for namespace in &available {
                let pick = on_pick.clone();
                let ns = namespace.clone();
                menu = menu.item(
                    PopupMenuItem::new(namespace.clone())
                        .checked(current.as_deref() == Some(namespace.as_str()))
                        .on_click(move |_, window, cx| pick(Some(ns.clone()), window, cx)),
                );
            }
            menu
        })
}

/// Opens the object an event is about in a Details tab.
pub fn open_object(row: &EventRow, feed: &Entity<EventsFeed>, window: &mut Window, cx: &mut App) {
    let Some(cluster) = feed.read(cx).cluster().cloned() else {
        return;
    };
    if let Some(target) = object_ref(row, &cluster, cx) {
        window.dispatch_action(
            Box::new(OpenView(ViewRequest::for_resource(
                ViewKind::Details,
                target,
            ))),
            cx,
        );
    }
}

/// One event in the dock (`.ev`, mockup 02): age, icon, kind with the object (a link) and the
/// colored reason, then the message.
pub fn event_item(
    index: usize,
    row: &EventRow,
    feed: &Entity<EventsFeed>,
    now: Timestamp,
    colors: &Colors,
) -> impl IntoElement {
    let open_row = row.clone();
    let feed = feed.clone();
    let object = match &row.namespace {
        Some(ns) => format!("{ns}/{}", row.name),
        None => row.name.to_string(),
    };
    h_flex()
        .items_start()
        .gap(u(6.0))
        .mx(u(8.0))
        .px(u(8.0))
        .py(u(7.0))
        .rounded(u(sizes::RADIUS))
        .text_size(u(12.0))
        .hover(|this| this.bg(colors.hover))
        .child(
            div()
                .flex_none()
                // `4m33s` never touches the icon.
                .w(u(44.0))
                .pt(u(1.0))
                .whitespace_nowrap()
                .text_size(u(11.0))
                .text_color(colors.text_faint)
                .child(age(row, now)),
        )
        .child(
            div()
                .flex_none()
                .w(u(18.0))
                .pt(u(2.0))
                .child(if row.warning {
                    Icon::new(IconName::TriangleAlert)
                        .size(12.0)
                        .color(colors.yellow)
                } else {
                    Icon::new(IconName::Check)
                        .size(12.0)
                        .color(colors.text_faint)
                }),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                // The kind and the reason on one line, the object's name on its own line.
                .child(
                    h_flex()
                        .min_w_0()
                        .items_baseline()
                        .gap_x(u(5.0))
                        .child(
                            div()
                                .flex_none()
                                .text_color(colors.text_faint)
                                .child(row.kind.clone()),
                        )
                        // The reason takes the free space before `×N`, so it is cut (with
                        // one `…`) only when the row is really full.
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if row.warning {
                                    colors.yellow
                                } else {
                                    colors.text_muted
                                })
                                .child(row.reason.clone()),
                        )
                        .when(row.count > 1, |this| {
                            this.child(
                                div()
                                    .flex_none()
                                    .text_size(u(11.0))
                                    .text_color(colors.text_faint)
                                    .child(format!("×{}", row.count)),
                            )
                        })
                        .when(row.derived, |this| {
                            this.child(
                                div()
                                    .flex_none()
                                    .text_size(u(10.5))
                                    .text_color(colors.text_faint)
                                    .child("pod status"),
                            )
                        }),
                )
                .child(
                    div()
                        .id(("event-object", index))
                        .min_w_0()
                        .cursor_pointer()
                        .font_family(fonts::MONO)
                        .text_size(u(11.5))
                        .hover(|this| this.text_color(colors.accent).underline())
                        // Generated names differ at the end: cut in the middle.
                        .child(middle_truncated(&object))
                        .on_click(move |_, window, cx| open_object(&open_row, &feed, window, cx)),
                )
                .child(
                    div()
                        .mt(u(1.0))
                        .text_size(u(11.5))
                        .line_height(u(16.0))
                        .line_clamp(2)
                        .text_ellipsis()
                        .text_color(colors.text_faint)
                        .child(row.message.clone()),
                ),
        )
}

/// A time group heading in the event list (`.evh`): `Last 15 minutes`, `Earlier`.
pub fn group_heading(label: &'static str, colors: &Colors) -> impl IntoElement {
    div()
        .px(u(16.0))
        .pt(u(10.0))
        .pb(u(6.0))
        .text_size(u(11.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(colors.text_faint)
        .child(label)
}
