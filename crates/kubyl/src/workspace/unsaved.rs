//! Asks before unsaved edits are thrown away: closing a tab or a window, and quitting.

use std::rc::{Rc, Weak};

use gpui::{App, Global, SharedString, Window};
use gpui_component::Root;
use kubyl_explorer::dialogs::{self, ConfirmSpec};

use super::Workspace;

/// Alive while the question is on screen, so a second ⌘W or ⌘Q doesn't stack another one.
#[derive(Default)]
struct Asking(Weak<()>);

impl Global for Asking {}

/// Asks whether to throw away the edits of the tabs called `titles`; `discard` runs on yes.
pub(super) fn ask(
    titles: Vec<SharedString>,
    confirm_label: &'static str,
    discard: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    if cx.default_global::<Asking>().0.strong_count() > 0 {
        return;
    }
    let asking = Rc::new(());
    cx.set_global(Asking(Rc::downgrade(&asking)));
    let mut spec = ConfirmSpec::new("Discard unsaved changes?", confirm_label);
    spec.note = Some(
        match titles.len() {
            1 => "The edits in this tab haven't been applied or saved.",
            _ => "The edits in these tabs haven't been applied or saved.",
        }
        .into(),
    );
    spec.lines = titles;
    spec.danger = true;
    dialogs::confirm(
        spec,
        move |_, window, cx| {
            // Dropped with the dialog.
            let _asking = &asking;
            discard(window, cx);
        },
        window,
        cx,
    );
}

/// Runs `then` (quit, restart), asking first when a tab of any window has unsaved edits. Call
/// it deferred from an action: the dispatching window can't be read while it is updating.
pub fn before_quitting(confirm_label: &'static str, then: fn(&mut App), cx: &mut App) {
    let mut titles = Vec::new();
    let mut first = None;
    for window in cx.windows() {
        let Some(root) = window.downcast::<Root>() else {
            continue;
        };
        let unsaved = root
            .read(cx)
            .ok()
            .and_then(|root| root.view().clone().downcast::<Workspace>().ok())
            .map(|workspace| workspace.read(cx).unsaved_tabs(cx))
            .unwrap_or_default();
        if !unsaved.is_empty() {
            first.get_or_insert(window);
            titles.extend(unsaved);
        }
    }
    let Some(window) = first else {
        then(cx);
        return;
    };
    window
        .update(cx, |_, window, cx| {
            window.activate_window();
            ask(titles, confirm_label, move |_, cx| then(cx), window, cx);
        })
        .ok();
}
