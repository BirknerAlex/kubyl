//! Key bindings and keystrokes written with `secondary-`, which GPUI resolves per host OS
//! (`cmd` on macOS, `ctrl` elsewhere). GPUI's `KeyBinding::new` and `Keystroke::parse` don't
//! know the OS and reject `secondary-`; these resolve it through the app.

use std::rc::Rc;

use gpui::{Action, App, InvalidKeystrokeError, KeyBinding, KeyBindingContextPredicate, Keystroke};

/// [`KeyBinding::new`] for keys that may use `secondary-`. Panics on invalid keys or context,
/// like `KeyBinding::new`.
pub fn binding<A: Action>(keys: &str, action: A, context: Option<&str>, cx: &App) -> KeyBinding {
    let predicate = context.map(|context| {
        Rc::new(
            KeyBindingContextPredicate::parse(context)
                .unwrap_or_else(|err| panic!("invalid key context {context:?}: {err}")),
        )
    });
    KeyBinding::load(keys, Box::new(action), predicate, false, None, cx)
        .unwrap_or_else(|err| panic!("invalid key binding {keys:?}: {err}"))
}

/// [`Keystroke::parse`] for keys that may use `secondary-`.
pub fn keystroke(keys: &str, cx: &App) -> Result<Keystroke, InvalidKeystrokeError> {
    Keystroke::parse_with_os(keys, cx.platform_info().os)
}

#[cfg(test)]
mod tests {
    use gpui::{TestAppContext, actions};

    use super::*;

    actions!(test_keys, [Save]);

    #[gpui::test]
    fn secondary_follows_the_host(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let mac = cx.platform_info().is_mac();
            let stroke = keystroke("secondary-s", cx).unwrap();
            assert_eq!(stroke.modifiers.platform, mac);
            assert_eq!(stroke.modifiers.control, !mac);
            let binding = binding("secondary-s", Save, Some("Workspace"), cx);
            assert_eq!(binding.keystrokes()[0].inner(), &stroke);
        });
    }
}
