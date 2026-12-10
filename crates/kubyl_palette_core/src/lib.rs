//! The command palette without the UI.
//!
//! - [`command`]: prefixed commands (`:deploy -A`, `@context`, `#namespace`, `>action`…).
//! - [`facts`]: the status a loaded object shows in the preview (`2/3 ready`, `Running`).
//! - [`matcher`]: fuzzy matching and scoring.
//! - [`references`]: references to other objects found in a resource (Secrets, ConfigMaps…).
//!
//! `kubyl_palette` re-exports these modules and adds the palette, its items and recent entries.

pub mod command;
pub mod facts;
pub mod matcher;
pub mod references;
