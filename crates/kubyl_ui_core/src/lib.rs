//! The Omarchy desktop theme without the UI.
//!
//! Omarchy (an Arch Linux desktop) writes the active theme's palette to
//! `~/.local/state/omarchy/current/theme/colors.toml` and swaps that file (or the symlinks above
//! it) on every theme change. Apps follow the theme by reading it and watching for changes.
//! `kubyl_ui` maps the [`OmarchyPalette`] onto its color tokens.

mod color;
mod palette;
mod watch;

pub use color::Rgb;
pub use palette::{OmarchyPalette, colors_path, is_omarchy, load, parse_palette};
pub use watch::{OmarchyWatcher, watch};
