//! The namespace switcher (`SwitchNamespace`, the scope card's namespace row): namespaces of the
//! active tab's cluster, "all namespaces", and a star per row to pin one. Enter scopes the active
//! tab, ⌘↵ adds or removes a namespace from its selection, ⌥↵ scopes every tab of the cluster.

use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, IntoElement, KeyBinding, Render,
    SharedString, Subscription, Window, actions, div, prelude::*,
};
use gpui_component::WindowExt as _;
use gpui_component::input::{Input, InputEvent, InputState};
use kubyl_core::actions::ScopeActiveTab;
use kubyl_core::{ActiveContext, ClusterId, Gvr, Notification, NotificationCenter, TabNamespaces};
use kubyl_kube::ConnectionManager;
use kubyl_resources::{ResourceStores, StoreHandle, StoreKey};
use kubyl_ui::{ActiveColors, Icon, IconButton, IconName, Kbd, fonts, h_flex, u, v_flex};

use crate::favorites::Favorites;

actions!(
    namespace_switcher,
    [
        SelectNext,
        SelectPrevious,
        Confirm,
        ToggleFavorite,
        ToggleSelected,
        ApplyToAllTabs
    ]
);

const CONTEXT: &str = "NamespaceSwitcher";

pub(crate) fn init(cx: &mut App) {
    let in_input = format!("{CONTEXT} > Input");
    cx.bind_keys([
        KeyBinding::new("down", SelectNext, Some(CONTEXT)),
        KeyBinding::new("up", SelectPrevious, Some(CONTEXT)),
        KeyBinding::new("enter", Confirm, Some(CONTEXT)),
        KeyBinding::new("down", SelectNext, Some(&in_input)),
        KeyBinding::new("up", SelectPrevious, Some(&in_input)),
        kubyl_core::keys::binding("secondary-p", ToggleFavorite, Some(CONTEXT), cx),
        kubyl_core::keys::binding("secondary-enter", ToggleSelected, Some(&in_input), cx),
        kubyl_core::keys::binding("secondary-enter", ToggleSelected, Some(CONTEXT), cx),
        kubyl_core::keys::binding("alt-enter", ApplyToAllTabs, Some(&in_input), cx),
        kubyl_core::keys::binding("alt-enter", ApplyToAllTabs, Some(CONTEXT), cx),
    ]);
}

/// Opens the switcher for the active cluster.
pub fn open(window: &mut Window, cx: &mut App) {
    let Some(cluster) = ActiveContext::global(cx)
        .cluster
        .as_ref()
        .map(|c| c.id.clone())
    else {
        NotificationCenter::push(cx, Notification::info("Pick a cluster first."));
        return;
    };
    let anchor = kubyl_ui::take_picker_anchor(cx);
    let view = cx.new(|cx| NamespaceSwitcher::new(cluster, window, cx));
    let colors = cx.colors().clone();
    let dialog_view = view.clone();
    window.open_dialog(cx, move |dialog, window, _| {
        // The pickers share one size; from the scope card they drop down under it.
        kubyl_ui::place_picker(dialog, 560., anchor, window)
            .p_0()
            .bg(colors.panel)
            .close_button(false)
            .child(dialog_view.clone())
    });
    let focus = view.read(cx).query.read(cx).focus_handle(cx);
    window.focus(&focus, cx);
}

/// What confirming a row does.
#[derive(Clone, Copy, PartialEq)]
enum Apply {
    /// The active tab shows only this namespace (or all).
    Only,
    /// Adds the namespace to the active tab's selection, or removes it.
    Toggle,
    /// Every tab of the cluster shows it (the old global switch).
    AllTabs,
}

pub struct NamespaceSwitcher {
    cluster: ClusterId,
    /// The active tab's namespaces when it opened (empty = all).
    current: Vec<String>,
    query: Entity<InputState>,
    selected: usize,
    focus: FocusHandle,
    /// Pod names of the cluster (a metadata watch), for the per-namespace counts.
    pods: StoreHandle,
    _subscriptions: Vec<Subscription>,
}

/// Pods per namespace, and how many of them are failing (when a full pod list of the cluster is
/// loaded anyway, e.g. by the Overview).
#[derive(Default)]
struct PodCounts {
    total: std::collections::HashMap<String, usize>,
    failing: std::collections::HashMap<String, usize>,
}

fn pods_gvr() -> Gvr {
    Gvr::new("", "v1", "pods")
}

fn namespace_of(object: &serde_json::Value) -> Option<&str> {
    object
        .pointer("/metadata/namespace")
        .and_then(|v| v.as_str())
}

impl NamespaceSwitcher {
    fn new(cluster: ClusterId, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("Switch to namespace…"));
        let subscriptions =
            vec![
                cx.subscribe_in(&query, window, |this, _, event: &InputEvent, window, cx| {
                    match event {
                        InputEvent::Change => {
                            this.selected = 0;
                            cx.notify();
                        }
                        InputEvent::PressEnter { .. } => this.confirm(Apply::Only, window, cx),
                        _ => {}
                    }
                }),
                cx.observe(&Favorites::global(cx), |_, _, cx| cx.notify()),
            ];
        let current = match TabNamespaces::get(cx) {
            Some(namespaces) => namespaces.to_vec(),
            None => ActiveContext::global(cx)
                .namespace
                .iter()
                .map(|n| n.to_string())
                .collect(),
        };
        let pods = ResourceStores::acquire(
            cx,
            StoreKey::new(cluster.clone(), pods_gvr(), None).metadata(),
        );
        let mut subscriptions = subscriptions;
        subscriptions.push(cx.observe(pods.entity(), |_, _, cx| cx.notify()));
        let mut this = Self {
            cluster,
            current,
            query,
            selected: 0,
            focus: cx.focus_handle(),
            pods,
            _subscriptions: subscriptions,
        };
        if let Some(ix) = this.items(cx).iter().position(|n| this.is_current(n)) {
            this.selected = ix;
        }
        this
    }

    fn pod_counts(&self, cx: &App) -> PodCounts {
        let mut counts = PodCounts::default();
        let store = self.pods.entity().read(cx);
        if store.status().is_ready() {
            for object in store.objects().values() {
                if let Some(ns) = namespace_of(object) {
                    *counts.total.entry(ns.to_string()).or_default() += 1;
                }
            }
        }
        let full = StoreKey::new(self.cluster.clone(), pods_gvr(), None);
        if let Some(store) = ResourceStores::peek(cx, &full) {
            let store = store.read(cx);
            if store.status().is_ready() {
                for object in store.objects().values() {
                    if kubyl_resources::columns::is_failing("", "Pod", object)
                        && let Some(ns) = namespace_of(object)
                    {
                        *counts.failing.entry(ns.to_string()).or_default() += 1;
                    }
                }
            }
        }
        counts
    }

    /// `None` = all namespaces, then the names matching the query.
    fn items(&self, cx: &App) -> Vec<Option<SharedString>> {
        let query = self.query.read(cx).value().to_lowercase();
        let names = ConnectionManager::try_global(cx)
            .map(|m| m.read(cx).namespaces(&self.cluster).names)
            .unwrap_or_default();
        let mut items = Vec::new();
        if query.is_empty() {
            items.push(None);
        }
        // The tab's namespaces first, then pinned ones, each group in the listed order.
        let favorites = Favorites::global(cx);
        let mut names: Vec<String> = names
            .into_iter()
            .filter(|n| query.is_empty() || n.to_lowercase().contains(&query))
            .collect();
        // Then namespaces with failing pods, so problems aren't below the fold.
        let failing = self.pod_counts(cx).failing;
        names.sort_by_key(|n| {
            let current = self.current.contains(n);
            let pinned = favorites
                .read(cx)
                .namespace_position(&self.cluster, n, cx)
                .is_some();
            (!current, !pinned, !failing.contains_key(n))
        });
        items.extend(names.into_iter().map(|n| Some(SharedString::from(n))));
        // A typed name that isn't listed (listing forbidden) can still be used.
        if !query.is_empty() && !items.iter().any(|i| i.as_deref() == Some(query.as_str())) {
            items.push(Some(query.into()));
        }
        items
    }

    /// Whether the active tab shows `item` (`None` = all namespaces).
    fn is_current(&self, item: &Option<SharedString>) -> bool {
        match item {
            Some(ns) => self.current.iter().any(|c| c == ns.as_ref()),
            None => self.current.is_empty(),
        }
    }

    fn confirm(&mut self, apply: Apply, window: &mut Window, cx: &mut Context<Self>) {
        let items = self.items(cx);
        let Some(namespace) = items.get(self.selected).cloned() else {
            return;
        };
        let namespace = namespace.map(|n| n.to_string());
        if apply == Apply::AllTabs {
            window.close_dialog(cx);
            let active = ActiveContext::global(cx).clone();
            ActiveContext::set(
                cx,
                ActiveContext {
                    namespace: namespace.map(SharedString::from),
                    ..active
                },
            );
            return;
        }
        let namespaces = match (apply, namespace) {
            (Apply::Toggle, Some(ns)) => {
                let mut next = self.current.clone();
                if let Some(ix) = next.iter().position(|n| *n == ns) {
                    next.remove(ix);
                } else {
                    next.push(ns);
                }
                next.sort();
                next
            }
            (_, Some(ns)) => vec![ns],
            (_, None) => Vec::new(),
        };
        // Toggling keeps the picker open to pick more.
        if apply == Apply::Toggle {
            self.current = namespaces.clone();
            cx.notify();
        } else {
            window.close_dialog(cx);
        }
        window.dispatch_action(
            Box::new(ScopeActiveTab {
                cluster: self.cluster.clone(),
                namespaces: Some(namespaces),
            }),
            cx,
        );
    }

    fn toggle_favorite(&mut self, namespace: &str, cx: &mut Context<Self>) {
        let Some(context) = ConnectionManager::global(cx)
            .read(cx)
            .context(&self.cluster)
            .cloned()
        else {
            return;
        };
        Favorites::global(cx).update(cx, |f, cx| {
            f.toggle_namespace(&context, namespace, cx);
        });
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let count = self.items(cx).len();
        if count > 0 {
            self.selected = (self.selected as isize + delta).rem_euclid(count as isize) as usize;
            cx.notify();
        }
    }
}

impl Focusable for NamespaceSwitcher {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for NamespaceSwitcher {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let items = self.items(cx);
        self.selected = self.selected.min(items.len().saturating_sub(1));
        let manager = ConnectionManager::global(cx);
        let (cluster_name, listed, from_kubeconfig) = {
            let m = manager.read(cx);
            let namespaces = m.namespaces(&self.cluster);
            // The namespaces of a group's contexts (`oc project`), or of the kubeconfig while
            // listing is forbidden, are marked.
            let group = m.context(&self.cluster).is_some_and(|c| c.is_group());
            let from_kubeconfig = if group || !namespaces.listed {
                namespaces.kubeconfig
            } else {
                Vec::new()
            };
            (
                m.display_name(&self.cluster),
                namespaces.listed,
                from_kubeconfig,
            )
        };
        let favorites = Favorites::global(cx);
        let counts = self.pod_counts(cx);
        let mut list = v_flex().p(u(6.0));
        let mut last_section = None;
        for (ix, item) in items.iter().enumerate() {
            // Sections as `items` orders them: current, pinned, with problems, the rest.
            let section = item.as_ref().map(|ns| {
                if self.current.iter().any(|c| c == ns.as_ref()) {
                    "Current"
                } else if favorites
                    .read(cx)
                    .namespace_position(&self.cluster, ns, cx)
                    .is_some()
                {
                    "Pinned"
                } else if counts.failing.contains_key(ns.as_ref()) {
                    "Failing pods"
                } else {
                    "Namespaces"
                }
            });
            if section.is_some() && section != last_section {
                last_section = section;
                list = list.child(
                    div()
                        .px(u(12.0))
                        .pt(u(10.0))
                        .pb(u(4.0))
                        .text_size(u(11.0))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(colors.text_faint)
                        .children(section),
                );
            }
            let selected = ix == self.selected;
            let hover = colors.hover;
            let is_current = self.is_current(item);
            let starred = match item {
                Some(ns) => favorites
                    .read(cx)
                    .namespace_position(&self.cluster, ns, cx)
                    .is_some(),
                None => false,
            };
            let kubeconfig = item
                .as_ref()
                .is_some_and(|ns| from_kubeconfig.iter().any(|k| k == ns.as_ref()));
            let label = item.clone().unwrap_or_else(|| "All namespaces".into());
            let row = h_flex()
                .id(("namespace", ix))
                .h(u(30.0))
                .pl(u(6.0))
                .pr(u(12.0))
                .gap(u(8.0))
                .rounded(u(5.0))
                .cursor_pointer()
                .when(selected, |this| this.bg(colors.selection))
                .when(!selected, |this| this.hover(move |s| s.bg(hover)))
                .on_click(
                    cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                        this.selected = ix;
                        let modifiers = event.modifiers();
                        let apply = if modifiers.alt {
                            Apply::AllTabs
                        } else if modifiers.secondary(cx) || modifiers.shift {
                            Apply::Toggle
                        } else {
                            Apply::Only
                        };
                        this.confirm(apply, window, cx);
                    }),
                )
                // The check slot, where the palette marks its selected row.
                .child(div().flex_none().w(u(14.0)).when(is_current, |this| {
                    this.child(Icon::new(IconName::Check).size(13.0).color(colors.accent))
                }))
                .child(
                    Icon::new(if item.is_some() {
                        IconName::Folder
                    } else {
                        IconName::Layers
                    })
                    .size(14.0),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .when(item.is_some(), |this| {
                            this.font_family(fonts::MONO).text_size(u(12.5))
                        })
                        .when(is_current, |this| {
                            this.font_weight(gpui::FontWeight::MEDIUM)
                        })
                        .child(label),
                )
                .map(|this| {
                    let (total, failing) = match item {
                        Some(ns) => (
                            counts.total.get(ns.as_ref()).copied(),
                            counts.failing.get(ns.as_ref()).copied().unwrap_or(0),
                        ),
                        None => (
                            (!counts.total.is_empty()).then(|| counts.total.values().sum()),
                            counts.failing.values().sum(),
                        ),
                    };
                    // A fixed slot, so the counts line up with and without a badge.
                    this.child(
                        h_flex()
                            .flex_none()
                            .w(u(22.0))
                            .justify_end()
                            .when(failing > 0, |this| {
                                this.child(kubyl_ui::problem_badge(failing, &colors))
                            }),
                    )
                    .when_some(total, |this, total| {
                        this.child(
                            div()
                                .flex_none()
                                .min_w(u(24.0))
                                .text_right()
                                .text_size(u(11.5))
                                .text_color(colors.text_faint)
                                .child(format!("{total}")),
                        )
                    })
                })
                .when(kubeconfig, |this| {
                    this.child(
                        div()
                            .flex_none()
                            .text_size(u(11.5))
                            .text_color(colors.text_dim)
                            .child("from kubeconfig"),
                    )
                });
            // The star shows on pinned rows and the selected one (⌘P pins it).
            let row = match item.clone() {
                Some(ns) if starred || selected => row.child(
                    IconButton::new(
                        ("star", ix),
                        if starred {
                            IconName::StarFilled
                        } else {
                            IconName::Star
                        },
                    )
                    .icon_size(13.0)
                    .toggled(starred)
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_favorite(&ns, cx))),
                ),
                _ => row,
            };
            list = list.child(row);
        }
        v_flex()
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.move_selection(1, cx)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.move_selection(-1, cx)))
            .on_action(
                cx.listener(|this, _: &Confirm, window, cx| this.confirm(Apply::Only, window, cx)),
            )
            .on_action(cx.listener(|this, _: &ToggleSelected, window, cx| {
                this.confirm(Apply::Toggle, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ApplyToAllTabs, window, cx| {
                this.confirm(Apply::AllTabs, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleFavorite, _, cx| {
                if let Some(Some(ns)) = this.items(cx).get(this.selected).cloned() {
                    this.toggle_favorite(&ns, cx);
                }
            }))
            .text_color(colors.text)
            .text_size(u(13.0))
            .child(
                div()
                    .p(u(8.0))
                    .border_b_1()
                    .border_color(colors.border_variant)
                    .child(
                        Input::new(&self.query)
                            .prefix(Icon::new(IconName::Folder).size(13.0).color(colors.accent))
                            .appearance(false),
                    ),
            )
            .child(
                div()
                    .id("namespace-list")
                    .max_h(u(420.0))
                    .overflow_y_scroll()
                    .child(list),
            )
            .child(
                h_flex()
                    .gap(u(16.0))
                    .px(u(14.0))
                    .py(u(8.0))
                    .border_t_1()
                    .border_color(colors.border_variant)
                    .text_size(u(11.5))
                    .text_color(colors.text_dim)
                    .child(
                        h_flex()
                            .gap(u(4.0))
                            .child(Kbd::keystroke("enter"))
                            .child("this tab"),
                    )
                    .child(
                        h_flex()
                            .gap(u(4.0))
                            .child(Kbd::keystroke("secondary-enter"))
                            .child("add to tab"),
                    )
                    .child(
                        h_flex()
                            .gap(u(4.0))
                            .child(Kbd::keystroke("alt-enter"))
                            .child("all tabs"),
                    )
                    .child(
                        h_flex()
                            .gap(u(4.0))
                            .child(Kbd::keystroke("secondary-p"))
                            .child("pin"),
                    )
                    .child(div().flex_1())
                    .child(if listed {
                        format!("{cluster_name}")
                    } else {
                        format!("{cluster_name} · listing forbidden, type a name")
                    }),
            )
    }
}
