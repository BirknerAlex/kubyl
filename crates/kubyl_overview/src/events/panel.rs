//! The right-dock Events panel (board 4): the live stream of the active cluster.

use std::rc::Rc;

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable, IntoElement, Render,
    SharedString, Subscription, Window, div, prelude::*,
};
use kubyl_core::{ActiveContext, DockPanel, DockPosition, TabHandle, TabView};
use kubyl_resources::format::seconds_since;
use kubyl_ui::{ActiveColors, IconName, h_flex, u, v_flex};

use super::feed::EventsFeed;
use super::model::Filter;
use super::ui;

/// Id of the panel, for `ActivateDockPanel`.
pub const PANEL_ID: &str = "events";
/// Rows rendered at most (the Events view shows everything).
const MAX_ROWS: usize = 200;
/// Events newer than this go under "Last 15 minutes".
const RECENT_SECONDS: i64 = 15 * 60;

pub struct EventsDock;

impl DockPanel for EventsDock {
    fn id(&self) -> &'static str {
        PANEL_ID
    }

    fn position(&self) -> DockPosition {
        DockPosition::Right
    }

    fn order(&self) -> i32 {
        10
    }

    fn build(&self, _: &mut Window, cx: &mut App) -> Box<dyn TabHandle> {
        Box::new(cx.new(EventsPanel::new))
    }
}

pub struct EventsPanel {
    feed: Entity<EventsFeed>,
    filter: Filter,
    /// Namespace picked in the chip (`Some(None)` = all); `None` follows the active namespace.
    picked: Option<Option<String>>,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventsPanel {
    fn new(cx: &mut Context<Self>) -> Self {
        let feed = cx.new(EventsFeed::new);
        let subscriptions = vec![
            cx.observe(&feed, |_, _, cx| cx.notify()),
            cx.observe_global::<ActiveContext>(|this, cx| this.follow(cx)),
        ];
        let mut this = Self {
            feed,
            // Warnings only by default (mockup 02); the chips switch to all or normal.
            filter: Filter {
                warnings: Some(true),
                ..Filter::default()
            },
            picked: None,
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        };
        this.follow(cx);
        this
    }

    /// Follows the active cluster (and namespace, unless one was picked in the chip).
    fn follow(&mut self, cx: &mut Context<Self>) {
        let active = ActiveContext::global(cx).clone();
        let cluster = active.cluster.map(|c| c.id);
        if cluster.as_ref() != self.feed.read(cx).cluster() {
            self.picked = None;
        }
        let namespace = match &self.picked {
            Some(picked) => picked.clone(),
            None => active.namespace.map(|n| n.to_string()),
        };
        self.feed
            .update(cx, |feed, cx| feed.set_scope(cluster, namespace, cx));
    }
}

impl Focusable for EventsPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TabView for EventsPanel {
    fn tab_title(&self, _: &App) -> SharedString {
        "Events".into()
    }

    fn tab_icon(&self, _: &App) -> Option<SharedString> {
        Some(IconName::Bell.path())
    }
}

impl Render for EventsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let feed = self.feed.read(cx);
        let rows = feed.rows();
        let status = feed.status(cx);
        let now = jiff::Timestamp::now();
        let weak = cx.weak_entity();
        let on_type = {
            let weak = weak.clone();
            Rc::new(move |value: Option<bool>, _: &mut Window, cx: &mut App| {
                weak.update(cx, |this, cx| {
                    this.filter.warnings = value;
                    cx.notify();
                })
                .ok();
            })
        };
        let on_namespace = Rc::new(move |ns: Option<String>, _: &mut Window, cx: &mut App| {
            weak.update(cx, |this, cx| {
                this.picked = Some(ns);
                this.follow(cx);
            })
            .ok();
        });
        // Grouped by time like the mockup: the last 15 minutes, then earlier.
        let mut visible: Vec<AnyElement> = Vec::new();
        let mut group = None;
        for (i, row) in rows
            .iter()
            .filter(|r| self.filter.matches(r))
            .take(MAX_ROWS)
            .enumerate()
        {
            let recent = row
                .last
                .is_some_and(|t| seconds_since(t, now) < RECENT_SECONDS);
            if group != Some(recent) {
                group = Some(recent);
                let label = if recent { "Last 15 minutes" } else { "Earlier" };
                visible.push(ui::group_heading(label, &colors).into_any_element());
            }
            visible.push(ui::event_item(i, row, &self.feed, now, &colors).into_any_element());
        }
        let empty = visible.is_empty();
        v_flex()
            .track_focus(&self.focus)
            .size_full()
            .text_color(colors.text)
            .child(
                h_flex()
                    .flex_none()
                    .gap(u(4.0))
                    .px(u(14.0))
                    .py(u(8.0))
                    .border_b_1()
                    .border_color(colors.border_variant)
                    // The chips give way first (they scroll); the namespace picker, the stream
                    // controls and Live keep their size and stay last.
                    .child(
                        h_flex()
                            .id("events-filters")
                            .flex_1()
                            .min_w_0()
                            .gap(u(4.0))
                            .overflow_x_scroll()
                            .child(ui::type_chips(&rows, &self.filter, on_type, &colors)),
                    )
                    .child(ui::namespace_chip(&self.feed, on_namespace, &colors, cx))
                    .child(
                        h_flex()
                            .flex_none()
                            .gap(u(4.0))
                            .child(ui::ask_button(&self.feed, &self.filter, cx))
                            .child(ui::pause_button(&self.feed, cx))
                            .child(ui::live_indicator(&status)),
                    ),
            )
            .child(
                div()
                    .id("events-stream")
                    .flex_1()
                    .min_h_0()
                    .py(u(4.0))
                    .overflow_y_scroll()
                    .children(visible)
                    // An inline empty: one centred 12 px text-3 line.
                    .when(empty, |this| {
                        this.child(
                            div()
                                .w_full()
                                .py(u(16.0))
                                .text_center()
                                .text_size(u(12.0))
                                .text_color(colors.text_dim)
                                .child(if self.filter.warnings == Some(true) {
                                    "No warnings"
                                } else {
                                    "No events"
                                }),
                        )
                    }),
            )
    }
}
