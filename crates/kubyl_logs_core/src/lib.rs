//! Log streams without the UI.
//!
//! - [`stream`]: multi-pod log streaming with reconnects at `sinceTime` and selector sources.
//! - [`ring`], [`line`]: the bounded line buffer and its lines.
//! - [`level`], [`json`]: level detection and JSON log parsing.
//! - [`ansi`]: terminal colors in log lines.
//! - [`search`]: find in the buffer.
//! - [`histogram`]: lines per time bucket for the volume histogram.
//! - [`settings`]: the `"logs"` settings.json section.
//! - [`waiting`]: why a pod's containers have no logs yet (unscheduled, waiting).
//!
//! `kubyl_logs` re-exports these modules and adds the log view, the dock and the active
//! sessions registry.

pub mod ansi;
pub mod histogram;
pub mod json;
pub mod level;
pub mod line;
pub mod ring;
pub mod search;
pub mod settings;
pub mod stream;
pub mod waiting;
