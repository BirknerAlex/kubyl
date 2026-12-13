//! The resource explorer without the UI.
//!
//! - [`favorites`]: pinned namespaces and views, as stored under `favorites` in state.json.
//! - [`namespaces`]: pod counts per namespace and the order of the namespace picker.
//! - [`rbac`]: the access checks behind actions.
//! - [`settings`]: the `"explorer"` settings.json section.
//!
//! `kubyl_explorer` re-exports these modules and adds the sidebar, lists, details and dialogs.

pub mod favorites;
pub mod namespaces;
pub mod rbac;
pub mod settings;
