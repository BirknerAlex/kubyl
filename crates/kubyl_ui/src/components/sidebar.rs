use gpui::{
    AnyElement, AnyView, App, ClickEvent, ElementId, FontWeight, Hsla, IntoElement, RenderOnce,
    SharedString, Window, div, prelude::*,
};
use gpui_component::h_flex;
use smallvec::SmallVec;

use crate::{ActiveColors, Icon, IconName, sizes, u};

type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;
type TooltipBuilder = Box<dyn Fn(&mut Window, &mut App) -> AnyView>;

/// A panel title row (`.phead`): `Explorer` with icon buttons on the right.
#[derive(IntoElement)]
pub struct PanelHeader {
    title: SharedString,
    end: SmallVec<[AnyElement; 3]>,
    bordered: bool,
}

impl PanelHeader {
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
            end: SmallVec::new(),
            bordered: false,
        }
    }

    /// Adds an element (usually an [`crate::IconButton`]) to the right side.
    pub fn end_child(mut self, child: impl IntoElement) -> Self {
        self.end.push(child.into_any_element());
        self
    }

    /// Draws a separator below (dock panel headers).
    pub fn bordered(mut self) -> Self {
        self.bordered = true;
        self
    }
}

impl RenderOnce for PanelHeader {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.colors();
        h_flex()
            .flex_none()
            .h(u(sizes::PANEL_HEADER))
            .pl(u(12.0))
            .pr(u(8.0))
            .gap(u(6.0))
            .text_size(u(12.0))
            .text_color(colors.text_muted)
            .when(self.bordered, |this| {
                this.border_b_1().border_color(colors.border_variant)
            })
            .child(
                div()
                    .flex_1()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(colors.text)
                    .child(self.title),
            )
            .children(self.end)
    }
}

/// A section title in the sidebar (`.sec`): `Favorites  4`, 11 px semibold, tertiary text. The
/// chevron shows on hover or when collapsed.
#[derive(IntoElement)]
pub struct SectionHeader {
    id: ElementId,
    title: SharedString,
    count: Option<SharedString>,
    end: SmallVec<[AnyElement; 1]>,
    collapsed: bool,
    on_toggle: Option<ClickHandler>,
}

impl SectionHeader {
    pub fn new(id: impl Into<ElementId>, title: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            count: None,
            end: SmallVec::new(),
            collapsed: false,
            on_toggle: None,
        }
    }

    pub fn count(mut self, count: impl Into<SharedString>) -> Self {
        self.count = Some(count.into());
        self
    }

    /// Adds an element before the count (a toggle). It should stop click propagation so it
    /// doesn't collapse the section.
    pub fn end_child(mut self, child: impl IntoElement) -> Self {
        self.end.push(child.into_any_element());
        self
    }

    pub fn collapsed(mut self, collapsed: bool) -> Self {
        self.collapsed = collapsed;
        self
    }

    pub fn on_toggle(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_toggle = Some(Box::new(f));
        self
    }
}

impl RenderOnce for SectionHeader {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.colors();
        let chevron = if self.collapsed {
            IconName::ChevronRight
        } else {
            IconName::ChevronDown
        };
        let group: SharedString = format!("section-{}", self.id).into();
        let collapsed = self.collapsed;
        h_flex()
            .id(self.id)
            .group(group.clone())
            .flex_none()
            .h(u(sizes::SECTION_HEADER))
            .mt(u(8.0))
            .px(u(16.0))
            .gap(u(6.0))
            .text_size(u(sizes::LABEL_FONT))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(colors.text_faint)
            .cursor_pointer()
            .child(div().flex_1().truncate().child(self.title))
            .children(self.end)
            .when_some(self.count, |this, count| {
                this.child(
                    div()
                        .font_weight(FontWeight::NORMAL)
                        .text_color(colors.text_faint)
                        .child(count),
                )
            })
            .child(
                div()
                    .flex_none()
                    .when(!collapsed, |this| {
                        this.invisible().group_hover(group, |s| s.visible())
                    })
                    .child(Icon::new(chevron).size(11.0).color(colors.text_faint)),
            )
            .when_some(self.on_toggle, |this, f| this.on_click(f))
    }
}

/// One row of a tree (`.ti`): indentation, disclosure chevron, icon, label, trailing count.
#[derive(IntoElement)]
pub struct TreeRow {
    id: ElementId,
    label: SharedString,
    depth: usize,
    expanded: Option<bool>,
    icon: Option<IconName>,
    icon_color: Option<Hsla>,
    count: Option<SharedString>,
    end: SmallVec<[AnyElement; 2]>,
    selected: bool,
    root: bool,
    muted_label: bool,
    heading: bool,
    leading: Option<AnyElement>,
    detail: Option<SharedString>,
    on_click: Option<ClickHandler>,
    tooltip: Option<TooltipBuilder>,
}

impl TreeRow {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            depth: 0,
            expanded: None,
            icon: None,
            icon_color: None,
            count: None,
            end: SmallVec::new(),
            selected: false,
            root: false,
            muted_label: false,
            heading: false,
            leading: None,
            detail: None,
            on_click: None,
            tooltip: None,
        }
    }

    /// Faint text after the label (`payments · kind-dev`); it truncates before the label does.
    pub fn detail(mut self, detail: impl Into<SharedString>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// Indentation level; each level is 14px.
    pub fn depth(mut self, depth: usize) -> Self {
        self.depth = depth;
        self
    }

    /// `Some(open)` shows a chevron; `None` leaves the same space empty.
    pub fn expanded(mut self, expanded: Option<bool>) -> Self {
        self.expanded = expanded;
        self
    }

    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn icon_color(mut self, color: Hsla) -> Self {
        self.icon_color = Some(color);
        self
    }

    pub fn count(mut self, count: impl Into<SharedString>) -> Self {
        self.count = Some(count.into());
        self
    }

    /// Adds an element between the label and the count (badges, status icons).
    pub fn end_child(mut self, child: impl IntoElement) -> Self {
        self.end.push(child.into_any_element());
        self
    }

    /// Selected rows get the accent-soft background and an accent icon.
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// Cluster roots use the primary text color and a medium weight.
    pub fn root(mut self, root: bool) -> Self {
        self.root = root;
        self
    }

    /// Dims the label (placeholders such as "14 more API groups…").
    pub fn muted_label(mut self, muted: bool) -> Self {
        self.muted_label = muted;
        self
    }

    /// Draws the row as a section title (`.sec`): 11 px semibold, tertiary text, the chevron
    /// at the end and only on hover or while collapsed.
    pub fn heading(mut self, heading: bool) -> Self {
        self.heading = heading;
        self
    }

    /// An element in place of the icon (a cluster's avatar tile). Drops the chevron space.
    pub fn leading(mut self, element: impl IntoElement) -> Self {
        self.leading = Some(element.into_any_element());
        self
    }

    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(f));
        self
    }

    /// Shown while the pointer rests on the row.
    pub fn tooltip(mut self, f: impl Fn(&mut Window, &mut App) -> AnyView + 'static) -> Self {
        self.tooltip = Some(Box::new(f));
        self
    }
}

impl RenderOnce for TreeRow {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.colors();
        if self.heading {
            let group: SharedString = format!("heading-{}", self.id).into();
            let collapsed = self.expanded == Some(false);
            return h_flex()
                .id(self.id)
                .group(group.clone())
                .flex_none()
                .h(u(sizes::SECTION_HEADER))
                .mt(u(8.0))
                .mx(u(8.0))
                .px(u(8.0))
                .gap(u(6.0))
                .rounded(u(sizes::RADIUS))
                .when(self.selected, |this| this.bg(colors.hover))
                .text_size(u(sizes::LABEL_FONT))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors.text_faint)
                .whitespace_nowrap()
                .cursor_pointer()
                .child(div().flex_1().min_w_0().truncate().child(self.label))
                .children(self.end)
                .when_some(self.expanded, |this, open| {
                    this.child(
                        div()
                            .flex_none()
                            .when(!collapsed, |this| {
                                this.invisible().group_hover(group, |s| s.visible())
                            })
                            .child(
                                Icon::new(if open {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .size(11.0)
                                .color(colors.text_faint),
                            ),
                    )
                })
                .when_some(self.on_click, |this, f| this.on_click(f))
                .when_some(self.tooltip, |this, f| this.tooltip(f))
                .into_any_element();
        }
        let text = if self.selected || self.root {
            colors.text
        } else if self.muted_label {
            colors.text_dim
        } else {
            colors.text_muted
        };
        let hover = colors.hover;
        let chevron = match self.expanded {
            Some(true) => Some(IconName::ChevronDown),
            Some(false) => Some(IconName::ChevronRight),
            None => None,
        };
        h_flex()
            .id(self.id)
            .relative()
            .flex_none()
            .h(u(sizes::TREE_ROW))
            .mx(u(8.0))
            .rounded(u(sizes::RADIUS))
            .pl(u(6.0 + 14.0 * self.depth as f32))
            .pr(u(8.0))
            .gap(u(8.0))
            .text_color(text)
            .whitespace_nowrap()
            .when(self.root, |this| this.font_weight(FontWeight::MEDIUM))
            .map(|this| {
                if self.selected {
                    this.bg(colors.accent_soft)
                } else {
                    this.hover(move |style| style.bg(hover))
                }
            })
            .map(|this| match (chevron, self.leading) {
                (_, Some(leading)) => this.child(leading),
                (Some(icon), None) => {
                    this.child(Icon::new(icon).size(11.0).color(colors.text_faint))
                }
                (None, None) => this.child(div().flex_none().w(u(12.0))),
            })
            .when_some(self.icon, |this, icon| {
                this.child(Icon::new(icon).size(15.0).color(
                    if self.selected && self.icon_color.is_none() {
                        colors.accent
                    } else {
                        self.icon_color.unwrap_or(colors.text_faint)
                    },
                ))
            })
            .map(|this| match self.detail {
                Some(detail) => this.child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(u(6.0))
                        .child(div().flex_none().max_w_full().truncate().child(self.label))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(colors.text_faint)
                                .child(detail),
                        ),
                ),
                None => this.child(div().flex_1().min_w_0().truncate().child(self.label)),
            })
            .children(self.end)
            .when_some(self.count, |this, count| {
                this.child(
                    div()
                        .text_size(u(11.0))
                        .font_weight(gpui::FontWeight::NORMAL)
                        .text_color(colors.text_faint)
                        .child(count),
                )
            })
            .when_some(self.on_click, |this, f| this.on_click(f))
            .when_some(self.tooltip, |this, f| this.tooltip(f))
            .into_any_element()
    }
}
