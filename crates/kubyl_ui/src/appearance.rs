use std::sync::atomic::{AtomicBool, Ordering};

use futures::StreamExt as _;
use gpui::{App, AsyncApp, Global, Window, WindowAppearance, px};
use kubyl_settings::{Settings, SettingsSection};
use kubyl_ui_core::{OmarchyPalette, OmarchyWatcher};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::theme::{Theme, sizes};

/// Whether the app may follow the Omarchy theme by default; see [`enable_omarchy_default`].
static OMARCHY_DEFAULT: AtomicBool = AtomicBool::new(false);

/// Makes `omarchy` the default theme on machines that run Omarchy (Linux with its theme file).
/// Call before [`init`], from the app's `main` only: tests and other hosts keep `dark`, so a
/// developer's desktop theme never changes what they assert.
pub fn enable_omarchy_default() {
    // The one filesystem probe, here at startup before any window exists; `ThemeChoice::default`
    // runs whenever settings are read and only looks at this.
    ON_OMARCHY.store(kubyl_ui_core::is_omarchy(), Ordering::Relaxed);
    OMARCHY_DEFAULT.store(true, Ordering::Relaxed);
}

/// Whether the machine runs Omarchy, probed once by [`enable_omarchy_default`].
static ON_OMARCHY: AtomicBool = AtomicBool::new(false);

/// Which theme to use.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ThemeChoice {
    Dark,
    Light,
    /// Follow the operating system.
    System,
    /// Follow the Omarchy desktop theme live (Linux). Falls back to `dark` without Omarchy.
    /// This is the default on Omarchy.
    Omarchy,
}

impl Default for ThemeChoice {
    fn default() -> Self {
        if OMARCHY_DEFAULT.load(Ordering::Relaxed) && ON_OMARCHY.load(Ordering::Relaxed) {
            Self::Omarchy
        } else {
            Self::Dark
        }
    }
}

/// Appearance settings (top level of settings.json).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct AppearanceSettings {
    /// `dark`, `light`, `system` or `omarchy`. Omarchy is the default on Omarchy, else `dark`.
    pub theme: ThemeChoice,
    /// UI font size in pixels. Zooming (⌘+ / ⌘-) changes it. Default 13.
    pub ui_font_size: f32,
}

impl Default for AppearanceSettings {
    fn default() -> Self {
        Self {
            theme: ThemeChoice::default(),
            ui_font_size: sizes::UI_FONT,
        }
    }
}

impl SettingsSection for AppearanceSettings {
    const KEY: Option<&'static str> = None;
}

const MIN_FONT: f32 = 9.0;
const MAX_FONT: f32 = 24.0;

pub(crate) fn init(cx: &mut App) {
    Settings::register::<AppearanceSettings>(cx);
    cx.set_global(OmarchyTheme::default());
    sync_omarchy(cx);
    apply_theme(cx);
    Settings::observe::<AppearanceSettings>(cx, |_, cx| {
        sync_omarchy(cx);
        apply_theme(cx);
        cx.refresh_windows();
    })
    .detach();
}

/// The Omarchy palette in use and the watcher that keeps it current. The watcher only runs
/// while the `omarchy` theme is selected, and only in the app (see [`enable_omarchy_default`]).
#[derive(Default)]
struct OmarchyTheme {
    palette: Option<OmarchyPalette>,
    watcher: Option<OmarchyWatcher>,
    /// Counts the times following started or stopped: a read that began in an earlier session
    /// must not replace what a later one loaded.
    session: u64,
}

impl Global for OmarchyTheme {}

/// Starts or stops following the Omarchy theme file to match the `theme` setting.
fn sync_omarchy(cx: &mut App) {
    let wanted = Settings::get::<AppearanceSettings>(cx).theme == ThemeChoice::Omarchy
        && cfg!(target_os = "linux");
    let running = cx.global::<OmarchyTheme>().watcher.is_some();
    if !wanted {
        let state = cx.global_mut::<OmarchyTheme>();
        state.watcher = None;
        state.palette = None;
        state.session += 1;
        return;
    }
    if running {
        return;
    }
    let Some(path) = kubyl_ui_core::colors_path() else {
        return;
    };
    // Tests and other hosts that never opted in read the file once and don't watch it: a watcher
    // thread would break GPUI's deterministic test scheduler.
    if !OMARCHY_DEFAULT.load(Ordering::Relaxed) {
        cx.global_mut::<OmarchyTheme>().palette = kubyl_ui_core::load(&path);
        return;
    }
    let (tx, mut rx) = futures::channel::mpsc::unbounded();
    let notify = tx.clone();
    // Watch first, then ask for the first read: a change between the two can't be missed, and a
    // file that appears while setting up is picked up. Reads happen off the UI thread.
    let watcher = kubyl_ui_core::watch(&path, move || {
        notify.unbounded_send(()).ok();
    });
    let state = cx.global_mut::<OmarchyTheme>();
    state.watcher = watcher;
    state.session += 1;
    let session = state.session;
    tx.unbounded_send(()).ok();
    cx.spawn(async move |cx: &mut AsyncApp| {
        // Ends when the watcher is dropped and its sender with it.
        drop(tx);
        while rx.next().await.is_some() {
            let path = path.clone();
            let palette = cx
                .background_executor()
                .spawn(async move { kubyl_ui_core::load(&path) })
                .await;
            // A half-written file reads as `None`: keep the last good palette.
            let Some(palette) = palette else { continue };
            cx.update(|cx| {
                if cx
                    .try_global::<OmarchyTheme>()
                    .is_none_or(|s| s.session != session)
                {
                    return;
                }
                cx.global_mut::<OmarchyTheme>().palette = Some(palette);
                apply_theme(cx);
            });
        }
    })
    .detach();
}

/// Applies the configured theme. Call again when the OS appearance changes.
pub fn apply_theme(cx: &mut App) {
    let theme = match Settings::get::<AppearanceSettings>(cx).theme {
        ThemeChoice::Dark => Theme::dark(),
        ThemeChoice::Light => Theme::light(),
        ThemeChoice::System => {
            if matches!(
                cx.window_appearance(),
                WindowAppearance::Dark | WindowAppearance::VibrantDark
            ) {
                Theme::dark()
            } else {
                Theme::light()
            }
        }
        ThemeChoice::Omarchy => cx
            .try_global::<OmarchyTheme>()
            .and_then(|state| state.palette.as_ref())
            .map_or_else(Theme::dark, Theme::omarchy),
    };
    if cx.try_global::<Theme>() != Some(&theme) {
        theme.apply(cx);
    }
}

/// Sets the window's rem size from the UI font size. Call at the start of the root view's render.
pub fn apply_zoom(window: &mut Window, cx: &App) {
    let font = Settings::get::<AppearanceSettings>(cx).ui_font_size;
    window.set_rem_size(px(16.0 * font / sizes::UI_FONT));
}

/// Changes the UI font size by `delta` pixels, or resets it with `None`. Persisted in settings.json.
pub fn zoom(cx: &mut App, delta: Option<f32>) {
    Settings::update::<AppearanceSettings>(cx, |settings| {
        settings.ui_font_size = match delta {
            Some(delta) => (settings.ui_font_size + delta).clamp(MIN_FONT, MAX_FONT),
            None => sizes::UI_FONT,
        };
    });
    cx.refresh_windows();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::ActiveColors as _;

    fn init_with(cx: &mut gpui::TestAppContext, settings: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("settings.json"), settings).unwrap();
        cx.update(|cx| {
            kubyl_core::init(cx);
            kubyl_settings::init_with_dir(cx, dir.path());
            gpui_component::init(cx);
            init(cx);
        });
        dir
    }

    fn palette(light: bool) -> OmarchyPalette {
        kubyl_ui_core::parse_palette(&format!(
            "mode = \"{}\"\naccent = \"#7aa2f7\"\nbackground = \"#1a1b26\"\nforeground = \"#a9b1d6\"\n",
            if light { "light" } else { "dark" }
        ))
    }

    #[test]
    fn omarchy_is_a_theme_choice() {
        let choice: ThemeChoice = serde_json::from_str("\"omarchy\"").unwrap();
        assert_eq!(choice, ThemeChoice::Omarchy);
        assert_eq!(serde_json::to_string(&choice).unwrap(), "\"omarchy\"");
    }

    #[gpui::test]
    fn omarchy_uses_the_palette_and_follows_updates(cx: &mut gpui::TestAppContext) {
        let _dir = init_with(cx, r#"{ "theme": "omarchy" }"#);
        cx.update(|cx| {
            cx.global_mut::<OmarchyTheme>().palette = Some(palette(false));
            apply_theme(cx);
            assert!(cx.global::<Theme>().dark);
            assert_eq!(crate::theme::to_hex(cx.colors().background), "#1a1b26");

            // A theme switch swaps the palette and lands on the next apply.
            cx.global_mut::<OmarchyTheme>().palette = Some(palette(true));
            apply_theme(cx);
            assert!(!cx.global::<Theme>().dark);
        });
    }

    #[gpui::test]
    fn omarchy_without_a_palette_falls_back_to_graphite(cx: &mut gpui::TestAppContext) {
        let _dir = init_with(cx, r#"{ "theme": "omarchy" }"#);
        cx.update(|cx| {
            cx.global_mut::<OmarchyTheme>().palette = None;
            apply_theme(cx);
            assert_eq!(*cx.global::<Theme>(), Theme::dark());
        });
    }

    #[gpui::test]
    fn leaving_omarchy_drops_the_palette(cx: &mut gpui::TestAppContext) {
        let _dir = init_with(cx, r#"{ "theme": "omarchy" }"#);
        cx.update(|cx| {
            cx.global_mut::<OmarchyTheme>().palette = Some(palette(false));
            Settings::reload_from_str(cx, r#"{ "theme": "light" }"#);
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(cx.global::<OmarchyTheme>().palette.is_none());
            assert_eq!(*cx.global::<Theme>(), Theme::light());
        });
    }

    #[gpui::test]
    fn dark_stays_the_default_without_opting_in(cx: &mut gpui::TestAppContext) {
        let _dir = init_with(cx, "{}");
        cx.update(|cx| {
            assert_eq!(
                Settings::get::<AppearanceSettings>(cx).theme,
                ThemeChoice::Dark
            );
            assert_eq!(*cx.global::<Theme>(), Theme::dark());
        });
    }
}
