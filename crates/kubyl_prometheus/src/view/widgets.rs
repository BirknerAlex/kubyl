//! Small pieces shared by the tabs.

use gpui::{AnyElement, App, ElementId, IntoElement, SharedString, div, prelude::*};
use jiff::Timestamp;
use kubyl_core::{ColumnDef, ColumnWidth, Tone};
use kubyl_ui::{Chip, Colors, StatusPill, fonts, h_flex, sizes, u, v_flex};

use crate::model::Health;

/// `● up`, `● down`: a [`StatusPill`] for cells and key/value rows.
pub fn health_label(health: Health) -> AnyElement {
    let tone = match health {
        Health::Up => Tone::Good,
        Health::Down => Tone::Bad,
        Health::Unknown => Tone::Muted,
    };
    StatusPill::new(health.label(), tone).into_any_element()
}

/// `14s`, `19m`, `2h 14m`, `3d 1h`.
pub fn short_duration(seconds: i64) -> String {
    let seconds = seconds.max(0);
    if seconds < 60 {
        return format!("{seconds}s");
    }
    let minutes = seconds / 60;
    if minutes < 60 {
        return format!("{minutes}m");
    }
    let hours = minutes / 60;
    if hours < 24 {
        let m = minutes % 60;
        return if m == 0 {
            format!("{hours}h")
        } else {
            format!("{hours}h {m}m")
        };
    }
    let days = hours / 24;
    let h = hours % 24;
    if h == 0 || days >= 7 {
        format!("{days}d")
    } else {
        format!("{days}d {h}h")
    }
}

/// How long ago, `—` when never.
pub fn ago(time: Option<Timestamp>, now: Timestamp) -> String {
    match time {
        Some(time) => format!("{} ago", short_duration(now.duration_since(time).as_secs())),
        None => "—".into(),
    }
}

/// A scrape or evaluation time: `12 ms`, `1.4 s`.
pub fn seconds(value: Option<f64>) -> String {
    match value {
        None => "—".into(),
        Some(s) if s < 1.0 => format!("{:.0} ms", (s * 1000.0).max(0.0)),
        Some(s) => format!("{s:.1} s"),
    }
}

/// `1,234,567`.
pub fn count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

pub fn bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = n as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{n} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// `2026-09-30 13:58` in the local time zone.
pub fn local_time(time: Timestamp) -> String {
    time.to_zoned(jiff::tz::TimeZone::system())
        .strftime("%Y-%m-%d %H:%M:%S")
        .to_string()
}

/// A query value, readable: `10.3`, `0.0213`, `1.2e+09`.
pub fn format_value(value: &str) -> String {
    let Ok(number) = value.parse::<f64>() else {
        return value.to_string();
    };
    if !number.is_finite() {
        return value.to_string();
    }
    let magnitude = number.abs();
    if magnitude != 0.0 && !(1e-4..1e9).contains(&magnitude) {
        return format!("{number:.3e}");
    }
    if number.fract() == 0.0 {
        return format!("{number:.0}");
    }
    let digits = if magnitude >= 100.0 {
        1
    } else if magnitude >= 1.0 {
        3
    } else {
        4
    };
    format!("{number:.digits$}")
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_string()
}

pub fn column_cell(def: &ColumnDef) -> gpui::Div {
    let cell = div().min_w_0().overflow_hidden().pr(u(8.0));
    match def.width {
        ColumnWidth::Fixed(width) => cell.flex_none().w(u(width)),
        ColumnWidth::Flex { weight, min } => {
            cell.flex_basis(u(0.0)).flex_grow(weight).min_w(u(min))
        }
    }
}

pub fn header(columns: &[ColumnDef], colors: &Colors) -> impl IntoElement {
    h_flex()
        .flex_none()
        .h(u(sizes::TABLE_HEADER))
        .px(u(12.0))
        .bg(colors.subheader_background)
        .border_b_1()
        .border_color(colors.border_variant)
        .text_size(u(11.0))
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(colors.text_faint)
        .whitespace_nowrap()
        .overflow_hidden()
        .children(
            columns
                .iter()
                .map(|def| column_cell(def).child(def.title.clone())),
        )
}

pub fn row(
    id: impl Into<ElementId>,
    selected: bool,
    height: f32,
    colors: &Colors,
) -> gpui::Stateful<gpui::Div> {
    let hover = colors.hover;
    h_flex()
        .id(id.into())
        .relative()
        .w_full()
        .h(u(height))
        // A fixed-height row in a scrolling list must not shrink to fit: with more rows than
        // the viewport holds, flexbox would squeeze them and `overflow_hidden` clip their text.
        .flex_none()
        .px(u(12.0))
        .border_b_1()
        .border_color(colors.row_border)
        .whitespace_nowrap()
        .overflow_hidden()
        .text_size(u(sizes::UI_FONT))
        .text_color(colors.text)
        .map(|this| {
            if selected {
                this.bg(colors.selection).child(
                    div()
                        .absolute()
                        .inset_0()
                        .border_1()
                        .border_color(colors.accent),
                )
            } else {
                this.hover(move |s| s.bg(hover))
            }
        })
}

/// Wrapping `name=value` [`Chip`]s.
pub fn chips<'a>(labels: impl IntoIterator<Item = (&'a String, &'a String)>) -> gpui::Div {
    h_flex().flex_wrap().gap(u(4.0)).children(
        labels
            .into_iter()
            .map(|(k, v)| Chip::new(format!("{k}={v}")).mono()),
    )
}

/// The scrolling column of sections in a details panel.
pub fn sections() -> gpui::Div {
    v_flex().p(u(12.0)).gap(u(14.0))
}

/// A monospace block (an expression, an error).
pub fn code(text: impl Into<SharedString>, colors: &Colors) -> gpui::Div {
    div()
        .w_full()
        .px(u(8.0))
        .py(u(6.0))
        .rounded(u(6.0))
        .bg(colors.chip_background)
        .font_family(fonts::MONO)
        .text_size(u(11.5))
        .text_color(colors.text)
        .child(text.into())
}

/// Copies text and says so.
pub fn copy(text: String, what: &str, cx: &mut App) {
    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
    kubyl_core::NotificationCenter::push(
        cx,
        kubyl_core::Notification::info(format!("Copied {what}.")),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        assert_eq!(count(1_234_567), "1,234,567");
        assert_eq!(count(12), "12");
        assert_eq!(bytes(1536), "1.5 KiB");
        assert_eq!(bytes(12), "12 B");
        assert_eq!(seconds(Some(0.012)), "12 ms");
        assert_eq!(seconds(Some(1.44)), "1.4 s");
        assert_eq!(short_duration(2 * 3600 + 14 * 60), "2h 14m");
    }

    #[test]
    fn values() {
        assert_eq!(format_value("1.0297191939677406e+01"), "10.297");
        assert_eq!(format_value("1"), "1");
        assert_eq!(format_value("NaN"), "NaN");
        assert_eq!(format_value("1234567890123"), "1.235e12");
    }
}
