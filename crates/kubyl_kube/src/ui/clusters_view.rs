//! The Clusters tab (mockup 10): the merged contexts as cards, the kubeconfig sources and what
//! Kubyl loads below them. The selected context (appearance, production safeguards, the
//! connection step by step, details) shows in the right dock's Details panel
//! ([`kubyl_core::Inspector`]).

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{
    AnyElement, AnyView, App, Bounds, ClickEvent, Context, Entity, ExternalPaths, FocusHandle,
    Focusable, FontWeight, Hsla, IntoElement, KeyBinding, Pixels, Render, ScrollHandle,
    SharedString, Styled, Subscription, Window, actions, div, point, prelude::*, px,
};
use gpui_component::Sizable as _;
use gpui_component::WindowExt as _;
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::scroll::ScrollableElement as _;
use kubyl_core::Tone;
use kubyl_core::actions::{EditKubeconfig, NewKubeconfig};
use kubyl_core::inspector::delegate;
use kubyl_core::{
    ActiveView, ClusterId, CustomDetails, Inspector, Notification, NotificationCenter, TabView,
    ViewRequest,
};
use kubyl_ui::{
    ActiveColors, Button, Colors, Icon, IconButton, IconName, IssueCard, KvList, Pill, ProdBadge,
    Section, StatusDot, StatusPill, Toggle, card, filter_field, fonts, h_flex, kv_link, kv_mono,
    kv_text, sizes, switch_row, u, v_flex, view_bar,
};

use super::{PasteKubeconfig, browse_kubeconfigs, clusters_view_kind, open_sign_in, switch_to};
use crate::ConnectionStateExt as _;
use crate::auth::{AuthMethod, store};
use crate::kubeconfig::{CaSource, ContextInfo, Source, SourceKind};
use crate::settings::{ColorTag, ColorTagExt as _, display_path};
use crate::{ConnectionEvent, ConnectionManager, ConnectionState};

actions!(
    clusters_view,
    [SelectNext, SelectPrevious, SelectFirst, SelectLast, Confirm]
);

/// Key context of the context table (it has its own focus; the inputs stay outside of it).
const TABLE_CONTEXT: &str = "ClustersTable";

pub(crate) fn bind_keys(cx: &mut App) {
    let table = Some(TABLE_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("down", SelectNext, table),
        KeyBinding::new("j", SelectNext, table),
        KeyBinding::new("up", SelectPrevious, table),
        KeyBinding::new("k", SelectPrevious, table),
        KeyBinding::new("home", SelectFirst, table),
        KeyBinding::new("end", SelectLast, table),
        KeyBinding::new("enter", Confirm, table),
    ]);
}

pub struct ClustersView {
    /// Focus of the context table: arrow keys move the selection.
    focus: FocusHandle,
    filter: Entity<InputState>,
    default_namespace: Entity<InputState>,
    selected: Option<ClusterId>,
    /// Scroll of the main column and of the context column.
    scroll: ScrollHandle,
    inspector_scroll: ScrollHandle,
    /// The cards the keyboard moves through, in order, with their child index in the grid.
    nav: Vec<(ClusterId, usize)>,
    /// Bounds of the grid's children at the last paint.
    row_bounds: Rc<RefCell<Vec<Bounds<Pixels>>>>,
    /// Width of the main column at the last paint: picks the number of card columns.
    width: Rc<Cell<f32>>,
    /// The selected context's details for the Details panel (built once).
    inspector: Option<AnyView>,
    _subscriptions: Vec<Subscription>,
}

impl ClustersView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let manager = ConnectionManager::global(cx);
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter contexts"));
        let default_namespace =
            cx.new(|cx| InputState::new(window, cx).placeholder("from kubeconfig"));
        let subscriptions = vec![
            cx.subscribe(&manager, |this, _, event: &ConnectionEvent, cx| {
                if matches!(event, ConnectionEvent::ContextsChanged) {
                    this.ensure_selection(cx);
                    this.sync_inspector(cx);
                }
                cx.notify();
            }),
            // Activating the tab puts its context back into the Details panel.
            cx.observe_global::<ActiveView>(|this, cx| {
                if ActiveView::get(cx) == Some(&ViewRequest::new(clusters_view_kind())) {
                    this.sync_inspector(cx);
                }
            }),
            cx.subscribe(&filter, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.subscribe(&default_namespace, |this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                    let value = input.read(cx).value().trim().to_string();
                    this.set_default_namespace(value, cx);
                }
            }),
        ];
        let mut this = Self {
            focus: cx.focus_handle(),
            filter,
            default_namespace,
            selected: manager.read(cx).active().cloned(),
            scroll: ScrollHandle::new(),
            inspector_scroll: ScrollHandle::new(),
            nav: Vec::new(),
            row_bounds: Rc::default(),
            width: Rc::default(),
            inspector: None,
            _subscriptions: subscriptions,
        };
        this.ensure_selection(cx);
        this.sync_inputs(window, cx);
        this
    }

    fn ensure_selection(&mut self, cx: &mut Context<Self>) {
        let manager = ConnectionManager::global(cx);
        let manager = manager.read(cx);
        if self
            .selected
            .as_ref()
            .is_none_or(|id| manager.context(id).is_none())
        {
            self.selected = manager
                .active()
                .cloned()
                .or_else(|| manager.entries().first().map(|c| c.id.clone()));
        } else if let Some(id) = &self.selected {
            // An entry that was re-keyed (grouped) stays selected.
            self.selected = Some(manager.resolve(id));
        }
    }

    fn select(&mut self, id: ClusterId, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected.as_ref() != Some(&id) {
            self.selected = Some(id);
            self.sync_inputs(window, cx);
            cx.notify();
        }
        self.sync_inspector(cx);
    }

    /// Shows the selected context in the Details panel (or clears it).
    fn sync_inspector(&mut self, cx: &mut Context<Self>) {
        let manager = ConnectionManager::global(cx);
        let name = self
            .selected
            .as_ref()
            .filter(|id| manager.read(cx).context(id).is_some())
            .map(|id| manager.read(cx).display_name(id));
        let Some(name) = name else {
            Inspector::clear(cx);
            return;
        };
        let view = match &self.inspector {
            Some(view) => view.clone(),
            None => {
                let view = delegate(cx, Self::render_inspector);
                self.inspector = Some(view.clone());
                view
            }
        };
        Inspector::show(
            cx,
            CustomDetails::new(name, view)
                .icon(IconName::Server.path())
                .scope(Some(ViewRequest::new(clusters_view_kind()))),
        );
    }

    /// Moves the selection through the listed contexts and scrolls it into view.
    fn move_selection(&mut self, movement: Move, window: &mut Window, cx: &mut Context<Self>) {
        let Some(last) = self.nav.len().checked_sub(1) else {
            return;
        };
        let current = self
            .selected
            .as_ref()
            .and_then(|id| self.nav.iter().position(|(n, _)| n == id));
        let next = match (current, movement) {
            (_, Move::First) | (None, Move::Next) => 0,
            (_, Move::Last) | (None, Move::Previous) => last,
            (Some(i), Move::Next) => (i + 1).min(last),
            (Some(i), Move::Previous) => i.saturating_sub(1),
        };
        let (id, child) = self.nav[next].clone();
        self.select(id, window, cx);
        self.reveal(child);
    }

    /// Scrolls the least amount that shows the table's child `ix` whole.
    fn reveal(&self, ix: usize) {
        let Some(row) = self.row_bounds.borrow().get(ix).copied() else {
            return;
        };
        let view = self.scroll.bounds();
        let margin = px(8.);
        let offset = self.scroll.offset();
        let y = if row.top() < view.top() {
            offset.y + (view.top() - row.top()) + margin
        } else if row.bottom() > view.bottom() {
            offset.y - (row.bottom() - view.bottom()) - margin
        } else {
            return;
        };
        let min = -self.scroll.max_offset().y;
        let y = if y > px(0.) {
            px(0.)
        } else if y < min {
            min
        } else {
            y
        };
        self.scroll.set_offset(point(offset.x, y));
    }

    fn sync_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let value = self
            .selected
            .as_ref()
            .and_then(|id| {
                ConnectionManager::global(cx)
                    .read(cx)
                    .context_settings(id)
                    .default_namespace
            })
            .unwrap_or_default();
        self.default_namespace
            .update(cx, |input, cx| input.set_value(value, window, cx));
    }

    fn set_default_namespace(&mut self, value: String, cx: &mut Context<Self>) {
        let Some(id) = self.selected.clone() else {
            return;
        };
        let value = (!value.is_empty()).then_some(value);
        ConnectionManager::global(cx).update(cx, |m, cx| {
            if m.context_settings(&id).default_namespace != value {
                m.update_context_settings(&id, cx, |s| s.default_namespace = value);
            }
        });
    }

    fn update_settings(&self, cx: &mut App, f: impl FnOnce(&mut crate::settings::ContextSettings)) {
        if let Some(id) = &self.selected {
            ConnectionManager::global(cx).update(cx, |m, cx| m.update_context_settings(id, cx, f));
        }
    }

    /// The view bar: the filter (it shrinks first), then the way in. The sources section says how
    /// many contexts each file has.
    fn render_view_bar(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.colors().clone();
        let focused = self.filter.read(cx).focus_handle(cx).is_focused(window);
        view_bar()
            .border_b_1()
            .border_color(colors.border_variant)
            .child(
                filter_field(focused, &colors)
                    .flex_1()
                    .min_w(u(120.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.filter).appearance(false).cleanable(true)),
                    ),
            )
            // "Connect cluster" is the dashed card of the grid.
            .child(
                div().flex_none().child(
                    Button::new("add-source")
                        .icon(IconName::Folder)
                        .label("Add kubeconfig…")
                        .on_click(|_, _, cx| browse_kubeconfigs(cx)),
                ),
            )
            .into_any_element()
    }

    /// The contexts as cards (mockup 10), plus the "Connect cluster" card.
    fn render_cards(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.colors().clone();
        let query = self.filter.read(cx).value().to_lowercase();
        let manager_entity = ConnectionManager::global(cx);
        let manager = manager_entity.read(cx);
        let total = manager.all_contexts().len();
        let cards: Vec<CardData> = manager
            .entries()
            .iter()
            .filter(|c| {
                query.is_empty()
                    || c.name.to_lowercase().contains(&query)
                    || c.server
                        .as_deref()
                        .unwrap_or_default()
                        .to_lowercase()
                        .contains(&query)
                    || manager.display_name(&c.id).to_lowercase().contains(&query)
                    || c.member_names().any(|m| m.to_lowercase().contains(&query))
            })
            .map(|c| {
                let settings = manager.context_settings(&c.id);
                let summary = manager
                    .cluster(&c.id)
                    .and_then(|cl| cl.info.as_ref())
                    .map(|i| i.summary());
                CardData {
                    info: c.clone(),
                    state: manager.state(&c.id),
                    color: manager.color(&c.id, cx),
                    name: manager.display_name(&c.id),
                    production: settings.production,
                    read_only: settings.read_only,
                    hidden: settings.hidden,
                    summary,
                }
            })
            .collect();

        let columns = match self.width.get() {
            w if w > 0.0 && w < 520.0 => 1,
            w if w > 0.0 && w < 820.0 => 2,
            _ => 3,
        };
        let mut nav = Vec::with_capacity(cards.len());
        let mut children: Vec<AnyElement> = Vec::with_capacity(cards.len() + 1);
        for card in cards {
            nav.push((card.info.id.clone(), children.len()));
            let selected = self.selected.as_ref() == Some(&card.info.id);
            let id = card.info.id.clone();
            children.push(
                context_card(&card, selected, &colors)
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        this.focus.focus(window, cx);
                        this.select(id.clone(), window, cx);
                        if event.click_count() >= 2 {
                            switch_to(&id, window, cx);
                        }
                    }))
                    .into_any_element(),
            );
        }
        let empty = children.is_empty();
        if query.is_empty() {
            children.push(add_card(&colors).into_any_element());
        }
        self.nav = nav;
        let row_bounds = self.row_bounds.clone();
        div()
            .flex_none()
            .key_context(TABLE_CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &SelectNext, window, cx| {
                this.move_selection(Move::Next, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectPrevious, window, cx| {
                this.move_selection(Move::Previous, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectFirst, window, cx| {
                this.move_selection(Move::First, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectLast, window, cx| {
                this.move_selection(Move::Last, window, cx)
            }))
            .on_action(cx.listener(|this, _: &Confirm, window, cx| {
                // Only a card the grid shows: the filter may hide the selected context.
                if let Some(id) = this
                    .selected
                    .clone()
                    .filter(|id| this.nav.iter().any(|(n, _)| n == id))
                {
                    switch_to(&id, window, cx);
                }
            }))
            .child(
                div()
                    .grid()
                    .grid_cols(columns)
                    .gap(u(12.0))
                    .on_children_prepainted(move |bounds, _, _| *row_bounds.borrow_mut() = bounds)
                    .children(children),
            )
            .when(empty && !query.is_empty(), |this| {
                this.child(
                    div()
                        .py(u(10.0))
                        .text_size(u(12.5))
                        .text_color(colors.text_dim)
                        .child(if total == 0 {
                            "No contexts. Add a kubeconfig."
                        } else {
                            "No context matches the filter."
                        }),
                )
            })
            .into_any_element()
    }

    fn render_sources(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.colors().clone();
        let manager = ConnectionManager::global(cx);
        let manager = manager.read(cx);
        let rows = source_rows(manager.sources());
        let first_context = |row: &SourceRow| {
            manager
                .entries()
                .iter()
                .find(|c| row.contains(&c.source_path, &c.file))
                .map(|c| c.id.clone())
        };
        let loading = manager.is_loading();
        let mut elements: Vec<gpui::Stateful<gpui::Div>> = rows
            .iter()
            .enumerate()
            .map(|(ix, row)| {
                let target = first_context(row);
                // Only the context card looks selected; a source row gets hover.
                source_row(ix, row, &colors).on_click(cx.listener(
                    move |this, _: &ClickEvent, window, cx| {
                        if let Some(id) = target.clone() {
                            this.select(id, window, cx);
                        }
                    },
                ))
            })
            .collect();
        if rows.is_empty() {
            elements.push(
                div()
                    .id("no-sources")
                    .px(u(14.0))
                    .py(u(11.0))
                    .text_size(u(12.0))
                    .text_color(colors.text_faint)
                    .child(if loading {
                        "Loading kubeconfigs…"
                    } else {
                        "No kubeconfigs yet."
                    }),
            );
        }
        elements.push(drop_zone(&colors, cx));
        let count = elements.len();
        let note = if rows.iter().any(SourceRow::watched) {
            "Watched for changes · Kubyl merges files and only writes them from the editor"
        } else {
            "Kubyl merges files and only writes them from the editor"
        };
        Section::new("kubeconfig-sources", "Kubeconfig sources")
            .trailing(div().truncate().text_color(colors.text_faint).child(note))
            .child(
                panel(&colors).children(elements.into_iter().enumerate().map(|(i, row)| {
                    row.when(i + 1 < count, |row| {
                        row.border_b_1().border_color(colors.border_variant)
                    })
                })),
            )
            .into_any_element()
    }

    /// Which kubeconfigs Kubyl loads and how it lists their contexts.
    fn render_loading(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.colors().clone();
        let settings = kubyl_settings::Settings::get::<crate::settings::KubeSettings>(cx).clone();
        let env_files = std::env::var_os("KUBECONFIG")
            .map(|v| {
                std::env::split_paths(&v)
                    .filter(|p| !p.as_os_str().is_empty())
                    .count()
            })
            .unwrap_or(0);
        let row = |id: &'static str,
                   title: &'static str,
                   sub: String,
                   on: bool,
                   set: fn(&mut ConnectionManager, bool, &mut Context<ConnectionManager>),
                   last: bool| {
            switch_row(
                title,
                Some(sub.into()),
                Toggle::new(id, on).on_click(move |_, _, cx| {
                    ConnectionManager::global(cx).update(cx, |m, cx| set(m, !on, cx));
                }),
                &colors,
            )
            .px(u(14.0))
            .py(u(9.0))
            .when(!last, |this| {
                this.border_b_1().border_color(colors.border_variant)
            })
        };
        let rows = panel(&colors)
            .child(row(
                "load-default-kubeconfig",
                "Load ~/.kube/config",
                "The default kubeconfig of kubectl".into(),
                settings.load_default_kubeconfig,
                |m, on, cx| m.set_load_default_kubeconfig(on, cx),
                false,
            ))
            .child(row(
                "load-kubeconfig-env",
                "Load $KUBECONFIG",
                match env_files {
                    0 => "Not set in Kubyl's environment".into(),
                    1 => "1 file from the environment".into(),
                    n => format!("{n} files from the environment, merged"),
                },
                settings.load_kubeconfig_env,
                |m, on, cx| m.set_load_kubeconfig_env(on, cx),
                false,
            ))
            .child(row(
                "group-contexts",
                "One entry per cluster and user",
                "Contexts that differ only in their namespace (oc project) share one sidebar row"
                    .into(),
                settings.group_contexts,
                |m, on, cx| m.set_group_contexts(on, cx),
                true,
            ));
        Section::new("loading", "Loading")
            .child(rows)
            .into_any_element()
    }

    /// The selected context, inspector style (mockup 10's right column; the Details panel shows
    /// it): appearance, production safeguards, the connection steps, details and actions.
    fn render_inspector(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.colors().clone();
        let manager = ConnectionManager::global(cx);
        let selected = self.selected.clone().and_then(|id| {
            let info = manager.read(cx).context(&id)?.clone();
            Some((id, info))
        });
        // The actions stay pinned at the bottom of the panel; the rest scrolls above them.
        let footer = selected.as_ref().map(|(id, info)| {
            let state = manager.read(cx).state(id);
            div()
                .flex_none()
                .p(u(12.0))
                .border_t_1()
                .border_color(colors.border_variant)
                .child(context_buttons(id, info, &state))
        });
        let body = match selected {
            Some((id, info)) => self.render_context(&id, &info, cx).into_any_element(),
            None => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_size(u(12.5))
                .text_color(colors.text_dim)
                .child("Select a context.")
                .into_any_element(),
        };
        v_flex()
            .size_full()
            .text_color(colors.text)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("context-inspector")
                            .track_scroll(&self.inspector_scroll)
                            .size_full()
                            .overflow_y_scroll()
                            .child(body),
                    )
                    .vertical_scrollbar(&self.inspector_scroll),
            )
            .children(footer)
            .into_any_element()
    }

    fn render_context(
        &self,
        id: &ClusterId,
        info: &ContextInfo,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = cx.colors().clone();
        let manager = ConnectionManager::global(cx);
        let m = manager.read(cx);
        let settings = m.context_settings(id);
        let name = m.display_name(id);
        let state = m.state(id);
        let summary = m
            .cluster(id)
            .and_then(|c| c.info.as_ref())
            .map(|i| i.summary());
        let current_color = m.color_tag(id);

        // Connection steps.
        let steps: Vec<gpui::Div> =
            connection_steps(info, &state, m.cluster(id), summary.as_deref())
                .into_iter()
                .map(|(step, title, detail)| step_row(step, title, detail, &colors))
                .collect();

        // Header: kind, name, pills.
        let mut pills: Vec<AnyElement> = Vec::new();
        if settings.production {
            pills.push(
                Pill::new("Production", Tone::Bad)
                    .color(colors.prod)
                    .into_any_element(),
            );
        }
        if settings.read_only {
            pills.push(Pill::neutral("Read-only").into_any_element());
        }
        if let Some(summary) = &summary {
            let distribution = summary.split(" · ").next().unwrap_or_default().to_string();
            pills.push(Pill::neutral(distribution).into_any_element());
        }
        pills.push(Pill::neutral(info.auth.label()).into_any_element());
        let header = v_flex()
            .px(u(16.0))
            .pt(u(14.0))
            .pb(u(12.0))
            .border_b_1()
            .border_color(colors.border_variant)
            .child(
                h_flex()
                    .gap(u(6.0))
                    .text_size(u(11.0))
                    .text_color(colors.text_faint)
                    .child(Icon::new(IconName::Server).size(12.0))
                    .child(if info.is_group() {
                        "Context group"
                    } else {
                        "Context"
                    }),
            )
            .child(
                div()
                    .mt(u(6.0))
                    .mb(u(8.0))
                    .text_size(u(15.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(name.clone()),
            )
            .child(h_flex().flex_wrap().gap(u(5.0)).children(pills));

        // Appearance.
        let dots = h_flex()
            .gap(u(6.0))
            .children(ColorTag::ALL.iter().map(|tag| {
                let tag = *tag;
                let color = tag.color(&colors);
                let on = tag == current_color;
                div()
                    .id(SharedString::from(format!("color-{tag:?}")))
                    .size(u(20.0))
                    .rounded_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .when(on, |this| this.border_2().border_color(color))
                    .child(
                        div()
                            .size(u(if on { 12.0 } else { 14.0 }))
                            .rounded_full()
                            .bg(color),
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.update_settings(cx, |s| s.color = Some(tag));
                    }))
            }));
        let appearance = KvList::new()
            .label_width(78.0)
            .row("Name", kv_text("name", name))
            .row_opt(
                "Context",
                (info.name != info.context).then(|| kv_mono("context", info.context.clone())),
            )
            .row("Color", dots)
            .row(
                "Namespace",
                div()
                    .w_full()
                    .child(Input::new(&self.default_namespace).small()),
            );

        // Safeguards.
        let guard = |id_: &'static str,
                     title: &'static str,
                     on: bool,
                     f: fn(&mut crate::settings::ContextSettings, bool),
                     cx: &mut Context<Self>| {
            switch_row(
                title,
                None,
                Toggle::new(id_, on).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.update_settings(cx, |s| f(s, !on));
                })),
                &colors,
            )
            .px(u(11.0))
        };
        let safeguards = vec![
            guard(
                "production",
                "Production: confirm delete & scale",
                settings.production,
                |s, v| s.production = v,
                cx,
            ),
            guard(
                "read-only",
                "Read-only: block all changes",
                settings.read_only,
                |s, v| s.read_only = v,
                cx,
            ),
            guard(
                "hidden",
                "Hide from sidebar & switcher",
                settings.hidden,
                |s, v| s.hidden = v,
                cx,
            ),
        ];

        let error = match &state {
            // The user cancelled the sign-in: the status says so, it isn't an error.
            ConnectionState::AuthRequired {
                sign_in: false,
                rejected: false,
                ..
            } => None,
            ConnectionState::AuthRequired {
                message, detail, ..
            } => Some((message.clone(), detail.clone())),
            ConnectionState::Unreachable { message, .. } | ConnectionState::Forbidden(message) => {
                Some((message.clone(), None))
            }
            _ => info.error.clone().map(|e| (e, None)),
        };

        let members = info.is_group().then(|| {
            let separate = info.id.clone();
            let mut rows: Vec<gpui::Div> = info
                .members
                .iter()
                .map(|member| {
                    h_flex()
                        .min_h(u(30.0))
                        .px(u(11.0))
                        .gap(u(10.0))
                        .text_size(u(12.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(fonts::MONO)
                                .text_size(u(11.5))
                                .child(member.context.clone()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_size(u(11.5))
                                .text_color(colors.text_faint)
                                .child(format!(
                                    "ns {}",
                                    member.namespace.as_deref().unwrap_or("default")
                                )),
                        )
                })
                .collect();
            rows.push(
                h_flex()
                    .min_h(u(30.0))
                    .px(u(11.0))
                    .text_size(u(12.0))
                    .child(kv_link(
                        SharedString::from(format!("separate-{}", info.id)),
                        "Show contexts separately",
                        &colors,
                        move |_, _, cx| {
                            ConnectionManager::global(cx)
                                .update(cx, |m, cx| m.set_group_separate(&separate, true, cx));
                        },
                    )),
            );
            rows
        });

        let details = connection_details(id, info, cx);

        v_flex().child(header).child(
            v_flex()
                .px(u(12.0))
                .py(u(12.0))
                .gap(u(12.0))
                .children(error.map(|(message, detail)| {
                    IssueCard::new("Connection failed")
                        .text(message)
                        .when_some(detail, |this, detail| this.message(detail))
                }))
                .child(Section::new("appearance", "Appearance").child(appearance))
                .child(
                    Section::new("safeguards", "Production safeguards")
                        .child(divided(safeguards, &colors)),
                )
                .child(Section::new("connection", "Connection").child(divided(steps, &colors)))
                .when_some(members, |this, rows| {
                    this.child(
                        Section::new("members", "Contexts in this entry")
                            .child(divided(rows, &colors)),
                    )
                })
                .child(Section::new("details", "Details").child(details)),
        )
    }
}

/// What a context card shows.
struct CardData {
    info: ContextInfo,
    state: ConnectionState,
    color: Hsla,
    name: SharedString,
    production: bool,
    read_only: bool,
    hidden: bool,
    /// `EKS · v1.30.4`, once connected.
    summary: Option<String>,
}

/// `127.0.0.1:6443` from `https://127.0.0.1:6443/`.
fn server_host(server: Option<&str>) -> Option<String> {
    let server = server?;
    let rest = server.split_once("://").map_or(server, |(_, rest)| rest);
    Some(rest.trim_end_matches('/').to_string())
}

fn context_card(card: &CardData, selected: bool, colors: &Colors) -> gpui::Stateful<gpui::Div> {
    let state_color = card.state.color(colors);
    let avatar = if card.production {
        colors.prod
    } else {
        card.color
    };
    let mut sub: Vec<String> = Vec::new();
    match &card.summary {
        Some(summary) => sub.push(summary.clone()),
        None => sub.push(card.info.auth.label()),
    }
    if let Some(host) = server_host(card.info.server.as_deref()) {
        sub.push(host);
    }
    let mut badges: Vec<AnyElement> = Vec::new();
    if card.production {
        badges.push(ProdBadge.into_any_element());
    }
    if card.read_only {
        badges.push(Pill::neutral("Read-only").into_any_element());
    }
    if card.info.is_group() {
        badges.push(
            Pill::neutral(format!("{} contexts", card.info.members.len())).into_any_element(),
        );
    }
    if card.hidden {
        badges.push(Pill::neutral("Hidden").into_any_element());
    }
    let border = colors.border;
    v_flex()
        .id(SharedString::from(format!("ctx-{}", card.info.id)))
        .min_h(u(118.0))
        .min_w_0()
        .px(u(14.0))
        .py(u(12.0))
        .gap(u(2.0))
        .rounded(u(sizes::RADIUS_PANEL))
        .bg(colors.panel)
        .border_1()
        .cursor_pointer()
        .map(|this| {
            if selected {
                this.border_color(colors.accent)
                    .shadow(vec![gpui::BoxShadow {
                        color: colors.accent_soft,
                        offset: point(px(0.), px(0.)),
                        blur_radius: px(0.),
                        spread_radius: px(3.),
                        inset: false,
                    }])
            } else {
                this.border_color(colors.border_variant)
                    .hover(move |s| s.border_color(border))
            }
        })
        .when(card.hidden, |this| this.opacity(0.55))
        .child(
            h_flex()
                .items_start()
                .justify_between()
                .mb(u(8.0))
                .child(
                    h_flex()
                        .flex_none()
                        .size(u(30.0))
                        .justify_center()
                        .rounded(u(8.0))
                        .bg(avatar)
                        .text_color(colors.avatar_text)
                        .text_size(u(11.0))
                        .font_weight(FontWeight::BOLD)
                        .child(kubyl_ui::initials(&card.name)),
                )
                .child(h_flex().gap(u(4.0)).children(badges)),
        )
        .child(
            div()
                .truncate()
                .text_size(u(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .child(card.name.clone()),
        )
        .child(
            div()
                .truncate()
                .text_size(u(12.0))
                .text_color(colors.text_faint)
                .child(sub.join(" · ")),
        )
        .child(div().flex_1())
        .child(
            h_flex()
                .pt(u(8.0))
                .gap(u(6.0))
                .text_size(u(12.0))
                .text_color(colors.text_muted)
                .child(StatusDot::new(state_color))
                .child(div().truncate().child(card.state.label())),
        )
}

fn add_card(colors: &Colors) -> gpui::Stateful<gpui::Div> {
    let hover = colors.hover;
    v_flex()
        .id("connect-cluster-card")
        .min_h(u(118.0))
        .items_center()
        .justify_center()
        .gap(u(4.0))
        .px(u(14.0))
        .rounded(u(sizes::RADIUS_PANEL))
        .border_1()
        .border_dashed()
        .border_color(colors.border)
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .text_color(colors.text_muted)
        .child(Icon::new(IconName::Plus).size(14.0))
        .child(div().text_size(u(12.5)).child("Connect cluster"))
        .child(
            div()
                .text_size(u(11.5))
                .text_color(colors.text_faint)
                .child("EKS, GKE, AKS, file or token"),
        )
        .on_click(|_, window, cx| window.dispatch_action(Box::new(NewKubeconfig), cx))
}

/// A bordered list (`.panel`): sources, loading options.
fn panel(colors: &Colors) -> gpui::Div {
    v_flex()
        .flex_none()
        .rounded(u(sizes::RADIUS_PANEL))
        .bg(colors.panel)
        .border_1()
        .border_color(colors.border_variant)
        .overflow_hidden()
}

/// A card whose rows are separated by thin lines.
fn divided(rows: Vec<gpui::Div>, colors: &Colors) -> impl IntoElement {
    let count = rows.len();
    let line = colors.border_variant;
    card(colors).children(
        rows.into_iter().enumerate().map(move |(i, row)| {
            row.when(i + 1 < count, |row| row.border_b_1().border_color(line))
        }),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Ok,
    Warn,
    Failed,
    /// Not tested (yet).
    Idle,
}

/// The connection, step by step: where it stands and, on failure, which step failed.
fn connection_steps(
    info: &ContextInfo,
    state: &ConnectionState,
    cluster: Option<&crate::Cluster>,
    summary: Option<&str>,
) -> Vec<(Step, &'static str, String)> {
    let host = server_host(info.server.as_deref()).unwrap_or_else(|| "no server".into());
    let auth = info.auth.label();
    let idle = |text: &str| (Step::Idle, text.to_string());
    let (reach, login, api, perms) = match state {
        ConnectionState::Connected { latency, version } => {
            let listed = cluster.is_some_and(|c| c.namespaces.listed);
            (
                (
                    Step::Ok,
                    format!("{host} · {} ms", latency.as_millis().max(1)),
                ),
                (Step::Ok, auth),
                (
                    Step::Ok,
                    summary.map_or_else(|| version.clone(), str::to_string),
                ),
                if listed {
                    (Step::Ok, "namespaces: list".to_string())
                } else {
                    (Step::Warn, "namespaces: list denied".to_string())
                },
            )
        }
        ConnectionState::AuthRequired {
            sign_in, rejected, ..
        } => (
            (Step::Ok, host),
            (
                Step::Warn,
                match (*sign_in, *rejected) {
                    (_, true) => "credentials rejected".to_string(),
                    (true, false) => "sign-in required".to_string(),
                    (false, false) => "sign-in cancelled".to_string(),
                },
            ),
            idle("—"),
            idle("—"),
        ),
        ConnectionState::Forbidden(_) => (
            (Step::Ok, host),
            (Step::Ok, auth),
            (Step::Failed, "forbidden".to_string()),
            (Step::Failed, "API read denied".to_string()),
        ),
        ConnectionState::Unreachable { .. } => (
            (Step::Failed, format!("{host} unreachable")),
            idle("—"),
            idle("—"),
            idle("—"),
        ),
        ConnectionState::Connecting => (idle("connecting…"), idle("—"), idle("—"), idle("—")),
        ConnectionState::Disconnected => (idle("not connected"), idle(&auth), idle("—"), idle("—")),
    };
    vec![
        (reach.0, "Network & TLS", reach.1),
        (login.0, "Authentication", login.1),
        (api.0, "API server", api.1),
        (perms.0, "Permissions", perms.1),
    ]
}

fn step_row(step: Step, title: &'static str, detail: String, colors: &Colors) -> gpui::Div {
    let (fg, bg) = match step {
        Step::Ok => (colors.green, colors.green_soft),
        Step::Warn => (colors.yellow, colors.yellow_soft),
        Step::Failed => (colors.red, colors.red_soft),
        Step::Idle => (colors.text_faint, colors.hover),
    };
    let mark = match step {
        Step::Ok => Icon::new(IconName::Check)
            .size(11.0)
            .color(fg)
            .into_any_element(),
        Step::Failed => Icon::new(IconName::X)
            .size(11.0)
            .color(fg)
            .into_any_element(),
        Step::Warn => div()
            .text_size(u(10.5))
            .font_weight(FontWeight::BOLD)
            .text_color(fg)
            .child("!")
            .into_any_element(),
        Step::Idle => Icon::new(IconName::Minus)
            .size(10.0)
            .color(fg)
            .into_any_element(),
    };
    h_flex()
        .px(u(11.0))
        .py(u(8.0))
        .gap(u(9.0))
        .text_size(u(12.5))
        .child(
            h_flex()
                .flex_none()
                .size(u(20.0))
                .justify_center()
                .rounded_full()
                .bg(bg)
                .child(mark),
        )
        .child(
            div()
                .flex_none()
                .when(step == Step::Idle, |this| {
                    this.text_color(colors.text_muted)
                })
                .child(title),
        )
        .child(
            div().flex_1().min_w_0().flex().justify_end().child(
                div()
                    .truncate()
                    .text_size(u(11.5))
                    .text_color(colors.text_faint)
                    .child(detail),
            ),
        )
}

/// Source, server, auth, token, CA, proxy, version, discovery, namespaces.
fn connection_details(
    id: &ClusterId,
    info: &ContextInfo,
    cx: &mut Context<ClustersView>,
) -> KvList {
    let colors = cx.colors().clone();
    let manager = ConnectionManager::global(cx);
    let m = manager.read(cx);
    let state = m.state(id);
    let cluster = m.cluster(id);
    let mut rows = KvList::new().label_width(78.0);
    let text = |id: &'static str, s: String| kv_text(id, s);
    let mono = |id: &'static str, s: String| kv_mono(id, s);
    let dim = |s: &'static str| {
        div()
            .text_color(colors.text_dim)
            .child(s)
            .into_any_element()
    };

    rows = rows.row("Source", mono("source", display_path(&info.file)));
    rows = rows.row(
        "Server",
        mono("server", info.server.clone().unwrap_or_else(|| "—".into())),
    );
    let auth = match &info.auth {
        AuthMethod::Oidc(params) => format!(
            "OIDC · {} · client {}",
            params.issuer_host(),
            params.client_id
        ),
        AuthMethod::Exec(exec) if exec.interactive => {
            format!("{} · interactive", info.auth.label())
        }
        other => other.label(),
    };
    rows = rows.row("Auth", text("auth", auth));
    let token = match (&info.auth, cluster.and_then(|c| c.credential_expires_at)) {
        (AuthMethod::Exec(_) | AuthMethod::Oidc(_) | AuthMethod::OpenShift, Some(at)) => {
            Some(expiry_label(at))
        }
        (AuthMethod::Exec(_), None) if state.is_connected() => Some("cached · no expiry".into()),
        (AuthMethod::Oidc(_), None) => Some(format!("stored in {}", store::store_name())),
        _ => None,
    };
    if let Some(token) = token {
        rows = rows.row("Token", text("token", token));
    }
    let ca = if info.insecure_skip_tls_verify {
        h_flex()
            .gap(u(6.0))
            .text_color(colors.yellow)
            .child(
                Icon::new(IconName::TriangleAlert)
                    .size(12.0)
                    .color(colors.yellow),
            )
            .child("TLS verification disabled")
            .into_any_element()
    } else {
        match &info.ca {
            CaSource::Inline => text("ca", "inline certificate".into()),
            CaSource::File(path) => mono("ca", display_path(path)),
            CaSource::System => text("ca", "system trust store".into()),
        }
    };
    rows = rows.row("CA", ca);
    if let Some(name) = &info.tls_server_name {
        rows = rows.row("TLS name", mono("tls name", name.clone()));
    }
    let proxy = cluster
        .and_then(|c| c.proxy.clone())
        .or_else(|| info.proxy_url.clone());
    rows = rows.row(
        "Proxy",
        match proxy {
            Some(proxy) => mono("proxy", proxy),
            None => dim("none"),
        },
    );
    if let Some(cluster_info) = cluster.and_then(|c| c.info.as_ref()) {
        rows = rows.row("Version", text("version", cluster_info.summary()));
        if let Some(user) = &cluster_info.user {
            rows = rows.row("User", mono("user", user.clone()));
        }
    }
    if let Some(cluster) = cluster.filter(|_| state.is_connected()) {
        let discovery = match (&cluster.discovery, cluster.crd_count) {
            (Some(d), Some(crds)) => format!("{} kinds · {crds} CRDs", d.kind_count()),
            (Some(d), None) => format!("{} kinds", d.kind_count()),
            (None, _) => "running…".into(),
        };
        rows = rows.row("Discovery", text("discovery", discovery));
        let ns = &cluster.namespaces;
        rows = rows.row(
            "Namespaces",
            if ns.listed {
                text("namespaces", format!("{} (watched)", ns.names.len()))
            } else {
                text(
                    "namespaces",
                    format!("{} (listing not allowed)", ns.names.len()),
                )
            },
        );
    }
    rows
}

/// Edit, sign in, connect or disconnect, switch to.
fn context_buttons(
    id: &ClusterId,
    info: &ContextInfo,
    state: &ConnectionState,
) -> impl IntoElement {
    let sign_in = matches!(state, ConnectionState::AuthRequired { sign_in: true, .. })
        || (info.auth.is_oidc() && !state.is_connected() && *state != ConnectionState::Connecting);
    let id_switch = id.clone();
    let id_connect = id.clone();
    let id_sign_in = id.clone();
    let connected = state.is_connected();
    let busy = *state == ConnectionState::Connecting;
    let path = info.file.clone();
    let context = info.context.clone();
    h_flex()
        .flex_wrap()
        .justify_end()
        .gap(u(8.0))
        .child(
            Button::new("edit-context")
                .ghost()
                .icon(IconName::SlidersVertical)
                .label("Edit…")
                .on_click(move |_, window, cx| {
                    window.dispatch_action(
                        Box::new(EditKubeconfig {
                            path: path.clone(),
                            context: Some(context.clone()),
                        }),
                        cx,
                    )
                }),
        )
        .when(sign_in, |this| {
            this.child(
                Button::new("sign-in")
                    .icon(IconName::Key)
                    .label("Sign in…")
                    .on_click(move |_, window, cx| open_sign_in(id_sign_in.clone(), window, cx)),
            )
        })
        // Connected: Disconnect and "Switch to cluster". Otherwise one primary that connects
        // and switches (switching connects).
        .when(connected, |this| {
            this.child(
                Button::new("disconnect")
                    .label("Disconnect")
                    .on_click(move |_, _, cx| {
                        ConnectionManager::global(cx)
                            .update(cx, |m, cx| m.disconnect(&id_connect, cx))
                    }),
            )
        })
        .child(
            Button::new("switch-to")
                .primary()
                .label(if connected {
                    "Switch to cluster"
                } else if busy {
                    "Connecting…"
                } else {
                    "Connect & switch"
                })
                .disabled(busy)
                .on_click(move |_, window, cx| switch_to(&id_switch, window, cx)),
        )
}

/// A keyboard move in the context table.
#[derive(Clone, Copy)]
enum Move {
    Next,
    Previous,
    First,
    Last,
}

fn expiry_label(at: jiff::Timestamp) -> String {
    let secs = at.as_second() - jiff::Timestamp::now().as_second();
    if secs <= 0 {
        "expired".into()
    } else if secs < 120 {
        format!("cached · expires in {secs}s")
    } else if secs < 7200 {
        format!("cached · expires in {}m", secs / 60)
    } else {
        format!("cached · expires in {}h", secs / 3600)
    }
}

#[derive(Clone)]
enum RowAction {
    /// Stop loading a user-added file or folder.
    Remove(PathBuf),
    /// Turn off loading `~/.kube/config`.
    StopDefault,
    /// Turn off loading `$KUBECONFIG`.
    StopEnv,
    /// Delete a pasted kubeconfig (Kubyl's own copy).
    DeletePasted(PathBuf),
}

/// One row of the sources list: a source, or one pasted kubeconfig of the pasted folder.
struct SourceRow {
    label: String,
    sub: String,
    icon: IconName,
    errors: Vec<String>,
    oidc: bool,
    source: PathBuf,
    /// Set for pasted kubeconfigs, which share the pasted folder as their source.
    file: Option<PathBuf>,
    /// The one file the row stands for (opened by the kubeconfig editor's "Edit…").
    edit: Option<PathBuf>,
    action: RowAction,
}

impl SourceRow {
    /// A file Kubyl watches with nothing to report: the status slot stays empty and the section
    /// says "watched" once.
    fn watched(&self) -> bool {
        self.errors.is_empty() && !self.oidc && !matches!(self.action, RowAction::DeletePasted(_))
    }

    /// The row shows the context defined in `file` of `source`.
    fn contains(&self, source: &Path, file: &Path) -> bool {
        self.source == source && self.file.as_deref().is_none_or(|f| f == file)
    }
}

fn contexts_label(count: usize) -> String {
    format!("{count} context{}", if count == 1 { "" } else { "s" })
}

fn source_rows(sources: &[Source]) -> Vec<SourceRow> {
    let mut rows = Vec::new();
    for source in sources {
        let spec = &source.spec;
        if spec.kind == SourceKind::Pasted {
            for file in &source.files {
                rows.push(SourceRow {
                    label: file
                        .path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    sub: format!("{} · pasted into Kubyl", contexts_label(file.contexts)),
                    icon: IconName::Copy,
                    errors: file.error.iter().cloned().collect(),
                    oidc: file.oidc,
                    source: spec.path.clone(),
                    file: Some(file.path.clone()),
                    edit: Some(file.path.clone()),
                    action: RowAction::DeletePasted(file.path.clone()),
                });
            }
            continue;
        }
        let contexts = contexts_label(source.context_count());
        rows.push(SourceRow {
            label: spec.label(),
            sub: match spec.kind {
                SourceKind::Env => format!("merged · {} files · {contexts}", spec.files.len()),
                _ if spec.is_dir => format!("{} files · {contexts}", source.files.len()),
                _ if source.has_oidc() => format!("{contexts} · OIDC"),
                _ => contexts,
            },
            icon: match spec.kind {
                SourceKind::Env => IconName::Zap,
                _ if spec.is_dir => IconName::Folder,
                _ => IconName::File,
            },
            errors: source.errors().map(str::to_string).collect(),
            oidc: source.has_oidc(),
            source: spec.path.clone(),
            file: None,
            edit: match (spec.is_dir, spec.files.as_slice()) {
                (false, [only]) => Some(only.clone()),
                _ => None,
            },
            action: match spec.kind {
                SourceKind::Default => RowAction::StopDefault,
                SourceKind::Env => RowAction::StopEnv,
                _ => RowAction::Remove(spec.path.clone()),
            },
        });
    }
    rows
}
fn source_row(ix: usize, row: &SourceRow, colors: &Colors) -> gpui::Stateful<gpui::Div> {
    let hover = colors.hover;
    let (button_icon, tooltip): (IconName, SharedString) = match &row.action {
        RowAction::Remove(_) => (IconName::X, "Remove from Kubyl (the file stays)".into()),
        RowAction::StopDefault => (IconName::X, "Stop loading ~/.kube/config".into()),
        RowAction::StopEnv => (IconName::X, "Stop loading $KUBECONFIG".into()),
        RowAction::DeletePasted(_) => (IconName::Trash, "Delete this pasted kubeconfig…".into()),
    };
    let status: Option<(&'static str, Tone)> = if !row.errors.is_empty() {
        Some(("Error", Tone::Bad))
    } else if row.oidc {
        Some(("OIDC", Tone::Warning))
    } else if matches!(row.action, RowAction::DeletePasted(_)) {
        Some(("Pasted", Tone::Muted))
    } else {
        // Watched: said once in the section's header.
        None
    };
    let action = row.action.clone();
    let label = row.label.clone();
    h_flex()
        .id(("source", ix))
        .relative()
        .items_start()
        .gap(u(12.0))
        .px(u(14.0))
        .py(u(10.0))
        .cursor_pointer()
        .text_size(u(12.5))
        .hover(move |s| s.bg(hover))
        .child(
            div()
                .pt(u(1.0))
                .child(Icon::new(row.icon).size(13.0).color(colors.text_faint)),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(u(2.0))
                .child(
                    h_flex()
                        .gap(u(12.0))
                        .min_w_0()
                        .child(
                            div()
                                .flex_shrink(1.0)
                                .min_w(u(60.0))
                                .truncate()
                                .font_family(fonts::MONO)
                                .text_color(colors.text)
                                .child(row.label.clone()),
                        )
                        .child(
                            div()
                                .flex_shrink(1.0)
                                .min_w_0()
                                .truncate()
                                .text_color(colors.text_faint)
                                .child(row.sub.clone()),
                        ),
                )
                .children(row.errors.first().map(|err| {
                    div()
                        .text_size(u(11.5))
                        .text_color(colors.red)
                        .child(format!(
                            "{}{}",
                            err,
                            if row.errors.len() > 1 {
                                format!(" (+{} more)", row.errors.len() - 1)
                            } else {
                                String::new()
                            }
                        ))
                })),
        )
        // Fixed trailing slots: the status and both buttons line up from row to row.
        .child(
            div()
                .flex_none()
                .w(u(76.0))
                .pt(u(1.0))
                .text_size(u(12.0))
                .children(status.map(|(status, tone)| StatusPill::new(status, tone))),
        )
        .child(
            div()
                .flex_none()
                .w(u(24.0))
                .children(row.edit.clone().map(|path| {
                    div()
                        .id(("source-edit-tip", ix))
                        .tooltip(|window, cx| {
                            gpui_component::tooltip::Tooltip::new("Edit this kubeconfig")
                                .build(window, cx)
                        })
                        .child(
                            IconButton::new(("source-edit", ix), IconName::SlidersVertical)
                                .icon_size(12.0)
                                .on_click(move |_, window, cx| {
                                    cx.stop_propagation();
                                    window.dispatch_action(
                                        Box::new(EditKubeconfig {
                                            path: path.clone(),
                                            context: None,
                                        }),
                                        cx,
                                    );
                                }),
                        )
                })),
        )
        .child(
            div()
                .id(("source-action-tip", ix))
                .tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx)
                })
                .child(
                    IconButton::new(("source-action", ix), button_icon)
                        .icon_size(12.0)
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            run_row_action(&action, &label, window, cx);
                        }),
                ),
        )
}

fn run_row_action(action: &RowAction, label: &str, window: &mut Window, cx: &mut App) {
    let manager = ConnectionManager::global(cx);
    match action {
        RowAction::Remove(path) => {
            manager.update(cx, |m, cx| m.remove_source(path, cx));
            NotificationCenter::push(
                cx,
                Notification::info(format!(
                    "Removed {label} from Kubyl. The file wasn't changed."
                )),
            );
        }
        RowAction::StopDefault => {
            manager.update(cx, |m, cx| m.set_load_default_kubeconfig(false, cx))
        }
        RowAction::StopEnv => manager.update(cx, |m, cx| m.set_load_kubeconfig_env(false, cx)),
        RowAction::DeletePasted(path) => {
            confirm_delete_pasted(path.clone(), label.to_string(), window, cx)
        }
    }
}

/// Asks before deleting a pasted kubeconfig: unlike removing a source, it deletes a file.
fn confirm_delete_pasted(path: PathBuf, label: String, window: &mut Window, cx: &mut App) {
    let colors = cx.colors().clone();
    window.open_dialog(cx, move |dialog, _, _| {
        let (path, label, colors) = (path.clone(), label.clone(), colors.clone());
        dialog
            .w(px(460.))
            .margin_top(px(90.))
            .p_0()
            .bg(colors.panel)
            .close_button(false)
            // As content, not a child: see `kubyl_explorer::dialogs::open`.
            .content(move |content, _, _| {
                content.child(delete_pasted_body(path.clone(), &label, &colors))
            })
    });
}

fn delete_pasted_body(path: PathBuf, label: &str, colors: &Colors) -> impl IntoElement {
    v_flex()
        .text_color(colors.text)
        .text_size(u(13.0))
        .child(
            div()
                .px(u(16.0))
                .py(u(14.0))
                .border_b_1()
                .border_color(colors.border_variant)
                .font_weight(FontWeight::SEMIBOLD)
                .child(format!("Delete {label}?")),
        )
        .child(
            v_flex()
                .p(u(16.0))
                .gap(u(8.0))
                .text_color(colors.text_muted)
                .child(
                    div()
                        .font_family(fonts::MONO)
                        .text_size(u(12.0))
                        .text_color(colors.text)
                        .child(display_path(&path)),
                )
                .child(
                    "The pasted kubeconfig and the credentials in it are deleted. \
                     Its contexts disappear from Kubyl.",
                ),
        )
        .child(
            h_flex()
                .justify_end()
                .gap(u(8.0))
                .px(u(16.0))
                .py(u(12.0))
                .border_t_1()
                .border_color(colors.border_variant)
                .child(
                    Button::new("cancel-delete-pasted")
                        .ghost()
                        .label("Cancel")
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                )
                .child(
                    Button::new("delete-pasted")
                        .danger()
                        .label("Delete")
                        .on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            let task = ConnectionManager::global(cx)
                                .update(cx, |m, cx| m.delete_pasted(&path, cx));
                            cx.spawn(async move |cx| {
                                if let Err(err) = task.await {
                                    cx.update(|cx| {
                                        NotificationCenter::push(
                                            cx,
                                            Notification::error(format!(
                                                "Couldn't delete the kubeconfig: {err}"
                                            )),
                                        )
                                    });
                                }
                            })
                            .detach();
                        }),
                ),
        )
}

/// The last row of the sources list: drop files here, or browse, or paste.
fn drop_zone(colors: &Colors, cx: &mut Context<ClustersView>) -> gpui::Stateful<gpui::Div> {
    let accent = colors.accent;
    let link = |id: &'static str, label: &'static str, on_click: fn(&mut Window, &mut App)| {
        div()
            .id(id)
            .text_color(accent)
            .cursor_pointer()
            .hover(|s| s.underline())
            .on_click(move |_, window, cx| on_click(window, cx))
            .child(label)
    };
    h_flex()
        .id("drop-zone")
        .gap(u(8.0))
        .px(u(14.0))
        .py(u(10.0))
        .text_size(u(12.0))
        .text_color(colors.text_faint)
        .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(accent.opacity(0.08)))
        .on_drop(cx.listener(|_, paths: &ExternalPaths, _, cx| {
            super::add_paths(paths.paths().to_vec(), cx);
        }))
        .child(Icon::new(IconName::Upload).size(13.0))
        .child("Drop kubeconfig files here, or")
        .child(link("browse", "browse", |_, cx| browse_kubeconfigs(cx)))
        .child("·")
        .child(link("paste", "paste YAML", |window, cx| {
            window.dispatch_action(Box::new(PasteKubeconfig), cx)
        }))
}

impl Focusable for ClustersView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TabView for ClustersView {
    fn tab_title(&self, _: &App) -> SharedString {
        "Clusters".into()
    }

    fn tab_icon(&self, _: &App) -> Option<SharedString> {
        Some(IconName::Server.path())
    }

    fn view_request(&self, _: &App) -> Option<ViewRequest> {
        Some(ViewRequest::new(clusters_view_kind()))
    }
}

impl Render for ClustersView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let accent = colors.accent;
        let measured = self.width.clone();
        let view_bar = self.render_view_bar(window, cx);
        let cards = self.render_cards(cx);
        let sources = self.render_sources(cx);
        let loading = self.render_loading(cx);
        let main = div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            // The width picks the number of card columns of the next frame.
            .child(
                gpui::canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        let width = f32::from(bounds.size.width);
                        if (measured.get() - width).abs() > 0.5 {
                            measured.set(width);
                            window.refresh();
                        }
                    },
                )
                .absolute()
                .size_full(),
            )
            .child(
                v_flex()
                    .id("contexts")
                    .track_scroll(&self.scroll)
                    .size_full()
                    .overflow_y_scroll()
                    .px(u(16.0))
                    .pt(u(10.0))
                    .pb(u(16.0))
                    .gap(u(12.0))
                    .child(cards)
                    .child(sources)
                    .child(loading)
                    .child(
                        div()
                            .flex_none()
                            .px(u(4.0))
                            .text_size(u(11.5))
                            .line_height(u(17.0))
                            .text_color(colors.text_faint)
                            .child(
                                "Only the kubeconfig editor writes files: Kubyl's own freely, \
                                 others after you turn on editing for them. Removing a source \
                                 only stops loading it. Contexts from every source are merged; \
                                 name collisions get the file name as suffix.",
                            ),
                    ),
            )
            .vertical_scrollbar(&self.scroll);
        v_flex()
            .id("clusters-view")
            .key_context("ClustersView")
            .size_full()
            .bg(colors.background)
            .text_color(colors.text)
            .font_family(fonts::UI)
            .text_size(u(sizes::UI_FONT))
            // Kubeconfigs can be dropped anywhere on the view, not only on the drop zone.
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(accent.opacity(0.04)))
            .on_drop(cx.listener(|_, paths: &ExternalPaths, _, cx| {
                super::add_paths(paths.paths().to_vec(), cx);
            }))
            .child(view_bar)
            .child(main)
    }
}
