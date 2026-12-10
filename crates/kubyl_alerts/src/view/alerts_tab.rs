//! The Alerts tab: filter chips, the alerts as card rows grouped by severity, and the details
//! pane.

use gpui::{
    AnyElement, App, Context, Focusable as _, FontWeight, IntoElement, SharedString, Window, div,
    list, prelude::*, px,
};
use gpui_component::input::Input;
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use jiff::Timestamp;
use kubyl_core::ClusterId;
use kubyl_ui::{
    ActiveColors, Chip, Colors, EmptyState, FilterChip, Icon, IconName, StatusPill,
    dropdown_button, filter_field, fonts, h_flex, kv_link, u, v_flex, vsep,
};

use super::rows::{self, Row, SEVERITY_CHIPS, STATE_CHIPS};
use super::widgets::{self, severity_color};
use super::{AlertsView, states};
use crate::merge::Heartbeat;
use crate::model::{Alert, AlertState, TargetKind};
use crate::settings::GroupBy;

pub(crate) fn target_icon(kind: TargetKind) -> IconName {
    match kind {
        TargetKind::Pod => IconName::Box,
        TargetKind::Deployment | TargetKind::ReplicaSet => IconName::Layers,
        TargetKind::StatefulSet | TargetKind::DaemonSet => IconName::Database,
        TargetKind::Job | TargetKind::CronJob => IconName::Play,
        TargetKind::HorizontalPodAutoscaler => IconName::Activity,
        TargetKind::PersistentVolumeClaim => IconName::HardDrive,
        TargetKind::Node => IconName::Server,
        TargetKind::ClusterOperator => IconName::Blocks,
        TargetKind::Service => IconName::Network,
        TargetKind::Namespace => IconName::Folder,
    }
}

impl AlertsView {
    pub(crate) fn render_alerts_tab(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let Some(blocking) = self.blocking_state(cx) {
            return self.render_blocking(blocking, cx);
        }
        let colors = cx.colors().clone();
        let filters = self.render_filters(window, cx);
        let all_clear = self.alerts.iter().all(|a| a.state == AlertState::Resolved)
            && self.filters.is_empty()
            && self.cluster.is_some();
        let body = if all_clear {
            self.render_all_clear(cx)
        } else if self.rows.is_empty() {
            EmptyState::new(if self.alerts.is_empty() {
                "No alerts."
            } else {
                "No alerts match the filters."
            })
            .into_any_element()
        } else {
            v_flex()
                .flex_1()
                .min_h_0()
                .border_t_1()
                .border_color(colors.border_variant)
                .child(
                    list(
                        self.list.clone(),
                        cx.processor(|this, index: usize, _, cx| this.render_row(index, cx)),
                    )
                    .flex_1(),
                )
                .into_any_element()
        };
        let problems = self.render_cluster_problems(cx);
        let details = (self.details_open && !all_clear)
            .then(|| self.selected_entry())
            .flatten()
            .map(|entry| self.render_details(entry, window, cx));
        v_flex()
            .size_full()
            .when(!all_clear, |this| this.child(filters))
            .child(
                self.focus_area()
                    .items_start()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(body)
                            .children(problems),
                    )
                    .children(details),
            )
            .into_any_element()
    }

    /// The Alertmanager's health in the view bar: the heartbeat, rules that fail, staleness.
    pub(crate) fn render_status(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.colors().clone();
        let now = Timestamp::now();
        let mut right: Vec<AnyElement> = Vec::new();
        if let Some(cluster) = &self.cluster
            && let Some(state) = self.state(cluster, cx)
        {
            if let Some(heartbeat) = &state.heartbeat {
                right.push(heartbeat_line(heartbeat, now, &colors, false));
            }
            let failing = state.failing_rules();
            if failing > 0 {
                right.push(
                    h_flex()
                        .gap(u(5.0))
                        .text_color(colors.red)
                        .child(Icon::new(IconName::CircleX).size(12.0).color(colors.red))
                        .child(format!(
                            "{failing} rule{} fail{} to evaluate",
                            if failing == 1 { "" } else { "s" },
                            if failing == 1 { "s" } else { "" }
                        ))
                        .into_any_element(),
                );
            }
            let stale = state.error.clone();
            let checked = state
                .checked_at
                .map(|t| format!("checked {} ago", widgets::ago(Some(t), now)));
            match stale {
                Some(error) => {
                    let tooltip = error.clone();
                    right.push(
                        h_flex()
                            .id("alerts-stale")
                            .gap(u(5.0))
                            .text_color(colors.yellow)
                            .child(
                                Icon::new(IconName::TriangleAlert)
                                    .size(12.0)
                                    .color(colors.yellow),
                            )
                            .child(format!(
                                "stale{}",
                                checked
                                    .as_ref()
                                    .map(|c| format!(" · {c}"))
                                    .unwrap_or_default()
                            ))
                            .tooltip(move |window, cx| {
                                gpui_component::tooltip::Tooltip::new(tooltip.clone())
                                    .build(window, cx)
                            })
                            .into_any_element(),
                    );
                }
                None => {
                    if let Some(checked) = checked {
                        right.push(
                            div()
                                .text_color(colors.text_dim)
                                .child(checked)
                                .into_any_element(),
                        );
                    }
                }
            }
        }
        h_flex()
            .flex_none()
            .gap(u(14.0))
            .text_size(u(11.5))
            .whitespace_nowrap()
            .children(right)
            .into_any_element()
    }

    fn render_filters(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.colors().clone();
        let counts = rows::chip_counts(&self.alerts, &self.filters);
        let focused = self
            .filter_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        let error = self.filters.query.error().map(str::to_string);
        // The object filter sits in the field as a token (`.tok`).
        let token = self.filters.object.as_ref().map(|object| {
            h_flex()
                .id("alerts-object-filter")
                .flex_none()
                .h(u(20.0))
                .px(u(6.0))
                .gap(u(4.0))
                .rounded(u(5.0))
                .bg(colors.accent_soft)
                .text_color(colors.accent)
                .cursor_pointer()
                .child(object.label())
                .child(Icon::new(IconName::X).size(10.0).color(colors.accent))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.filters.object = None;
                    this.rebuild(cx);
                }))
        });
        let input = filter_field(focused, &colors)
            .id("alerts-filter")
            .min_w(u(180.0))
            .when(error.is_some(), |this| this.border_color(colors.red))
            .children(token)
            .child(
                div().flex_1().min_w_0().text_color(colors.text).child(
                    Input::new(&self.filter_input)
                        .appearance(false)
                        .text_size(u(12.5)),
                ),
            )
            .when_some(error, |this, error| {
                let error: SharedString = error.into();
                this.tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(error.clone()).build(window, cx)
                })
            });
        let chip = |id: SharedString,
                    label: String,
                    count: usize,
                    swatch: Option<gpui::Hsla>,
                    selected: bool| {
            FilterChip::new(id, label)
                .count(count)
                .when_some(swatch, |this, color| this.dot(color))
                .selected(selected)
        };
        let mut row = h_flex()
            .flex_none()
            .min_h(u(44.0))
            .py(u(8.0))
            .px(u(14.0))
            .gap(u(6.0))
            .flex_wrap();
        for key in STATE_CHIPS {
            let count = counts.states.get(key).copied().unwrap_or(0);
            let selected = self.filters.states.contains(key);
            if count == 0 && !selected {
                continue;
            }
            row = row.child(
                chip(
                    format!("state-chip-{key}").into(),
                    capitalize(key),
                    count,
                    None,
                    selected,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.filters.states.remove(key) {
                        this.filters.states.insert(key.to_string());
                    }
                    this.save_options(cx);
                    this.rebuild(cx);
                })),
            );
        }
        row = row.child(vsep(&colors));
        for key in SEVERITY_CHIPS {
            let count = counts.severities.get(key).copied().unwrap_or(0);
            let selected = self.filters.severities.contains(key);
            if count == 0 && !selected {
                continue;
            }
            let severity = crate::model::Severity::from_value(key, &Default::default());
            let label = capitalize(key);
            row = row.child(
                chip(
                    format!("sev-chip-{key}").into(),
                    label,
                    count,
                    Some(severity_color(&severity, &colors)),
                    selected,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.filters.severities.remove(key) {
                        this.filters.severities.insert(key.to_string());
                    }
                    this.save_options(cx);
                    this.rebuild(cx);
                })),
            );
        }
        row.child(vsep(&colors))
            .child(input)
            .child(self.namespace_menu(cx))
            .child(self.receiver_menu(cx))
            .child(self.group_menu(cx))
            .into_any_element()
    }

    fn namespace_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.colors().clone();
        let mut namespaces: Vec<String> = self
            .alerts
            .iter()
            .filter_map(|a| a.namespace().map(str::to_string))
            .collect();
        namespaces.sort();
        namespaces.dedup();
        let current = self.filters.namespace.clone();
        let title = match &current {
            None => "All namespaces".to_string(),
            Some(ns) if ns.is_empty() => "Cluster".to_string(),
            Some(ns) => ns.clone(),
        };
        let active_ns = kubyl_core::ActiveContext::global(cx)
            .namespace
            .as_ref()
            .map(|n| n.to_string());
        let weak = cx.entity().downgrade();
        dropdown_button("alerts-namespace", title, None, &colors)
            .flex_none()
            .dropdown_menu(move |menu, _, _| {
                let mut menu = menu.max_h(px(420.0)).scrollable(true);
                let pick = |value: Option<String>, follow: bool| {
                    let weak = weak.clone();
                    move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                        let value = value.clone();
                        weak.update(cx, |this, cx| {
                            this.filters.namespace = value;
                            this.options.active_namespace_only = follow;
                            this.save_options(cx);
                            this.rebuild(cx);
                        })
                        .ok();
                    }
                };
                menu = menu.item(
                    PopupMenuItem::new("All namespaces")
                        .checked(current.is_none())
                        .on_click(pick(None, false)),
                );
                if let Some(active) = &active_ns {
                    menu = menu.item(
                        PopupMenuItem::new(format!("The active namespace ({active})"))
                            .on_click(pick(Some(active.clone()), true)),
                    );
                }
                menu = menu.item(
                    PopupMenuItem::new("Cluster (no namespace)")
                        .checked(current.as_deref() == Some(""))
                        .on_click(pick(Some(String::new()), false)),
                );
                menu = menu.separator();
                for ns in &namespaces {
                    menu = menu.item(
                        PopupMenuItem::new(ns.clone())
                            .checked(current.as_deref() == Some(ns.as_str()))
                            .on_click(pick(Some(ns.clone()), false)),
                    );
                }
                menu
            })
            .into_any_element()
    }

    fn receiver_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.colors().clone();
        let mut receivers: Vec<String> = self
            .alerts
            .iter()
            .flat_map(|a| a.receivers.iter().cloned())
            .collect();
        receivers.sort();
        receivers.dedup();
        let current = self.filters.receiver.clone();
        if receivers.is_empty() && current.is_none() {
            return div().into_any_element();
        }
        let title = current
            .clone()
            .map(|r| format!("Receiver: {r}"))
            .unwrap_or_else(|| "All receivers".into());
        let weak = cx.entity().downgrade();
        dropdown_button("alerts-receiver", title, None, &colors)
            .flex_none()
            .dropdown_menu(move |menu, _, _| {
                let pick = |value: Option<String>| {
                    let weak = weak.clone();
                    move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                        let value = value.clone();
                        weak.update(cx, |this, cx| {
                            this.filters.receiver = value;
                            this.rebuild(cx);
                        })
                        .ok();
                    }
                };
                let mut menu = menu
                    .item(
                        PopupMenuItem::new("All receivers")
                            .checked(current.is_none())
                            .on_click(pick(None)),
                    )
                    .separator();
                for receiver in &receivers {
                    menu = menu.item(
                        PopupMenuItem::new(receiver.clone())
                            .checked(current.as_deref() == Some(receiver.as_str()))
                            .on_click(pick(Some(receiver.clone()))),
                    );
                }
                menu
            })
            .into_any_element()
    }

    fn group_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.colors().clone();
        let current = self.options.group_by;
        let weak = cx.entity().downgrade();
        dropdown_button(
            "alerts-group",
            format!("Group by: {}", current.label()),
            None,
            &colors,
        )
        .flex_none()
        .dropdown_menu(move |mut menu, _, _| {
            for by in GroupBy::ALL {
                let weak = weak.clone();
                menu = menu.item(
                    PopupMenuItem::new(capitalize(by.label()))
                        .checked(by == current)
                        .on_click(move |_, _, cx| {
                            weak.update(cx, |this, cx| {
                                this.options.group_by = by;
                                this.save_options(cx);
                                this.rebuild(cx);
                            })
                            .ok();
                        }),
                );
            }
            menu
        })
        .into_any_element()
    }

    /// A header row (group, suppressed, resolved): 32 px on the raised surface (`.agh`).
    fn header_row(id: impl Into<gpui::ElementId>, colors: &Colors) -> gpui::Stateful<gpui::Div> {
        h_flex()
            .id(id)
            .w_full()
            .flex_none()
            .h(u(32.0))
            .pl(u(10.0))
            .pr(u(18.0))
            .gap(u(8.0))
            .bg(colors.surface)
            .border_b_1()
            .border_color(colors.border_variant)
            .text_size(u(12.0))
            .whitespace_nowrap()
            .overflow_hidden()
    }

    fn render_row(&mut self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.colors().clone();
        let selected = self.selected_index();
        let now = Timestamp::now();
        let Some(row) = self.rows.get(index).cloned() else {
            return div().into_any_element();
        };
        match row {
            Row::Group {
                key,
                label,
                count,
                severity,
                oldest,
                collapsed,
            } => Self::header_row(("alert-group", index), &colors)
                .cursor_pointer()
                .hover(|s| s.bg(colors.hover))
                .child(
                    Icon::new(if collapsed {
                        IconName::ChevronRight
                    } else {
                        IconName::ChevronDown
                    })
                    .size(12.0)
                    .color(colors.text_faint),
                )
                .child(widgets::severity_square(
                    severity_color(&severity, &colors),
                    9.0,
                ))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(capitalize(&label)),
                )
                .child(div().text_color(colors.text_faint).child(count.to_string()))
                .child(div().flex_1())
                .when_some(oldest, |this, oldest| {
                    this.child(
                        div()
                            .text_color(colors.text_faint)
                            .child(format!("oldest {}", widgets::ago(Some(oldest), now))),
                    )
                })
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_group(&key, cx)))
                .into_any_element(),
            Row::Suppressed {
                silenced,
                inhibited,
            } => {
                let mut text = format!("{silenced} silenced");
                if inhibited > 0 {
                    text.push_str(&format!(" · {inhibited} inhibited"));
                }
                Self::header_row(("alert-suppressed", index), &colors)
                    .text_color(colors.text_muted)
                    .child(Icon::new(IconName::BellOff).size(12.0))
                    .child(text)
                    .child(kv_link("show-suppressed", "Show", &colors, {
                        let weak = cx.entity().downgrade();
                        move |_, _, cx| {
                            weak.update(cx, |this, cx| {
                                this.filters.show_suppressed = true;
                                this.save_options(cx);
                                this.rebuild(cx);
                            })
                            .ok();
                        }
                    }))
                    .into_any_element()
            }
            Row::ResolvedHeader { count, collapsed } => {
                Self::header_row(("alert-resolved", index), &colors)
                    .cursor_pointer()
                    .hover(|s| s.bg(colors.hover))
                    .text_color(colors.text_muted)
                    .child(
                        Icon::new(if collapsed {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        })
                        .size(12.0)
                        .color(colors.text_faint),
                    )
                    .child(widgets::severity_square(colors.green, 9.0))
                    .child(format!("{count} resolved in the last 15 min"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.resolved_open = !this.resolved_open;
                        this.rebuild(cx);
                    }))
                    .into_any_element()
            }
            Row::Alert {
                index: alert_index,
                resolved,
                nested,
            } => {
                let pair = if resolved {
                    self.resolved
                        .get(alert_index)
                        .cloned()
                        .zip(self.resolved_clusters.get(alert_index).cloned())
                } else {
                    self.alerts
                        .get(alert_index)
                        .cloned()
                        .zip(self.alert_clusters.get(alert_index).cloned())
                };
                let Some((alert, cluster)) = pair else {
                    return div().into_any_element();
                };
                self.render_alert_row(
                    index,
                    &alert,
                    &cluster,
                    resolved,
                    nested,
                    selected == Some(index),
                    now,
                    &colors,
                    cx,
                )
            }
        }
    }

    /// An alert as a card row (mockup `.alr`): severity square, name with its state, the summary,
    /// label chips; since and target on the right.
    #[allow(clippy::too_many_arguments)]
    fn render_alert_row(
        &self,
        index: usize,
        alert: &Alert,
        cluster: &ClusterId,
        resolved: bool,
        nested: bool,
        is_selected: bool,
        now: Timestamp,
        colors: &Colors,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let hover = colors.hover;
        let suppressed = alert.state.suppressed();
        let state_tag: Option<(IconName, String, gpui::Hsla)> = match alert.state {
            AlertState::Silenced => Some((IconName::BellOff, "silenced".into(), colors.text_faint)),
            AlertState::Inhibited => {
                Some((IconName::EyeOff, "inhibited".into(), colors.text_faint))
            }
            AlertState::Pending => Some((IconName::Clock, "pending".into(), colors.yellow)),
            AlertState::Resolved => Some((IconName::CircleCheck, "resolved".into(), colors.green)),
            _ => None,
        };
        let tag = state_tag.map(|(icon, text, color)| {
            let tooltip = self.suppressed_by(alert, cluster, now, cx);
            h_flex()
                .id(SharedString::from(format!("state-{}", alert.fingerprint)))
                .flex_none()
                .h(u(18.0))
                .px(u(6.0))
                .gap(u(4.0))
                .rounded(u(5.0))
                .border_1()
                .border_color(colors.border_variant)
                .text_size(u(11.0))
                .font_weight(FontWeight::NORMAL)
                .text_color(color)
                .child(Icon::new(icon).size(11.0).color(color))
                .child(text)
                .when_some(tooltip, |this, tooltip| {
                    this.tooltip(move |window, cx| {
                        gpui_component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx)
                    })
                })
        });
        let summary = alert.summary().to_string();
        let hidden = ["alertname", "severity"];
        let labels: Vec<Chip> = alert
            .labels
            .iter()
            .filter(|(k, _)| !hidden.contains(&k.as_str()))
            .take(5)
            .map(|(k, v)| Chip::new(format!("{k}={v}")).mono())
            .collect();
        let since = self.cell(alert, cluster, "since", nested, now, colors, cx);
        let side = if self.cluster.is_none() {
            div()
                .max_w(u(160.0))
                .truncate()
                .text_color(colors.text_faint)
                .child(Self::cluster_name(cluster, cx))
                .into_any_element()
        } else {
            self.cell(alert, cluster, "target", nested, now, colors, cx)
        };
        h_flex()
            .id(("alert-row", index))
            .relative()
            .w_full()
            .items_start()
            .gap(u(12.0))
            .pl(u(if nested { 22.0 } else { 10.0 }))
            .pr(u(18.0))
            .py(u(11.0))
            .border_b_1()
            .border_color(colors.border_variant)
            .map(|this| {
                if is_selected {
                    this.bg(colors.accent_soft)
                        .child(widgets::selection_bar(colors))
                } else {
                    this.hover(move |s| s.bg(hover))
                }
            })
            .child(div().mt(u(4.0)).child(widgets::severity_square(
                severity_color(&alert.severity, colors),
                9.0,
            )))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .when(suppressed, |this| this.opacity(0.55))
                    .when(resolved, |this| this.opacity(0.65))
                    .child(
                        h_flex()
                            .gap(u(8.0))
                            .text_size(u(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(div().min_w_0().truncate().child(alert.name.clone()))
                            .children(tag),
                    )
                    .when(!summary.is_empty(), |this| {
                        this.child(
                            div()
                                .mt(u(2.0))
                                .truncate()
                                .text_size(u(12.5))
                                .text_color(colors.text_muted)
                                .child(summary),
                        )
                    })
                    .when(!labels.is_empty(), |this| {
                        this.child(h_flex().mt(u(6.0)).gap(u(5.0)).flex_wrap().children(labels))
                    }),
            )
            .child(
                v_flex()
                    .flex_none()
                    .max_w(u(220.0))
                    .items_end()
                    .gap(u(2.0))
                    .text_size(u(12.0))
                    .child(since)
                    .child(side),
            )
            .on_click(
                cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                    this.focus.focus(window, cx);
                    this.select_row(index, cx);
                    if event.click_count() == 2 {
                        this.details_open = true;
                    }
                }),
            )
            .into_any_element()
    }

    /// "Silenced by alice@example.com: “…” · ends in 2h 51m", or who inhibits it.
    fn suppressed_by(
        &self,
        alert: &Alert,
        cluster: &ClusterId,
        now: Timestamp,
        cx: &App,
    ) -> Option<SharedString> {
        match alert.state {
            AlertState::Silenced => {
                let silences = self
                    .state(cluster, cx)
                    .map(|s| s.silences.clone())
                    .unwrap_or_default();
                let lines: Vec<String> = alert
                    .silenced_by
                    .iter()
                    .map(|id| match silences.iter().find(|s| &s.id == id) {
                        Some(silence) => {
                            let ends = silence
                                .ends_at
                                .map(|t| {
                                    format!(
                                        " · ends in {} ({})",
                                        widgets::short_duration(t.duration_since(now).as_secs()),
                                        widgets::local_and_utc(t)
                                    )
                                })
                                .unwrap_or_default();
                            format!(
                                "Silenced by {}: “{}”{ends}",
                                silence.created_by, silence.comment
                            )
                        }
                        None => format!(
                            "Silenced by silence {}",
                            id.chars().take(8).collect::<String>()
                        ),
                    })
                    .collect();
                Some(if lines.is_empty() {
                    "Firing, but silenced: nobody is notified.".into()
                } else {
                    format!("Firing, but nobody is notified.\n{}", lines.join("\n")).into()
                })
            }
            AlertState::Inhibited => {
                let by: Vec<String> = alert
                    .inhibited_by
                    .iter()
                    .map(|fp| {
                        self.alerts
                            .iter()
                            .find(|a| &a.fingerprint == fp)
                            .map(|a| a.name.clone())
                            .unwrap_or_else(|| fp.clone())
                    })
                    .collect();
                Some(
                    format!(
                        "Firing, but inhibited by {}: nobody is notified.",
                        by.join(", ")
                    )
                    .into(),
                )
            }
            _ => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn cell(
        &self,
        alert: &Alert,
        cluster: &ClusterId,
        column: &str,
        nested: bool,
        now: Timestamp,
        colors: &Colors,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match column {
            "severity" => StatusPill::new(
                alert.severity.label().to_string(),
                widgets::severity_tone(&alert.severity),
            )
            .into_any_element(),
            "cluster" => div()
                .truncate()
                .text_color(colors.text_muted)
                .child(Self::cluster_name(cluster, cx))
                .into_any_element(),
            "alert" => div()
                .truncate()
                .when(nested, |this| this.pl(u(14.0)))
                .font_family(fonts::MONO)
                .text_size(u(12.0))
                .child(alert.name.clone())
                .into_any_element(),
            "state" => {
                let label = widgets::state_label(alert.state, false, colors);
                match self.suppressed_by(alert, cluster, now, cx) {
                    Some(tooltip) => div()
                        .id(SharedString::from(format!("state-{}", alert.fingerprint)))
                        .child(label)
                        .tooltip(move |window, cx| {
                            gpui_component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx)
                        })
                        .into_any_element(),
                    None => label,
                }
            }
            "since" => {
                let (text, at) = if alert.state == AlertState::Resolved {
                    (widgets::ago(alert.ends_at, now), alert.ends_at)
                } else {
                    (widgets::ago(alert.since(), now), alert.since())
                };
                let approx = alert.starts_approx && alert.state != AlertState::Pending;
                let tooltip: Option<SharedString> = at.map(|t| {
                    let mut tip = widgets::local_and_utc(t);
                    if alert.state == AlertState::Resolved {
                        tip = format!("Resolved {tip}");
                    } else if approx {
                        tip.push_str(" · approximate (Prometheus' activeAt plus the rule's for)");
                    }
                    tip.into()
                });
                div()
                    .id(SharedString::from(format!("since-{}", alert.fingerprint)))
                    .font_family(fonts::MONO)
                    .text_size(u(11.5))
                    .text_color(colors.text_muted)
                    .child(if approx { format!("~{text}") } else { text })
                    .when_some(tooltip, |this, tooltip| {
                        this.tooltip(move |window, cx| {
                            gpui_component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx)
                        })
                    })
                    .into_any_element()
            }
            "summary" => div()
                .truncate()
                .text_color(colors.text_muted)
                .child(alert.summary().to_string())
                .into_any_element(),
            "target" => match &alert.target {
                Some(target) => {
                    let open_target = target.clone();
                    let cluster = cluster.clone();
                    h_flex()
                        .min_w_0()
                        .gap(u(5.0))
                        .child(
                            Icon::new(target_icon(target.kind))
                                .size(12.0)
                                .color(colors.accent),
                        )
                        .child(
                            kv_link(
                                SharedString::from(format!("target-{}", alert.fingerprint)),
                                target.name.clone(),
                                colors,
                                move |_, window, cx| {
                                    crate::actions::open_target(
                                        &cluster,
                                        &open_target,
                                        false,
                                        window,
                                        cx,
                                    )
                                },
                            )
                            .font_family(fonts::MONO)
                            .text_size(u(11.5)),
                        )
                        .into_any_element()
                }
                None => div().into_any_element(),
            },
            "namespace" => div()
                .truncate()
                .text_color(colors.text_muted)
                .child(alert.namespace().unwrap_or("—").to_string())
                .into_any_element(),
            "source" => div()
                .truncate()
                .text_color(colors.text_muted)
                .child(alert.source.clone())
                .into_any_element(),
            "receivers" => div()
                .truncate()
                .text_color(colors.text_muted)
                .child(alert.receivers.join(", "))
                .into_any_element(),
            "labels" => {
                let shown = ["alertname", "severity", "namespace"];
                h_flex()
                    .gap(u(4.0))
                    .overflow_hidden()
                    .children(
                        alert
                            .labels
                            .iter()
                            .filter(|(k, _)| !shown.contains(&k.as_str()))
                            .take(4)
                            .map(|(k, v)| Chip::new(format!("{k}={v}")).mono()),
                    )
                    .into_any_element()
            }
            _ => div().into_any_element(),
        }
    }

    fn render_all_clear(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.colors().clone();
        let now = Timestamp::now();
        let Some(cluster) = &self.cluster else {
            return EmptyState::new("No alerts firing.").into_any_element();
        };
        let Some(state) = self.state(cluster, cx) else {
            return EmptyState::new("No alerts firing.").into_any_element();
        };
        let counts = state.counts();
        let mut lines: Vec<AnyElement> = Vec::new();
        if let Some(heartbeat) = &state.heartbeat {
            lines.push(heartbeat_line(heartbeat, now, &colors, true));
        }
        let rules = state.rule_count();
        if rules > 0 {
            let failing = state.failing_rules();
            lines.push(
                div()
                    .text_color(if failing > 0 {
                        colors.red
                    } else {
                        colors.text_muted
                    })
                    .child(if failing > 0 {
                        format!("{rules} alerting rules · {failing} fail to evaluate")
                    } else {
                        format!("{rules} alerting rules evaluate · all healthy")
                    })
                    .into_any_element(),
            );
        }
        let mut quiet = Vec::new();
        if counts.pending > 0 {
            quiet.push(format!("{} pending", counts.pending));
        }
        if counts.silenced > 0 {
            quiet.push(format!("{} silenced", counts.silenced));
        }
        if !quiet.is_empty() {
            lines.push(
                kv_link("all-clear-show", quiet.join(" · "), &colors, {
                    let weak = cx.entity().downgrade();
                    move |_, _, cx| {
                        weak.update(cx, |this, cx| {
                            this.filters.show_suppressed = true;
                            this.filters.states = ["pending", "silenced", "inhibited"]
                                .iter()
                                .map(|s| s.to_string())
                                .collect();
                            this.rebuild(cx);
                        })
                        .ok();
                    }
                })
                .into_any_element(),
            );
        }
        let source = state
            .sources
            .first()
            .map(|s| format!(" · Alertmanager {}", s.label()))
            .or_else(|| state.rules_source.as_ref().map(|r| format!(" · {r}")))
            .unwrap_or_default();
        if let Some(checked) = state.checked_at {
            lines.push(
                div()
                    .text_color(colors.text_dim)
                    .child(format!(
                        "Last check {} ago{source}",
                        widgets::ago(Some(checked), now)
                    ))
                    .into_any_element(),
            );
        }
        v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap(u(8.0))
            .text_size(u(12.5))
            .child(
                div()
                    .size(u(56.0))
                    .rounded_full()
                    .border_1()
                    .border_color(colors.green)
                    .bg(colors.green.opacity(0.12))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Icon::new(IconName::Check).size(26.0).color(colors.green)),
            )
            .child(
                div()
                    .pt(u(6.0))
                    .text_size(u(15.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("No alerts firing"),
            )
            .children(lines)
            .into_any_element()
    }

    /// All clusters: clusters without a source, or with errors, at the bottom.
    fn render_cluster_problems(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.cluster.is_some() {
            return None;
        }
        let colors = cx.colors().clone();
        let mut lines = Vec::new();
        for cluster in self.clusters(cx) {
            let name = Self::cluster_name(&cluster, cx);
            let Some(state) = self.state(&cluster, cx) else {
                lines.push((
                    name,
                    "looking for alert sources…".to_string(),
                    colors.text_dim,
                ));
                continue;
            };
            let (text, color) = match (&state.phase, &state.error) {
                (crate::service::Phase::NoSource, _) => (
                    "no Alertmanager or Prometheus found".to_string(),
                    colors.text_dim,
                ),
                (crate::service::Phase::Disabled, _) => {
                    ("alerts are off".to_string(), colors.text_dim)
                }
                (crate::service::Phase::Unknown | crate::service::Phase::Discovering, _) => {
                    ("looking for alert sources…".to_string(), colors.text_dim)
                }
                (_, Some(error)) => (error.to_string(), colors.red),
                _ => continue,
            };
            lines.push((name, text, color));
        }
        if lines.is_empty() {
            return None;
        }
        Some(
            v_flex()
                .flex_none()
                .px(u(14.0))
                .py(u(10.0))
                .gap(u(4.0))
                .border_t_1()
                .border_color(colors.border_variant)
                .text_size(u(12.0))
                .child(
                    div()
                        .text_size(u(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(colors.text_dim)
                        .child("Clusters without alerts"),
                )
                .children(lines.into_iter().map(|(name, text, color)| {
                    h_flex()
                        .gap(u(8.0))
                        .child(div().w(u(160.0)).truncate().child(name))
                        .child(div().truncate().text_color(color).child(text))
                }))
                .into_any_element(),
        )
    }

    pub(crate) fn render_blocking(
        &self,
        blocking: states::Blocking,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(cluster) = self.cluster.clone() else {
            return self.focus_area().into_any_element();
        };
        let state = states::render(blocking, &cluster, self.state(&cluster, cx), cx);
        self.focus_area().child(state).into_any_element()
    }
}

/// `Heartbeat OK · Watchdog received 14s ago`, or what's wrong.
pub(crate) fn heartbeat_line(
    heartbeat: &Heartbeat,
    now: Timestamp,
    colors: &Colors,
    long: bool,
) -> AnyElement {
    let (icon, color, text) = match heartbeat {
        Heartbeat::Unknown => return div().into_any_element(),
        Heartbeat::Ok(at) => (
            IconName::Activity,
            colors.text_muted,
            if long {
                format!(
                    "Heartbeat OK · Watchdog received {} ago",
                    widgets::ago(Some(*at), now)
                )
            } else {
                format!("Heartbeat OK · {} ago", widgets::ago(Some(*at), now))
            },
        ),
        Heartbeat::Stale(at) => (
            IconName::TriangleAlert,
            colors.yellow,
            format!(
                "Heartbeat stale · last received {} ago",
                widgets::ago(Some(*at), now)
            ),
        ),
        Heartbeat::NotDelivered => (
            IconName::TriangleAlert,
            colors.red,
            "Prometheus isn't delivering alerts to this Alertmanager".to_string(),
        ),
        Heartbeat::NoAlertmanagerConfigured => (
            IconName::TriangleAlert,
            colors.red,
            "Prometheus has no Alertmanager configured".to_string(),
        ),
        Heartbeat::FiringInPrometheus => (
            IconName::Activity,
            colors.text_muted,
            "Heartbeat fires in Prometheus (no Alertmanager to check delivery)".to_string(),
        ),
    };
    h_flex()
        .gap(u(5.0))
        .text_color(color)
        .child(Icon::new(icon).size(12.0).color(color))
        .child(text)
        .into_any_element()
}

pub(crate) fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}
