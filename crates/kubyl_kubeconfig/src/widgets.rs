//! Small UI pieces shared by the editor, the wizard and the dialogs (board 11).

use gpui::{
    AnyElement, App, ClickEvent, ElementId, Entity, FontWeight, Hsla, IntoElement, SharedString,
    Window, div, prelude::*,
};
use gpui_component::input::{Input, InputState};
use kubyl_ui::{Colors, Icon, IconName, Segment, Segmented, fonts, h_flex, sizes, u, v_flex};

use crate::conntest::Status;
use crate::validate::Severity;

/// A segmented control (`Form | YAML`, the CA source) over a value: the shared
/// [`Segmented`], one [`Segment`] per option.
pub fn segmented<T: Clone + PartialEq + 'static>(
    id: &str,
    options: Vec<(T, SharedString, Option<IconName>)>,
    selected: T,
    on_select: impl Fn(&T, &mut Window, &mut App) + Clone + 'static,
) -> Segmented {
    Segmented::new().children(
        options
            .into_iter()
            .enumerate()
            .map(|(ix, (value, label, icon))| {
                let on_select = on_select.clone();
                let segment = Segment::new(SharedString::from(format!("{id}-{ix}")), label)
                    .selected(value == selected)
                    .on_click(move |_, window, cx| on_select(&value, window, cx));
                match icon {
                    Some(icon) => segment.icon(icon),
                    None => segment,
                }
            }),
    )
}

/// A form row: a label column and the control.
pub fn row(
    label: impl Into<SharedString>,
    control: impl IntoElement,
    colors: &Colors,
) -> gpui::Div {
    h_flex()
        .items_center()
        .gap(u(12.0))
        .min_h(u(30.0))
        .child(
            div()
                .w(u(150.0))
                .flex_none()
                .text_size(u(12.5))
                .text_color(colors.text_muted)
                .child(label.into()),
        )
        .child(div().flex_1().min_w_0().child(control))
}

/// A row with a hint line under the control.
pub fn row_with_hint(
    label: impl Into<SharedString>,
    control: impl IntoElement,
    hint: Option<AnyElement>,
    colors: &Colors,
) -> gpui::Div {
    let label: SharedString = label.into();
    h_flex()
        .items_start()
        .gap(u(12.0))
        .child(
            div()
                .w(u(150.0))
                .flex_none()
                .pt(u(6.0))
                .text_size(u(12.5))
                .text_color(colors.text_muted)
                .child(label),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(u(4.0))
                .child(control)
                .children(hint),
        )
}

/// A text input box styled like the mockups.
pub fn text_input(
    state: &Entity<InputState>,
    mono: bool,
    mask_toggle: bool,
    colors: &Colors,
) -> impl IntoElement {
    let mut input = Input::new(state).appearance(false);
    if mask_toggle {
        input = input.mask_toggle();
    }
    div()
        .h(u(sizes::CONTROL))
        .px(u(8.0))
        .flex()
        .items_center()
        .rounded(u(sizes::RADIUS))
        .bg(colors.surface)
        .border_1()
        .border_color(colors.border_variant)
        .when(mono, |this| {
            this.font_family(fonts::MONO).text_size(u(12.5))
        })
        .child(input)
}

/// A dim one-line hint.
pub fn hint(text: impl Into<SharedString>, colors: &Colors) -> AnyElement {
    div()
        .text_size(u(11.5))
        .text_color(colors.text_faint)
        .child(text.into())
        .into_any_element()
}

/// A checkbox with a label.
pub fn checkbox(
    id: impl Into<ElementId>,
    checked: bool,
    label: impl Into<SharedString>,
    colors: &Colors,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let label: SharedString = label.into();
    h_flex()
        .id(id.into())
        .items_start()
        .gap(u(8.0))
        .cursor_pointer()
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            on_click(event, window, cx)
        })
        .child(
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
                }),
        )
        .child(div().text_size(u(12.5)).child(label))
}

/// A warning or error box.
pub fn notice(severity: Severity, text: impl Into<SharedString>, colors: &Colors) -> gpui::Div {
    let (color, icon) = severity_style(severity, colors);
    h_flex()
        .items_start()
        .gap(u(8.0))
        .px(u(12.0))
        .py(u(9.0))
        .rounded(u(sizes::RADIUS_CARD))
        .border_1()
        .border_color(color.opacity(0.22))
        .bg(color.opacity(0.1))
        .child(
            div()
                .pt(u(1.0))
                .child(Icon::new(icon).size(13.0).color(color)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(u(12.0))
                .child(text.into()),
        )
}

pub fn severity_style(severity: Severity, colors: &Colors) -> (Hsla, IconName) {
    match severity {
        Severity::Error => (colors.red, IconName::CircleX),
        Severity::Warning => (colors.yellow, IconName::TriangleAlert),
        Severity::Info => (colors.text_dim, IconName::Info),
    }
}

/// The icon of a test step (`.ci`): a mark in a softly tinted circle.
pub fn status_icon(status: Status, colors: &Colors) -> AnyElement {
    let (mark, color, bg): (Option<IconName>, Hsla, Hsla) = match status {
        Status::Ok => (Some(IconName::Check), colors.green, colors.green_soft),
        Status::Warn => (None, colors.yellow, colors.yellow_soft),
        Status::Fail => (Some(IconName::X), colors.red, colors.red_soft),
        Status::Running => (Some(IconName::RefreshCw), colors.accent, colors.accent_soft),
        Status::Pending | Status::Skipped => {
            (Some(IconName::Minus), colors.text_faint, colors.hover)
        }
    };
    h_flex()
        .flex_none()
        .size(u(20.0))
        .justify_center()
        .rounded_full()
        .bg(bg)
        .child(match mark {
            Some(icon) => Icon::new(icon).size(11.0).color(color).into_any_element(),
            None => div()
                .text_size(u(10.5))
                .font_weight(FontWeight::BOLD)
                .text_color(color)
                .child("!")
                .into_any_element(),
        })
        .into_any_element()
}
