//! The left sidebar (mockup 01): a floating panel with the traffic lights, the scope card of the
//! active tab, its recent scopes and the registered sidebar sections.

use gpui::{
    AnyView, App, Context, Entity, FocusHandle, Focusable, IntoElement, Render, SharedString,
    Window, div, prelude::*,
};
use gpui_component::menu::{AppMenuBar, DropdownMenu as _, PopupMenuItem};
use kubyl_core::actions::{AddKubeconfig, FilterSidebar, NewKubeconfig, ScopeActiveTab};
use kubyl_core::{ActiveContext, ChromeRegistry, TabNamespaces};
use kubyl_kube::ConnectionManager;
use kubyl_kube::ui::{OpenClusters, PasteKubeconfig};
use kubyl_ui::{
    ActiveColors, INLINE_MENUS_MIN_WIDTH, IconButton, IconName, ScopeCard, SidebarDragStrip,
    TreeRow, app_menu_button, cluster_avatar, sizes, u, v_flex,
};

/// How many recent scopes the sidebar lists (the current one isn't among them).
const RECENT_ROWS: usize = 3;

pub struct Sidebar {
    /// The sections and whether each fills the remaining height.
    sections: Vec<(AnyView, bool)>,
    focus: FocusHandle,
    /// The application menus, listed in the header when the sidebar is wide enough (Windows and
    /// Linux; macOS has the system menu bar).
    menu_bar: Option<Entity<AppMenuBar>>,
    /// Current width in logical px, set by the workspace.
    width: f32,
    _subscriptions: Vec<gpui::Subscription>,
}

impl Focusable for Sidebar {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Sidebar {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let registered: Vec<_> = ChromeRegistry::global(cx).sidebar_sections().to_vec();
        let sections: Vec<(AnyView, bool)> = registered
            .iter()
            .map(|section| (section.build(window, cx), section.fills()))
            .collect();
        Self {
            sections,
            focus: cx.focus_handle(),
            menu_bar: (!cfg!(target_os = "macos")).then(|| AppMenuBar::new(cx)),
            width: sizes::SIDEBAR_WIDTH,
            _subscriptions: [
                Some(cx.observe_global::<ActiveContext>(|_, cx| cx.notify())),
                Some(cx.observe_global::<TabNamespaces>(|_, cx| cx.notify())),
                // Recent scopes and connection states.
                ConnectionManager::try_global(cx).map(|m| cx.observe(&m, |_, _, cx| cx.notify())),
            ]
            .into_iter()
            .flatten()
            .collect(),
        }
    }
}

impl Render for Sidebar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let context = ActiveContext::global(cx).clone();
        let inset = u(sizes::SIDEBAR_INSET);
        v_flex()
            .id("sidebar")
            .track_focus(&self.focus)
            .size_full()
            .p(inset)
            .bg(colors.background)
            .child(
                v_flex()
                    .size_full()
                    .rounded(u(11.0))
                    .bg(colors.sidebar)
                    .border_1()
                    .border_color(colors.sidebar_border)
                    .overflow_hidden()
                    .child(self.header(&cx.colors().clone()))
                    .child(match namespace_label(&context, cx) {
                        Some(label) => ScopeCard::new(context.cluster.clone()).namespace(label),
                        None => ScopeCard::new(context.cluster.clone()),
                    })
                    .children(recent_scopes(&context, &colors, cx))
                    .child(
                        v_flex()
                            .id("sidebar-sections")
                            .flex_1()
                            .min_h_0()
                            .overflow_hidden()
                            .children(self.sections.iter().map(|(view, fills)| {
                                if *fills {
                                    v_flex()
                                        .flex_1()
                                        .min_h_0()
                                        .overflow_hidden()
                                        .child(view.clone())
                                } else {
                                    div().flex_none().child(view.clone())
                                }
                            })),
                    ),
            )
    }
}

/// The scope card's namespace row: the active tab's namespaces, or for a tab without any
/// (Overview, Nodes) the namespace new tabs open in. `None` before a cluster is picked.
fn namespace_label(context: &ActiveContext, cx: &App) -> Option<SharedString> {
    context.cluster.as_ref()?;
    Some(match TabNamespaces::get(cx) {
        Some([]) => "All namespaces".into(),
        Some([one]) => one.clone().into(),
        Some(many) => format!("{} namespaces", many.len()).into(),
        None => context
            .namespace
            .clone()
            .unwrap_or_else(|| "All namespaces".into()),
    })
}

/// The Recent rows under the scope card: cluster / namespace pairs used last, newest first,
/// without the one shown. Clicking one scopes the active tab to it.
fn recent_scopes(
    context: &ActiveContext,
    colors: &kubyl_ui::Colors,
    cx: &App,
) -> Option<gpui::AnyElement> {
    let manager = ConnectionManager::try_global(cx)?;
    let manager = manager.read(cx);
    let shown = (
        context.cluster.as_ref().map(|c| c.id.clone()),
        context.namespace.as_ref().map(|n| n.to_string()),
    );
    let rows: Vec<_> = manager
        .recent_scopes()
        .into_iter()
        .filter(|r| (Some(r.cluster.clone()), r.namespace.clone()) != shown)
        .take(RECENT_ROWS)
        .enumerate()
        .map(|(ix, scope)| {
            let name = manager.display_name(&scope.cluster);
            let color = manager.color(&scope.cluster, cx);
            let production = manager.context_settings(&scope.cluster).production;
            let namespace: SharedString = scope
                .namespace
                .clone()
                .unwrap_or_else(|| "All namespaces".into())
                .into();
            let action = ScopeActiveTab {
                cluster: scope.cluster.clone(),
                namespaces: Some(scope.namespace.clone().into_iter().collect()),
            };
            let full: SharedString = format!("{name} / {namespace}").into();
            // The avatar names the cluster; the row reads as the namespace, like the card.
            TreeRow::new(("recent-scope", ix), namespace)
                .detail(name.clone())
                .leading(
                    // In the icon column of the rows below.
                    div()
                        .flex_none()
                        .ml(u(19.0))
                        .child(cluster_avatar(&name, color, production, 16.0, colors)),
                )
                .tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(full.clone()).build(window, cx)
                })
                .on_click(move |_, window, cx| window.dispatch_action(Box::new(action.clone()), cx))
        })
        .collect();
    if rows.is_empty() {
        return None;
    }
    Some(
        v_flex()
            .flex_none()
            .mt(u(-6.0))
            .mb(u(4.0))
            .child(TreeRow::new("recent-heading", "Recent").heading(true))
            .children(rows)
            .into_any_element(),
    )
}

impl Sidebar {
    /// Tells the sidebar how wide it is, which decides between inline menus and the burger.
    pub fn set_width(&mut self, width: f32, cx: &mut Context<Self>) {
        if (self.width - width).abs() >= 0.5 {
            self.width = width;
            cx.notify();
        }
    }

    /// The drag strip with the traffic lights, and the kubeconfig and filter buttons.
    fn header(&self, colors: &kubyl_ui::Colors) -> SidebarDragStrip {
        let mut strip = SidebarDragStrip::new();
        match &self.menu_bar {
            Some(bar) if self.width >= INLINE_MENUS_MIN_WIDTH => {
                strip = strip.start_child(bar.clone())
            }
            Some(_) => strip = strip.start_child(app_menu_button(colors)),
            None => {}
        }
        strip
            .end_child(
                IconButton::new("filter-kinds", IconName::Search)
                    .icon_size(13.0)
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(FilterSidebar), cx)),
            )
            .end_child(
                kubyl_ui::dropdown_icon_button("add-kubeconfig", IconName::Plus, colors)
                    .dropdown_menu(|menu, _, _| {
                        menu.item(PopupMenuItem::new("New kubeconfig…").on_click(
                            |_, window, cx| window.dispatch_action(Box::new(NewKubeconfig), cx),
                        ))
                        .item(
                            PopupMenuItem::new("Add kubeconfig file or folder…").on_click(
                                |_, window, cx| window.dispatch_action(Box::new(AddKubeconfig), cx),
                            ),
                        )
                        .item(PopupMenuItem::new("Paste kubeconfig YAML…").on_click(
                            |_, window, cx| window.dispatch_action(Box::new(PasteKubeconfig), cx),
                        ))
                        .separator()
                        .item(
                            PopupMenuItem::new("Manage kubeconfigs").on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(OpenClusters), cx)
                            }),
                        )
                    }),
            )
    }
}
