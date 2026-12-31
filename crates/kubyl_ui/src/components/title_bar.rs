//! Window chrome without a title bar (mockup 01): the window toolbar above the content, the
//! draggable strip at the top of the sidebar that holds the traffic lights, and the scope card.

use gpui::{
    Action, AnyElement, App, Context, FontWeight, IntoElement, MouseButton, OwnedMenuItem,
    RenderOnce, SharedString, Window, div, prelude::*,
};
use gpui_component::{
    GlobalState, h_flex,
    menu::{DropdownMenu as _, PopupMenu},
    v_flex,
};
use kubyl_core::ClusterBadge;
use kubyl_core::actions::{
    ShowNotifications, SwitchCluster, SwitchNamespace, ToggleCommandPalette,
};

use crate::{ActiveColors, Icon, IconName, Kbd, StatusDot, dropdown_icon_button, sizes, u};

/// Width the sidebar needs to list every application menu inline in its header (Windows and
/// Linux); narrower, the menus collapse into [`app_menu_button`].
pub const INLINE_MENUS_MIN_WIDTH: f32 = 440.0;

/// The burger button: all application menus as submenus of one popup (Windows and Linux, which
/// have no system menu bar).
pub fn app_menu_button(colors: &crate::Colors) -> impl IntoElement + use<> {
    dropdown_icon_button("app-menu", IconName::Menu, colors).dropdown_menu(|menu, window, cx| {
        let menus = GlobalState::global(cx).app_menus().to_vec();
        menus.into_iter().fold(menu, |menu, submenu| {
            menu.submenu(submenu.name.clone(), window, cx, move |menu, window, cx| {
                add_menu_items(menu, &submenu.items, window, cx)
            })
        })
    })
}

fn add_menu_items(
    mut menu: PopupMenu,
    items: &[OwnedMenuItem],
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    use gpui_component::menu::PopupMenuItem;
    for item in items {
        menu = match item {
            OwnedMenuItem::Action {
                name,
                action,
                checked,
                disabled,
                ..
            } => menu.item(
                PopupMenuItem::new(name.clone())
                    .action(action.boxed_clone())
                    .checked(*checked)
                    .disabled(*disabled),
            ),
            OwnedMenuItem::Separator => menu.separator(),
            OwnedMenuItem::Submenu(sub) => {
                let items = sub.items.clone();
                menu.submenu(sub.name.clone(), window, cx, move |menu, window, cx| {
                    add_menu_items(menu, &items, window, cx)
                })
            }
            OwnedMenuItem::SystemMenu(_) => menu,
        };
    }
    menu
}

/// Room the macOS traffic lights need at the left edge of the window.
pub const TRAFFIC_LIGHTS_WIDTH: f32 = 84.0;

/// A control inside a drag region: stops the mouse-down from starting a window drag and
/// dispatches `action`.
fn control(id: impl Into<gpui::ElementId>, action: Box<dyn Action>) -> gpui::Stateful<gpui::Div> {
    h_flex()
        .id(id)
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| window.dispatch_action(action.boxed_clone(), cx))
        .cursor_pointer()
}

/// The toolbar above the content (`.toolbar`, 52 px): the active view's title and subtitle,
/// the ⌘K field, notifications and the dock toggles. It moves the window like a title bar and,
/// on Windows and Linux, holds the app menus and the window controls.
#[derive(IntoElement)]
pub struct WindowToolbar {
    title: SharedString,
    subtitle: Option<SharedString>,
    unread: usize,
    menu_button: Option<AnyElement>,
    /// Leaves room for the traffic lights (macOS, sidebar hidden).
    inset_traffic_lights: bool,
    close_action: Option<Box<dyn Action>>,
    end: Vec<AnyElement>,
}

impl WindowToolbar {
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
            subtitle: None,
            unread: 0,
            menu_button: None,
            inset_traffic_lights: false,
            close_action: None,
            end: Vec::new(),
        }
    }

    pub fn subtitle(mut self, subtitle: Option<SharedString>) -> Self {
        self.subtitle = subtitle;
        self
    }

    /// Unread notifications; shows a dot on the bell.
    pub fn unread(mut self, unread: usize) -> Self {
        self.unread = unread;
        self
    }

    /// The burger menu at the start, for when the sidebar (which holds the application menus on
    /// Windows and Linux) is hidden.
    pub fn menu_button(mut self, button: Option<AnyElement>) -> Self {
        self.menu_button = button;
        self
    }

    /// What the close button of the Linux window controls does, instead of closing the window
    /// at once.
    pub fn close_action(mut self, action: Box<dyn Action>) -> Self {
        self.close_action = Some(action);
        self
    }

    pub fn inset_traffic_lights(mut self, inset: bool) -> Self {
        self.inset_traffic_lights = inset && cfg!(target_os = "macos");
        self
    }

    /// Buttons at the end, after the ⌘K field (dock toggles).
    pub fn end_child(mut self, child: impl IntoElement) -> Self {
        self.end.push(child.into_any_element());
        self
    }
}

impl RenderOnce for WindowToolbar {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.colors().clone();
        let hover = colors.hover;

        let search = control("search", Box::new(ToggleCommandPalette))
            .flex_shrink(1.0)
            .min_w(u(150.0))
            .w(u(260.0))
            .h(u(30.0))
            .px(u(10.0))
            .gap(u(8.0))
            .rounded(u(sizes::RADIUS + 1.0))
            .bg(colors.surface)
            .border_1()
            .border_color(colors.border_variant)
            .text_color(colors.text_faint)
            .child(Icon::new(IconName::Search).size(13.0))
            .child(div().flex_1().truncate().child("Go to or run…"))
            .child(Kbd::keystroke(if cfg!(target_os = "macos") {
                "cmd-k"
            } else {
                "ctrl-k"
            }));

        let bell = control("notifications", Box::new(ShowNotifications))
            .relative()
            .flex_none()
            .size(u(30.0))
            .justify_center()
            .rounded(u(sizes::RADIUS))
            .text_color(colors.text_muted)
            .hover(move |s| s.bg(hover))
            .child(Icon::new(IconName::Bell).size(15.0))
            .when(self.unread > 0, |this| {
                this.child(
                    div()
                        .absolute()
                        .top(u(6.0))
                        .right(u(6.0))
                        .child(StatusDot::new(colors.accent)),
                )
            });

        let title = v_flex()
            .min_w_0()
            .flex_shrink(1.0)
            .child(
                div()
                    .truncate()
                    .text_size(u(15.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.text)
                    .child(self.title),
            )
            .children(self.subtitle.map(|subtitle| {
                div()
                    .truncate()
                    .text_size(u(11.5))
                    .text_color(colors.text_faint)
                    .child(subtitle)
            }));

        let left_pad = if self.inset_traffic_lights {
            TRAFFIC_LIGHTS_WIDTH + 8.0
        } else {
            18.0
        };
        gpui_component::TitleBar::new()
            .when_some(self.close_action, |this, action| {
                this.on_close_window(move |_, window, cx| {
                    window.dispatch_action(action.boxed_clone(), cx)
                })
            })
            .h(u(sizes::VIEW_TOOLBAR))
            .pl(u(left_pad))
            .bg(colors.background)
            .border_b_0()
            .child(
                h_flex()
                    .size_full()
                    .min_w_0()
                    .gap(u(10.0))
                    .pr(u(10.0))
                    .text_size(u(sizes::UI_FONT))
                    .children(self.menu_button)
                    .child(title)
                    .child(div().flex_1())
                    .child(search)
                    .child(bell)
                    .children(self.end),
            )
    }
}

/// The top of the floating sidebar: a strip that moves the window and holds the macOS traffic
/// lights (on Windows and Linux the application menus), with optional buttons at its end.
#[derive(IntoElement)]
pub struct SidebarDragStrip {
    start: Vec<AnyElement>,
    end: Vec<AnyElement>,
}

impl SidebarDragStrip {
    pub fn new() -> Self {
        Self {
            start: Vec::new(),
            end: Vec::new(),
        }
    }

    /// Fills the space before the end buttons (the menu bar or burger on Windows and Linux).
    pub fn start_child(mut self, child: impl IntoElement) -> Self {
        self.start.push(child.into_any_element());
        self
    }

    pub fn end_child(mut self, child: impl IntoElement) -> Self {
        self.end.push(child.into_any_element());
        self
    }
}

impl Default for SidebarDragStrip {
    fn default() -> Self {
        Self::new()
    }
}

impl RenderOnce for SidebarDragStrip {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        gpui_component::TitleBar::new()
            .window_controls(false)
            .h(u(48.0))
            .pl(u(if cfg!(target_os = "macos") {
                TRAFFIC_LIGHTS_WIDTH
            } else {
                10.0
            }))
            .bg(gpui::transparent_black())
            .border_b_0()
            .child(
                h_flex()
                    .size_full()
                    .gap(u(2.0))
                    .pr(u(6.0))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .overflow_hidden()
                            .children(self.start),
                    )
                    .children(self.end),
            )
    }
}

/// The scope card at the top of the sidebar (`.scope`): the active tab's cluster (avatar, name,
/// connection and version) on top, its namespace below. Each row is its own control: the
/// cluster row opens the cluster switcher, the namespace row the namespace picker. Both change
/// the active tab only. A production cluster rings the avatar and tints the card.
#[derive(IntoElement)]
pub struct ScopeCard {
    cluster: Option<ClusterBadge>,
    /// The namespace row's label (`All namespaces`, `payments`, `3 namespaces`). `None` hides
    /// the row (no cluster yet).
    namespace: Option<SharedString>,
}

impl ScopeCard {
    pub fn new(cluster: Option<ClusterBadge>) -> Self {
        Self {
            cluster,
            namespace: None,
        }
    }

    pub fn namespace(mut self, label: impl Into<SharedString>) -> Self {
        self.namespace = Some(label.into());
        self
    }
}

/// A cluster's initials tile (`.av`) of `size` px in its color. A production cluster sits in
/// an orange ring instead of turning orange, so its own color stays recognizable.
pub fn cluster_avatar(
    name: &str,
    color: gpui::Hsla,
    production: bool,
    size: f32,
    colors: &crate::Colors,
) -> gpui::Div {
    let ring = if production {
        (size / 14.0).max(1.5)
    } else {
        0.0
    };
    let tile = size - 2.0 * (ring + if production { 1.0 } else { 0.0 });
    let radius = (size / 4.0).round();
    let tile = h_flex()
        .flex_none()
        .size(u(tile))
        .justify_center()
        .rounded(u((tile / 4.0).round()))
        .bg(color)
        .text_color(colors.avatar_text)
        .text_size(u((size * 0.4).round().max(8.0)))
        .font_weight(FontWeight::BOLD)
        .child(initials(name));
    if production {
        div()
            .flex_none()
            .p(u(ring))
            .rounded(u(radius + 1.0))
            .border_1()
            .border_color(colors.prod)
            .child(tile)
    } else {
        div().flex_none().child(tile)
    }
}

/// Up to two initials of a cluster name (`kind-kubyl-dev` → `KD`).
pub fn initials(name: &str) -> SharedString {
    let mut parts = name
        .split(|c: char| !c.is_alphanumeric())
        .filter(|part| !part.is_empty());
    let first = parts.next().and_then(|p| p.chars().next());
    let last = parts.next_back().and_then(|p| p.chars().next());
    let text: String = first.into_iter().chain(last).collect();
    text.to_uppercase().into()
}

impl RenderOnce for ScopeCard {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.colors().clone();
        let hover = colors.title_bar_hover;
        let (avatar_bg, name, production, connected, meta) = match &self.cluster {
            Some(cluster) => (
                cluster.color,
                cluster.name.clone(),
                cluster.production,
                cluster.connected,
                cluster.meta.clone(),
            ),
            None => (
                colors.grey,
                SharedString::new_static("No cluster"),
                false,
                false,
                None,
            ),
        };
        let avatar = cluster_avatar(&name, avatar_bg, production, 28.0, &colors);

        let meta = meta.unwrap_or_else(|| {
            SharedString::new_static(if connected {
                "Connected"
            } else {
                "Not connected"
            })
        });
        let status_line = h_flex()
            .gap(u(5.0))
            .min_w_0()
            .text_size(u(11.0))
            .text_color(colors.text_faint)
            .child(StatusDot::new(if connected {
                colors.green
            } else {
                colors.grey
            }))
            .when(production, |this| {
                this.child(
                    div()
                        .flex_none()
                        .text_color(colors.prod)
                        .font_weight(FontWeight::MEDIUM)
                        .child("Production ·"),
                )
            })
            .child(div().truncate().child(meta));

        // The card's bounds (measured while it paints), so the pickers its rows open drop down
        // under it.
        let card_bounds = std::rc::Rc::new(std::cell::Cell::new(gpui::Bounds::default()));
        let anchor = |bounds: std::rc::Rc<std::cell::Cell<gpui::Bounds<gpui::Pixels>>>| {
            move |_: &gpui::MouseDownEvent, _: &mut Window, cx: &mut App| {
                cx.set_global(PickerAnchor(Some(bounds.get())));
            }
        };
        let cluster_row = control("scope-cluster", Box::new(SwitchCluster))
            .on_mouse_down(MouseButton::Left, anchor(card_bounds.clone()))
            .p(u(8.0))
            .gap(u(9.0))
            .rounded(u(8.0))
            .hover(move |s| s.bg(hover))
            .child(avatar)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors.text)
                            .child(name),
                    )
                    .child(status_line),
            )
            .child(
                Icon::new(IconName::ChevronsUpDown)
                    .size(13.0)
                    .color(colors.text_faint),
            );

        let field_hover = colors.title_bar_hover;
        let namespace_row = self.namespace.map(|label| {
            control("scope-namespace", Box::new(SwitchNamespace))
                .on_mouse_down(MouseButton::Left, anchor(card_bounds.clone()))
                .mx(u(6.0))
                .mb(u(6.0))
                .h(u(sizes::CONTROL))
                .px(u(8.0))
                .gap(u(7.0))
                .rounded(u(sizes::RADIUS))
                .bg(colors.surface)
                .hover(move |s| s.bg(field_hover))
                .text_size(u(12.5))
                .child(
                    // Same icons as the namespace picker: layers for all, a folder for one.
                    Icon::new(if label.starts_with("All ") {
                        IconName::Layers
                    } else {
                        IconName::Folder
                    })
                    .size(13.0)
                    .color(colors.text_faint),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(colors.text)
                        .child(label),
                )
                .child(
                    Icon::new(IconName::ChevronDown)
                        .size(12.0)
                        .color(colors.text_faint),
                )
        });

        let measured = card_bounds.clone();
        let measure = gpui::canvas(move |bounds, _, _| measured.set(bounds), |_, _, _, _| {})
            .absolute()
            .size_full();
        v_flex()
            .relative()
            .child(measure)
            .mx(u(8.0))
            .mb(u(10.0))
            .rounded(u(10.0))
            .bg(if production {
                colors.prod.opacity(0.07)
            } else {
                colors.hover
            })
            .border_1()
            .border_color(if production {
                colors.prod.opacity(0.45)
            } else {
                colors.border_variant
            })
            .child(cluster_row)
            .children(namespace_row)
    }
}

/// Where the next picker should drop down: the bounds of the scope card whose row opened it.
/// Pickers take it when they open ([`take_picker_anchor`]); opened from a key or the palette
/// they find none and open centered like the palette.
#[derive(Clone, Copy, Default)]
pub struct PickerAnchor(pub Option<gpui::Bounds<gpui::Pixels>>);

impl gpui::Global for PickerAnchor {}

/// Takes the anchor a scope card click left (see [`PickerAnchor`]).
pub fn take_picker_anchor(cx: &mut App) -> Option<gpui::Bounds<gpui::Pixels>> {
    cx.try_global::<PickerAnchor>()
        .and_then(|a| a.0)
        .inspect(|_| cx.set_global(PickerAnchor(None)))
}

/// Places a picker dialog `width` wide: under `anchor` when a scope card opened it, else at the
/// palette's top anchor, centered.
pub fn place_picker(
    dialog: gpui_component::dialog::Dialog,
    width: f32,
    anchor: Option<gpui::Bounds<gpui::Pixels>>,
    window: &Window,
) -> gpui_component::dialog::Dialog {
    let width = gpui::px(width);
    let dialog = dialog.w(width);
    match anchor {
        Some(anchor) => {
            // The dialog centers itself; shift it so its left edge meets the card's.
            let centered = (window.viewport_size().width - width) / 2.;
            dialog
                .margin_top(anchor.bottom() + gpui::px(6.))
                .ml(anchor.left() - centered)
        }
        None => dialog.margin_top(gpui::px(34.)),
    }
}

/// The `PROD` badge (`.prod`): orange, used wherever a production cluster is named.
#[derive(IntoElement)]
pub struct ProdBadge;

impl RenderOnce for ProdBadge {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.colors();
        div()
            .flex_none()
            .px(u(5.0))
            .py(u(1.0))
            .rounded(u(4.0))
            .bg(colors.prod.opacity(0.14))
            .text_color(colors.prod)
            .text_size(u(10.0))
            .font_weight(FontWeight::BOLD)
            .child("PROD")
    }
}

#[cfg(test)]
mod tests {
    use super::initials;

    #[test]
    fn initials_use_first_and_last_word() {
        assert_eq!(initials("kind-kubyl-dev").as_ref(), "KD");
        assert_eq!(initials("prod-eu-west-1").as_ref(), "P1");
        assert_eq!(initials("homelab").as_ref(), "H");
        assert_eq!(initials("").as_ref(), "");
    }
}
