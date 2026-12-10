//! Controls shared by every view: segmented controls, filter chips, pills, toggles, the view bar
//! and its filter field, the live indicator. One look each; views don't keep local copies.

use gpui::{
    AnyElement, App, ClickEvent, ElementId, FontWeight, Hsla, IntoElement, ParentElement,
    RenderOnce, SharedString, Window, div, prelude::*,
};
use gpui_component::{h_flex, tooltip::Tooltip};
use kubyl_core::Tone;
use smallvec::SmallVec;

use crate::{ActiveColors, Colors, Icon, IconName, StatusDot, fonts, sizes, tone_color, u};

type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// A segmented control (`.seg`); add [`Segment`]s as children.
#[derive(IntoElement, Default)]
pub struct Segmented {
    children: SmallVec<[AnyElement; 4]>,
}

impl Segmented {
    pub fn new() -> Self {
        Self::default()
    }
}

impl ParentElement for Segmented {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for Segmented {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.colors();
        h_flex()
            .flex_none()
            .p(u(2.0))
            .gap(u(1.0))
            .rounded(u(8.0))
            .bg(colors.surface)
            .border_1()
            .border_color(colors.border_variant)
            .children(self.children)
    }
}

/// One segment of a [`Segmented`] control. Selected = raised with a shadow, never the accent.
#[derive(IntoElement)]
pub struct Segment {
    id: ElementId,
    label: Option<SharedString>,
    icon: Option<IconName>,
    count: Option<SharedString>,
    count_tone: Option<Tone>,
    selected: bool,
    disabled: bool,
    tooltip: Option<SharedString>,
    on_click: Option<ClickHandler>,
}

impl Segment {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: Some(label.into()),
            icon: None,
            count: None,
            count_tone: None,
            selected: false,
            disabled: false,
            tooltip: None,
            on_click: None,
        }
    }

    /// Colors the count in a status tone (`3` critical findings in red).
    pub fn count_tone(mut self, tone: Tone) -> Self {
        self.count_tone = Some(tone);
        self
    }

    /// Dimmed and inert (no data for this mode).
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// An icon-only segment; give it a tooltip.
    pub fn icon_only(id: impl Into<ElementId>, icon: IconName) -> Self {
        Self {
            label: None,
            icon: Some(icon),
            ..Self::new(id, "")
        }
    }

    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn count(mut self, count: impl Into<SharedString>) -> Self {
        self.count = Some(count.into());
        self
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    pub fn tooltip(mut self, text: impl Into<SharedString>) -> Self {
        self.tooltip = Some(text.into());
        self
    }

    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(f));
        self
    }
}

impl RenderOnce for Segment {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.colors();
        let hover = colors.text;
        let selected = self.selected;
        let count_color = match self.count_tone {
            Some(Tone::Neutral | Tone::Muted) | None => colors.text_faint,
            Some(tone) => tone_color(tone, colors),
        };
        let disabled = self.disabled;
        h_flex()
            .id(self.id)
            .flex_none()
            .h(u(22.0))
            .px(u(if self.label.is_some() { 10.0 } else { 6.0 }))
            .gap(u(5.0))
            .rounded(u(6.0))
            .border_1()
            .text_size(u(12.0))
            .whitespace_nowrap()
            .when(!disabled, |this| this.cursor_pointer())
            .when(disabled, |this| this.opacity(0.45))
            .map(|this| {
                if selected {
                    this.bg(colors.elevated)
                        .border_color(colors.border)
                        .text_color(colors.text)
                        .shadow_xs()
                } else {
                    this.border_color(gpui::transparent_black())
                        .text_color(colors.text_muted)
                        .hover(move |s| s.text_color(hover))
                }
            })
            .when_some(self.icon, |this, icon| {
                this.child(Icon::new(icon).size(12.0))
            })
            .when_some(self.label, |this, label| this.child(label))
            .when_some(self.count, |this, count| {
                this.child(div().text_color(count_color).child(count))
            })
            .when_some(self.tooltip, |this, text| {
                this.tooltip(move |window, cx| Tooltip::new(text.clone()).build(window, cx))
            })
            .when_some(self.on_click.filter(|_| !disabled), |this, on_click| {
                this.on_click(on_click)
            })
    }
}

/// A chip that is both counter and filter (`.chip`): `● Failing 2`.
///
/// Selected = filled with the text color. [`FilterChip::alert`] tints the chip in a status color
/// while it isn't selected: this bucket has problems.
#[derive(IntoElement)]
pub struct FilterChip {
    id: ElementId,
    label: SharedString,
    count: Option<SharedString>,
    dot: Option<Hsla>,
    icon: Option<IconName>,
    alert: Option<Hsla>,
    selected: bool,
    dimmed: bool,
    removable: bool,
    tooltip: Option<SharedString>,
    on_click: Option<ClickHandler>,
}

impl FilterChip {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            count: None,
            dot: None,
            icon: None,
            alert: None,
            selected: false,
            dimmed: false,
            removable: false,
            tooltip: None,
            on_click: None,
        }
    }

    pub fn count(mut self, count: impl ToString) -> Self {
        self.count = Some(count.to_string().into());
        self
    }

    /// Fades the chip (a deleted pod, an inactive source).
    pub fn dimmed(mut self, dimmed: bool) -> Self {
        self.dimmed = dimmed;
        self
    }

    /// A trailing ×; the click handler removes it.
    pub fn removable(mut self) -> Self {
        self.removable = true;
        self
    }

    pub fn tooltip(mut self, text: impl Into<SharedString>) -> Self {
        self.tooltip = Some(text.into());
        self
    }

    pub fn dot(mut self, color: Hsla) -> Self {
        self.dot = Some(color);
        self
    }

    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Tints the unselected chip (`.chip.err`); pass `None` when the bucket is empty.
    pub fn alert(mut self, color: Option<Hsla>) -> Self {
        self.alert = color;
        self
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(f));
        self
    }
}

impl RenderOnce for FilterChip {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.colors();
        let hover = colors.hover;
        let (selected, alert) = (self.selected, self.alert);
        let fg = match (selected, alert) {
            (true, _) => colors.text,
            (false, Some(color)) => color,
            (false, None) => colors.text_muted,
        };
        h_flex()
            .id(self.id)
            .flex_none()
            .h(u(26.0))
            .px(u(9.0))
            .gap(u(6.0))
            .rounded_full()
            .border_1()
            .text_size(u(12.0))
            .text_color(fg)
            .whitespace_nowrap()
            .cursor_pointer()
            .map(|this| match (selected, alert) {
                // Selection is the accent (soft), never an inverted fill.
                (true, _) => this
                    .bg(colors.accent_soft)
                    .border_color(colors.accent.opacity(0.45)),
                (false, Some(color)) => this
                    .bg(color.opacity(0.12))
                    .border_color(color.opacity(0.3)),
                (false, None) => this
                    .border_color(colors.border_variant)
                    .hover(move |s| s.bg(hover)),
            })
            .when_some(self.dot, |this, dot| this.child(StatusDot::new(dot)))
            .when_some(self.icon, |this, icon| {
                this.child(Icon::new(icon).size(12.0).color(fg))
            })
            .child(self.label)
            .when_some(self.count, |this, count| {
                this.child(
                    div()
                        .when(selected, |this| this.text_color(colors.text_muted))
                        .when(!selected && alert.is_none(), |this| {
                            this.text_color(colors.text_faint)
                        })
                        .child(count),
                )
            })
            .when(self.removable, |this| {
                this.child(Icon::new(IconName::X).size(10.0).color(fg))
            })
            .when(self.dimmed, |this| this.opacity(0.5))
            .when_some(self.tooltip, |this, text| {
                this.tooltip(move |window, cx| Tooltip::new(text.clone()).build(window, cx))
            })
            .when_some(self.on_click, |this, on_click| this.on_click(on_click))
    }
}

/// An icon-only menu trigger (`⋯` More): 28 px square, ghost. Chain `.dropdown_menu(..)`.
pub fn dropdown_icon_button(
    id: impl Into<ElementId>,
    icon: IconName,
    colors: &Colors,
) -> gpui_component::button::Button {
    use gpui_component::button::ButtonVariants as _;
    gpui_component::button::Button::new(id)
        .ghost()
        .compact()
        .p_0()
        .child(
            h_flex()
                .size(u(sizes::CONTROL))
                .justify_center()
                .rounded(u(sizes::RADIUS))
                .child(Icon::new(icon).size(14.0).color(colors.text_dim)),
        )
}

/// A small red count badge (`2`) for rows whose objects fail, next to a quiet total.
pub fn problem_badge(count: usize, colors: &Colors) -> gpui::Div {
    div()
        .flex_none()
        .px(u(5.0))
        .rounded(u(4.0))
        .bg(colors.red.opacity(0.14))
        .text_size(u(11.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(colors.red)
        .child(count.to_string())
}

/// A short vertical separator between groups of controls (`.vsep`).
pub fn vsep(colors: &Colors) -> impl IntoElement + use<> {
    div()
        .flex_none()
        .w(u(1.0))
        .h(u(16.0))
        .mx(u(4.0))
        .bg(colors.border)
}

/// A view's filter row under the window toolbar (`.filters`): chips │ filter field │ live.
pub fn view_bar() -> gpui::Div {
    h_flex()
        .flex_none()
        .w_full()
        .min_w_0()
        .h(u(sizes::VIEW_BAR))
        .pl(u(18.0))
        .pr(u(14.0))
        .gap(u(6.0))
        .overflow_hidden()
}

/// A filter field frame (`.q`): funnel icon, then the caller's input. UI font, `text-3`
/// placeholder; mono only for typed tokens.
pub fn filter_field(focused: bool, colors: &Colors) -> gpui::Div {
    field_frame(IconName::Funnel, focused, false, colors)
}

/// A search field frame: like [`filter_field`] with a magnifier (free-text search, not a filter).
pub fn search_field(focused: bool, colors: &Colors) -> gpui::Div {
    field_frame(IconName::Search, focused, false, colors)
}

/// A field frame with an icon; `error` draws a red border (the query doesn't parse).
pub fn field_frame(icon: IconName, focused: bool, error: bool, colors: &Colors) -> gpui::Div {
    h_flex()
        .flex_1()
        .min_w(u(120.0))
        .h(u(sizes::CONTROL))
        .px(u(8.0))
        .gap(u(6.0))
        .rounded(u(sizes::RADIUS))
        .bg(colors.surface)
        .border_1()
        .border_color(if error {
            colors.red
        } else if focused {
            colors.accent
        } else {
            colors.border_variant
        })
        .text_size(u(12.5))
        .text_color(colors.text_faint)
        .child(Icon::new(icon).size(13.0))
}

/// A read-only capsule (`.pill`): status tint with a dot, or neutral.
#[derive(IntoElement)]
pub struct Pill {
    label: SharedString,
    color: Option<Hsla>,
    tone: Option<Tone>,
    icon: Option<IconName>,
    dot: bool,
    mono: bool,
}

impl Pill {
    /// A tinted pill in a status tone, with a dot.
    pub fn new(label: impl Into<SharedString>, tone: Tone) -> Self {
        Self {
            label: label.into(),
            color: None,
            tone: Some(tone),
            icon: None,
            dot: true,
            mono: false,
        }
    }

    /// A neutral pill (`.pill.n`): facts like `BestEffort`, `rev 7`.
    pub fn neutral(label: impl Into<SharedString>) -> Self {
        Self {
            tone: None,
            dot: false,
            ..Self::new(label, Tone::Neutral)
        }
    }

    /// A tinted pill in any color (pod identity, provider colors).
    pub fn color(mut self, color: Hsla) -> Self {
        self.color = Some(color);
        self.tone = None;
        self
    }

    /// An icon instead of the dot.
    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self.dot = false;
        self
    }

    pub fn no_dot(mut self) -> Self {
        self.dot = false;
        self
    }

    pub fn mono(mut self) -> Self {
        self.mono = true;
        self
    }
}

impl RenderOnce for Pill {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.colors();
        let color = self
            .color
            .or_else(|| self.tone.map(|tone| tone_color(tone, colors)))
            .filter(|_| !matches!(self.tone, Some(Tone::Neutral | Tone::Muted)));
        h_flex()
            .flex_none()
            .h(u(22.0))
            .px(u(8.0))
            .gap(u(6.0))
            .rounded_full()
            .text_size(u(11.5))
            .whitespace_nowrap()
            .when(self.mono, |this| {
                this.font_family(fonts::MONO).text_size(u(11.0))
            })
            .map(|this| match color {
                Some(color) => this
                    .bg(color.opacity(0.13))
                    .text_color(color)
                    .font_weight(FontWeight::MEDIUM)
                    .when(self.dot, |this| this.child(StatusDot::new(color)))
                    .when_some(self.icon, |this, icon| {
                        this.child(Icon::new(icon).size(12.0).color(color))
                    }),
                None => this
                    .bg(colors.hover)
                    .text_color(colors.text_muted)
                    .when_some(self.icon, |this, icon| {
                        this.child(Icon::new(icon).size(12.0).color(colors.text_dim))
                    }),
            })
            .child(self.label)
    }
}

/// An on/off switch (`.tg`): 26×15, green when on.
#[derive(IntoElement)]
pub struct Toggle {
    id: ElementId,
    on: bool,
    disabled: bool,
    on_click: Option<ClickHandler>,
}

impl Toggle {
    pub fn new(id: impl Into<ElementId>, on: bool) -> Self {
        Self {
            id: id.into(),
            on,
            disabled: false,
            on_click: None,
        }
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(f));
        self
    }
}

impl RenderOnce for Toggle {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.colors();
        let on = self.on;
        div()
            .id(self.id)
            .flex_none()
            .relative()
            .w(u(26.0))
            .h(u(15.0))
            .rounded(u(8.0))
            .bg(if on {
                colors.accent
            } else {
                colors.text_faint.opacity(0.45)
            })
            .when(self.disabled, |this| this.opacity(0.45))
            .when_some(
                self.on_click.filter(|_| !self.disabled),
                |this, on_click| {
                    this.cursor_pointer().on_click(move |event, window, cx| {
                        cx.stop_propagation();
                        on_click(event, window, cx)
                    })
                },
            )
            .child(
                div()
                    .absolute()
                    .top(u(2.0))
                    .when(on, |this| this.right(u(2.0)))
                    .when(!on, |this| this.left(u(2.0)))
                    .size(u(11.0))
                    .rounded_full()
                    .bg(gpui::white())
                    .shadow_xs(),
            )
    }
}

/// The trigger of a dropdown menu (`All namespaces ⌄`): ghost, 28 px, 12.5 px `text-2`, the
/// chevron after the label. Returns gpui-component's button so callers chain
/// `.dropdown_menu(..)` (`gpui_component::menu::DropdownMenu`).
pub fn dropdown_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    icon: Option<IconName>,
    colors: &Colors,
) -> gpui_component::button::Button {
    use gpui_component::button::ButtonVariants as _;
    gpui_component::button::Button::new(id)
        .ghost()
        .compact()
        .p_0()
        .child(
            h_flex()
                .h(u(sizes::CONTROL))
                .px(u(8.0))
                .gap(u(5.0))
                .rounded(u(sizes::RADIUS))
                .text_size(u(12.5))
                .font_weight(FontWeight::NORMAL)
                .text_color(colors.text_muted)
                .whitespace_nowrap()
                .when_some(icon, |this, icon| {
                    this.child(Icon::new(icon).size(13.0).color(colors.text_dim))
                })
                .child(div().max_w(u(180.0)).truncate().child(label.into()))
                .child(
                    Icon::new(IconName::ChevronDown)
                        .size(11.0)
                        .color(colors.text_dim),
                ),
        )
}

/// A settings row: label (and a note under it) on the left, a control on the right.
pub fn switch_row(
    label: impl Into<SharedString>,
    note: Option<SharedString>,
    control: impl IntoElement,
    colors: &Colors,
) -> gpui::Div {
    h_flex()
        .w_full()
        .min_h(u(30.0))
        .gap(u(10.0))
        .child(
            gpui_component::v_flex()
                .flex_1()
                .min_w_0()
                .text_size(u(12.5))
                .text_color(colors.text)
                .child(label.into())
                .when_some(note, |this, note| {
                    this.child(
                        div()
                            .text_size(u(11.5))
                            .text_color(colors.text_dim)
                            .child(note),
                    )
                }),
        )
        .child(control)
}

/// Whether a stream is live (`.live`): a green dot with a halo and `Live`, or a grey `Paused`.
#[derive(IntoElement)]
pub struct LiveIndicator {
    live: bool,
    label: Option<SharedString>,
    detail: Option<SharedString>,
}

impl LiveIndicator {
    pub fn new(live: bool) -> Self {
        Self {
            live,
            label: None,
            detail: None,
        }
    }

    /// Replaces `Live` / `Paused`.
    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Shown after a dot: `Live · 247 flows/s`.
    pub fn detail(mut self, detail: impl Into<SharedString>) -> Self {
        self.detail = Some(detail.into());
        self
    }
}

impl RenderOnce for LiveIndicator {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.colors();
        let label = self
            .label
            .unwrap_or_else(|| if self.live { "Live" } else { "Paused" }.into());
        let dot = if self.live { colors.green } else { colors.grey };
        h_flex()
            .flex_none()
            .gap(u(6.0))
            .text_size(u(11.5))
            .text_color(colors.text_dim)
            .whitespace_nowrap()
            .child(
                div()
                    .flex_none()
                    .p(u(3.0))
                    .m(u(-3.0))
                    .rounded_full()
                    .when(self.live, |this| this.bg(colors.green_soft))
                    .child(div().size(u(7.0)).rounded_full().bg(dot)),
            )
            .child(label)
            .when_some(self.detail, |this, detail| {
                this.child(format!("· {detail}"))
            })
    }
}
