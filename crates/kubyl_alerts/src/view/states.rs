//! The states that explain an empty Alerts tab: not connected, loading, off, no Alertmanager
//! found (with what was tried), and reads that fail.

use gpui::{AnyElement, App, FontWeight, IntoElement, div, prelude::*};
use jiff::Timestamp;
use kubyl_core::ClusterId;
use kubyl_kube::ConnectionManager;
use kubyl_ui::{ActiveColors, Button, Icon, IconName, Section, card, fonts, h_flex, u, v_flex};

use super::widgets;
use crate::service::{AlertsService, ClusterAlerts};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Blocking {
    NotConnected,
    Loading,
    Disabled,
    NoSource,
    /// Sources were found, but no read worked yet.
    Failed,
}

/// A full-pane state laid out like [`kubyl_ui::EmptyState`] (centred icon, title and hint),
/// with room for details below. Children go into the centred column.
fn frame(icon: IconName, title: String, detail: String, cx: &App) -> gpui::Div {
    let colors = cx.colors().clone();
    v_flex().w_full().max_w(u(560.0)).gap(u(14.0)).child(
        v_flex()
            .items_center()
            .gap(u(6.0))
            .child(
                div()
                    .mb(u(4.0))
                    .child(Icon::new(icon).size(20.0).color(colors.text_faint)),
            )
            .child(
                div()
                    .text_size(u(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(colors.text_muted)
                    .child(title),
            )
            .when(!detail.is_empty(), |this| {
                this.child(
                    div()
                        .max_w(u(360.0))
                        .text_center()
                        .text_size(u(12.0))
                        .text_color(colors.text_dim)
                        .child(detail),
                )
            }),
    )
}

/// Centres a [`frame`] in the pane; scrolls when it is taller.
fn centred(content: impl IntoElement) -> AnyElement {
    div()
        .id("alerts-state")
        .flex_1()
        .size_full()
        .overflow_y_scroll()
        .child(
            v_flex()
                .min_h_full()
                .items_center()
                .justify_center()
                .p(u(24.0))
                .child(content),
        )
        .into_any_element()
}

/// The height of a 12.5 px text line: icons in front of a line sit on its middle.
const LINE: f32 = 18.0;

/// An icon in front of a two-line item, centred on the first line.
fn bullet(icon: Icon) -> impl IntoElement {
    h_flex().flex_none().h(u(LINE)).child(icon)
}

fn look_again(cluster: &ClusterId) -> impl IntoElement {
    let cluster = cluster.clone();
    Button::new("alerts-look-again")
        .icon(IconName::RefreshCw)
        .label("Look again")
        .on_click(move |_, _, cx| {
            if let Some(service) = AlertsService::global(cx) {
                let cluster = cluster.clone();
                service.update(cx, |s, cx| s.redetect(&cluster, cx));
            }
        })
}

pub fn render(
    blocking: Blocking,
    cluster: &ClusterId,
    state: Option<&ClusterAlerts>,
    cx: &App,
) -> AnyElement {
    let colors = cx.colors().clone();
    let now = Timestamp::now();
    match blocking {
        Blocking::NotConnected => {
            let connect = cluster.clone();
            centred(frame(
                IconName::Cloud,
                "Not connected".into(),
                "Alerts are read while the cluster is connected.".into(),
                cx,
            )
            .child(
                h_flex().justify_center().child(
                    Button::new("alerts-connect")
                        .primary()
                        .label("Connect")
                        .on_click(move |_, _, cx| {
                            if let Some(manager) = ConnectionManager::try_global(cx) {
                                let id = connect.clone();
                                manager.update(cx, |m, cx| m.connect(&id, cx));
                            }
                        }),
                ),
            ))
        }
        Blocking::Loading => v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap(u(8.0))
            .text_color(colors.text_dim)
            .child(Icon::new(IconName::Siren).size(22.0).color(colors.text_faint))
            .child("Looking for Alertmanager and Prometheus…")
            .into_any_element(),
        Blocking::Disabled => centred(frame(
            IconName::BellOff,
            "Alerts are off".into(),
            "alerts.enabled is false, or this cluster has \"disabled\": true under alerts.clusters in settings.json.".into(),
            cx,
        )),
        Blocking::Failed => {
            let errors: Vec<String> = state
                .map(|s| {
                    s.sources
                        .iter()
                        .filter_map(|src| src.error.as_ref().map(|e| format!("{}: {e}", src.label())))
                        .collect()
                })
                .unwrap_or_default();
            let sign_in = errors.iter().any(|e| e.contains("401") || e.contains("Unauthorized"));
            let error = state
                .and_then(|s| s.error.clone())
                .map(|e| e.to_string())
                .unwrap_or_default();
            let sign_in_cluster = cluster.clone();
            centred(frame(
                IconName::TriangleAlert,
                if sign_in {
                    "Sign in again".into()
                } else {
                    "Alertmanager doesn't answer".into()
                },
                if sign_in {
                    "The token was refused. Signing in again gets a new one.".into()
                } else {
                    "Kubyl found it, but reading alerts failed.".into()
                },
                cx,
            )
            .child(
                card(&colors)
                    .gap(u(4.0))
                    .p(u(12.0))
                    .font_family(fonts::MONO)
                    .text_size(u(11.5))
                    .text_color(colors.red)
                    .children(if errors.is_empty() {
                        vec![error]
                    } else {
                        errors
                    }),
            )
            .child(
                h_flex()
                    .justify_center()
                    .gap(u(8.0))
                    .when(sign_in, |this| {
                        this.child(
                            Button::new("alerts-sign-in")
                                .primary()
                                .label("Sign in again")
                                .on_click(move |_, _, cx| {
                                    if let Some(manager) = ConnectionManager::try_global(cx) {
                                        let id = sign_in_cluster.clone();
                                        manager.update(cx, |m, cx| m.connect_interactive(&id, cx));
                                    }
                                }),
                        )
                    })
                    .child(look_again(cluster)),
            ))
        }
        Blocking::NoSource => {
            let (tried, notes, looked) = state
                .map(|s| (s.tried.clone(), s.notes.clone(), s.discovered_at))
                .unwrap_or_default();
            let when = looked
                .map(|t| {
                    format!(
                        "Kubyl looked {} ago and looks again every 5 min.",
                        widgets::ago(Some(t), now)
                    )
                })
                .unwrap_or_default();
            let mut list = card(&colors).p(u(14.0)).gap(u(10.0));
            for note in &notes {
                let (step, detail) = note.split_once(": ").unwrap_or((note.as_str(), ""));
                list = list.child(
                    h_flex()
                        .items_start()
                        .gap(u(10.0))
                        .child(bullet(
                            Icon::new(IconName::Minus).size(12.0).color(colors.text_dim),
                        ))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_size(u(12.5))
                                        .line_height(u(LINE))
                                        .child(step.to_string()),
                                )
                                .child(
                                    div()
                                        .text_size(u(11.5))
                                        .text_color(colors.text_dim)
                                        .child(detail.to_string()),
                                ),
                        ),
                );
            }
            for attempt in &tried {
                let failed = attempt.error.is_some();
                list = list.child(
                    h_flex()
                        .items_start()
                        .gap(u(10.0))
                        .child(bullet(
                            Icon::new(if failed { IconName::CircleX } else { IconName::CircleCheck })
                                .size(12.0)
                                .color(if failed { colors.red } else { colors.green }),
                        ))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_size(u(12.5))
                                        .line_height(u(LINE))
                                        .child(attempt.found_by.to_string()),
                                )
                                .child(
                                    div()
                                        .whitespace_normal()
                                        .font_family(fonts::MONO)
                                        .text_size(u(11.5))
                                        .text_color(colors.text_dim)
                                        .child(format!(
                                            "{}{}",
                                            attempt.label,
                                            attempt
                                                .error
                                                .as_ref()
                                                .map(|e| format!(" · {e}"))
                                                .unwrap_or_default()
                                        )),
                                ),
                        ),
                );
            }
            if let Some(best) = tried.iter().find(|t| t.error.is_some()) {
                list = list.child(
                    div()
                        .text_size(u(11.5))
                        .text_color(colors.text_muted)
                        .child(format!(
                            "Best candidate: {} · {}",
                            best.label,
                            best.error.clone().unwrap_or_default()
                        )),
                );
            }
            let key = ConnectionManager::try_global(cx)
                .map(|m| m.read(cx).display_name(cluster).to_string())
                .unwrap_or_else(|| cluster.to_string());
            let snippet = settings_snippet(&key);
            let settings_cluster = cluster.clone();
            centred(frame(IconName::BellOff, "No Alertmanager found".into(), when, cx)
                .child(Section::new("what-was-tried", "What was tried").child(list))
                .child(
                    div()
                        .text_size(u(12.5))
                        .child("Alertmanager somewhere else? Name it in settings.json:"),
                )
                // One line per row, never wrapped (a URL doesn't break in the middle).
                .child(
                    v_flex()
                        .id("alerts-snippet")
                        .p(u(12.0))
                        .rounded(u(6.0))
                        .bg(colors.panel)
                        .overflow_x_scroll()
                        .font_family(fonts::MONO)
                        .text_size(u(11.5))
                        .line_height(u(17.0))
                        .text_color(colors.text_muted)
                        .children(
                            snippet
                                .lines()
                                .map(|line| div().whitespace_nowrap().child(line.to_string())),
                        ),
                )
                .child(
                    h_flex()
                        .justify_center()
                        .gap(u(8.0))
                        .child(
                            Button::new("alerts-set-am")
                                .primary()
                                .icon(IconName::Settings)
                                .label("Set Alertmanager…")
                                .on_click(move |_, window, cx| {
                                    crate::actions::open_settings(&settings_cluster, window, cx)
                                }),
                        )
                        .child(look_again(cluster)),
                ))
        }
    }
}

/// The `alerts.clusters` entry for settings.json, pretty-printed.
fn settings_snippet(key: &str) -> String {
    let key = serde_json::to_string(key).unwrap_or_else(|_| format!("\"{key}\""));
    format!(
        "\"alerts\": {{\n  \"clusters\": {{\n    {key}: {{\n      \"alertmanagers\": [\n        {{ \"url\": \"https://alertmanager.example.com\" }}\n      ]\n    }}\n  }}\n}}"
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn snippet_is_pretty_printed() {
        let snippet = super::settings_snippet("kind-dev");
        assert!(snippet.lines().count() > 5);
        assert!(snippet.contains("    \"kind-dev\": {"));
        let json: serde_json::Value =
            serde_json::from_str(&format!("{{{snippet}}}")).expect("valid JSON");
        assert_eq!(
            json["alerts"]["clusters"]["kind-dev"]["alertmanagers"][0]["url"],
            "https://alertmanager.example.com"
        );
    }
}
