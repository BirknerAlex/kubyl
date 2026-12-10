//! Small UI pieces shared by the Argo CD views (boards 12–15): Argo CD's status colors mapped
//! to theme tokens, checkboxes and table cells. Everything else comes from
//! `kubyl_ui`.

use gpui::{
    AnyElement, App, ClickEvent, ElementId, FontWeight, Hsla, IntoElement, SharedString, Window,
    div, prelude::*,
};
use kubyl_core::{Align, ColumnDef, ColumnWidth, Tone};
use kubyl_ui::{ActiveColors, Chip, Colors, Icon, IconName, fonts, h_flex, sizes, u, v_flex};

use crate::model::{Health, OperationPhase, SyncStatus};
use crate::state::ApiState;

/// Argo CD's sync colors as theme tokens: Synced green, OutOfSync yellow, Unknown grey.
pub fn sync_color(status: SyncStatus, colors: &Colors) -> Hsla {
    match status {
        SyncStatus::Synced => colors.green,
        SyncStatus::OutOfSync => colors.yellow,
        SyncStatus::Unknown => colors.text_dim,
    }
}

/// Argo CD's health colors as theme tokens.
pub fn health_color(health: Health, colors: &Colors) -> Hsla {
    match health {
        Health::Healthy => colors.green,
        // Accent is never a status color: in-between states are amber, idle ones grey.
        Health::Progressing => colors.yellow,
        Health::Degraded => colors.red,
        Health::Suspended => colors.grey,
        Health::Missing => colors.yellow,
        Health::Unknown => colors.text_dim,
    }
}

/// Tones for generic tables (the explorer's Applications table).
pub fn sync_tone(status: SyncStatus) -> Tone {
    match status {
        SyncStatus::Synced => Tone::Good,
        SyncStatus::OutOfSync => Tone::Warning,
        SyncStatus::Unknown => Tone::Muted,
    }
}

pub fn health_tone(health: Health) -> Tone {
    match health {
        Health::Healthy => Tone::Good,
        Health::Progressing => Tone::Warning,
        Health::Degraded => Tone::Bad,
        Health::Missing => Tone::Warning,
        Health::Suspended | Health::Unknown => Tone::Muted,
    }
}

/// The last operation's result as an icon.
pub fn result_icon(phase: OperationPhase, colors: &Colors) -> Icon {
    match phase {
        OperationPhase::Succeeded => Icon::new(IconName::CircleCheck).color(colors.green),
        OperationPhase::Failed | OperationPhase::Error => {
            Icon::new(IconName::CircleX).color(colors.red)
        }
        _ => Icon::new(IconName::RefreshCw).color(colors.yellow),
    }
}

/// "Kubernetes mode" or "API · alice", for toolbars and headers.
pub fn mode_chip(state: &ApiState) -> Chip {
    match state {
        ApiState::Connected { user, .. } => Chip::new(format!("API · {user}"))
            .icon(IconName::Link)
            .selected(true),
        ApiState::Connecting => Chip::new("API · connecting…").icon(IconName::Link),
        ApiState::SignInRequired(_) => Chip::new("API · sign in").icon(IconName::Key),
        ApiState::Failed(_) => Chip::new("Kubernetes mode · API failed").icon(IconName::ShipWheel),
        ApiState::Off => Chip::new("Kubernetes mode").icon(IconName::ShipWheel),
    }
}

/// A checkbox with a label and an optional explanation.
pub fn checkbox(
    id: impl Into<ElementId>,
    checked: bool,
    label: impl Into<SharedString>,
    detail: Option<SharedString>,
    enabled: bool,
    colors: &Colors,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let label: SharedString = label.into();
    h_flex()
        .id(id.into())
        .items_start()
        .gap(u(8.0))
        .when(!enabled, |this| this.opacity(0.5))
        .when(enabled, |this| {
            this.cursor_pointer().on_click(move |event, window, cx| {
                cx.stop_propagation();
                on_click(event, window, cx)
            })
        })
        .child(check_box(checked, colors))
        .when(!label.is_empty(), |this| {
            this.child(
                v_flex()
                    .min_w_0()
                    .child(div().text_size(u(12.5)).child(label))
                    .when_some(detail, |this, detail| {
                        this.child(
                            div()
                                .text_size(u(11.5))
                                .text_color(colors.text_dim)
                                .child(detail),
                        )
                    }),
            )
        })
}

/// Just the box.
pub fn check_box(checked: bool, colors: &Colors) -> impl IntoElement {
    div()
        .flex_none()
        .mt(u(1.0))
        .size(u(14.0))
        .rounded(u(4.0))
        .flex()
        .items_center()
        .justify_center()
        .map(|this| {
            if checked {
                this.bg(colors.accent_strong).child(
                    Icon::new(IconName::Check)
                        .size(11.0)
                        .color(colors.on_accent),
                )
            } else {
                this.border_1().border_color(colors.text_faint)
            }
        })
}

/// Plain monospace text for a table cell.
pub fn mono(value: impl Into<SharedString>) -> AnyElement {
    div()
        .truncate()
        .font_family(fonts::MONO)
        .text_size(u(11.5))
        .child(value.into())
        .into_any_element()
}

/// A cell sized by its column (like the explorer's tables).
pub fn column_cell(def: &ColumnDef) -> gpui::Div {
    let cell = div().min_w_0().overflow_hidden().pr(u(8.0));
    let cell = match def.width {
        ColumnWidth::Fixed(width) => cell.flex_none().w(u(width)),
        ColumnWidth::Flex { weight, min } => {
            cell.flex_basis(u(0.0)).flex_grow(weight).min_w(u(min))
        }
    };
    match def.align {
        Align::Start => cell,
        Align::End => cell.flex().justify_end().pr(u(18.0)),
    }
}

/// The width of column `id` in a row `list_width` wide (the flex columns share what the fixed
/// ones leave, by weight), minus the cell's padding. `None` before the first layout.
pub fn column_width(columns: &[ColumnDef], id: &str, list_width: f32) -> Option<f32> {
    if list_width <= 0.0 {
        return None;
    }
    let def = columns.iter().find(|c| c.id.as_ref() == id)?;
    let width = match def.width {
        ColumnWidth::Fixed(width) => width,
        ColumnWidth::Flex { weight, min } => {
            let (fixed, weights) =
                columns
                    .iter()
                    .fold((0.0, 0.0), |(fixed, weights), c| match c.width {
                        ColumnWidth::Fixed(w) => (fixed + w, weights),
                        ColumnWidth::Flex { weight, .. } => (fixed, weights + weight),
                    });
            // The row's horizontal padding is 16 px a side.
            let free = (list_width - 32.0 - fixed).max(0.0);
            (free * weight / weights.max(f32::EPSILON)).max(min)
        }
    };
    Some((width - 8.0).max(0.0))
}

/// How many characters about `char_px` wide fit `width`.
pub fn chars_in(width: f32, char_px: f32) -> usize {
    (width / char_px).floor().max(0.0) as usize
}

/// Text that is clipped without an ellipsis: callers shorten it with `truncate_middle`, so a
/// second (end) ellipsis never joins the middle one.
pub trait Clipped: Styled + Sized {
    fn clipped(mut self) -> Self {
        self.text_style().text_overflow = None;
        self.overflow_hidden().whitespace_nowrap()
    }
}

impl<T: Styled> Clipped for T {}

/// `● Live` for a list's store, or what it waits for.
pub fn live_indicator(status: Option<&kubyl_resources::StoreStatus>) -> kubyl_ui::LiveIndicator {
    use kubyl_resources::StoreStatus;
    match status {
        Some(StoreStatus::Ready) => kubyl_ui::LiveIndicator::new(true),
        Some(StoreStatus::Paused) => kubyl_ui::LiveIndicator::new(false),
        Some(StoreStatus::Error(_)) => kubyl_ui::LiveIndicator::new(false).label("Retrying"),
        _ => kubyl_ui::LiveIndicator::new(false).label("Loading"),
    }
}

/// A table header for `columns`.
pub fn header(columns: &[ColumnDef], colors: &Colors) -> impl IntoElement {
    h_flex()
        .flex_none()
        .h(u(sizes::TABLE_HEADER))
        .px(u(16.0))
        .border_b_1()
        .border_color(colors.border_variant)
        .text_size(u(11.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(colors.text_faint)
        .whitespace_nowrap()
        .overflow_hidden()
        .children(
            columns
                .iter()
                .map(|def| column_cell(def).child(def.title.clone())),
        )
}

/// A table row (selected: accent-soft background and a 2 px accent bar, like the explorer).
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
        .px(u(16.0))
        .border_b_1()
        .border_color(colors.row_border)
        .whitespace_nowrap()
        .overflow_hidden()
        .text_size(u(sizes::UI_FONT))
        .text_color(colors.text)
        .map(|this| {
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
}

/// `12m`, `3d` since an RFC 3339 time.
pub fn age(time: Option<&str>) -> String {
    let now = jiff::Timestamp::now();
    time.and_then(kubyl_resources::format::timestamp)
        .map(|t| {
            kubyl_resources::format::human_duration(kubyl_resources::format::seconds_since(t, now))
        })
        .unwrap_or_default()
}

/// `12m` since a timestamp.
pub fn age_of(time: Option<jiff::Timestamp>) -> String {
    let now = jiff::Timestamp::now();
    time.map(|t| {
        kubyl_resources::format::human_duration(kubyl_resources::format::seconds_since(t, now))
    })
    .unwrap_or_default()
}

/// Sort helper: a column id and direction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sort {
    pub column: SharedString,
    pub ascending: bool,
}

/// Colors for the current theme.
pub fn colors(cx: &App) -> Colors {
    cx.colors().clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_keep_their_height_in_a_long_list() {
        // The Diff tab lists every out-of-sync resource: 64 rows of 40 px overflow the tab, and
        // rows that may shrink get squeezed to half their height with their text clipped.
        let mut row = row("row", false, 40.0, &Colors::graphite());
        assert_eq!(row.style().flex_shrink, Some(0.0));
    }
}
