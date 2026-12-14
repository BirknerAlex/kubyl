use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::color::Rgb;

/// The active Omarchy theme's `colors.toml`: `mode` plus named colors (`accent`, `background`,
/// `foreground`, `selection`, `red`…).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OmarchyPalette {
    /// `mode = "light"`. Anything else (including a missing key) is dark.
    pub light: bool,
    pub colors: HashMap<String, Rgb>,
    /// A quoted value had no closing quote: the file was cut off mid-write.
    pub truncated: bool,
}

impl OmarchyPalette {
    pub fn get(&self, key: &str) -> Option<Rgb> {
        self.colors.get(key).copied()
    }

    /// Everything the mapping needs is there: the base colors every theme defines, and the file
    /// isn't cut off mid-line.
    pub fn is_usable(&self) -> bool {
        !self.truncated
            && ["background", "foreground", "accent"]
                .iter()
                .all(|key| self.colors.contains_key(*key))
    }
}

/// Omarchy's theme file, `$XDG_STATE_HOME/omarchy/current/theme/colors.toml`.
pub fn colors_path() -> Option<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| dirs::home_dir().map(|home| home.join(".local/state")))?;
    Some(state.join("omarchy/current/theme/colors.toml"))
}

/// Whether this machine runs Omarchy (its theme file exists). Always false off Linux.
pub fn is_omarchy() -> bool {
    cfg!(target_os = "linux") && colors_path().is_some_and(|path| path.is_file())
}

/// Reads and parses `path`. `None` when it can't be read or lacks the base colors, e.g. while
/// Omarchy is still writing it.
pub fn load(path: &Path) -> Option<OmarchyPalette> {
    let text = std::fs::read_to_string(path).ok()?;
    Some(parse_palette(&text)).filter(OmarchyPalette::is_usable)
}

/// Parses the flat `key = "#rrggbb"` lines of a theme file. Values may be quoted with `"` or
/// `'`, bare, or followed by a `#` comment; other lines (tables, other types) are ignored. A
/// quote that never closes marks the palette [`truncated`](OmarchyPalette::truncated).
pub fn parse_palette(text: &str) -> OmarchyPalette {
    let mut palette = OmarchyPalette::default();
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let value = value.trim();
        let value = match value.chars().next() {
            Some(quote @ ('"' | '\'')) => match value[1..].split_once(quote) {
                Some((inside, _)) => inside,
                None => {
                    palette.truncated = true;
                    continue;
                }
            },
            // Bare values end at whitespace; a `#` comment follows after it.
            _ => value.split_whitespace().next().unwrap_or_default(),
        };
        if key == "mode" {
            palette.light = value.eq_ignore_ascii_case("light");
        } else if let Some(color) = Rgb::from_hex(value) {
            palette.colors.insert(key.to_string(), color);
        }
    }
    palette
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quoted_bare_and_commented_values() {
        let palette = parse_palette(
            "mode = \"light\"\n\
             accent = \"#7aa2f7\"\n\
             background = '#1a1b26'\n\
             foreground = #a9b1d6\n\
             red = \"#f7768e\" # comment\n\
             green = #9ece6a # bare, then a comment\n\
             # commented = \"#000000\"\n\
             [table]\n\
             broken = \"#12\"\n\
             name = \"not a color\"\n",
        );
        assert!(palette.light);
        assert_eq!(palette.get("accent").unwrap().to_hex(), "#7aa2f7");
        assert_eq!(palette.get("background").unwrap().to_hex(), "#1a1b26");
        assert_eq!(palette.get("foreground").unwrap().to_hex(), "#a9b1d6");
        assert_eq!(palette.get("red").unwrap().to_hex(), "#f7768e");
        assert_eq!(palette.get("green").unwrap().to_hex(), "#9ece6a");
        assert_eq!(palette.get("broken"), None);
        assert_eq!(palette.get("name"), None);
        assert_eq!(palette.get("commented"), None);
        assert_eq!(palette.colors.len(), 5);
    }

    #[test]
    fn an_unterminated_quote_is_a_cut_off_file() {
        let cut =
            parse_palette("background = \"#1a1b26\"\nforeground = \"#a9b1d6\"\naccent = \"#ff0000");
        assert!(cut.truncated && !cut.is_usable());
        let whole = parse_palette(
            "background = \"#1a1b26\"\nforeground = \"#a9b1d6\"\naccent = \"#ff0000\"\nred = #f7768e",
        );
        assert!(!whole.truncated && whole.is_usable());
    }

    #[test]
    fn mode_defaults_to_dark() {
        assert!(!parse_palette("accent = \"#ffffff\"").light);
        assert!(!parse_palette("mode = \"dark\"").light);
        assert!(parse_palette("mode = 'LIGHT'").light);
    }

    #[test]
    fn load_needs_the_base_colors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("colors.toml");
        assert!(load(&path).is_none());
        std::fs::write(&path, "accent = \"#ffffff\"\n").unwrap();
        assert!(load(&path).is_none(), "half-written file");
        std::fs::write(
            &path,
            "accent = \"#fff000\"\nbackground = \"#000000\"\nforeground = \"#ffffff\"\n",
        )
        .unwrap();
        assert!(load(&path).unwrap().is_usable());
    }
}
