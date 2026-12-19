//! The `"routeflow"` section of settings.json. It never holds certificates or traffic numbers.

use kubyl_settings_core::SettingsSection;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Route flow settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct RouteflowSettings {
    /// Show the Route flow row under every cluster.
    pub sidebar: bool,
    /// Certificates with fewer days left are flagged.
    pub cert_warn_days: u32,
    /// Read traffic numbers from the controller's metrics in Prometheus (when there are any).
    pub stats: StatsMode,
    /// The window the traffic numbers are averaged over.
    pub stats_window: StatsWindow,
    /// Paths kept per route in the top-paths table; the rest is shown as "other".
    pub max_paths: usize,
    /// Show the Pods of a group expanded.
    pub show_pods: bool,
}

impl Default for RouteflowSettings {
    fn default() -> Self {
        Self {
            sidebar: true,
            cert_warn_days: 14,
            stats: StatsMode::Auto,
            stats_window: StatsWindow::FiveMinutes,
            max_paths: 50,
            show_pods: false,
        }
    }
}

impl SettingsSection for RouteflowSettings {
    const KEY: Option<&'static str> = Some("routeflow");
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StatsMode {
    #[default]
    Auto,
    Off,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum StatsWindow {
    #[default]
    #[serde(rename = "5m")]
    FiveMinutes,
    #[serde(rename = "1h")]
    OneHour,
    #[serde(rename = "24h")]
    OneDay,
}

impl StatsWindow {
    pub const ALL: [StatsWindow; 3] = [
        StatsWindow::FiveMinutes,
        StatsWindow::OneHour,
        StatsWindow::OneDay,
    ];

    /// The PromQL range: `5m`, `1h`, `24h`.
    pub fn range(self) -> &'static str {
        match self {
            StatsWindow::FiveMinutes => "5m",
            StatsWindow::OneHour => "1h",
            StatsWindow::OneDay => "24h",
        }
    }
}
