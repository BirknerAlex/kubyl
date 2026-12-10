//! The cluster overview and events stream without the UI: the "Needs attention" list, event
//! rows and the settings section.
//!
//! `kubyl_overview` re-exports these modules and adds the overview, the events feed, view and
//! panel.

pub mod attention;
pub mod events;
pub mod settings;
