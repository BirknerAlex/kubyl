//! Dialogs: Sync (board 15), Rollback (board 14), Delete, and the API-mode sign-in.
//!
//! Rollback and delete ask for the application's name on production clusters (delete always:
//! a cascading delete removes every resource of the app). Nothing opens on read-only clusters.

use std::collections::BTreeSet;
use std::sync::Arc;

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable, FontWeight,
    IntoElement, Render, SharedString, Subscription, Task, Window, div, prelude::*, px,
};
use gpui_component::WindowExt as _;
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use kubyl_core::Tone;
use kubyl_core::{ClusterId, Notification, NotificationCenter, ResourceRef};
use kubyl_kube::ConnectionManager;
use kubyl_resources::{ResourceStores, StoreHandle, StoreKey};
use kubyl_ui::{
    ActiveColors, Button, Chip, Colors, Icon, IconName, IssueCard, KvList, ProdBadge, Segment,
    Segmented, StatusPill, UnderlineTab, fonts, h_flex, kv_link, kv_mono, kv_text, sizes, u,
    underline_tabs, v_flex,
};
use secrecy::SecretString;

use crate::detect::Install;
use crate::links;
use crate::model::{Application, HistoryEntry, Project, ResourceKey, SyncStatus, short_revision};
use crate::ops::{self, Cascade, PolicyChange, SyncRequest, SyncResource};
use crate::run::{self, Op};
use crate::settings;
use crate::state::{self, ApiState, ArgoCd, Credentials};
use crate::widgets;
use crate::windows::{self, Verdict};

fn open<V: Render>(
    view: Entity<V>,
    width: f32,
    focus: Option<FocusHandle>,
    window: &mut Window,
    cx: &mut App,
) {
    let colors = cx.colors().clone();
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .w(px(width))
            .margin_top(px(80.0))
            .p_0()
            .bg(colors.panel)
            .close_button(false)
            // Enter in an input would close the dialog first; the views submit themselves.
            .on_ok(|_, _, _| false)
            // As content, not a child, so presses on the footer reach its buttons.
            .content({
                let view = view.clone();
                move |content, _, _| content.child(view.clone())
            })
    });
    // After opening: the dialog takes focus when it opens.
    if let Some(focus) = focus {
        window.focus(&focus, cx);
    }
}

fn header(
    icon: IconName,
    title: impl Into<SharedString>,
    extra: Option<AnyElement>,
    colors: &Colors,
) -> impl IntoElement {
    h_flex()
        .gap(u(10.0))
        .px(u(16.0))
        .py(u(14.0))
        .border_b_1()
        .border_color(colors.border_variant)
        .child(Icon::new(icon).size(16.0).color(colors.accent))
        .child(
            div()
                .flex_1()
                .font_weight(FontWeight::SEMIBOLD)
                .child(title.into()),
        )
        .children(extra)
}

fn footer(note: Option<AnyElement>, buttons: Vec<AnyElement>, colors: &Colors) -> impl IntoElement {
    h_flex()
        .gap(u(8.0))
        .px(u(16.0))
        .py(u(12.0))
        .border_t_1()
        .border_color(colors.border_variant)
        .children(note)
        .child(div().flex_1())
        .children(buttons)
}

fn error_line(error: &Option<String>, colors: &Colors) -> Option<AnyElement> {
    error.as_ref().map(|e| {
        div()
            .text_size(u(12.0))
            .text_color(colors.red)
            .child(e.clone())
            .into_any_element()
    })
}

/// "Kubernetes mode: …" / "API mode · as alice".
fn mode_note(cluster: &ClusterId, kubernetes: &'static str, cx: &App) -> AnyElement {
    let colors = cx.colors().clone();
    let state = ArgoCd::try_global(cx)
        .map(|a| a.read(cx).api_state(cluster))
        .unwrap_or_default();
    let (icon, text) = match state {
        ApiState::Connected { user, .. } => (IconName::Link, format!("API mode · as {user}")),
        _ => (IconName::ShipWheel, kubernetes.to_string()),
    };
    h_flex()
        .gap(u(6.0))
        .min_w_0()
        .text_size(u(11.5))
        .text_color(colors.text_dim)
        .child(Icon::new(icon).size(12.0))
        .child(div().truncate().child(text))
        .into_any_element()
}

fn production(cluster: &ClusterId, cx: &App) -> bool {
    ConnectionManager::try_global(cx).is_some_and(|m| m.read(cx).caps(cluster).production)
}

/// A labelled text input.
fn field(
    label: &'static str,
    input: &Entity<InputState>,
    mono: bool,
    colors: &Colors,
) -> impl IntoElement {
    v_flex()
        .gap(u(4.0))
        .child(
            div()
                .text_size(u(12.0))
                .text_color(colors.text_dim)
                .child(label),
        )
        .child(
            div()
                .h(u(28.0))
                .px(u(8.0))
                .flex()
                .items_center()
                .rounded(u(sizes::RADIUS))
                .bg(colors.input_background)
                .border_1()
                .border_color(colors.border)
                .when(mono, |this| {
                    this.font_family(fonts::MONO).text_size(u(12.5))
                })
                .child(Input::new(input).appearance(false)),
        )
}

/// The app's object from the watches, else `None` (the dialogs need it loaded).
fn load_app(target: &ResourceRef, cx: &App) -> Option<(Arc<serde_json::Value>, Application)> {
    let app = run::app_target(target)?;
    let object = crate::apps::find_object(&target.cluster, &target.gvr, &app, cx)?;
    let parsed = Application::parse(&object)?;
    Some((object, parsed))
}

fn guard(target: &ResourceRef, cx: &mut App) -> Option<Application> {
    if run::read_only(&target.cluster, cx) {
        NotificationCenter::push(
            cx,
            Notification::error("This cluster is read-only in Kubyl."),
        );
        return None;
    }
    match load_app(target, cx) {
        Some((_, app)) => Some(app),
        None => {
            NotificationCenter::push(cx, Notification::error("The application isn't loaded yet."));
            None
        }
    }
}

// ----- Sync -----

/// Opens the Sync dialog for an app.
pub fn open_sync(target: ResourceRef, window: &mut Window, cx: &mut App) {
    let Some(app) = guard(&target, cx) else {
        return;
    };
    let view = cx.new(|cx| SyncDialog::new(target, app, window, cx));
    let focus = view.read(cx).focus.clone();
    open(view, 580.0, Some(focus), window, cx);
}

struct SyncDialog {
    target: ResourceRef,
    app: Application,
    revisions: Vec<Entity<InputState>>,
    prune: bool,
    dry_run: bool,
    apply_only: bool,
    force: bool,
    replace: bool,
    server_side: bool,
    selective: bool,
    all_resources: bool,
    selected: BTreeSet<ResourceKey>,
    project: Option<StoreHandle>,
    error: Option<String>,
    busy: bool,
    focus: FocusHandle,
    _task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl SyncDialog {
    fn new(
        target: ResourceRef,
        app: Application,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let revisions: Vec<Entity<InputState>> = app
            .spec
            .all_sources()
            .iter()
            .map(|source| {
                let value = source.target().to_string();
                cx.new(|cx| {
                    let mut state = InputState::new(window, cx);
                    state.set_value(value, window, cx);
                    state
                })
            })
            .collect();
        let subscriptions = revisions
            .iter()
            .map(|input| {
                cx.subscribe_in(input, window, |this, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.submit(window, cx);
                    }
                })
            })
            .collect();
        let options = app.policy().sync_options;
        let selected = app.out_of_sync().iter().map(|r| r.key()).collect();
        // The project, for its sync windows.
        let project = crate::state::resource(&target.cluster, "appprojects", cx).map(|(gvr, _)| {
            let namespace = app
                .status
                .controller_namespace
                .clone()
                .unwrap_or_else(|| app.namespace().to_string());
            let handle = ResourceStores::acquire(
                cx,
                StoreKey::new(target.cluster.clone(), gvr, Some(namespace))
                    .fields(format!("metadata.name={}", app.spec.project)),
            );
            cx.observe(handle.entity(), |_, _, cx| cx.notify()).detach();
            handle
        });
        Self {
            target,
            prune: false,
            dry_run: false,
            apply_only: false,
            force: false,
            replace: ops::has_option(&options, "Replace"),
            server_side: ops::has_option(&options, "ServerSideApply"),
            selective: false,
            all_resources: false,
            selected,
            project,
            app,
            revisions,
            error: None,
            busy: false,
            focus: cx.focus_handle(),
            _task: None,
            _subscriptions: subscriptions,
        }
    }

    fn window_verdict(&self, cx: &App) -> Option<(Verdict, String)> {
        let store = self.project.as_ref()?.read(cx);
        let object = store.objects().values().next()?;
        let project = Project::parse(object)?;
        let verdict = windows::verdict(
            &project.spec.sync_windows,
            &self.app,
            jiff::Timestamp::now(),
        );
        (verdict != Verdict::Allowed).then_some((verdict, project.metadata.name))
    }

    fn request(&self, cx: &App) -> SyncRequest {
        let sources = self.app.spec.all_sources();
        let revisions = self
            .revisions
            .iter()
            .zip(&sources)
            .map(|(input, source)| {
                let value = input.read(cx).value().trim().to_string();
                (!value.is_empty() && value != source.target()).then_some(value)
            })
            .collect();
        let mut options = self.app.policy().sync_options;
        ops::set_option(&mut options, "Replace", self.replace);
        ops::set_option(&mut options, "ServerSideApply", self.server_side);
        let resources = if self.selective {
            self.app
                .status
                .resources
                .iter()
                .filter(|r| self.selected.contains(&r.key()))
                .map(|r| SyncResource {
                    group: r.group.clone(),
                    kind: r.kind.clone(),
                    namespace: r.namespace.clone(),
                    name: r.name.clone(),
                })
                .collect()
        } else {
            Vec::new()
        };
        SyncRequest {
            revisions,
            prune: self.prune,
            dry_run: self.dry_run,
            apply_only: self.apply_only,
            force: self.force,
            sync_options: Some(options),
            resources,
        }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if self.selective && self.selected.is_empty() {
            self.error = Some("Select at least one resource.".into());
            cx.notify();
            return;
        }
        let request = self.request(cx);
        self.busy = true;
        self.error = None;
        let task = run::run(self.target.clone(), Op::Sync(request), cx);
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(()) => window.close_dialog(cx),
                    Err(err) => this.error = Some(err),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }
}

impl Focusable for SyncDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for SyncDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let app = self.app.clone();
        let sources = app.spec.all_sources();
        let mut revisions =
            v_flex()
                .gap(u(6.0))
                .child(div().text_size(u(12.0)).text_color(colors.text_dim).child(
                    if sources.len() > 1 {
                        "Revisions"
                    } else {
                        "Revision"
                    },
                ));
        for (source, input) in sources.iter().zip(&self.revisions) {
            revisions = revisions.child(
                h_flex()
                    .gap(u(8.0))
                    .text_size(u(12.0))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(u(6.0))
                            .child(
                                Icon::new(IconName::GitBranch)
                                    .size(12.0)
                                    .color(colors.text_dim),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .font_family(fonts::MONO)
                                    .text_size(u(11.5))
                                    .child(format!("{} · {}", source.repo_short(), source.what())),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .w(u(170.0))
                            .h(u(26.0))
                            .px(u(8.0))
                            .flex()
                            .items_center()
                            .rounded(u(sizes::RADIUS))
                            .bg(colors.input_background)
                            .border_1()
                            .border_color(colors.border)
                            .font_family(fonts::MONO)
                            .text_size(u(12.0))
                            .child(Input::new(input).appearance(false)),
                    ),
            );
        }
        if app.policy().auto_sync() {
            revisions = revisions
                .child(div().text_size(u(11.5)).text_color(colors.text_dim).child(
                "Auto-sync is on: Argo CD only accepts the target revision (except for dry runs).",
            ));
        }
        let check = |id: &'static str,
                     on: bool,
                     label: &'static str,
                     detail: Option<&'static str>,
                     set: fn(&mut Self),
                     cx: &mut Context<Self>|
         -> AnyElement {
            widgets::checkbox(
                id,
                on,
                label,
                detail.map(SharedString::from),
                true,
                &colors,
                cx.listener(move |this, _, _, cx| {
                    set(this);
                    cx.notify();
                }),
            )
            .into_any_element()
        };
        let options = div()
            .grid()
            .grid_cols(2)
            .gap(u(10.0))
            .child(check(
                "sync-prune",
                self.prune,
                "Prune",
                Some("delete resources no longer in Git"),
                |t| t.prune = !t.prune,
                cx,
            ))
            .child(check(
                "sync-dry",
                self.dry_run,
                "Dry run",
                None,
                |t| t.dry_run = !t.dry_run,
                cx,
            ))
            .child(check(
                "sync-apply",
                self.apply_only,
                "Apply only",
                Some("skip hooks (kubectl apply)"),
                |t| t.apply_only = !t.apply_only,
                cx,
            ))
            .child(check(
                "sync-force",
                self.force,
                "Force",
                Some("delete and re-create when apply fails"),
                |t| t.force = !t.force,
                cx,
            ))
            .child(check(
                "sync-replace",
                self.replace,
                "Replace",
                Some("kubectl replace/create"),
                |t| t.replace = !t.replace,
                cx,
            ))
            .child(check(
                "sync-ssa",
                self.server_side,
                "Server-side apply",
                None,
                |t| t.server_side = !t.server_side,
                cx,
            ));
        let own_options: Vec<String> = app
            .policy()
            .sync_options
            .into_iter()
            .filter(|o| !o.starts_with("Replace=") && !o.starts_with("ServerSideApply="))
            .collect();

        // Selective sync.
        let resources: Vec<_> = app
            .status
            .resources
            .iter()
            .filter(|r| self.all_resources || r.sync() == SyncStatus::OutOfSync)
            .cloned()
            .collect();
        let total = app.status.resources.len();
        let mut list = v_flex()
            .id("sync-resources")
            .max_h(u(200.0))
            .overflow_y_scroll();
        for (index, resource) in resources.iter().enumerate() {
            let key = resource.key();
            let on = self.selected.contains(&key);
            list = list.child(
                h_flex()
                    .id(("sync-resource", index))
                    .gap(u(8.0))
                    .h(u(26.0))
                    .flex_none()
                    .px(u(10.0))
                    .border_t_1()
                    .border_color(colors.border_variant)
                    .text_size(u(12.0))
                    .when(self.selective, |this| {
                        this.cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !this.selected.remove(&key) {
                                    this.selected.insert(key.clone());
                                }
                                cx.notify();
                            }))
                    })
                    .when(!self.selective, |this| this.opacity(0.55))
                    .child(widgets::check_box(on || !self.selective, &colors))
                    .child(
                        div()
                            .flex_none()
                            .w(u(108.0))
                            .truncate()
                            .text_color(colors.text_dim)
                            .child(resource.kind.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(fonts::MONO)
                            .text_size(u(11.5))
                            .child(resource.name.clone()),
                    )
                    .child(StatusPill::new(
                        resource.sync().label(),
                        widgets::sync_tone(resource.sync()),
                    )),
            );
        }
        if resources.is_empty() {
            list = list.child(
                div()
                    .px(u(10.0))
                    .py(u(6.0))
                    .border_t_1()
                    .border_color(colors.border_variant)
                    .text_size(u(12.0))
                    .text_color(colors.text_dim)
                    .child("Every resource is in sync."),
            );
        }
        let selective_header = h_flex()
            .gap(u(8.0))
            .h(u(30.0))
            .px(u(10.0))
            .text_size(u(12.0))
            .child(widgets::checkbox(
                "sync-selective",
                self.selective,
                "Selective sync",
                None,
                true,
                &colors,
                cx.listener(|this, _, _, cx| {
                    this.selective = !this.selective;
                    cx.notify();
                }),
            ))
            .child(div().text_color(colors.text_dim).child(if self.selective {
                format!("· {} of {total} selected", self.selected.len())
            } else {
                format!("· all {total} resources")
            }))
            .child(div().flex_1())
            .child(
                Segmented::new()
                    .child(
                        Segment::new("sync-oos", "Out of sync")
                            .selected(!self.all_resources)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.all_resources = false;
                                cx.notify();
                            })),
                    )
                    .child(
                        Segment::new("sync-all", "All")
                            .selected(self.all_resources)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.all_resources = true;
                                cx.notify();
                            })),
                    ),
            );
        let window_warning = self.window_verdict(cx).map(|(verdict, project)| {
            let (title, text) = match verdict {
                Verdict::Blocked => (
                    "Sync window blocks syncing",
                    format!(
                        "A sync window of project {project} blocks syncing now; Argo CD will refuse."
                    ),
                ),
                _ => (
                    "Sync window active",
                    format!(
                        "A sync window of project {project} is active: only manual syncs are allowed."
                    ),
                ),
            };
            IssueCard::new(title).tone(Tone::Warning).text(text)
        });
        let submit = Button::new("sync-submit")
            .primary()
            .icon(IconName::RefreshCw)
            .label(if self.busy {
                "Starting…"
            } else if self.dry_run {
                "Dry run"
            } else {
                "Synchronize"
            })
            .disabled(self.busy)
            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)));
        v_flex()
            .track_focus(&self.focus)
            .text_color(colors.text)
            .text_size(u(13.0))
            .child(header(
                IconName::RefreshCw,
                format!("Sync {}", app.name()),
                Some(
                    StatusPill::new(app.sync().label(), widgets::sync_tone(app.sync()))
                        .into_any_element(),
                ),
                &colors,
            ))
            .child(
                v_flex()
                    .p(u(16.0))
                    .gap(u(14.0))
                    .child(revisions)
                    .child(options)
                    .when(!own_options.is_empty(), |this| {
                        this.child(
                            h_flex()
                                .gap(u(6.0))
                                .flex_wrap()
                                .text_size(u(12.0))
                                .text_color(colors.text_dim)
                                .child("From the app:")
                                .children(own_options.into_iter().map(|o| Chip::new(o).mono())),
                        )
                    })
                    .children(window_warning)
                    .child(
                        v_flex()
                            .rounded(u(sizes::RADIUS_CARD))
                            .border_1()
                            .border_color(colors.border)
                            .bg(colors.background)
                            .overflow_hidden()
                            .child(selective_header)
                            .child(list),
                    )
                    .children(error_line(&self.error, &colors)),
            )
            .child(footer(
                Some(mode_note(
                    &self.target.cluster,
                    "Kubernetes mode: writes the Application's operation, like argocd app sync --core",
                    cx,
                )),
                vec![
                    Button::new("argo-dialog-cancel")
                        .ghost()
                        .label("Cancel")
                        .on_click(|_, window, cx| window.close_dialog(cx))
                        .into_any_element(),
                    submit.into_any_element(),
                ],
                &colors,
            ))
    }
}

// ----- Rollback -----

/// Opens the Rollback dialog for history entry `id` (the previous deployment when `None`).
pub fn open_rollback(target: ResourceRef, id: Option<i64>, window: &mut Window, cx: &mut App) {
    let Some(app) = guard(&target, cx) else {
        return;
    };
    let current = app.current_history_id();
    let entry = match id {
        Some(id) => app.status.history.iter().find(|h| h.id == id).cloned(),
        None => app
            .history_newest_first()
            .into_iter()
            .find(|h| Some(h.id) != current),
    };
    let Some(entry) = entry else {
        NotificationCenter::push(
            cx,
            Notification::error(format!(
                "{} has no earlier deployment to roll back to.",
                app.name()
            )),
        );
        return;
    };
    let view = cx.new(|cx| RollbackDialog::new(target, app, entry, window, cx));
    let focus = {
        let dialog = view.read(cx);
        if dialog.production {
            dialog.typed.read(cx).focus_handle(cx)
        } else {
            dialog.focus.clone()
        }
    };
    open(view, 560.0, Some(focus), window, cx);
}

struct RollbackDialog {
    target: ResourceRef,
    app: Application,
    entry: HistoryEntry,
    disable_auto_sync: bool,
    prune: bool,
    dry_run: bool,
    typed: Entity<InputState>,
    production: bool,
    error: Option<String>,
    busy: bool,
    focus: FocusHandle,
    _task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl RollbackDialog {
    fn new(
        target: ResourceRef,
        app: Application,
        entry: HistoryEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let typed = cx.new(|cx| InputState::new(window, cx).placeholder(app.name().to_string()));
        let subscriptions =
            vec![
                cx.subscribe_in(&typed, window, |this, _, event: &InputEvent, window, cx| {
                    match event {
                        InputEvent::PressEnter { .. } => this.submit(window, cx),
                        InputEvent::Change => cx.notify(),
                        _ => {}
                    }
                }),
            ];
        let production = production(&target.cluster, cx);
        Self {
            target,
            app,
            entry,
            disable_auto_sync: true,
            prune: false,
            dry_run: false,
            typed,
            production,
            error: None,
            busy: false,
            focus: cx.focus_handle(),
            _task: None,
            _subscriptions: subscriptions,
        }
    }

    fn ready(&self, cx: &App) -> bool {
        let typed_ok = !self.production || self.typed.read(cx).value().trim() == self.app.name();
        let auto_ok = !self.app.policy().auto_sync() || self.disable_auto_sync || self.dry_run;
        typed_ok && auto_ok && self.entry.can_roll_back() && !self.busy
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ready(cx) {
            if self.production && self.typed.read(cx).value().trim() != self.app.name() {
                self.error = Some("Type the application's name to confirm.".into());
                cx.notify();
            }
            return;
        }
        let op = Op::Rollback {
            id: self.entry.id,
            prune: self.prune,
            dry_run: self.dry_run,
            disable_auto_sync: self.app.policy().auto_sync()
                && self.disable_auto_sync
                && !self.dry_run,
        };
        self.busy = true;
        self.error = None;
        let task = run::run(self.target.clone(), op, cx);
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(()) => window.close_dialog(cx),
                    Err(err) => this.error = Some(err),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn pick(&mut self, id: i64, cx: &mut Context<Self>) {
        if let Some(entry) = self.app.status.history.iter().find(|h| h.id == id) {
            self.entry = entry.clone();
            cx.notify();
        }
    }
}

impl Focusable for RollbackDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for RollbackDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let app = self.app.clone();
        let entry = self.entry.clone();
        let current = app
            .current_history_id()
            .and_then(|id| app.status.history.iter().find(|h| h.id == id).cloned());
        let ago = |e: &HistoryEntry| widgets::age_of(e.deployed());
        let by = |e: &HistoryEntry| {
            e.initiated_by
                .clone()
                .map(|i| i.label())
                .unwrap_or_else(|| "unknown".into())
        };

        // The entry picker.
        let entries: Vec<HistoryEntry> = app
            .history_newest_first()
            .into_iter()
            .filter(|h| Some(h.id) != app.current_history_id())
            .collect();
        let weak = cx.entity().downgrade();
        let picker =
            kubyl_ui::dropdown_button("rollback-entry", format!("#{}", entry.id), None, &colors)
                .dropdown_menu(move |menu, _, _| {
                    let mut menu = menu;
                    for e in &entries {
                        let weak = weak.clone();
                        let id = e.id;
                        let label = format!(
                            "#{} · {} · {} ago",
                            e.id,
                            e.all_revisions()
                                .first()
                                .map(|r| short_revision(r))
                                .unwrap_or_default(),
                            widgets::age_of(e.deployed())
                        );
                        menu = menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                            weak.update(cx, |this, cx| this.pick(id, cx)).ok();
                        }));
                    }
                    menu
                });

        // Revision and source changes.
        let from = current
            .as_ref()
            .map(|c| c.all_revisions())
            .unwrap_or_default();
        let to = entry.all_revisions();
        let from_sources = current
            .as_ref()
            .map(|c| c.all_sources())
            .unwrap_or_default();
        let to_sources = entry.all_sources();
        let mut card = v_flex()
            .gap(u(6.0))
            .p(u(10.0))
            .rounded(u(sizes::RADIUS_CARD))
            .border_1()
            .border_color(colors.border)
            .bg(colors.background)
            .text_size(u(12.0));
        for (index, target_revision) in to.iter().enumerate() {
            let old = from.get(index).cloned().unwrap_or_default();
            let repo = to_sources
                .get(index)
                .map(|s| s.repo_url.clone())
                .unwrap_or_default();
            let compare = links::compare_url(&repo, &old, target_revision);
            let link = links::commit_url(&repo, target_revision);
            card = card.child(
                h_flex()
                    .gap(u(10.0))
                    .child(
                        div()
                            .flex_none()
                            .w(u(70.0))
                            .text_color(colors.text_dim)
                            .child(if to.len() > 1 {
                                format!("Revision {}", index + 1)
                            } else {
                                "Revision".into()
                            }),
                    )
                    .child(widgets::mono(if old.is_empty() {
                        "—".into()
                    } else {
                        short_revision(&old)
                    }))
                    .child(
                        Icon::new(IconName::ArrowRight)
                            .size(11.0)
                            .color(colors.text_dim),
                    )
                    .child(match link {
                        Some(url) => kv_link(
                            ("rollback-rev", index),
                            short_revision(target_revision),
                            &colors,
                            move |_, _, cx| cx.open_url(&url),
                        )
                        .into_any_element(),
                        None => widgets::mono(short_revision(target_revision)),
                    })
                    .child(div().flex_1())
                    .when_some(compare, |this, url| {
                        this.child(
                            kv_link(
                                ("rollback-compare", index),
                                "compare ↗",
                                &colors,
                                move |_, _, cx| cx.open_url(&url),
                            )
                            .flex_none(),
                        )
                    }),
            );
        }
        let source_changed = from_sources != to_sources;
        card = card.child(
            h_flex()
                .gap(u(10.0))
                .child(
                    div()
                        .flex_none()
                        .w(u(70.0))
                        .text_color(colors.text_dim)
                        .child("Source"),
                )
                .child(div().child(if source_changed {
                    "changed"
                } else {
                    "unchanged"
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(fonts::MONO)
                        .text_size(u(11.5))
                        .text_color(colors.text_dim)
                        .child(
                            to_sources
                                .iter()
                                .map(|s| {
                                    format!("{} · {} @ {}", s.repo_short(), s.what(), s.target())
                                })
                                .collect::<Vec<_>>()
                                .join(", "),
                        ),
                ),
        );
        if let Some(current) = &current {
            card = card.child(
                h_flex()
                    .gap(u(10.0))
                    .child(
                        div()
                            .flex_none()
                            .w(u(70.0))
                            .text_color(colors.text_dim)
                            .child("Current"),
                    )
                    .child(format!(
                        "#{} · deployed {} ago by {}",
                        current.id,
                        ago(current),
                        by(current)
                    )),
            );
        }

        let auto_on = app.policy().auto_sync();
        let auto_warning = auto_on.then(|| {
            let target = app
                .spec
                .all_sources()
                .first()
                .map(|s| s.target().to_string())
                .unwrap_or_default();
            IssueCard::new("Auto-sync is on")
                .tone(Tone::Warning)
                .text(format!(
                    "Argo CD would sync back to {target} right away, so rollback needs it off."
                ))
                .action(widgets::checkbox(
                    "rollback-disable-auto",
                    self.disable_auto_sync,
                    "Turn off auto-sync first",
                    Some(
                        "Removes spec.syncPolicy.automated; turn it on again from the summary."
                            .into(),
                    ),
                    true,
                    &colors,
                    cx.listener(|this, _, _, cx| {
                        this.disable_auto_sync = !this.disable_auto_sync;
                        cx.notify();
                    }),
                ))
        });
        let options = h_flex()
            .items_start()
            .gap(u(18.0))
            .child(widgets::checkbox(
                "rollback-prune",
                self.prune,
                "Prune",
                Some(
                    format!(
                        "delete resources that {} doesn't have",
                        to.first().map(|r| short_revision(r)).unwrap_or_default()
                    )
                    .into(),
                ),
                true,
                &colors,
                cx.listener(|this, _, _, cx| {
                    this.prune = !this.prune;
                    cx.notify();
                }),
            ))
            .child(widgets::checkbox(
                "rollback-dry",
                self.dry_run,
                "Dry run",
                None,
                true,
                &colors,
                cx.listener(|this, _, _, cx| {
                    this.dry_run = !this.dry_run;
                    cx.notify();
                }),
            ));
        let typed = self.production.then(|| {
            v_flex()
                .gap(u(6.0))
                .child(
                    h_flex()
                        .gap(u(6.0))
                        .text_size(u(12.0))
                        .text_color(colors.text_muted)
                        .child("This is a production cluster. Type")
                        .child(
                            div()
                                .font_family(fonts::MONO)
                                .text_color(colors.text)
                                .child(app.name().to_string()),
                        )
                        .child("to confirm."),
                )
                .child(field("Confirmation", &self.typed, true, &colors))
        });
        let blocked = !entry.can_roll_back();
        let submit = Button::new("rollback-submit")
            .danger()
            .icon(IconName::RotateCcw)
            .label(if self.busy {
                "Rolling back…".to_string()
            } else {
                format!("Roll back to #{}", entry.id)
            })
            .disabled(!self.ready(cx))
            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)));
        v_flex()
            .track_focus(&self.focus)
            .text_color(colors.text)
            .text_size(u(13.0))
            .child(header(
                IconName::RotateCcw,
                format!("Roll back {}", app.name()),
                self.production.then(|| ProdBadge.into_any_element()),
                &colors,
            ))
            .child(
                v_flex()
                    .p(u(16.0))
                    .gap(u(14.0))
                    .child(
                        h_flex()
                            .gap(u(6.0))
                            .text_size(u(12.5))
                            .child(div().text_color(colors.text_muted).child("History entry"))
                            .child(picker)
                            .child(div().text_color(colors.text_dim).child(format!(
                                "synced {} ago by {}",
                                ago(&entry),
                                by(&entry)
                            ))),
                    )
                    .child(div().text_size(u(12.5)).text_color(colors.text_muted).child(
                        "Rollback syncs the revision and source this entry deployed, like argocd app rollback.",
                    ))
                    .child(card)
                    .children(auto_warning)
                    .when(blocked, |this| {
                        this.child(div().text_size(u(12.0)).text_color(colors.red).child(
                            "This entry was deployed by Argo CD 0.11 or older and has no source: sync to its revision instead.",
                        ))
                    })
                    .child(options)
                    .children(typed)
                    .children(error_line(&self.error, &colors)),
            )
            .child(footer(
                Some(mode_note(
                    &self.target.cluster,
                    "Kubernetes mode: writes operation.sync with the entry's revision and source",
                    cx,
                )),
                vec![
                    Button::new("argo-dialog-cancel")
                        .ghost()
                        .label("Cancel")
                        .on_click(|_, window, cx| window.close_dialog(cx))
                        .into_any_element(),
                    submit.into_any_element(),
                ],
                &colors,
            ))
    }
}

// ----- Delete -----

/// Opens the Delete dialog: cascading (the default when the app has the resources finalizer)
/// or not, confirmed by typing the name.
pub fn open_delete(target: ResourceRef, window: &mut Window, cx: &mut App) {
    let Some(app) = guard(&target, cx) else {
        return;
    };
    let view = cx.new(|cx| DeleteDialog::new(target, app, window, cx));
    let focus = view.read(cx).typed.read(cx).focus_handle(cx);
    open(view, 540.0, Some(focus), window, cx);
}

struct DeleteDialog {
    target: ResourceRef,
    app: Application,
    cascade: Cascade,
    typed: Entity<InputState>,
    error: Option<String>,
    busy: bool,
    focus: FocusHandle,
    _task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl DeleteDialog {
    fn new(
        target: ResourceRef,
        app: Application,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let typed = cx.new(|cx| InputState::new(window, cx).placeholder(app.name().to_string()));
        let subscriptions =
            vec![
                cx.subscribe_in(&typed, window, |this, _, event: &InputEvent, window, cx| {
                    match event {
                        InputEvent::PressEnter { .. } => this.submit(window, cx),
                        InputEvent::Change => cx.notify(),
                        _ => {}
                    }
                }),
            ];
        // Argo CD's default: cascade as the app's finalizer says (the API's default too).
        let background = app
            .metadata
            .finalizers
            .iter()
            .find(|f| {
                *f == crate::model::FINALIZER
                    || f.starts_with(&format!("{}/", crate::model::FINALIZER))
            })
            .is_some_and(|f| f == crate::model::FINALIZER_BACKGROUND);
        let cascade = if background {
            Cascade::Background
        } else if app.cascades() || app.metadata.finalizers.is_empty() {
            Cascade::Foreground
        } else {
            Cascade::None
        };
        Self {
            target,
            app,
            cascade,
            typed,
            error: None,
            busy: false,
            focus: cx.focus_handle(),
            _task: None,
            _subscriptions: subscriptions,
        }
    }

    fn ready(&self, cx: &App) -> bool {
        self.typed.read(cx).value().trim() == self.app.name() && !self.busy
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ready(cx) {
            self.error = Some("Type the application's name to confirm.".into());
            cx.notify();
            return;
        }
        self.busy = true;
        self.error = None;
        let task = run::run(self.target.clone(), Op::Delete(self.cascade), cx);
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(()) => window.close_dialog(cx),
                    Err(err) => this.error = Some(err),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }
}

impl Focusable for DeleteDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for DeleteDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let app = self.app.clone();
        let count = app.status.resources.len();
        let destination = app.spec.destination.label();
        let choice = |id: &'static str,
                      cascade: Cascade,
                      label: String,
                      detail: String,
                      cx: &mut Context<Self>| {
            let on = self.cascade == cascade;
            h_flex()
                .id(id)
                .items_start()
                .gap(u(10.0))
                .p(u(10.0))
                .rounded(u(7.0))
                .border_1()
                .border_color(if on { colors.accent } else { colors.border })
                .when(on, |this| this.bg(colors.selection))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.cascade = cascade;
                    cx.notify();
                }))
                .child(
                    div()
                        .flex_none()
                        .mt(u(2.0))
                        .size(u(14.0))
                        .rounded_full()
                        .border_1()
                        .border_color(if on { colors.accent } else { colors.text_faint })
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(on, |this| {
                            this.child(div().size(u(7.0)).rounded_full().bg(colors.accent))
                        }),
                )
                .child(
                    v_flex()
                        .min_w_0()
                        .child(div().text_size(u(12.5)).child(label))
                        .child(
                            div()
                                .text_size(u(11.5))
                                .text_color(colors.text_dim)
                                .child(detail),
                        ),
                )
        };
        let resources = format!("{count} resource{}", if count == 1 { "" } else { "s" });
        let submit = Button::new("delete-submit")
            .danger()
            .icon(IconName::Trash)
            .label(if self.busy { "Deleting…" } else { "Delete" })
            .disabled(!self.ready(cx))
            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)));
        v_flex()
            .track_focus(&self.focus)
            .text_color(colors.text)
            .text_size(u(13.0))
            .child(header(
                IconName::Trash,
                format!("Delete {}", app.name()),
                production(&self.target.cluster, cx).then(|| ProdBadge.into_any_element()),
                &colors,
            ))
            .child(
                v_flex()
                    .p(u(16.0))
                    .gap(u(10.0))
                    .child(choice(
                        "delete-cascade",
                        Cascade::Foreground,
                        format!("Delete the application and its {resources}"),
                        format!("Cascading: Argo CD deletes everything it deployed to {destination} first (the resources finalizer)."),
                        cx,
                    ))
                    .child(choice(
                        "delete-background",
                        Cascade::Background,
                        format!("Delete the application, its {resources} in the background"),
                        "Cascading, background propagation: the app goes first, its resources follow.".to_string(),
                        cx,
                    ))
                    .child(choice(
                        "delete-keep",
                        Cascade::None,
                        "Delete only the application, keep its resources".to_string(),
                        "Non-cascading: removes the resources finalizer; the workloads keep running, unmanaged.".to_string(),
                        cx,
                    ))
                    .child(
                        h_flex()
                            .gap(u(6.0))
                            .pt(u(4.0))
                            .text_size(u(12.0))
                            .text_color(colors.text_muted)
                            .child("Type")
                            .child(div().font_family(fonts::MONO).text_color(colors.text).child(app.name().to_string()))
                            .child("to confirm."),
                    )
                    .child(field("Confirmation", &self.typed, true, &colors))
                    .children(error_line(&self.error, &colors)),
            )
            .child(footer(
                Some(mode_note(&self.target.cluster, "Kubernetes mode: sets or removes the finalizer, then deletes", cx)),
                vec![
                    Button::new("argo-dialog-cancel")
                        .ghost()
                        .label("Cancel")
                        .on_click(|_, window, cx| window.close_dialog(cx))
                        .into_any_element(),
                    submit.into_any_element(),
                ],
                &colors,
            ))
    }
}

// ----- Confirm (Terminate, policy switches) -----

/// Whether the typed confirmation lets the action through: always off production, the app's
/// name on it.
fn confirmation_ok(production: bool, typed: &str, name: &str) -> bool {
    !production || typed.trim() == name
}

/// Runs `op`, asking first when it `needs_confirm`: a dialog, with the app's name to type on
/// production clusters.
pub fn run_confirmed(target: ResourceRef, op: Op, window: &mut Window, cx: &mut App) {
    if !op.needs_confirm() {
        run::run(target, op, cx).detach();
        return;
    }
    let Some(app) = guard(&target, cx) else {
        return;
    };
    let view = cx.new(|cx| ConfirmDialog::new(target, app, op, window, cx));
    let focus = view.read(cx).focus.clone();
    open(view, 500.0, Some(focus), window, cx);
}

struct ConfirmDialog {
    target: ResourceRef,
    app: Application,
    op: Op,
    production: bool,
    typed: Entity<InputState>,
    error: Option<String>,
    busy: bool,
    focus: FocusHandle,
    _task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl ConfirmDialog {
    fn new(
        target: ResourceRef,
        app: Application,
        op: Op,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let production = production(&target.cluster, cx);
        let typed = cx.new(|cx| InputState::new(window, cx).placeholder(app.name().to_string()));
        let subscriptions =
            vec![
                cx.subscribe_in(&typed, window, |this, _, event: &InputEvent, window, cx| {
                    match event {
                        InputEvent::PressEnter { .. } => this.submit(window, cx),
                        InputEvent::Change => cx.notify(),
                        _ => {}
                    }
                }),
            ];
        Self {
            target,
            app,
            op,
            production,
            typed,
            error: None,
            busy: false,
            focus: cx.focus_handle(),
            _task: None,
            _subscriptions: subscriptions,
        }
    }

    fn ready(&self, cx: &App) -> bool {
        !self.busy
            && confirmation_ok(
                self.production,
                &self.typed.read(cx).value(),
                self.app.name(),
            )
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ready(cx) {
            if !self.busy {
                self.error = Some("Type the application's name to confirm.".into());
                cx.notify();
            }
            return;
        }
        self.busy = true;
        self.error = None;
        let task = run::run(self.target.clone(), self.op.clone(), cx);
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(()) => window.close_dialog(cx),
                    Err(err) => this.error = Some(err),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }
}

impl Focusable for ConfirmDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ConfirmDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let name = self.app.name().to_string();
        let label = self.op.label();
        let (icon, detail) = match &self.op {
            Op::Terminate => (
                IconName::Square,
                "Stops the running operation; a half-finished sync can leave the app out of sync.",
            ),
            Op::Policy(PolicyChange::Prune(_)) => (
                IconName::Trash,
                "Automated syncs will delete live resources that are no longer in Git.",
            ),
            Op::Policy(PolicyChange::SelfHeal(_)) => (
                IconName::RotateCcw,
                "Argo CD will revert manual changes to the live resources.",
            ),
            _ => (
                IconName::RotateCcw,
                "Argo CD will sync this application automatically whenever it drifts from Git.",
            ),
        };
        let typed = self.production.then(|| {
            v_flex()
                .gap(u(6.0))
                .child(
                    h_flex()
                        .gap(u(6.0))
                        .text_size(u(12.0))
                        .text_color(colors.text_muted)
                        .child("This is a production cluster. Type")
                        .child(
                            div()
                                .font_family(fonts::MONO)
                                .text_color(colors.text)
                                .child(name.clone()),
                        )
                        .child("to confirm."),
                )
                .child(field("Confirmation", &self.typed, true, &colors))
        });
        let submit = Button::new("argo-confirm-submit")
            .danger()
            .label(label)
            .disabled(!self.ready(cx))
            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)));
        v_flex()
            .track_focus(&self.focus)
            .text_color(colors.text)
            .text_size(u(13.0))
            .child(header(
                icon,
                format!("{label}: {name}"),
                self.production.then(|| ProdBadge.into_any_element()),
                &colors,
            ))
            .child(
                v_flex()
                    .p(u(16.0))
                    .gap(u(10.0))
                    .child(
                        div()
                            .text_size(u(12.0))
                            .text_color(colors.text_muted)
                            .child(detail),
                    )
                    .children(typed)
                    .children(error_line(&self.error, &colors)),
            )
            .child(footer(
                Some(mode_note(
                    &self.target.cluster,
                    "Kubernetes mode: patches the Application",
                    cx,
                )),
                vec![
                    Button::new("argo-dialog-cancel")
                        .ghost()
                        .label("Cancel")
                        .on_click(|_, window, cx| window.close_dialog(cx))
                        .into_any_element(),
                    submit.into_any_element(),
                ],
                &colors,
            ))
    }
}

// ----- Sign in (API mode) -----

/// Opens the API-mode sign-in for a cluster: it shows which install (namespace, Service, URL)
/// the credentials go to; signing in confirms it.
pub fn open_sign_in(cluster: ClusterId, window: &mut Window, cx: &mut App) {
    let Some(argo) = ArgoCd::try_global(cx) else {
        return;
    };
    let installs = argo.read(cx).installs(&cluster);
    if installs.is_empty() {
        argo.update(cx, |argo, cx| argo.redetect(&cluster, cx));
    }
    let view = cx.new(|cx| SignInDialog::new(cluster, window, cx));
    let focus = {
        let dialog = view.read(cx);
        match dialog.method {
            Method::Token => dialog.token.read(cx).focus_handle(cx),
            Method::Password => dialog.password.read(cx).focus_handle(cx),
            Method::Sso => dialog.focus.clone(),
        }
    };
    open(view, 540.0, Some(focus), window, cx);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Method {
    Sso,
    Password,
    Token,
}

struct SignInDialog {
    cluster: ClusterId,
    install: Option<Install>,
    method: Method,
    username: Entity<InputState>,
    password: Entity<InputState>,
    token: Entity<InputState>,
    error: Option<String>,
    busy: bool,
    /// The SSO sign-in page, while the browser is at it.
    sso_url: Option<String>,
    focus: FocusHandle,
    _task: Option<Task<()>>,
    _sso_urls: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl SignInDialog {
    fn new(cluster: ClusterId, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let trusted = settings::trusted(&cluster, cx);
        let username = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("username");
            state.set_value(
                trusted
                    .as_ref()
                    .and_then(|t| t.username.clone())
                    .unwrap_or_else(|| "admin".into()),
                window,
                cx,
            );
            state
        });
        // Masked inputs mask their placeholder too.
        let password = cx.new(|cx| InputState::new(window, cx).masked(true));
        let token = cx.new(|cx| InputState::new(window, cx).masked(true));
        let on_enter = |this: &mut Self,
                        _: &Entity<InputState>,
                        event: &InputEvent,
                        window: &mut Window,
                        cx: &mut Context<Self>| {
            if let InputEvent::PressEnter { .. } = event {
                this.submit(window, cx);
            }
        };
        let mut subscriptions = vec![
            cx.subscribe_in(&username, window, on_enter),
            cx.subscribe_in(&password, window, on_enter),
            cx.subscribe_in(&token, window, on_enter),
        ];
        if let Some(argo) = ArgoCd::try_global(cx) {
            subscriptions.push(cx.observe(&argo, |this, _, cx| {
                if this.install.is_none() {
                    this.pick_default(cx);
                }
                cx.notify();
            }));
        }
        let mut this = Self {
            cluster,
            install: None,
            method: Method::Password,
            username,
            password,
            token,
            error: None,
            busy: false,
            sso_url: None,
            focus: cx.focus_handle(),
            _task: None,
            _sso_urls: None,
            _subscriptions: subscriptions,
        };
        this.pick_default(cx);
        this
    }

    /// The confirmed install, else the first one found.
    fn pick_default(&mut self, cx: &App) {
        let Some(argo) = ArgoCd::try_global(cx) else {
            return;
        };
        let argo = argo.read(cx);
        let trusted = settings::trusted(&self.cluster, cx);
        let installs = argo.installs(&self.cluster);
        self.install = trusted
            .and_then(|t| {
                installs
                    .iter()
                    .find(|i| i.namespace == t.namespace)
                    .cloned()
            })
            .or_else(|| installs.iter().find(|i| i.server.is_some()).cloned())
            .or_else(|| installs.first().cloned());
        if let Some(install) = &self.install
            && self.method == Method::Password
        {
            if install.sso.configured() {
                self.method = Method::Sso;
            } else if !install.admin_enabled {
                self.method = Method::Token;
            }
        }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(install) = self.install.clone() else {
            self.error = Some("No Argo CD install found on this cluster.".into());
            cx.notify();
            return;
        };
        let credentials = match self.method {
            Method::Password => {
                let username = self.username.read(cx).value().trim().to_string();
                let password = self.password.read(cx).value().to_string();
                if username.is_empty() || password.is_empty() {
                    self.error = Some("Enter a username and a password.".into());
                    cx.notify();
                    return;
                }
                Credentials::Password {
                    username,
                    password: SecretString::from(password),
                }
            }
            Method::Token => {
                let token = self.token.read(cx).value().trim().to_string();
                if token.is_empty() {
                    self.error = Some("Paste a token.".into());
                    cx.notify();
                    return;
                }
                Credentials::Token(SecretString::from(token))
            }
            Method::Sso => {
                let (urls, mut received) = futures::channel::mpsc::unbounded::<String>();
                self.sso_url = None;
                self._sso_urls = Some(cx.spawn(async move |this, cx| {
                    while let Some(url) = futures::StreamExt::next(&mut received).await {
                        this.update(cx, |this, cx| {
                            this.sso_url = Some(url);
                            cx.notify();
                        })
                        .ok();
                    }
                }));
                Credentials::Sso(Some(urls))
            }
        };
        let Some(argo) = ArgoCd::try_global(cx) else {
            return;
        };
        self.busy = true;
        self.error = None;
        let cluster = self.cluster.clone();
        let task = argo.update(cx, |argo, cx| {
            argo.sign_in(&cluster, install, credentials, cx)
        });
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(_) => {
                        // Clear the secret inputs before the view goes.
                        this.password
                            .update(cx, |i, cx| i.set_value("", window, cx));
                        this.token.update(cx, |i, cx| i.set_value("", window, cx));
                        window.close_dialog(cx);
                    }
                    Err(err) => this.error = Some(err),
                }
                this.sso_url = None;
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }
}

impl SignInDialog {
    fn sso_body(&self, colors: &Colors) -> AnyElement {
        let sso = self
            .install
            .as_ref()
            .map(|i| i.sso.clone())
            .unwrap_or_default();
        let provider = sso
            .oidc_issuer
            .clone()
            .or_else(|| sso.dex.then(|| "Argo CD's Dex".to_string()));
        let intro = match &provider {
            Some(provider) => format!(
                "Opens {provider} in your browser, like `argocd login --sso`. After you sign in there, the browser comes back to {}.",
                crate::sso::REDIRECT_URI
            ),
            None => "This Argo CD has no SSO configured in argocd-cm (dex.config or oidc.config). Sign in with a username and password or a token.".into(),
        };
        let mut body = v_flex()
            .gap(u(8.0))
            .text_size(u(12.0))
            .child(div().text_color(colors.text_muted).child(intro));
        if provider.is_some() && !sso.from_browser() {
            body = body.child(
                IssueCard::new("No public client for SSO")
                    .tone(Tone::Warning)
                    .text(format!(
                        "Argo CD's oidc.config has no `cliClientID`, so the provider will probably only accept argocd-server (it has the client secret). Like `argocd login --sso`, Kubyl needs a public client: add one in {} with the redirect URI {}, and set it as `cliClientID` in argocd-cm. Until then, use the Token tab.",
                        provider.clone().unwrap_or_default(),
                        crate::sso::REDIRECT_URI
                    )),
            );
        }
        if self.busy {
            body = body.child(
                h_flex()
                    .gap(u(8.0))
                    .child(Icon::new(IconName::Globe).size(13.0).color(colors.accent))
                    .child(div().flex_1().min_w_0().child(
                        "Finish signing in in your browser. You can close this dialog: the sign-in completes in the background.",
                    ))
                    .when_some(self.sso_url.clone(), |this, url| {
                        this.child(
                            div()
                                .id("sso-open-again")
                                .cursor_pointer()
                                .text_color(colors.accent)
                                .hover(|s| s.underline())
                                .on_click(move |_, _, _| {
                                    open::that_detached(&url).ok();
                                })
                                .child("Open the page again"),
                        )
                    }),
            );
        }
        body.into_any_element()
    }
}

impl Focusable for SignInDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for SignInDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let argo = ArgoCd::try_global(cx);
        let detecting = argo.as_ref().is_some_and(|a| {
            matches!(
                a.read(cx).detection(&self.cluster),
                state::Detection::Running
            )
        });
        let installs = argo
            .as_ref()
            .map(|a| a.read(cx).installs(&self.cluster))
            .unwrap_or_default();
        let problem = argo
            .as_ref()
            .and_then(|a| a.read(cx).trust_problem(&self.cluster, cx));
        let name = ConnectionManager::try_global(cx)
            .map(|m| m.read(cx).display_name(&self.cluster))
            .unwrap_or_default();
        let transport = match settings::get(cx).api_transport {
            settings::ApiTransport::Auto => {
                "the API server's service proxy (a temporary port-forward if that fails)"
            }
            settings::ApiTransport::Proxy => "the API server's service proxy",
            settings::ApiTransport::Forward => "a temporary port-forward",
        };
        let mut body = v_flex().p(u(16.0)).gap(u(14.0));
        match &self.install {
            None if detecting => body = body.child(div().text_color(colors.text_dim).child("Looking for Argo CD…")),
            None => {
                body = body.child(div().text_color(colors.red).child(
                    "No Argo CD install found. Kubyl looks for the argocd-cm ConfigMap and the argocd-server Service (you need to be allowed to read them).",
                ))
            }
            Some(install) => {
                let server = install.server.clone();
                let service = server
                    .as_ref()
                    .map(|s| {
                        let port = if install.insecure { s.http_port } else { s.https_port.or(s.http_port) };
                        format!("{}{}", s.name, port.map(|p| format!(":{p}")).unwrap_or_default())
                    })
                    .unwrap_or_else(|| "not found".into());
                let facts = KvList::new()
                    .label_width(78.0)
                    .row("Cluster", kv_text("cluster", name.clone()))
                    .row("Namespace", kv_mono("namespace", install.namespace.clone()))
                    .row("Service", kv_mono("service", service))
                    .row("Through", kv_text("through", transport))
                    .row_opt(
                        "Argo CD URL",
                        install.url.as_ref().map(|url| {
                            let used = if install.sso.dex { "SSO signs in there" } else { "not used" };
                            kv_mono("url", format!("{url} ({used})"))
                        }),
                    )
                    .row_opt(
                        "Version",
                        install.version.clone().map(|version| kv_mono("version", version)),
                    );
                body = body.child(facts);
                if installs.len() > 1 {
                    let weak = cx.entity().downgrade();
                    let choices: Vec<Install> = installs.iter().cloned().collect();
                    body = body.child(
                        kubyl_ui::dropdown_button(
                            "sign-in-install",
                            format!("{} installs found · choose another", installs.len()),
                            None,
                            &colors,
                        )
                        .dropdown_menu(move |menu, _, _| {
                                let mut menu = menu;
                                for install in &choices {
                                    let weak = weak.clone();
                                    let pick = install.clone();
                                    menu = menu.item(PopupMenuItem::new(install.label()).on_click(move |_, _, cx| {
                                        let pick = pick.clone();
                                        weak.update(cx, |this, cx| {
                                            this.install = Some(pick);
                                            cx.notify();
                                        })
                                        .ok();
                                    }));
                                }
                                menu
                            }),
                    );
                }
                if let Some(problem) = &problem {
                    body = body.child(
                        IssueCard::new("Check this Argo CD")
                            .tone(Tone::Warning)
                            .text(problem.clone()),
                    );
                }

            }
        }
        let method_tab =
            |id: &'static str, method: Method, label: &'static str, cx: &mut Context<Self>| {
                UnderlineTab::new(id, label)
                    .selected(self.method == method)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.method = method;
                        let focus = match method {
                            Method::Password => this.password.read(cx).focus_handle(cx),
                            Method::Token => this.token.read(cx).focus_handle(cx),
                            Method::Sso => this.focus.clone(),
                        };
                        focus.focus(window, cx);
                        cx.notify();
                    }))
            };
        body = body
            .child(
                underline_tabs(&colors)
                    .px_0()
                    .child(method_tab("sign-in-sso", Method::Sso, "SSO", cx))
                    .child(method_tab("sign-in-password", Method::Password, "Username & password", cx))
                    .child(method_tab("sign-in-token", Method::Token, "Token", cx)),
            )
            .child(match self.method {
                Method::Password => v_flex()
                    .gap(u(10.0))
                    .child(field("Username", &self.username, false, &colors))
                    .child(field("Password", &self.password, true, &colors))
                    .into_any_element(),
                Method::Token => field("API token", &self.token, true, &colors).into_any_element(),
                Method::Sso => self.sso_body(&colors),
            })
            .child(
                h_flex()
                    .items_start()
                    .gap(u(8.0))
                    .text_size(u(11.5))
                    .text_color(colors.text_dim)
                    .child(Icon::new(IconName::Lock).size(12.0))
                    .child(div().flex_1().min_w_0().child(format!(
                        "Signing in confirms this install: Kubyl remembers it for {name} and asks again if its Service is replaced. The token goes to the {store}{}; your Kubernetes credentials are never sent to Argo CD.",
                        if self.method == Method::Password {
                            ", with the username and password to sign in again when the session expires (deleted once Argo CD rejects them)"
                        } else {
                            ""
                        },
                        store = kubyl_kube::auth::store::store_name()
                    ))),
            )
            .children(error_line(&self.error, &colors));
        let submit = Button::new("sign-in-submit")
            .primary()
            .icon(IconName::Key)
            .label(match (self.busy, self.method) {
                (true, Method::Sso) => "Waiting for the browser…",
                (true, _) => "Signing in…",
                (false, Method::Sso) => "Sign in with SSO",
                (false, _) => "Sign in",
            })
            .disabled(self.busy || self.install.as_ref().is_none_or(|i| i.server.is_none()))
            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)));
        v_flex()
            .key_context("ArgoSignIn")
            .track_focus(&self.focus)
            .text_color(colors.text)
            .text_size(u(13.0))
            .child(header(
                IconName::Key,
                "Sign in to Argo CD (API mode)",
                None,
                &colors,
            ))
            .child(body)
            .child(footer(
                None,
                vec![
                    Button::new("argo-dialog-cancel")
                        .ghost()
                        .label("Cancel")
                        .on_click(|_, window, cx| window.close_dialog(cx))
                        .into_any_element(),
                    submit.into_any_element(),
                ],
                &colors,
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_needs_the_typed_name() {
        assert!(confirmation_ok(false, "", "guestbook"));
        assert!(!confirmation_ok(true, "", "guestbook"));
        assert!(!confirmation_ok(true, "guest", "guestbook"));
        assert!(confirmation_ok(true, "  guestbook ", "guestbook"));
    }
}
