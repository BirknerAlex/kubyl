//! Small building blocks of the Updates tab: cards, key/value rows, table headers, status
//! icons, buttons.

use gpui::{App, FontWeight, Hsla, IntoElement, SharedString, Window, div, prelude::*};
use kubyl_ui::{Colors, Icon, IconName, fonts, h_flex, sizes, u};

use crate::check::CheckStatus;

/// Mono text.
pub fn mono(text: impl Into<SharedString>) -> gpui::Div {
    div()
        .font_family(fonts::MONO)
        .text_size(u(12.0))
        .child(text.into())
}

/// The icon and color of a check status.
pub fn status_icon(status: CheckStatus, colors: &Colors) -> (IconName, Hsla) {
    match status {
        CheckStatus::Fail => (IconName::CircleX, colors.red),
        CheckStatus::Warn => (IconName::TriangleAlert, colors.yellow),
        CheckStatus::Unknown => (IconName::Info, colors.text_dim),
        CheckStatus::Pass => (IconName::CircleCheck, colors.green),
        CheckStatus::Info => (IconName::Info, colors.text_dim),
    }
}

/// A table header row with fixed column widths (`None`: flexible).
pub fn table_header(columns: &[(&'static str, Option<f32>)], colors: &Colors) -> impl IntoElement {
    h_flex()
        .h(u(sizes::TABLE_HEADER))
        .px(u(16.0))
        .gap(u(10.0))
        .bg(colors.subheader_background)
        .text_size(u(11.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(colors.text_faint)
        .children(columns.iter().map(|(title, width)| {
            let cell = div().child(*title);
            match width {
                Some(w) => cell.flex_none().w(u(*w)),
                None => cell.flex_1().min_w_0(),
            }
        }))
}

/// One table cell of a fixed width (`None`: flexible).
pub fn cell(width: Option<f32>, child: impl IntoElement) -> gpui::Div {
    let cell = div().min_w_0().overflow_hidden().child(child);
    match width {
        Some(w) => cell.flex_none().w(u(w)),
        None => cell.flex_1(),
    }
}

/// A table row.
pub fn table_row(colors: &Colors) -> gpui::Div {
    h_flex()
        .min_h(u(sizes::TABLE_ROW))
        .px(u(16.0))
        .gap(u(10.0))
        .border_t_1()
        .border_color(colors.row_border)
        .text_size(u(12.5))
}

/// An icon followed by text.
pub fn icon_text(icon: IconName, color: Hsla, text: impl Into<SharedString>) -> impl IntoElement {
    h_flex()
        .gap(u(6.0))
        .child(Icon::new(icon).size(12.0).color(color))
        .child(div().min_w_0().child(text.into()))
}

/// `2 min ago`.
pub fn ago(timestamp: jiff::Timestamp) -> String {
    let seconds = jiff::Timestamp::now()
        .duration_since(timestamp)
        .as_secs()
        .max(0);
    format!("{} ago", kubyl_resources::format::human_duration(seconds))
}

/// `1 h 12 min`.
pub fn took(started: jiff::Timestamp, completed: jiff::Timestamp) -> String {
    let minutes = completed.duration_since(started).as_secs().max(0) / 60;
    if minutes >= 60 {
        format!("{} h {} min", minutes / 60, minutes % 60)
    } else {
        format!("{minutes} min")
    }
}

/// A date like `2026-08-30`.
pub fn date(timestamp: jiff::Timestamp) -> String {
    timestamp.strftime("%Y-%m-%d").to_string()
}

/// Opens a URL in the browser (http(s) only).
pub fn open_url(url: &str, _: &mut Window, cx: &mut App) {
    if url.starts_with("https://") || url.starts_with("http://") {
        cx.open_url(url);
    }
}
