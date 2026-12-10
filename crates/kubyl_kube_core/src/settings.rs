//! The `"kubernetes"` section of settings.json: kubeconfig sources and per-context overrides.
//!
//! Overrides live here and never in the kubeconfig files.

use std::collections::BTreeMap;

use kubyl_settings_core::SettingsSection;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Kubeconfig sources and per-context settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct KubeSettings {
    /// Load `~/.kube/config`.
    pub load_default_kubeconfig: bool,
    /// Load every file listed in `$KUBECONFIG`.
    pub load_kubeconfig_env: bool,
    /// Extra kubeconfig files or folders (every file in a folder is loaded). `~` is expanded.
    /// Only the kubeconfig editor writes them, after the user turns on editing for a file.
    pub kubeconfigs: Vec<String>,
    /// Per-context overrides, keyed by the cluster id (`<context>@<kubeconfig path>`, or a
    /// group's `group:<cluster>,<user>@<kubeconfig path>/`). A group also reads its members'.
    pub contexts: BTreeMap<String, ContextSettings>,
    /// Seconds between health pings of connected clusters.
    pub health_check_interval: u64,
    /// Show contexts of one kubeconfig file that differ only in their namespace (`oc project`)
    /// as one cluster.
    pub group_contexts: bool,
    /// Groups shown as separate contexts anyway (group ids, "Show Contexts Separately").
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub separate_groups: Vec<String>,
}

impl Default for KubeSettings {
    fn default() -> Self {
        Self {
            load_default_kubeconfig: true,
            load_kubeconfig_env: true,
            kubeconfigs: Vec::new(),
            contexts: BTreeMap::new(),
            health_check_interval: 30,
            group_contexts: true,
            separate_groups: Vec::new(),
        }
    }
}

impl SettingsSection for KubeSettings {
    const KEY: Option<&'static str> = Some("kubernetes");
}

impl KubeSettings {
    pub fn context(&self, id: &str) -> ContextSettings {
        self.contexts.get(id).cloned().unwrap_or_default()
    }

    /// The settings of an entry stored under `keys` (the entry's id first, then its members'):
    /// production and read-only if any sets them, hidden only if the entry or every member is,
    /// color, display name and default namespace from the first that sets them, the union of
    /// the namespaces.
    pub fn merged(&self, keys: &[&str]) -> ContextSettings {
        let found: Vec<&ContextSettings> =
            keys.iter().filter_map(|k| self.contexts.get(*k)).collect();
        let mut merged = ContextSettings {
            display_name: found.iter().find_map(|s| s.display_name.clone()),
            color: found.iter().find_map(|s| s.color),
            default_namespace: found.iter().find_map(|s| s.default_namespace.clone()),
            production: found.iter().any(|s| s.production),
            read_only: found.iter().any(|s| s.read_only),
            hidden: false,
            namespaces: Vec::new(),
        };
        let own = keys.first().and_then(|k| self.contexts.get(*k));
        let members = &keys[keys.len().min(1)..];
        merged.hidden = own.is_some_and(|s| s.hidden)
            || (!members.is_empty()
                && members
                    .iter()
                    .all(|k| self.contexts.get(*k).is_some_and(|s| s.hidden)));
        for settings in found {
            for ns in &settings.namespaces {
                if !merged.namespaces.contains(ns) {
                    merged.namespaces.push(ns.clone());
                }
            }
        }
        merged
    }
}

/// Settings for one context. Every field is optional; defaults come from the kubeconfig.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ContextSettings {
    /// Name shown instead of the context name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Color tag of the cluster root, favorites and title bar icon.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<ColorTag>,
    /// Namespace selected when switching to this cluster (overrides the kubeconfig namespace).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_namespace: Option<String>,
    /// Red PROD badge and typed confirmation for destructive actions.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub production: bool,
    /// Blocks mutating requests from this app.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
    /// Hides the context from the sidebar and the cluster switcher.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub hidden: bool,
    /// Namespaces to offer when listing namespaces is forbidden.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub namespaces: Vec<String>,
}

/// A cluster color tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ColorTag {
    Red,
    Orange,
    Yellow,
    Green,
    Cyan,
    Blue,
    Purple,
    Gray,
}

impl ColorTag {
    pub const ALL: [ColorTag; 8] = [
        ColorTag::Red,
        ColorTag::Orange,
        ColorTag::Yellow,
        ColorTag::Green,
        ColorTag::Cyan,
        ColorTag::Blue,
        ColorTag::Purple,
        ColorTag::Gray,
    ];

    /// A stable default for contexts without a tag, so a cluster keeps its color across runs.
    /// Production clusters default to red.
    pub fn default_for(id: &str, production: bool) -> Self {
        if production {
            return ColorTag::Red;
        }
        DEFAULT_PALETTE[default_slot(id)]
    }

    /// The default for `id` among `others` (every other context without a color of its own):
    /// contexts sorted by id take their hashed color in turn, moving on to the next free one
    /// when an earlier context has it, so a few clusters never share a color. Adding a context
    /// can only move later ones that collided.
    pub fn default_among<'a>(
        id: &str,
        production: bool,
        others: impl IntoIterator<Item = &'a str>,
    ) -> Self {
        if production {
            return ColorTag::Red;
        }
        let mut ids: Vec<&str> = others.into_iter().filter(|o| *o != id).collect();
        ids.push(id);
        ids.sort_unstable();
        ids.dedup();
        let mut used = [false; DEFAULT_PALETTE.len()];
        for other in ids {
            let mut slot = default_slot(other);
            if used.iter().all(|u| *u) {
                used = [false; DEFAULT_PALETTE.len()];
            }
            while used[slot] {
                slot = (slot + 1) % DEFAULT_PALETTE.len();
            }
            if other == id {
                return DEFAULT_PALETTE[slot];
            }
            used[slot] = true;
        }
        DEFAULT_PALETTE[default_slot(id)]
    }
}

const DEFAULT_PALETTE: [ColorTag; 5] = [
    ColorTag::Blue,
    ColorTag::Green,
    ColorTag::Cyan,
    ColorTag::Purple,
    ColorTag::Orange,
];

/// The hashed palette slot of `id`. FNV-1a: stable across Rust versions, unlike `DefaultHasher`.
fn default_slot(id: &str) -> usize {
    let hash = id.bytes().fold(0xcbf29ce484222325u64, |h, b| {
        (h ^ b as u64).wrapping_mul(0x100000001b3)
    });
    (hash % DEFAULT_PALETTE.len() as u64) as usize
}

/// The color tag of a context: its own, or a stable default.
pub fn context_color_tag(id: &str, settings: &ContextSettings) -> ColorTag {
    settings
        .color
        .unwrap_or_else(|| ColorTag::default_for(id, settings.production))
}

/// Expands a leading `~` to the home directory.
pub fn expand_home(path: &str) -> std::path::PathBuf {
    if let Some(rest) = path.strip_prefix("~")
        && (rest.is_empty() || rest.starts_with('/') || rest.starts_with('\\'))
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest.trim_start_matches(['/', '\\']));
    }
    std::path::PathBuf::from(path)
}

/// Shortens a path under the home directory to `~/…` for display.
pub fn display_path(path: &std::path::Path) -> String {
    if let Some(home) = dirs::home_dir()
        && let Ok(rest) = path.strip_prefix(&home)
    {
        let sep = std::path::MAIN_SEPARATOR;
        return format!("~{sep}{}", rest.display());
    }
    path.display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_load_default_and_env_kubeconfigs() {
        let settings: KubeSettings = serde_json::from_str("{}").unwrap();
        assert!(settings.load_default_kubeconfig);
        assert!(settings.load_kubeconfig_env);
        assert_eq!(settings.health_check_interval, 30);
    }

    #[test]
    fn context_settings_skip_defaults_when_serialized() {
        let settings = ContextSettings {
            production: true,
            ..Default::default()
        };
        assert_eq!(
            serde_json::to_value(&settings).unwrap(),
            serde_json::json!({ "production": true })
        );
    }

    #[test]
    fn groups_merge_their_members_settings() {
        let mut settings = KubeSettings::default();
        let set = |s: &mut KubeSettings, key: &str, f: &dyn Fn(&mut ContextSettings)| {
            f(s.contexts.entry(key.into()).or_default());
        };
        set(&mut settings, "a", &|s| {
            s.production = true;
            s.namespaces = vec!["x".into()];
        });
        set(&mut settings, "b", &|s| {
            s.color = Some(ColorTag::Green);
            s.hidden = true;
            s.namespaces = vec!["y".into(), "x".into()];
        });
        set(&mut settings, "group", &|s| {
            s.display_name = Some("Shop".into())
        });
        let merged = settings.merged(&["group", "a", "b"]);
        assert!(merged.production, "one member's PROD marks the group");
        assert!(!merged.hidden, "hidden only when every member is");
        assert_eq!(merged.color, Some(ColorTag::Green));
        assert_eq!(merged.display_name.as_deref(), Some("Shop"));
        assert_eq!(merged.namespaces, ["x", "y"]);
        set(&mut settings, "a", &|s| s.hidden = true);
        assert!(settings.merged(&["group", "a", "b"]).hidden);
        // A context without siblings reads only its own entry.
        assert!(!settings.merged(&["b"]).production);
        assert!(settings.merged(&["b"]).hidden);
    }

    #[test]
    fn default_color_is_stable_and_red_for_production() {
        assert_eq!(ColorTag::default_for("a", true), ColorTag::Red);
        // Five contexts get five colors, whatever their hashes.
        let ids = ["kind-a", "kind-b", "kind-c", "kind-d", "kind-e"];
        let mut tags: Vec<ColorTag> = ids
            .iter()
            .map(|id| ColorTag::default_among(id, false, ids))
            .collect();
        tags.sort_by_key(|t| *t as u8);
        tags.dedup();
        assert_eq!(tags.len(), 5);
        // The first context (by id) keeps its hashed color.
        assert_eq!(
            ColorTag::default_among("kind-a", false, ids),
            ColorTag::default_for("kind-a", false)
        );
        assert_eq!(
            ColorTag::default_for("kind-dev@/x", false),
            ColorTag::default_for("kind-dev@/x", false)
        );
    }

    #[test]
    fn expands_home() {
        let home = dirs::home_dir().unwrap();
        assert_eq!(expand_home("~/x/y"), home.join("x/y"));
        assert_eq!(expand_home("/abs"), std::path::PathBuf::from("/abs"));
        assert_eq!(
            display_path(&home.join("a")),
            format!("~{}a", std::path::MAIN_SEPARATOR)
        );
    }
}
