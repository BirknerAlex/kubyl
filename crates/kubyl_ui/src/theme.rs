use gpui::{App, Global, Hsla, Rgba, px, rgb, rgba};
use kubyl_ui_core::{OmarchyPalette, Rgb};

/// Font families. IBM Plex is bundled (see `assets/fonts`); macOS uses its system UI font.
pub mod fonts {
    /// The UI font: SF Pro on macOS, IBM Plex Sans elsewhere.
    #[cfg(target_os = "macos")]
    pub const UI: &str = ".SystemUIFont";
    #[cfg(not(target_os = "macos"))]
    pub const UI: &str = "IBM Plex Sans";
    /// Names, values and code.
    pub const MONO: &str = "IBM Plex Mono";
}

/// Fixed chrome sizes from the mockups, in unscaled pixels (wrap with [`crate::u`]).
pub mod sizes {
    pub const TITLE_BAR: f32 = 38.0;
    /// A view's toolbar: title, subtitle, view switchers, the ⌘K field.
    pub const VIEW_TOOLBAR: f32 = 52.0;
    pub const TAB_BAR: f32 = 32.0;
    pub const STATUS_BAR: f32 = 26.0;
    pub const KEY_HINTS: f32 = 28.0;
    pub const PANEL_HEADER: f32 = 34.0;
    pub const SECTION_HEADER: f32 = 24.0;
    pub const TREE_ROW: f32 = 28.0;
    pub const TABLE_HEADER: f32 = 30.0;
    pub const TABLE_ROW: f32 = 32.0;
    pub const TOOLBAR: f32 = 40.0;
    /// A view's filter row under the toolbar: chips │ filter │ live.
    pub const VIEW_BAR: f32 = 42.0;
    pub const CONTROL: f32 = 28.0;
    pub const SIDEBAR_WIDTH: f32 = 236.0;
    pub const RIGHT_DOCK_WIDTH: f32 = 340.0;
    pub const BOTTOM_DOCK_HEIGHT: f32 = 260.0;
    /// Gap between the window edge and the floating sidebar.
    pub const SIDEBAR_INSET: f32 = 8.0;
    /// Corner radii: controls, cards and panels, the window and the palette.
    pub const RADIUS: f32 = 7.0;
    pub const RADIUS_CARD: f32 = 10.0;
    pub const RADIUS_PANEL: f32 = 12.0;
    pub const RADIUS_WINDOW: f32 = 14.0;
    /// Default UI font size; zoom is relative to it.
    pub const UI_FONT: f32 = 13.0;
    pub const SMALL_FONT: f32 = 12.0;
    pub const LABEL_FONT: f32 = 11.0;
}

/// Color tokens. Names follow the mockup CSS variables (`design/mockups/01-pods.html`).
#[derive(Clone, Debug, PartialEq)]
pub struct Colors {
    /// Window and content background (`--win`).
    pub background: Hsla,
    /// Docks, the inspector, popovers (`--surface`).
    pub panel: Hsla,
    /// Group rows, inputs, cards inside panels (`--surface-2`).
    pub surface: Hsla,
    /// Floating things: palette, menus, graph nodes (`--raised`).
    pub elevated: Hsla,
    /// The floating sidebar (`--side`).
    pub sidebar: Hsla,
    pub sidebar_border: Hsla,
    /// Strong lines: control borders, splitters (`--line-strong`).
    pub border: Hsla,
    /// Subtle separators inside panels (`--line`).
    pub border_variant: Hsla,
    pub text: Hsla,
    pub text_muted: Hsla,
    pub text_dim: Hsla,
    pub text_faint: Hsla,
    /// Indigo: selection, focus, links. Never a status color.
    pub accent: Hsla,
    /// Fills behind white text (primary buttons, the selected palette row).
    pub accent_strong: Hsla,
    /// Selected rows, active chips, tokens.
    pub accent_soft: Hsla,
    pub green: Hsla,
    pub green_soft: Hsla,
    pub red: Hsla,
    pub red_soft: Hsla,
    pub yellow: Hsla,
    pub yellow_soft: Hsla,
    /// Completed, idle, unknown.
    pub grey: Hsla,
    pub grey_soft: Hsla,
    pub purple: Hsla,
    pub cyan: Hsla,
    pub orange: Hsla,
    /// Production clusters.
    pub prod: Hsla,
    /// Selected row background (`--accent-soft`).
    pub selection: Hsla,
    /// Hovered row/button background (`--hover`).
    pub hover: Hsla,
    pub title_bar_hover: Hsla,
    pub input_background: Hsla,
    pub button_background: Hsla,
    pub kbd_background: Hsla,
    pub chip_background: Hsla,
    pub chip_selected_background: Hsla,
    pub chip_selected_text: Hsla,
    pub chip_selected_border: Hsla,
    /// Key-hint bar and table header background.
    pub subheader_background: Hsla,
    pub row_border: Hsla,
    pub bar_track: Hsla,
    pub error_row_background: Hsla,
    pub avatar_background: Hsla,
    pub avatar_text: Hsla,
    /// Text on accent/red fills (primary buttons, PROD badge).
    pub on_accent: Hsla,
    pub window_border: Hsla,
    pub modal_backdrop: Hsla,
    /// YAML/JSON syntax: keys, strings, numbers.
    pub syntax_key: Hsla,
    pub syntax_string: Hsla,
    pub syntax_number: Hsla,
}

fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

fn ca(hex_with_alpha: u32) -> Hsla {
    rgba(hex_with_alpha).into()
}

impl Colors {
    /// Graphite, the dark theme.
    pub fn graphite() -> Self {
        Self {
            background: c(0x17181c),
            panel: c(0x1c1d22),
            surface: c(0x222329),
            elevated: c(0x26272e),
            sidebar: c(0x202127),
            sidebar_border: ca(0xffffff12),
            border: ca(0xffffff1c),
            border_variant: ca(0xffffff11),
            text: c(0xececf1),
            text_muted: c(0xa4a6b3),
            text_dim: c(0x8f91a0),
            text_faint: c(0x6e7080),
            accent: c(0x8b8cff),
            accent_strong: c(0x6062e6),
            accent_soft: ca(0x8b8cff24),
            green: c(0x4fcf8d),
            green_soft: ca(0x4fcf8d1f),
            red: c(0xff6b6b),
            red_soft: ca(0xff6b6b1f),
            yellow: c(0xf2b84b),
            yellow_soft: ca(0xf2b84b21),
            grey: c(0x8a8d9b),
            grey_soft: ca(0x8a8d9b21),
            purple: c(0xd38bf0),
            cyan: c(0x5cc8d6),
            orange: c(0xff8a4c),
            prod: c(0xff8a4c),
            selection: ca(0x8b8cff24),
            hover: ca(0xffffff0b),
            title_bar_hover: ca(0xffffff14),
            input_background: c(0x222329),
            button_background: c(0x222329),
            kbd_background: ca(0xffffff0b),
            chip_background: ca(0xffffff0b),
            chip_selected_background: ca(0x8b8cff24),
            chip_selected_text: c(0xb4b6ff),
            chip_selected_border: ca(0x8b8cff61),
            subheader_background: c(0x17181c),
            row_border: ca(0xffffff11),
            bar_track: ca(0xffffff1c),
            error_row_background: ca(0xff6b6b1a),
            avatar_background: c(0x6062e6),
            avatar_text: c(0xffffff),
            on_accent: c(0xffffff),
            window_border: ca(0xffffff14),
            modal_backdrop: ca(0x08080c73),
            syntax_key: c(0xb4b6ff),
            syntax_string: c(0x7dd3a8),
            syntax_number: c(0xf2b84b),
        }
    }

    /// Paper, the light theme.
    pub fn paper() -> Self {
        Self {
            background: c(0xffffff),
            panel: c(0xffffff),
            surface: c(0xf6f6f9),
            elevated: c(0xffffff),
            sidebar: c(0xf4f4f8),
            sidebar_border: ca(0x0000000f),
            border: ca(0x0000001c),
            border_variant: ca(0x00000011),
            text: c(0x1b1c21),
            text_muted: c(0x5d606e),
            text_dim: c(0x686b79),
            text_faint: c(0x7d808c),
            accent: c(0x5b5df0),
            accent_strong: c(0x4d4fe3),
            accent_soft: ca(0x5b5df01a),
            green: c(0x16834a),
            green_soft: ca(0x16834a1a),
            red: c(0xcf2f35),
            red_soft: ca(0xcf2f3517),
            yellow: c(0x9a6200),
            yellow_soft: ca(0x9a62001a),
            grey: c(0x717482),
            grey_soft: ca(0x7174821f),
            purple: c(0xa347c9),
            cyan: c(0x1b8a9a),
            orange: c(0xc4501b),
            prod: c(0xc4501b),
            selection: ca(0x5b5df01a),
            hover: ca(0x00000009),
            title_bar_hover: ca(0x00000012),
            input_background: c(0xffffff),
            button_background: c(0xf6f6f9),
            kbd_background: ca(0x00000009),
            chip_background: ca(0x00000009),
            chip_selected_background: ca(0x5b5df01a),
            chip_selected_text: c(0x4d4fe3),
            chip_selected_border: ca(0x5b5df059),
            subheader_background: c(0xffffff),
            row_border: ca(0x00000011),
            bar_track: ca(0x0000001c),
            error_row_background: ca(0xcf2f3512),
            avatar_background: c(0x5b5df0),
            avatar_text: c(0xffffff),
            on_accent: c(0xffffff),
            window_border: ca(0x0000001f),
            modal_backdrop: ca(0xf0f0f88c),
            syntax_key: c(0x4d4fe3),
            syntax_string: c(0x1f8a52),
            syntax_number: c(0xb86e00),
        }
    }
}

fn hsla(color: Rgb) -> Hsla {
    Rgba {
        r: color.r,
        g: color.g,
        b: color.b,
        a: 1.0,
    }
    .into()
}

impl Colors {
    /// The tokens for an Omarchy theme: Graphite or Paper (by the theme's `mode`) with the
    /// palette's background, foreground, accent and status colors in place of ours. Surfaces and
    /// text steps are mixes of background and foreground, and every text and status color is
    /// lifted until it reads against the background (4.5:1 text, 3:1 status and accent).
    pub fn omarchy(palette: &OmarchyPalette) -> Self {
        let base = if palette.light {
            Self::paper()
        } else {
            Self::graphite()
        };
        let (Some(bg), Some(fg), Some(accent)) = (
            palette.get("background"),
            palette.get("foreground"),
            palette.get("accent"),
        ) else {
            return base;
        };
        let light = palette.light;
        // The surfaces run from the background (mix 0) to `elevated` (mix 0.095, dark) or to
        // `surface` (0.05, light), so a color must read on both ends, not on one reference.
        let surfaces = [bg, bg.mix(fg, 0.095)];

        let surface_step = |amount: f32| hsla(bg.mix(fg, amount));
        // Translucent foreground for lines and hovers, like the base themes' black/white alphas.
        let veil = |alpha: f32| hsla(fg).opacity(alpha);
        let text_step =
            |amount: f32, ratio: f32| hsla(fg.mix(bg, amount).ensure_contrast_on(&surfaces, ratio));
        // The palette's color, or our theme's when it has none: both are lifted to read on this
        // theme's surfaces (a stock red may not on a mid-gray background).
        let tint = |key: &str, ratio: f32, fallback: Hsla| {
            let rgba: Rgba = fallback.into();
            let color = palette.get(key).unwrap_or(Rgb::new(rgba.r, rgba.g, rgba.b));
            hsla(color.ensure_contrast_on(&surfaces, ratio))
        };
        let status = |key: &str, fallback: Hsla| tint(key, 3.0, fallback);
        let soft = if light { 0.10 } else { 0.14 };

        let accent = accent.ensure_contrast_on(&surfaces, 3.0);
        // Selected chips and syntax keys: the accent text sits on the accent's own translucent
        // fill over each surface, which is what it must read against.
        let chip_fills = surfaces.map(|surface| surface.mix(accent, soft + 0.04));
        let accent_text = accent.ensure_contrast_on(
            &[surfaces[0], surfaces[1], chip_fills[0], chip_fills[1]],
            4.5,
        );
        let green = status("green", base.green);
        let red = status("red", base.red);
        let yellow = status("yellow", base.yellow);
        let orange = status("orange", base.orange);
        let grey = text_step(0.45, 3.0);
        let panel = surface_step(if light { 0.025 } else { 0.035 });
        let surface = surface_step(if light { 0.05 } else { 0.07 });

        Self {
            background: hsla(bg),
            panel,
            surface,
            elevated: surface_step(if light { 0.0 } else { 0.095 }),
            sidebar: surface_step(if light { 0.035 } else { 0.055 }),
            sidebar_border: veil(0.07),
            border: veil(0.12),
            border_variant: veil(0.07),
            text: hsla(fg.ensure_contrast_on(&surfaces, 7.0)),
            text_muted: text_step(0.25, 4.5),
            text_dim: text_step(0.4, 4.5),
            text_faint: text_step(0.55, 3.0),
            accent: hsla(accent),
            accent_strong: hsla(accent),
            accent_soft: hsla(accent).opacity(soft),
            green,
            green_soft: green.opacity(soft),
            red,
            red_soft: red.opacity(soft),
            yellow,
            yellow_soft: yellow.opacity(soft),
            grey,
            grey_soft: grey.opacity(soft),
            purple: status("magenta", base.purple),
            cyan: status("cyan", base.cyan),
            orange,
            prod: orange,
            selection: hsla(accent).opacity(soft + 0.04),
            hover: veil(0.05),
            title_bar_hover: veil(0.08),
            input_background: if light { hsla(bg) } else { surface_step(0.05) },
            button_background: surface,
            kbd_background: veil(0.06),
            chip_background: veil(0.06),
            chip_selected_background: hsla(accent).opacity(soft + 0.04),
            chip_selected_text: hsla(accent_text),
            chip_selected_border: hsla(accent).opacity(0.35),
            subheader_background: panel,
            row_border: veil(0.07),
            bar_track: veil(0.12),
            error_row_background: red.opacity(soft - 0.05),
            avatar_background: hsla(accent),
            avatar_text: hsla(accent.on_color()),
            on_accent: hsla(accent.on_color()),
            window_border: veil(0.12),
            modal_backdrop: hsla(bg).opacity(0.6),
            syntax_key: hsla(accent_text),
            syntax_string: tint("green", 4.5, base.syntax_string),
            syntax_number: tint("orange", 4.5, base.syntax_number),
        }
    }
}

/// The active Kubyl theme.
#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    pub dark: bool,
    pub colors: Colors,
}

impl Global for Theme {}

impl Theme {
    pub fn dark() -> Self {
        Self {
            dark: true,
            colors: Colors::graphite(),
        }
    }

    pub fn light() -> Self {
        Self {
            dark: false,
            colors: Colors::paper(),
        }
    }

    /// The Omarchy desktop theme. Light or dark follows the theme's `mode`.
    pub fn omarchy(palette: &OmarchyPalette) -> Self {
        Self {
            dark: !palette.light,
            colors: Colors::omarchy(palette),
        }
    }

    /// Makes this the active theme and restyles gpui-component to match.
    pub fn apply(self, cx: &mut App) {
        let mode = if self.dark {
            gpui_component::ThemeMode::Dark
        } else {
            gpui_component::ThemeMode::Light
        };
        gpui_component::Theme::change(mode, None, cx);
        style_components(&self.colors, cx);
        cx.set_global(self);
        cx.refresh_windows();
    }
}

/// `cx.colors()` for any context that derefs to [`App`].
pub trait ActiveColors {
    fn colors(&self) -> &Colors;
}

impl ActiveColors for App {
    fn colors(&self) -> &Colors {
        &self.global::<Theme>().colors
    }
}

/// Maps our tokens onto gpui-component's theme so its inputs, menus, dialogs and toasts match.
fn style_components(colors: &Colors, cx: &mut App) {
    let theme = gpui_component::Theme::global_mut(cx);
    theme.font_family = fonts::UI.into();
    theme.mono_font_family = fonts::MONO.into();
    theme.font_size = px(sizes::UI_FONT);
    theme.mono_font_size = px(sizes::SMALL_FONT);
    theme.radius = px(sizes::RADIUS);
    theme.radius_lg = px(sizes::RADIUS_CARD);
    theme.shadow = true;
    theme.focus_ring = false;

    if let Some(editor) = editor_theme(colors, theme.mode.is_dark()) {
        theme.highlight_theme = std::sync::Arc::new(editor);
    }

    let t = &mut theme.colors;
    let transparent = Hsla::transparent_black();
    t.background = colors.background;
    t.foreground = colors.text;
    t.border = colors.border;
    t.input = colors.border;
    t.ring = colors.accent;
    t.caret = colors.accent;
    t.selection = colors.accent.opacity(0.3);
    t.muted = colors.surface;
    t.muted_foreground = colors.text_dim;
    t.accent = colors.hover;
    t.accent_foreground = colors.text;
    t.primary = colors.accent_strong;
    t.primary_hover = colors.accent_strong.opacity(0.9);
    t.primary_active = colors.accent_strong.opacity(0.8);
    t.primary_foreground = colors.on_accent;
    t.secondary = colors.button_background;
    t.secondary_hover = colors.hover;
    t.secondary_active = colors.selection;
    t.secondary_foreground = colors.text;
    t.danger = colors.red;
    t.danger_foreground = colors.on_accent;
    t.success = colors.green;
    t.warning = colors.yellow;
    t.info = colors.accent;
    t.link = colors.accent;
    t.link_hover = colors.accent.opacity(0.85);
    t.popover = colors.elevated;
    t.popover_foreground = colors.text;
    t.list = colors.panel;
    t.list_hover = colors.hover;
    t.list_active = colors.selection;
    t.list_active_border = colors.accent;
    t.table = colors.background;
    t.table_head = colors.subheader_background;
    t.table_head_foreground = colors.text_faint;
    t.table_hover = colors.hover;
    t.table_active = colors.selection;
    t.table_active_border = colors.accent;
    t.table_row_border = colors.row_border;
    t.tab_bar = colors.background;
    t.tab = transparent;
    t.tab_active = colors.elevated;
    t.tab_foreground = colors.text_dim;
    t.tab_active_foreground = colors.text;
    t.title_bar = colors.background;
    t.title_bar_border = colors.border_variant;
    t.status_bar = colors.background;
    t.status_bar_border = colors.border_variant;
    t.sidebar = colors.sidebar;
    t.sidebar_border = colors.sidebar_border;
    t.sidebar_foreground = colors.text_muted;
    t.sidebar_accent = colors.accent_soft;
    t.sidebar_accent_foreground = colors.text;
    t.scrollbar = transparent;
    t.scrollbar_thumb = colors.border;
    t.scrollbar_thumb_hover = colors.text_faint;
    t.overlay = colors.modal_backdrop;
    t.window_border = colors.window_border;
    t.progress_bar = colors.accent;
    t.drag_border = colors.accent;
    t.drop_target = colors.accent.opacity(0.15);
    t.red = colors.red;
    t.green = colors.green;
    t.blue = colors.accent;
    t.yellow = colors.yellow;
    t.magenta = colors.purple;
    t.cyan = colors.cyan;
    gpui_component::Theme::sync_base(cx);
}

/// Converts an `Hsla` to a CSS-style `#rrggbb` string.
#[cfg(test)]
pub fn to_hex(color: Hsla) -> String {
    let gpui::Rgba { r, g, b, .. } = color.to_rgb();
    format!(
        "#{:02x}{:02x}{:02x}",
        (r * 255.0).round() as u8,
        (g * 255.0).round() as u8,
        (b * 255.0).round() as u8
    )
}

/// Code editor colors (YAML editor, mockup 04): syntax, gutter and active line on our tokens. Built through serde because gpui-component only exposes the Zed theme format.
fn editor_theme(
    colors: &Colors,
    dark: bool,
) -> Option<gpui_component::highlighter::HighlightTheme> {
    let c = |color: Hsla| serde_json::to_value(color).ok();
    let style = |color: Hsla| serde_json::json!({ "color": c(color) });
    let comment = serde_json::json!({ "color": c(colors.text_dim), "font_style": "italic" });
    let value = serde_json::json!({
        "name": "Kubyl",
        "appearance": if dark { "dark" } else { "light" },
        "style": {
            "editor.background": c(colors.panel),
            "editor.foreground": c(colors.text),
            "editor.gutter.background": c(colors.panel),
            "editor.active_line.background": c(colors.hover),
            "editor.line_number": c(colors.text_faint),
            "editor.active_line_number": c(colors.text),
            "editor.invisible": c(colors.text_faint),
            "syntax": {
                "property": style(colors.syntax_key),
                "attribute": style(colors.syntax_key),
                "string": style(colors.syntax_string),
                "string.special": style(colors.syntax_string),
                "number": style(colors.syntax_number),
                "boolean": style(colors.syntax_number),
                "constant": style(colors.syntax_number),
                "constant.builtin": style(colors.syntax_number),
                "comment": comment,
                "punctuation": style(colors.text_muted),
                "punctuation.delimiter": style(colors.text_muted),
                "punctuation.special": style(colors.text_dim),
                "punctuation.bracket": style(colors.text_muted),
                "type": style(colors.cyan),
                "label": style(colors.purple),
                "keyword": style(colors.purple),
            }
        }
    });
    serde_json::from_value(value)
        .inspect_err(|err| tracing::warn!("editor theme: {err}"))
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_match_the_mockup() {
        let dark = Colors::graphite();
        assert_eq!(to_hex(dark.background), "#17181c");
        assert_eq!(to_hex(dark.panel), "#1c1d22");
        assert_eq!(to_hex(dark.surface), "#222329");
        assert_eq!(to_hex(dark.elevated), "#26272e");
        assert_eq!(to_hex(dark.text), "#ececf1");
        assert_eq!(to_hex(dark.text_muted), "#a4a6b3");
        assert_eq!(to_hex(dark.text_faint), "#6e7080");
        assert_eq!(to_hex(dark.accent), "#8b8cff");
        assert_eq!(to_hex(dark.green), "#4fcf8d");
        assert_eq!(to_hex(dark.red), "#ff6b6b");
        assert_eq!(to_hex(dark.yellow), "#f2b84b");
        let light = Colors::paper();
        assert_eq!(to_hex(light.background), "#ffffff");
        assert_eq!(to_hex(light.text), "#1b1c21");
        assert_eq!(to_hex(light.accent), "#5b5df0");
    }

    fn opaque_contrast(a: Hsla, b: Hsla) -> f32 {
        let (a, b): (Rgba, Rgba) = (a.into(), b.into());
        Rgb::new(a.r, a.g, a.b).contrast(Rgb::new(b.r, b.g, b.b))
    }

    /// Colors the palette doesn't define fall back to ours, lifted to read on its surfaces.
    #[test]
    fn omarchy_fallback_colors_are_lifted() {
        let palette = kubyl_ui_core::parse_palette(
            "background = \"#555555\"\nforeground = \"#ffffff\"\naccent = \"#8b8cff\"\n",
        );
        let colors = Colors::omarchy(&palette);
        for status in [colors.red, colors.green, colors.yellow, colors.orange] {
            assert!(opaque_contrast(status, colors.background) >= 3.0);
            assert!(opaque_contrast(status, colors.elevated) >= 3.0);
        }
    }

    /// The accent is never a status color.
    #[test]
    fn accent_differs_from_status_colors() {
        for colors in [Colors::graphite(), Colors::paper()] {
            for status in [
                colors.green,
                colors.red,
                colors.yellow,
                colors.grey,
                colors.prod,
            ] {
                assert_ne!(to_hex(colors.accent), to_hex(status));
            }
        }
    }
    /// WCAG contrast of `fg` drawn over `bg` (which sits on `base`).
    fn contrast(fg: Hsla, bg: Hsla, base: Hsla) -> f32 {
        fn blend(top: Hsla, under: [f32; 3]) -> [f32; 3] {
            let c = top.to_rgb();
            [
                c.r * c.a + under[0] * (1.0 - c.a),
                c.g * c.a + under[1] * (1.0 - c.a),
                c.b * c.a + under[2] * (1.0 - c.a),
            ]
        }
        fn lum(c: [f32; 3]) -> f32 {
            let f = |v: f32| {
                if v <= 0.039_28 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * f(c[0]) + 0.7152 * f(c[1]) + 0.0722 * f(c[2])
        }
        let b = base.to_rgb();
        let back = blend(bg, [b.r, b.g, b.b]);
        let (a, b) = (lum(blend(fg, back)), lum(back));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// Body text keeps 4.5:1 and secondary text, status colors and tinted badges 3:1 on every
    /// surface; white text keeps 4.5:1 on the primary button.
    #[test]
    fn tokens_meet_contrast() {
        for colors in [Colors::graphite(), Colors::paper()] {
            let base = colors.panel;
            for surface in [
                colors.background,
                colors.panel,
                colors.surface,
                colors.sidebar,
            ] {
                for (fg, min) in [
                    (colors.text, 4.5),
                    (colors.text_muted, 4.5),
                    (colors.text_dim, 3.5),
                    (colors.text_faint, 3.0),
                    (colors.green, 3.0),
                    (colors.red, 3.0),
                    (colors.yellow, 3.0),
                    (colors.accent, 3.0),
                ] {
                    let ratio = contrast(fg, surface, base);
                    assert!(
                        ratio >= min,
                        "{} on {}: {ratio:.2}",
                        to_hex(fg),
                        to_hex(surface)
                    );
                }
            }
            for (fg, soft) in [
                (colors.green, colors.green_soft),
                (colors.red, colors.red_soft),
                (colors.yellow, colors.yellow_soft),
                (colors.accent, colors.accent_soft),
            ] {
                let ratio = contrast(fg, soft, base);
                assert!(ratio >= 3.0, "{} on its tint: {ratio:.2}", to_hex(fg));
            }
            let ratio = contrast(colors.on_accent, colors.accent_strong, base);
            assert!(ratio >= 4.5, "white on accent_strong: {ratio:.2}");
        }
    }

    fn palette(text: &str) -> OmarchyPalette {
        kubyl_ui_core::parse_palette(text)
    }

    const TOKYO_NIGHT: &str = "accent = \"#7aa2f7\"\nbackground = \"#1a1b26\"\nforeground = \"#a9b1d6\"\n\
        red = \"#f7768e\"\nyellow = \"#e0af68\"\norange = \"#eb927b\"\ngreen = \"#9ece6a\"\n\
        cyan = \"#449dab\"\nmagenta = \"#ad8ee6\"\nmuted = \"#414868\"\n";
    const LATTE: &str = "mode = \"light\"\naccent = \"#1e66f5\"\nbackground = \"#eff1f5\"\n\
        foreground = \"#4c4f69\"\nred = \"#d20f39\"\nyellow = \"#df8e1d\"\norange = \"#fe640b\"\n\
        green = \"#40a02b\"\ncyan = \"#179299\"\nmagenta = \"#8839ef\"\n";
    /// Pale text on a pale background, yellow accent: everything has to be pulled apart.
    const LOW_CONTRAST: &str = "accent = \"#ffd60a\"\nbackground = \"#202020\"\nforeground = \"#303030\"\n\
        red = \"#202020\"\ngreen = \"#222222\"\nyellow = \"#232323\"\n";

    #[test]
    fn omarchy_takes_the_palette_and_mode() {
        let dark = Theme::omarchy(&palette(TOKYO_NIGHT));
        assert!(dark.dark);
        assert_eq!(to_hex(dark.colors.background), "#1a1b26");
        assert_eq!(to_hex(dark.colors.accent), "#7aa2f7");
        assert_eq!(to_hex(dark.colors.green), "#9ece6a");
        let light = Theme::omarchy(&palette(LATTE));
        assert!(!light.dark);
        assert_eq!(to_hex(light.colors.background), "#eff1f5");
        assert_eq!(to_hex(light.colors.on_accent), "#ffffff");
    }

    #[test]
    fn omarchy_without_the_base_colors_keeps_graphite_or_paper() {
        assert_eq!(Colors::omarchy(&palette("")), Colors::graphite());
        assert_eq!(
            Colors::omarchy(&palette("mode = \"light\"")),
            Colors::paper()
        );
    }

    #[test]
    fn omarchy_fills_missing_colors_from_the_base_theme() {
        let colors = Colors::omarchy(&palette(
            "accent = \"#7aa2f7\"\nbackground = \"#1a1b26\"\nforeground = \"#a9b1d6\"\n",
        ));
        assert_eq!(colors.red, Colors::graphite().red);
    }

    #[test]
    fn omarchy_tokens_meet_contrast() {
        for text in [TOKYO_NIGHT, LATTE, LOW_CONTRAST] {
            let colors = Colors::omarchy(&palette(text));
            let base = colors.panel;
            for surface in [
                colors.background,
                colors.panel,
                colors.surface,
                colors.sidebar,
                colors.elevated,
            ] {
                for (fg, min) in [
                    (colors.text, 4.5),
                    (colors.text_muted, 4.5),
                    (colors.text_dim, 4.5),
                    (colors.text_faint, 3.0),
                    (colors.green, 3.0),
                    (colors.red, 3.0),
                    (colors.yellow, 3.0),
                    (colors.accent, 3.0),
                    (colors.chip_selected_text, 4.5),
                ] {
                    let ratio = contrast(fg, surface, base);
                    assert!(
                        ratio >= min,
                        "{} on {}: {ratio:.2} (< {min}) in\n{text}",
                        to_hex(fg),
                        to_hex(surface)
                    );
                }
            }
            let ratio = contrast(colors.on_accent, colors.accent_strong, base);
            assert!(ratio >= 4.5, "text on the accent: {ratio:.2}");
        }
    }
}
