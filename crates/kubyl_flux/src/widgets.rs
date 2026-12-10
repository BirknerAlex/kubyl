//! Flux-specific UI pieces (board 21): Flux states mapped to theme tokens, kind icons and table
//! cells. Pills, chips, sections, cards and key/value rows come from `kubyl_ui`.

use gpui::{AnyElement, ElementId, FontWeight, Hsla, IntoElement, SharedString, div, prelude::*};
use kubyl_core::{Align, ColumnDef, ColumnWidth, Tone};
use kubyl_flux_core::kinds::{Category, FluxKind};
use kubyl_flux_core::model::State;
use kubyl_ui::{Colors, IconName, fonts, h_flex, sizes, u};

/// Flux states as theme tokens: Ready green, Reconciling amber, Failed and Stalled red,
/// Suspended and Unknown grey (accent is never a status color).
pub fn state_color(state: State, colors: &Colors) -> Hsla {
    match state {
        State::Ready => colors.green,
        State::Reconciling => colors.yellow,
        State::Failed | State::Stalled => colors.red,
        State::Suspended => colors.grey,
        State::Unknown => colors.text_dim,
    }
}

/// Tones for generic tables.
pub fn state_tone(state: State) -> Tone {
    match state {
        State::Ready => Tone::Good,
        State::Reconciling => Tone::Warning,
        State::Failed | State::Stalled => Tone::Bad,
        State::Suspended | State::Unknown => Tone::Muted,
    }
}

pub fn kind_icon(kind: FluxKind) -> IconName {
    category_icon(kind.category())
}

pub fn category_icon(category: Category) -> IconName {
    match category {
        Category::Kustomizations => IconName::Layers,
        Category::HelmReleases => IconName::Anchor,
        Category::Sources => IconName::GitBranch,
        Category::ImageAutomation => IconName::Box,
        Category::Notifications => IconName::Bell,
    }
}

/// Mono text for a table cell or an inline value (not selectable).
pub fn mono(value: impl Into<SharedString>) -> AnyElement {
    div()
        .min_w_0()
        .truncate()
        .font_family(fonts::MONO)
        .text_size(u(11.5))
        .child(value.into())
        .into_any_element()
}

/// A cell sized by its column.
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

/// A table header.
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

/// A table row (selected: accent-soft background and a 2 px accent bar).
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
