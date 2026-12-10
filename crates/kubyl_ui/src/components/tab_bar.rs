use gpui::{
    AnyElement, App, ClickEvent, Div, ElementId, Hsla, IntoElement, MouseButton, RenderOnce,
    SharedString, Stateful, Window, div, prelude::*,
};
use gpui_component::h_flex;
use smallvec::SmallVec;

use crate::{ActiveColors, Icon, StatusDot, sizes, u};

type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;
type Decorate<E> = Box<dyn FnOnce(E) -> E>;

/// One tab (`.tab`): icon, label, and a close button or a dirty dot.
#[derive(IntoElement)]
pub struct Tab {
    id: ElementId,
    label: SharedString,
    icon: Option<SharedString>,
    dot: Option<Hsla>,
    active: bool,
    dirty: bool,
    icon_only: bool,
    on_click: Option<ClickHandler>,
    on_close: Option<CloseHandler>,
    decorate: Option<Decorate<Stateful<Div>>>,
}

type CloseHandler = Box<dyn Fn(&mut Window, &mut App)>;

impl Tab {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            icon: None,
            dot: None,
            active: false,
            dirty: false,
            icon_only: false,
            on_click: None,
            on_close: None,
            decorate: None,
        }
    }

    /// Icon asset path (see [`crate::IconName::path`]).
    pub fn icon(mut self, path: Option<SharedString>) -> Self {
        self.icon = path;
        self
    }

    /// A colored dot before the icon (e.g. the cluster color).
    pub fn dot(mut self, color: Option<Hsla>) -> Self {
        self.dot = color;
        self
    }

    /// Only the icon, the label in a tooltip (inactive dock panels, so narrow docks don't clip).
    pub fn icon_only(mut self, icon_only: bool) -> Self {
        self.icon_only = icon_only;
        self
    }

    pub fn active(mut self, active: bool) -> Self {
        self.active = active;
        self
    }

    /// Unsaved changes: shows an accent dot instead of the close button (until hovered). Only
    /// for closable tabs ([`Self::on_close`]).
    pub fn dirty(mut self, dirty: bool) -> Self {
        self.dirty = dirty;
        self
    }

    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(f));
        self
    }

    /// Called by the × button and by middle-clicking the tab. Without it the tab has no ×.
    pub fn on_close(mut self, f: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_close = Some(Box::new(f));
        self
    }

    /// Adds behavior to the tab's element, e.g. dragging it and dropping onto it.
    pub fn decorate(mut self, f: impl FnOnce(Stateful<Div>) -> Stateful<Div> + 'static) -> Self {
        self.decorate = Some(Box::new(f));
        self
    }
}

impl RenderOnce for Tab {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.colors();
        let group = SharedString::from(format!("tab-{}", self.id));
        let icon_color = if self.active {
            colors.accent
        } else {
            colors.text_dim
        };
        let on_close = self.on_close.map(std::rc::Rc::new);
        let has_icon = self.icon.is_some();
        let close_button = {
            let on_close = on_close.clone();
            div()
                .id("close")
                .flex_none()
                .size(u(16.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(u(3.0))
                .cursor_pointer()
                .hover(|style| style.bg(colors.hover))
                .child(
                    Icon::new(crate::IconName::X)
                        .size(11.0)
                        .color(colors.text_faint),
                )
                .when_some(on_close, |this, f| {
                    this.on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        f(window, cx)
                    })
                })
        };
        // Tabs that can't be closed (dock panels) show no × at all.
        let closable = on_close.is_some();
        let trailing = if !closable {
            None
        } else if self.dirty {
            div()
                .flex_none()
                .size(u(16.0))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .group_hover(group.clone(), |s| s.invisible())
                        .child(StatusDot::new(colors.accent)),
                )
                .child(
                    div()
                        .absolute()
                        .invisible()
                        .group_hover(group.clone(), |s| s.visible())
                        .child(close_button),
                )
                .into_any_element()
                .into()
        } else {
            Some(close_button.into_any_element())
        };

        // A full strip shrinks its tabs (titles truncate, the × stays) before it scrolls.
        h_flex()
            .id(self.id)
            .group(group)
            // The active tab keeps its title; the others give way first.
            .flex_shrink(if self.active { 0.0 } else { 1.0 })
            .min_w(u(if self.icon_only { 0.0 } else { 84.0 }))
            .overflow_hidden()
            .my(u(4.0))
            .pl(u(10.0))
            .pr(u(6.0))
            .gap(u(7.0))
            .rounded(u(sizes::RADIUS))
            .whitespace_nowrap()
            .cursor_pointer()
            .map(|this| {
                if self.active {
                    this.bg(colors.elevated)
                        .border_1()
                        .border_color(colors.border_variant)
                        .text_color(colors.text)
                } else {
                    this.text_color(colors.text_muted)
                        .hover(|style| style.bg(colors.hover))
                }
            })
            .when_some(self.dot, |this, color| this.child(StatusDot::new(color)))
            .when_some(self.icon, |this, path| {
                this.child(Icon::from_path(path).size(13.0).color(icon_color))
            })
            .map(|this| {
                if self.icon_only && has_icon {
                    let label = self.label.clone();
                    this.tooltip(move |window, cx| {
                        gpui_component::tooltip::Tooltip::new(label.clone()).build(window, cx)
                    })
                } else {
                    this.child(
                        div()
                            .flex_shrink(1.0)
                            .min_w_0()
                            .truncate()
                            .child(self.label),
                    )
                }
            })
            .children(trailing)
            .when(!closable, |this| this.pr(u(10.0)))
            .when_some(self.on_click, |this, f| this.on_click(f))
            .when_some(on_close, |this, f| {
                this.on_mouse_up(MouseButton::Middle, move |_, window, cx| f(window, cx))
            })
            .when_some(self.decorate, |this, f| f(this))
    }
}

/// The tab strip (`.tabs`) with optional tool buttons on the right.
#[derive(IntoElement)]
pub struct TabBar {
    id: ElementId,
    tabs: SmallVec<[AnyElement; 8]>,
    tools: SmallVec<[AnyElement; 4]>,
    decorate_end: Option<Decorate<Div>>,
}

impl TabBar {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            tabs: SmallVec::new(),
            tools: SmallVec::new(),
            decorate_end: None,
        }
    }

    pub fn tab(mut self, tab: Tab) -> Self {
        self.tabs.push(tab.into_any_element());
        self
    }

    /// Adds a tab wrapped in another element (for a context menu around it).
    pub fn tab_element(mut self, tab: impl IntoElement) -> Self {
        self.tabs.push(tab.into_any_element());
        self
    }

    pub fn tabs(mut self, tabs: impl IntoIterator<Item = Tab>) -> Self {
        self.tabs
            .extend(tabs.into_iter().map(IntoElement::into_any_element));
        self
    }

    /// Adds a tool button (new tab, split, zoom…) on the right.
    pub fn tool(mut self, tool: impl IntoElement) -> Self {
        self.tools.push(tool.into_any_element());
        self
    }

    /// Adds behavior to the empty space after the last tab (e.g. a drop target).
    pub fn decorate_end(mut self, f: impl FnOnce(Div) -> Div + 'static) -> Self {
        self.decorate_end = Some(Box::new(f));
        self
    }
}

impl RenderOnce for TabBar {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.colors();
        h_flex()
            .flex_none()
            .h(u(sizes::TAB_BAR))
            .items_stretch()
            .px(u(8.0))
            .gap(u(2.0))
            .bg(colors.background)
            .border_b_1()
            .border_color(colors.border_variant)
            .child(
                h_flex()
                    .id(self.id)
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .items_stretch()
                    .gap(u(2.0))
                    .overflow_x_scroll()
                    .children(self.tabs)
                    .child(
                        div()
                            .flex_1()
                            .min_w(u(16.0))
                            .when_some(self.decorate_end, |this, f| f(this)),
                    ),
            )
            .when(!self.tools.is_empty(), |this| {
                this.child(h_flex().flex_none().gap(u(2.0)).children(self.tools))
            })
    }
}
