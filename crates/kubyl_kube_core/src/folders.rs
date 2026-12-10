//! User-made cluster folders ("Prod", "Staging") that group contexts across kubeconfigs in the
//! cluster picker. Stored in state.json under `explorer_groups`, the key the sidebar's cluster
//! list used, so folders made there carry over.

use std::collections::BTreeSet;

use kubyl_settings_core::StateSection;
use serde::{Deserialize, Serialize};

/// One folder.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClusterFolder {
    /// Stable id, unrelated to the name so a rename keeps the members.
    pub id: String,
    pub name: String,
    /// Member cluster ids, in display order. A member whose context is gone (a removed
    /// kubeconfig) is kept, in case it comes back.
    pub members: Vec<String>,
}

/// The folders, in display order.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClusterFolders {
    #[serde(rename = "groups")]
    pub folders: Vec<ClusterFolder>,
    /// Written by the former sidebar list (manual order of unfiled clusters); kept unread so
    /// state.json round-trips.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub order: Vec<String>,
    /// As `order`: collapsed folder ids of the former sidebar list.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub collapsed: BTreeSet<String>,
}

impl StateSection for ClusterFolders {
    const KEY: &'static str = "explorer_groups";
}

impl ClusterFolders {
    /// The folder `cluster` is filed in.
    pub fn folder_of(&self, cluster: &str) -> Option<&ClusterFolder> {
        self.folders
            .iter()
            .find(|f| f.members.iter().any(|m| m == cluster))
    }

    /// Files `cluster` in folder `id` (out of any other). Unknown ids change nothing.
    pub fn move_to(&mut self, cluster: &str, id: &str) {
        if !self.folders.iter().any(|f| f.id == id) {
            return;
        }
        self.unfile(cluster);
        if let Some(folder) = self.folders.iter_mut().find(|f| f.id == id) {
            folder.members.push(cluster.to_string());
        }
    }

    /// Takes `cluster` out of its folder.
    pub fn unfile(&mut self, cluster: &str) {
        for folder in &mut self.folders {
            folder.members.retain(|m| m != cluster);
        }
    }

    /// Adds a folder named `name` (trimmed; empty names are refused) and returns its id.
    pub fn create(&mut self, name: &str) -> Option<String> {
        let name = name.trim();
        if name.is_empty() {
            return None;
        }
        let id = (1..)
            .map(|n| format!("folder-{n}"))
            .find(|id| !self.folders.iter().any(|f| &f.id == id))?;
        self.folders.push(ClusterFolder {
            id: id.clone(),
            name: name.to_string(),
            members: Vec::new(),
        });
        Some(id)
    }

    /// Renames folder `id`; empty names are refused.
    pub fn rename(&mut self, id: &str, name: &str) {
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        if let Some(folder) = self.folders.iter_mut().find(|f| f.id == id) {
            folder.name = name.to_string();
        }
    }

    /// Deletes folder `id`; its clusters become unfiled.
    pub fn delete(&mut self, id: &str) {
        self.folders.retain(|f| f.id != id);
        self.collapsed.remove(id);
    }

    /// Moves memberships from `from` to `to` (a context's id changed).
    pub fn rekey(&mut self, from: &str, to: &str) {
        for folder in &mut self.folders {
            for member in &mut folder.members {
                if member == from {
                    *member = to.to_string();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clusters_live_in_one_folder() {
        let mut folders = ClusterFolders::default();
        let prod = folders.create(" Prod ").unwrap();
        let staging = folders.create("Staging").unwrap();
        assert_ne!(prod, staging);
        assert_eq!(folders.create("  "), None);
        folders.move_to("a", &prod);
        folders.move_to("a", &staging);
        assert_eq!(folders.folder_of("a").unwrap().name, "Staging");
        assert!(folders.folders[0].members.is_empty());
        folders.move_to("a", "nope");
        assert_eq!(folders.folder_of("a").unwrap().id, staging);
        folders.unfile("a");
        assert!(folders.folder_of("a").is_none());
    }

    #[test]
    fn rename_delete_and_rekey() {
        let mut folders = ClusterFolders::default();
        let id = folders.create("Prod").unwrap();
        folders.move_to("old", &id);
        folders.rename(&id, "Production");
        folders.rename(&id, "");
        assert_eq!(folders.folders[0].name, "Production");
        folders.rekey("old", "new");
        assert_eq!(folders.folder_of("new").unwrap().id, id);
        folders.delete(&id);
        assert!(folders.folder_of("new").is_none());
    }

    #[test]
    fn reads_the_sidebar_format() {
        let json = r#"{"groups":[{"id":"g1","name":"Prod","members":["a"]}],"order":["b"],"collapsed":["g1"]}"#;
        let folders: ClusterFolders = serde_json::from_str(json).unwrap();
        assert_eq!(folders.folder_of("a").unwrap().name, "Prod");
        let back = serde_json::to_value(&folders).unwrap();
        assert_eq!(
            back,
            serde_json::from_str::<serde_json::Value>(json).unwrap()
        );
    }
}
