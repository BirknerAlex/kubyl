//! The cluster picker (`SwitchCluster`, the scope card's cluster row): Recent clusters, the
//! user's folders, then the other contexts by kubeconfig, with status, PROD and a filter that
//! also matches folder names and servers. ↑/↓ to move, ↵ to switch, esc to close. Right-click a
//! cluster to connect, disconnect or file it in a folder; right-click a folder to rename or
//! delete it.

use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, FontWeight, IntoElement,
    KeyBinding, Render, SharedString, Subscription, WeakEntity, Window, actions, div, prelude::*,
};
use gpui_component::WindowExt as _;
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::menu::{ContextMenuExt as _, PopupMenuItem};
use kubyl_core::ClusterId;
use kubyl_kube_core::folders::ClusterFolders;
use kubyl_settings::State;
use kubyl_ui::{ActiveColors, Icon, IconName, Kbd, StatusDot, fonts, h_flex, u, v_flex};

use super::{open_clusters, switch_to};
use crate::kubeconfig::SourceKind;
use crate::settings::display_path;
use crate::{ConnectionManager, ConnectionStateExt as _};

actions!(
    cluster_switcher,
    [
        SelectNext,
        SelectPrevious,
        Confirm,
        ToggleConnection,
        MoveToFolder
    ]
);

const CONTEXT: &str = "ClusterSwitcher";

/// How many recently used clusters lead the list.
const RECENT: usize = 3;

pub(crate) fn bind_keys(cx: &mut App) {
    // The filter input has focus; `> Input` makes these win over the input's own up/down.
    let in_input = format!("{CONTEXT} > Input");
    cx.bind_keys([
        KeyBinding::new("down", SelectNext, Some(CONTEXT)),
        KeyBinding::new("up", SelectPrevious, Some(CONTEXT)),
        KeyBinding::new("enter", Confirm, Some(CONTEXT)),
        KeyBinding::new("down", SelectNext, Some(&in_input)),
        KeyBinding::new("up", SelectPrevious, Some(&in_input)),
    ]);
    for context in [CONTEXT, in_input.as_str()] {
        cx.bind_keys([
            kubyl_core::keys::binding("secondary-backspace", ToggleConnection, Some(context), cx),
            kubyl_core::keys::binding("secondary-m", MoveToFolder, Some(context), cx),
        ]);
    }
}

/// Opens the switcher in `window`.
pub fn open_switcher(window: &mut Window, cx: &mut App) {
    let anchor = kubyl_ui::take_picker_anchor(cx);
    let view = cx.new(|cx| ClusterSwitcher::new(window, cx));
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

/// The group a row is listed under.
#[derive(Clone, PartialEq)]
enum Section {
    Recent,
    /// A user folder: id and name.
    Folder(String, SharedString),
    /// A kubeconfig source.
    Source(SharedString),
}

struct Item {
    id: ClusterId,
    section: Section,
    name: SharedString,
    server: String,
    color: gpui::Hsla,
    state_color: gpui::Hsla,
    state: String,
    connected: bool,
    production: bool,
    active: bool,
    /// The folder the cluster is filed in.
    folder: Option<String>,
}

/// What the input is for.
#[derive(Clone, PartialEq)]
enum Naming {
    /// Filtering clusters.
    Off,
    /// Naming a new folder for this cluster.
    NewFolder(ClusterId),
    /// Renaming this folder.
    Rename(String),
    /// Filing this cluster in the folder named (made if there's none of that name).
    MoveTo(ClusterId),
}

pub struct ClusterSwitcher {
    query: Entity<InputState>,
    selected: usize,
    naming: Naming,
    focus: FocusHandle,
    _subscription: Subscription,
}

impl ClusterSwitcher {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("Switch to cluster…"));
        let subscription = cx.subscribe_in(
            &query,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    if this.naming == Naming::Off {
                        this.selected = 0;
                    }
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.confirm(window, cx),
                _ => {}
            },
        );
        let mut this = Self {
            query,
            selected: 0,
            naming: Naming::Off,
            focus: cx.focus_handle(),
            _subscription: subscription,
        };
        // The most recent other cluster, so ↵ goes back to where you were (like ⌘⇥).
        let items = this.items(cx);
        this.selected = items
            .iter()
            .position(|i| !i.active)
            .filter(|ix| items[*ix].section == Section::Recent)
            .or_else(|| items.iter().position(|i| i.active))
            .unwrap_or(0);
        this
    }

    fn items(&self, cx: &App) -> Vec<Item> {
        let query = if self.naming == Naming::Off {
            self.query.read(cx).value().to_lowercase()
        } else {
            String::new()
        };
        let manager = ConnectionManager::global(cx);
        let manager = manager.read(cx);
        let colors = cx.colors();
        let folders = State::get::<ClusterFolders>(cx);
        let item = |id: &ClusterId, section: Section| -> Option<Item> {
            let context = manager.context(id)?;
            let state = manager.state(id);
            Some(Item {
                id: id.clone(),
                section,
                name: manager.display_name(id),
                server: context.server.clone().unwrap_or_default(),
                color: manager.color(id, cx),
                state_color: state.color(colors),
                state: state.label(),
                connected: state.is_connected(),
                production: manager.context_settings(id).production,
                active: manager.active() == Some(id),
                folder: folders.folder_of(id.as_str()).map(|f| f.id.clone()),
            })
        };
        let matches = |id: &ClusterId, folder: Option<&str>| {
            query.is_empty()
                || manager.display_name(id).to_lowercase().contains(&query)
                || folder.is_some_and(|f| f.to_lowercase().contains(&query))
                || manager
                    .context(id)
                    .and_then(|c| c.server.as_deref())
                    .unwrap_or_default()
                    .to_lowercase()
                    .contains(&query)
        };

        let mut items = Vec::new();
        if query.is_empty() {
            let mut seen = Vec::new();
            for scope in manager.recent_scopes() {
                if seen.len() == RECENT {
                    break;
                }
                // The active cluster is listed (checked) in its own group below.
                if manager.active() != Some(&scope.cluster) && !seen.contains(&scope.cluster) {
                    seen.push(scope.cluster.clone());
                    items.extend(item(&scope.cluster, Section::Recent));
                }
            }
        }
        // A cluster under Recent isn't listed again in its folder or kubeconfig.
        let recent: Vec<ClusterId> = items.iter().map(|i| i.id.clone()).collect();
        let known: Vec<ClusterId> = manager
            .contexts()
            .map(|c| c.id.clone())
            .filter(|id| !recent.contains(id))
            .collect();
        for folder in &folders.folders {
            let section = Section::Folder(folder.id.clone(), folder.name.clone().into());
            for member in &folder.members {
                let id = ClusterId::new(member.clone());
                if known.contains(&id) && matches(&id, Some(&folder.name)) {
                    items.extend(item(&id, section.clone()));
                }
            }
        }
        for context in manager.contexts() {
            if folders.folder_of(context.id.as_str()).is_some()
                || recent.contains(&context.id)
                || !matches(&context.id, None)
            {
                continue;
            }
            let source = match context.source {
                SourceKind::Env => format!("$KUBECONFIG · {}", display_path(&context.file)),
                _ => display_path(&context.file),
            };
            items.extend(item(&context.id, Section::Source(source.into())));
        }
        items
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match std::mem::replace(&mut self.naming, Naming::Off) {
            Naming::Off => {}
            naming => {
                let name = self.query.read(cx).value().to_string();
                State::update::<ClusterFolders>(cx, |folders| match &naming {
                    Naming::NewFolder(cluster) => {
                        if let Some(id) = folders.create(&name) {
                            folders.move_to(cluster.as_str(), &id);
                        }
                    }
                    Naming::Rename(id) => folders.rename(id, &name),
                    Naming::MoveTo(cluster) => {
                        let existing = folders
                            .folders
                            .iter()
                            .find(|f| f.name.eq_ignore_ascii_case(name.trim()))
                            .map(|f| f.id.clone());
                        if let Some(id) = existing.or_else(|| folders.create(&name)) {
                            folders.move_to(cluster.as_str(), &id);
                        }
                    }
                    Naming::Off => {}
                });
                self.set_query("", "Switch to cluster…", window, cx);
                return;
            }
        }
        let items = self.items(cx);
        if let Some(item) = items.get(self.selected) {
            let id = item.id.clone();
            window.close_dialog(cx);
            switch_to(&id, window, cx);
        }
    }

    fn set_query(
        &mut self,
        value: &str,
        placeholder: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let value = value.to_string();
        let placeholder = placeholder.to_string();
        self.query.update(cx, |input, cx| {
            input.set_placeholder(placeholder, window, cx);
            input.set_value(value, window, cx);
        });
        let focus = self.query.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    /// Asks for a folder name in the filter field.
    fn start_naming(&mut self, naming: Naming, window: &mut Window, cx: &mut Context<Self>) {
        let (value, placeholder) = match &naming {
            Naming::NewFolder(_) => (String::new(), "New folder name, then ↵".to_string()),
            Naming::MoveTo(cluster) => {
                let folders = State::get::<ClusterFolders>(cx);
                let names: Vec<String> = folders.folders.iter().map(|f| f.name.clone()).collect();
                let current = folders
                    .folder_of(cluster.as_str())
                    .map(|f| f.name.clone())
                    .unwrap_or_default();
                let hint = if names.is_empty() {
                    "Folder name, then ↵".to_string()
                } else {
                    format!("Folder ({}), then ↵", names.join(", "))
                };
                (current, hint)
            }
            Naming::Rename(id) => (
                State::get::<ClusterFolders>(cx)
                    .folders
                    .iter()
                    .find(|f| &f.id == id)
                    .map(|f| f.name.clone())
                    .unwrap_or_default(),
                "Folder name, then ↵".to_string(),
            ),
            Naming::Off => return,
        };
        self.naming = naming;
        self.set_query(&value, &placeholder, window, cx);
    }

    /// ⌘⌫: connects the selected cluster, or disconnects it.
    fn toggle_connection(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.items(cx).into_iter().nth(self.selected) else {
            return;
        };
        let manager = ConnectionManager::global(cx);
        manager.update(cx, |m, cx| {
            if item.connected {
                m.disconnect(&item.id, cx);
            } else {
                m.connect_interactive(&item.id, cx);
            }
        });
        cx.notify();
    }

    /// ⌘M: asks for the folder to file the selected cluster in.
    fn move_to_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(item) = self.items(cx).into_iter().nth(self.selected) {
            self.start_naming(Naming::MoveTo(item.id), window, cx);
        }
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let count = self.items(cx).len();
        if count > 0 {
            self.selected = (self.selected as isize + delta).rem_euclid(count as isize) as usize;
            cx.notify();
        }
    }
}

/// The right-click menu of a cluster row.
fn cluster_menu(
    menu: gpui_component::menu::PopupMenu,
    item: (ClusterId, bool, Option<String>),
    this: WeakEntity<ClusterSwitcher>,
    window: &mut Window,
    cx: &mut Context<gpui_component::menu::PopupMenu>,
) -> gpui_component::menu::PopupMenu {
    let (id, connected, folder) = item;
    let switch = id.clone();
    let connection = id.clone();
    let menu = menu
        .item(PopupMenuItem::new("Switch").on_click(move |_, window, cx| {
            window.close_dialog(cx);
            switch_to(&switch, window, cx);
        }))
        .separator()
        .item(
            PopupMenuItem::new(if connected { "Disconnect" } else { "Connect" }).on_click(
                move |_, _, cx| {
                    let manager = ConnectionManager::global(cx);
                    manager.update(cx, |m, cx| {
                        if connected {
                            m.disconnect(&connection, cx);
                        } else {
                            m.connect_interactive(&connection, cx);
                        }
                    });
                },
            ),
        )
        .separator();
    let folders = State::get::<ClusterFolders>(cx);
    let submenu_id = id.clone();
    let submenu_this = this.clone();
    let current = folder.clone();
    let menu = menu.submenu("Move to folder", window, cx, move |mut menu, _, _| {
        for f in &folders.folders {
            let fid = f.id.clone();
            let cluster = submenu_id.clone();
            menu = menu.item(
                PopupMenuItem::new(f.name.clone())
                    .checked(current.as_deref() == Some(f.id.as_str()))
                    .on_click(move |_, _, cx| {
                        State::update::<ClusterFolders>(cx, |folders| {
                            folders.move_to(cluster.as_str(), &fid)
                        });
                    }),
            );
        }
        if !folders.folders.is_empty() {
            menu = menu.separator();
        }
        let cluster = submenu_id.clone();
        let this = submenu_this.clone();
        menu.item(
            PopupMenuItem::new("New folder…").on_click(move |_, window, cx| {
                let cluster = cluster.clone();
                this.update(cx, |this, cx| {
                    this.start_naming(Naming::NewFolder(cluster), window, cx)
                })
                .ok();
            }),
        )
    });
    match folder {
        Some(_) => menu.item(
            PopupMenuItem::new("Remove from folder").on_click(move |_, _, cx| {
                State::update::<ClusterFolders>(cx, |folders| folders.unfile(id.as_str()));
            }),
        ),
        None => menu,
    }
}

impl Focusable for ClusterSwitcher {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ClusterSwitcher {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let items = self.items(cx);
        self.selected = self.selected.min(items.len().saturating_sub(1));
        let selected_connected = items.get(self.selected).is_some_and(|i| i.connected);
        let weak = cx.entity().downgrade();
        let mut list = v_flex().p(u(6.0));
        let mut last_section: Option<Section> = None;
        for (ix, item) in items.iter().enumerate() {
            if last_section.as_ref() != Some(&item.section) {
                last_section = Some(item.section.clone());
                let (label, path): (SharedString, Option<SharedString>) = match &item.section {
                    Section::Recent => ("Recent".into(), None),
                    Section::Folder(_, name) => (name.clone(), None),
                    Section::Source(source) => ("Kubeconfig".into(), Some(source.clone())),
                };
                // One section label style; a kubeconfig's path follows in tertiary mono.
                let header = h_flex()
                    .id(SharedString::from(format!("section-{ix}")))
                    .px(u(12.0))
                    .pt(u(10.0))
                    .pb(u(4.0))
                    .gap(u(6.0))
                    .text_size(u(11.0))
                    .text_color(colors.text_faint)
                    .child(
                        div()
                            .flex_none()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(label),
                    )
                    .when_some(path, |this, path| {
                        this.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_family(fonts::MONO)
                                .child(path),
                        )
                    });
                list = match &item.section {
                    Section::Folder(id, _) => {
                        let rename = id.clone();
                        let delete = id.clone();
                        let this = weak.clone();
                        list.child(header.context_menu(move |menu, _, _| {
                            let rename = rename.clone();
                            let delete = delete.clone();
                            let this = this.clone();
                            menu.item(PopupMenuItem::new("Rename…").on_click(
                                move |_, window, cx| {
                                    let rename = rename.clone();
                                    this.update(cx, |this, cx| {
                                        this.start_naming(Naming::Rename(rename), window, cx)
                                    })
                                    .ok();
                                },
                            ))
                            .item(
                                PopupMenuItem::new("Delete folder").on_click(move |_, _, cx| {
                                    State::update::<ClusterFolders>(cx, |f| f.delete(&delete));
                                }),
                            )
                        }))
                    }
                    _ => list.child(header),
                };
            }
            let selected = ix == self.selected;
            let hover = colors.hover;
            let menu_item = (item.id.clone(), item.connected, item.folder.clone());
            let this = weak.clone();
            list = list.child(
                h_flex()
                    .id(("cluster", ix))
                    .h(u(32.0))
                    .pl(u(6.0))
                    .pr(u(12.0))
                    .gap(u(8.0))
                    .rounded(u(5.0))
                    .cursor_pointer()
                    .when(selected, |this| this.bg(colors.selection))
                    .when(!selected, |this| this.hover(move |s| s.bg(hover)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.selected = ix;
                        this.confirm(window, cx);
                    }))
                    .context_menu(move |menu, window, cx| {
                        cluster_menu(menu, menu_item.clone(), this.clone(), window, cx)
                    })
                    // The check slot, where the palette marks its selected row.
                    .child(div().flex_none().w(u(14.0)).when(item.active, |this| {
                        this.child(Icon::new(IconName::Check).size(13.0).color(colors.accent))
                    }))
                    .child(kubyl_ui::cluster_avatar(
                        &item.name,
                        item.color,
                        item.production,
                        20.0,
                        &colors,
                    ))
                    .child(
                        div()
                            .flex_none()
                            .font_weight(if item.active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .child(item.name.clone()),
                    )
                    .when(item.production, |this| this.child(kubyl_ui::ProdBadge))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(fonts::MONO)
                            .text_size(u(11.5))
                            .text_color(colors.text_dim)
                            .child(item.server.clone()),
                    )
                    // The dot carries the state; the words stay quiet.
                    .child(
                        h_flex()
                            .flex_none()
                            .gap(u(6.0))
                            .text_size(u(11.5))
                            .text_color(colors.text_faint)
                            .child(StatusDot::new(item.state_color))
                            .child(item.state.clone()),
                    ),
            );
        }
        if items.is_empty() {
            list = list.child(
                div()
                    .px(u(12.0))
                    .py(u(10.0))
                    .text_color(colors.text_dim)
                    .child("No matching cluster."),
            );
        }

        v_flex()
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.move_selection(1, cx)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.move_selection(-1, cx)))
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.confirm(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleConnection, _, cx| this.toggle_connection(cx)))
            .on_action(
                cx.listener(|this, _: &MoveToFolder, window, cx| this.move_to_folder(window, cx)),
            )
            .text_color(colors.text)
            .text_size(u(13.0))
            .child(
                div()
                    .p(u(8.0))
                    .border_b_1()
                    .border_color(colors.border_variant)
                    .child(
                        Input::new(&self.query)
                            .prefix(
                                Icon::new(IconName::ShipWheel)
                                    .size(13.0)
                                    .color(colors.accent),
                            )
                            .appearance(false),
                    ),
            )
            .child(
                div()
                    .id("cluster-list")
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
                            .child("switch"),
                    )
                    .child(
                        h_flex()
                            .gap(u(4.0))
                            .child(Kbd::keystroke("up"))
                            .child(Kbd::keystroke("down"))
                            .child("move"),
                    )
                    .child(
                        h_flex()
                            .gap(u(4.0))
                            .child(Kbd::keystroke("secondary-backspace"))
                            .child(if selected_connected {
                                "disconnect"
                            } else {
                                "connect"
                            }),
                    )
                    .child(
                        h_flex()
                            .gap(u(4.0))
                            .child(Kbd::keystroke("secondary-m"))
                            .child("folder"),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("manage-clusters")
                            .text_color(colors.accent)
                            .cursor_pointer()
                            .on_click(|_, window, cx| {
                                window.close_dialog(cx);
                                open_clusters(window, cx);
                            })
                            .child("Manage kubeconfigs…"),
                    ),
            )
    }
}
