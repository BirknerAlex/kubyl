use gpui::div;
use gpui::{
    App, ClickEvent, ElementId, FontWeight, IntoElement, RenderOnce, SharedString, Window,
    prelude::*,
};
use gpui_component::{h_flex, tooltip::Tooltip};

use crate::{ActiveColors, Icon, IconName, fonts, format_keystroke, sizes, u};

type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ButtonVariant {
    /// Bordered, raised background (`.btn`).
    #[default]
    Default,
    /// No border or background until hovered (`.btn.g`).
    Ghost,
    /// Accent fill (`.btn.p`).
    Primary,
    /// Red label for destructive actions (`.btn.d`).
    Danger,
}

/// A button (`.btn`): 28 px, radius 7, 12.5 px medium in every variant; [`Button::small`] is the
/// 26 px size for actions inside cards and rows.
#[derive(IntoElement)]
pub struct Button {
    id: ElementId,
    label: Option<SharedString>,
    icon: Option<IconName>,
    variant: ButtonVariant,
    disabled: bool,
    small: bool,
    selected: bool,
    full_width: bool,
    kbd: Option<SharedString>,
    tooltip: Option<SharedString>,
    on_click: Option<ClickHandler>,
}

impl Button {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            label: None,
            icon: None,
            variant: ButtonVariant::Default,
            disabled: false,
            small: false,
            selected: false,
            full_width: false,
            kbd: None,
            tooltip: None,
            on_click: None,
        }
    }

    /// 26 px, 12 px text: actions inside cards, rows and issue cards.
    pub fn small(mut self) -> Self {
        self.small = true;
        self
    }

    /// A toggle button that is on (Follow, Wrap): raised with a strong border, never the accent.
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    pub fn full_width(mut self) -> Self {
        self.full_width = true;
        self
    }

    /// A trailing shortcut badge, as a GPUI keystroke (`cmd-s`, `enter`).
    pub fn kbd(mut self, keystroke: impl Into<SharedString>) -> Self {
        self.kbd = Some(keystroke.into());
        self
    }

    pub fn tooltip(mut self, text: impl Into<SharedString>) -> Self {
        self.tooltip = Some(text.into());
        self
    }

    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn variant(mut self, variant: ButtonVariant) -> Self {
        self.variant = variant;
        self
    }

    pub fn primary(self) -> Self {
        self.variant(ButtonVariant::Primary)
    }

    pub fn ghost(self) -> Self {
        self.variant(ButtonVariant::Ghost)
    }

    pub fn danger(self) -> Self {
        self.variant(ButtonVariant::Danger)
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

impl RenderOnce for Button {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.colors();
        let (bg, border, fg, hover_bg) = match self.variant {
            ButtonVariant::Default => (
                colors.button_background,
                colors.border,
                colors.text,
                colors.hover,
            ),
            ButtonVariant::Ghost => (
                gpui::transparent_black(),
                gpui::transparent_black(),
                colors.text_muted,
                colors.hover,
            ),
            // `accent_strong`: white text on it keeps 4.5:1 in both themes.
            ButtonVariant::Primary => (
                colors.accent_strong,
                colors.accent_strong,
                colors.on_accent,
                colors.accent_strong.opacity(0.88),
            ),
            ButtonVariant::Danger => (
                colors.button_background,
                colors.border,
                colors.red,
                colors.hover,
            ),
        };
        let primary = self.variant == ButtonVariant::Primary;
        let (bg, border) = if self.selected && !primary {
            (colors.elevated, colors.border)
        } else {
            (bg, border)
        };
        let kbd = self.kbd.map(|keys| format_keystroke(&keys));
        let tooltip = self.tooltip;
        h_flex()
            .id(self.id)
            .flex_none()
            .h(u(if self.small { 26.0 } else { 28.0 }))
            .px(u(if self.small { 9.0 } else { 11.0 }))
            .gap(u(6.0))
            .justify_center()
            .rounded(u(sizes::RADIUS))
            .border_1()
            .border_color(border)
            .bg(bg)
            .text_color(fg)
            .text_size(u(if self.small { 12.0 } else { 12.5 }))
            .font_weight(FontWeight::MEDIUM)
            .whitespace_nowrap()
            .when(self.full_width, |this| this.w_full())
            .when(self.selected && !primary, |this| {
                this.text_color(colors.text).shadow_xs()
            })
            .when(self.disabled, |this| this.opacity(0.5))
            .when(!self.disabled, |this| {
                this.cursor_pointer().hover(move |style| style.bg(hover_bg))
            })
            .when_some(self.icon, |this, icon| {
                this.child(Icon::new(icon).size(13.0).color(fg))
            })
            .when_some(self.label, |this, label| this.child(label))
            .when_some(kbd, |this, keys| {
                this.child(
                    div()
                        .font_family(fonts::MONO)
                        .text_size(u(11.0))
                        .opacity(0.7)
                        .child(keys),
                )
            })
            .when_some(tooltip, |this, text| {
                this.tooltip(move |window, cx| Tooltip::new(text.clone()).build(window, cx))
            })
            .when_some(
                self.on_click.filter(|_| !self.disabled),
                |this, on_click| this.on_click(on_click),
            )
    }
}

/// A square icon-only button: 26 px in panels (`.ib`), 30 px in toolbars (`.tb`, [`IconButton::toolbar`]).
#[derive(IntoElement)]
pub struct IconButton {
    id: ElementId,
    icon: IconName,
    icon_size: f32,
    size: f32,
    toggled: bool,
    tooltip: Option<SharedString>,
    on_click: Option<ClickHandler>,
}

impl IconButton {
    pub fn new(id: impl Into<ElementId>, icon: IconName) -> Self {
        Self {
            id: id.into(),
            icon,
            icon_size: 14.0,
            size: 26.0,
            toggled: false,
            tooltip: None,
            on_click: None,
        }
    }

    pub fn icon_size(mut self, px: f32) -> Self {
        self.icon_size = px;
        self
    }

    /// The 30 px toolbar size (`.tb`).
    pub fn toolbar(mut self) -> Self {
        self.size = 30.0;
        self
    }

    pub fn tooltip(mut self, text: impl Into<SharedString>) -> Self {
        self.tooltip = Some(text.into());
        self
    }

    /// Shows the icon in the accent color (dock visible, filter active…).
    pub fn toggled(mut self, toggled: bool) -> Self {
        self.toggled = toggled;
        self
    }

    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(f));
        self
    }
}

impl RenderOnce for IconButton {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.colors();
        let color = if self.toggled {
            colors.accent
        } else {
            colors.text_dim
        };
        let hover = colors.hover;
        h_flex()
            .id(self.id)
            .flex_none()
            .size(u(self.size))
            .justify_center()
            .rounded(u(sizes::RADIUS))
            .cursor_pointer()
            .hover(move |style| style.bg(hover))
            .child(Icon::new(self.icon).size(self.icon_size).color(color))
            .when_some(self.tooltip, |this, text| {
                this.tooltip(move |window, cx| Tooltip::new(text.clone()).build(window, cx))
            })
            .when_some(self.on_click, |this, on_click| this.on_click(on_click))
    }
}
