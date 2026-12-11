//! Favorites without the UI: namespaces (optionally a kind and label selector) or any view (a tab's
//! [`ViewRequest`]) from any cluster, pinned at the top of the sidebar and stored in state.json.
//!
//! A favorite is keyed by **context name + API server URL**, with the kubeconfig file as a
//! hint. [`resolve`] finds the context again after a kubeconfig reload, an edit, or a moved
//! file:
//! 1. same context name, server and file;
//! 2. same context name and server, any file (the file moved or was copied);
//! 3. same context name and file (the server URL was edited);
//! 4. same server and file (the context was renamed).
//!
//! `ClusterId` (`<context>@<path>`) isn't stored because it changes when the file moves.

use std::path::PathBuf;

use kubyl_base::{ClusterId, Gvr, TabNamespace, ViewRequest};
use kubyl_kube_core::kubeconfig::ContextInfo;
use kubyl_settings_core::StateSection;
use serde::{Deserialize, Serialize};

/// One favorite.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Favorite {
    /// Context name inside its kubeconfig.
    pub context: String,
    /// API server URL of the context's cluster.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    /// The kubeconfig file the context came from.
    pub file: PathBuf,
    /// `None`: the view isn't scoped to a namespace (all namespaces, a cluster-level view).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// The view shows all namespaces (and reopens that way), as opposed to a view that isn't
    /// scoped to a namespace at all.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub all_namespaces: bool,
    /// The view to open, for a favorite made from a tab. Its target's cluster is blank (a
    /// cluster id changes when the kubeconfig moves); [`Favorite::request`] fills it in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<ViewRequest>,
    /// Tab title of a view favorite, shown unless there's an alias.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Resource to open (`pods`, `deployments.apps`). `None`: pods.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Label selector applied to the list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selector: Option<String>,
    /// Shown instead of the namespace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
}

impl Favorite {
    pub fn new(context: &ContextInfo, namespace: impl Into<String>) -> Self {
        Self {
            context: context.context.clone(),
            server: context.server.clone(),
            file: context.file.clone(),
            namespace: Some(namespace.into()),
            all_namespaces: false,
            view: None,
            title: None,
            kind: None,
            selector: None,
            alias: None,
        }
    }

    /// A favorite of the view `request` (a tab) in `namespace` of `context`.
    pub fn for_view(
        context: &ContextInfo,
        scope: Scope,
        title: impl Into<String>,
        mut request: ViewRequest,
    ) -> Self {
        if let Some(target) = &mut request.target {
            target.cluster = ClusterId::new("");
        }
        Self {
            namespace: scope.namespace,
            all_namespaces: scope.all,
            view: Some(request),
            title: Some(title.into()),
            ..Self::new(context, "")
        }
    }

    /// The label in the sidebar: the alias, the view's title, or the namespace.
    pub fn label(&self) -> &str {
        self.alias
            .as_deref()
            .or(self.title.as_deref())
            .or(self.namespace.as_deref())
            .unwrap_or(&self.context)
    }

    /// The request that opens a view favorite on `cluster`.
    pub fn request(&self, cluster: &ClusterId) -> Option<ViewRequest> {
        let mut request = self.view.clone()?;
        if let Some(target) = &mut request.target {
            target.cluster = cluster.clone();
        }
        Some(request)
    }

    /// Same place (context, server, file, namespace, kind and selector), ignoring the alias.
    pub fn same_target(&self, other: &Favorite) -> bool {
        self.context == other.context
            && self.server == other.server
            && self.file == other.file
            && self.same_view(other)
    }

    /// Same namespace, view, kind and selector, in whichever cluster.
    pub fn same_view(&self, other: &Favorite) -> bool {
        self.namespace == other.namespace
            && self.all_namespaces == other.all_namespaces
            && self.view == other.view
            && self.kind == other.kind
            && self.selector == other.selector
    }

    /// The resource to list: `kind` split into plural and group (`deployments.apps`).
    pub fn gvr(&self) -> Gvr {
        let kind = self.kind.as_deref().unwrap_or("pods");
        match kind.split_once('.') {
            Some((resource, group)) => Gvr::new(group, "v1", resource),
            None => Gvr::new("", "v1", kind),
        }
    }
}

/// The namespace a favorite's view is scoped to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scope {
    pub namespace: Option<String>,
    /// All namespaces, explicitly.
    pub all: bool,
}

impl Scope {
    /// From what a tab reports: its [`TabNamespace`], the namespace of its request's target
    /// and the title bar's namespace (for views that follow it).
    pub fn of_tab(
        tab: Option<TabNamespace>,
        target: Option<Option<String>>,
        active: Option<String>,
    ) -> Self {
        match tab {
            Some(TabNamespace::One(namespace)) => Self {
                namespace: Some(namespace),
                all: false,
            },
            Some(TabNamespace::All) => Self {
                namespace: None,
                all: true,
            },
            // The view follows the title bar's namespace.
            Some(TabNamespace::Keep) | None => Self {
                namespace: target.unwrap_or(active),
                all: false,
            },
        }
    }
}

/// Finds the context a favorite points at (see the module docs for the rules).
pub fn resolve<'a>(favorite: &Favorite, contexts: &'a [ContextInfo]) -> Option<&'a ContextInfo> {
    let rules: [&dyn Fn(&ContextInfo) -> bool; 4] = [
        &|c| {
            c.context == favorite.context && c.server == favorite.server && c.file == favorite.file
        },
        &|c| c.context == favorite.context && c.server == favorite.server,
        &|c| c.context == favorite.context && c.file == favorite.file,
        &|c| favorite.server.is_some() && c.server == favorite.server && c.file == favorite.file,
    ];
    rules
        .iter()
        .find_map(|rule| contexts.iter().find(|c| rule(c)))
}

/// What state.json stores under `favorites`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FavoritesState {
    pub items: Vec<Favorite>,
    /// Favorites left out of the Favorites workspace (indices into `items`).
    pub workspace_excluded: Vec<usize>,
}

impl StateSection for FavoritesState {
    const KEY: &'static str = "favorites";
}

/// Which cluster entry a favorite resolves to right now (the group of a grouped context).
/// Favorites are keyed by context name, server and file; the entry's id changes when a file moves.
pub type ClusterOf<'a> = &'a dyn Fn(&Favorite) -> Option<ClusterId>;

impl FavoritesState {
    /// Where `favorite` is saved: the same place, or the same view, namespace and kind in the
    /// cluster entry it resolves to (the kubeconfig moved, the context was renamed).
    pub fn position(&self, favorite: &Favorite, cluster_of: ClusterOf) -> Option<usize> {
        let cluster = cluster_of(favorite);
        self.items.iter().position(|f| {
            f.same_target(favorite)
                || (cluster.is_some() && f.same_view(favorite) && cluster_of(f) == cluster)
        })
    }

    /// Adds a favorite unless the same one exists. Returns whether it was added.
    pub fn add(&mut self, favorite: Favorite, cluster_of: ClusterOf) -> bool {
        if self.position(&favorite, cluster_of).is_some() {
            return false;
        }
        self.items.push(favorite);
        true
    }

    /// Adds or removes a favorite. Returns whether it's a favorite now.
    pub fn toggle(&mut self, favorite: Favorite, cluster_of: ClusterOf) -> bool {
        match self.position(&favorite, cluster_of) {
            Some(index) => {
                self.remove(index);
                false
            }
            None => self.add(favorite, cluster_of),
        }
    }

    /// Removes the favorite at `index`; the workspace exclusions keep pointing at the same ones.
    /// Returns whether there was one.
    pub fn remove(&mut self, index: usize) -> bool {
        if index >= self.items.len() {
            return false;
        }
        self.items.remove(index);
        self.workspace_excluded = self
            .workspace_excluded
            .iter()
            .filter(|&&i| i != index)
            .map(|&i| if i > index { i - 1 } else { i })
            .collect();
        true
    }

    /// Moves the favorite at `from` so it ends up at `to` (drag to reorder). Returns whether
    /// anything moved.
    pub fn move_item(&mut self, from: usize, to: usize) -> bool {
        let len = self.items.len();
        if from >= len || to >= len || from == to {
            return false;
        }
        let item = self.items.remove(from);
        self.items.insert(to, item);
        // Keep workspace exclusions attached to the same favorites.
        let mut order: Vec<usize> = (0..len).collect();
        let moved = order.remove(from);
        order.insert(to, moved);
        self.workspace_excluded = self
            .workspace_excluded
            .iter()
            .filter_map(|old| order.iter().position(|o| o == old))
            .collect();
        true
    }

    /// Gives the favorite at `index` an alias (blank clears it). Returns whether there was one.
    pub fn rename(&mut self, index: usize, alias: Option<String>) -> bool {
        match self.items.get_mut(index) {
            Some(item) => {
                item.alias = alias.filter(|a| !a.trim().is_empty());
                true
            }
            None => false,
        }
    }

    pub fn set_in_workspace(&mut self, index: usize, included: bool) {
        self.workspace_excluded.retain(|&i| i != index);
        if !included {
            self.workspace_excluded.push(index);
        }
    }

    /// The favorite of `namespace` on the cluster entry `cluster` (saved with any of its
    /// contexts), without a kind or selector: the namespace picker's star.
    pub fn namespace_position(
        &self,
        cluster: &ClusterId,
        namespace: &str,
        cluster_of: ClusterOf,
    ) -> Option<usize> {
        self.items.iter().position(|f| {
            f.namespace.as_deref() == Some(namespace)
                && f.view.is_none()
                && f.kind.is_none()
                && f.selector.is_none()
                && cluster_of(f).as_ref() == Some(cluster)
        })
    }

    /// The namespaces pinned on the cluster entry `cluster`, in the saved order.
    pub fn pinned_namespaces(&self, cluster: &ClusterId, cluster_of: ClusterOf) -> Vec<String> {
        self.items
            .iter()
            .filter(|f| {
                f.view.is_none()
                    && f.kind.is_none()
                    && f.selector.is_none()
                    && cluster_of(f).as_ref() == Some(cluster)
            })
            .filter_map(|f| f.namespace.clone())
            .collect()
    }

    /// Adds or removes the namespace favorite of a cluster entry. Returns whether it's a
    /// favorite now.
    pub fn toggle_namespace(
        &mut self,
        context: &ContextInfo,
        namespace: &str,
        cluster_of: ClusterOf,
    ) -> bool {
        match self.namespace_position(&context.id, namespace, cluster_of) {
            Some(index) => {
                self.remove(index);
                false
            }
            None => self.add(Favorite::new(context, namespace), cluster_of),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kubyl_base::ViewKind;
    use kubyl_kube_core::auth::AuthMethod;
    use kubyl_kube_core::kubeconfig::{CaSource, SourceKind};

    fn context(name: &str, server: &str, file: &str) -> ContextInfo {
        ContextInfo {
            id: ContextInfo::make_id(name, std::path::Path::new(file)),
            name: name.into(),
            context: name.into(),
            file: file.into(),
            source: SourceKind::User,
            source_path: file.into(),
            cluster: name.into(),
            user: None,
            server: Some(server.into()),
            namespace: None,
            auth: AuthMethod::None,
            insecure_skip_tls_verify: false,
            proxy_url: None,
            tls_server_name: None,
            ca: CaSource::System,
            error: None,
            members: Vec::new(),
            group: None,
        }
    }

    #[test]
    fn resolves_after_moves_and_edits() {
        let original = context("prod", "https://prod:6443", "/a/config");
        let favorite = Favorite::new(&original, "payments");
        assert_eq!(
            resolve(&favorite, std::slice::from_ref(&original))
                .unwrap()
                .id,
            original.id
        );

        // The file moved.
        let moved = context("prod", "https://prod:6443", "/b/config");
        assert_eq!(
            resolve(&favorite, std::slice::from_ref(&moved)).unwrap().id,
            moved.id
        );

        // The server URL changed in place.
        let edited = context("prod", "https://prod-new:6443", "/a/config");
        assert_eq!(
            resolve(&favorite, std::slice::from_ref(&edited))
                .unwrap()
                .id,
            edited.id
        );

        // The context was renamed in place.
        let renamed = context("production", "https://prod:6443", "/a/config");
        assert_eq!(
            resolve(&favorite, std::slice::from_ref(&renamed))
                .unwrap()
                .id,
            renamed.id
        );

        // An exact match wins over a looser one.
        let both = [moved.clone(), original.clone()];
        assert_eq!(resolve(&favorite, &both).unwrap().id, original.id);

        let unrelated = context("staging", "https://staging:6443", "/c/config");
        assert!(resolve(&favorite, &[unrelated]).is_none());
    }

    #[test]
    fn view_favorites_keep_their_request_without_a_cluster() {
        use kubyl_base::ResourceRef;
        let info = context("c", "s", "/f");
        let request = ViewRequest::for_resource(
            ViewKind::Table,
            ResourceRef::list(
                info.id.clone(),
                Gvr::new("apps", "v1", "deployments"),
                Some("ns".into()),
            ),
        );
        let scope = Scope {
            namespace: Some("ns".into()),
            all: false,
        };
        let favorite = Favorite::for_view(&info, scope, "Deployments", request);
        assert_eq!(favorite.label(), "Deployments");
        assert!(
            favorite
                .view
                .as_ref()
                .and_then(|v| v.target.as_ref())
                .is_some_and(|t| t.cluster.as_str().is_empty())
        );
        let cluster = ClusterId::new("other@/g");
        let opened = favorite.request(&cluster).unwrap();
        assert_eq!(opened.target.unwrap().cluster, cluster);

        // The same view in another namespace is another favorite; a plain namespace favorite
        // isn't the view's.
        let plain = Favorite::new(&info, "ns");
        assert!(!plain.same_target(&favorite));
        let json = serde_json::to_string(&favorite).unwrap();
        assert_eq!(serde_json::from_str::<Favorite>(&json).unwrap(), favorite);
    }

    #[test]
    fn scopes_follow_the_tab_then_the_target_then_the_title_bar() {
        let one = Scope::of_tab(Some(TabNamespace::One("a".into())), None, Some("t".into()));
        assert_eq!(one.namespace.as_deref(), Some("a"));
        assert!(!one.all);
        let all = Scope::of_tab(Some(TabNamespace::All), Some(None), Some("t".into()));
        assert!(all.namespace.is_none() && all.all);
        // Follows the title bar: the target's namespace, or the title bar's own.
        let target = Scope::of_tab(Some(TabNamespace::Keep), Some(Some("x".into())), None);
        assert_eq!(target.namespace.as_deref(), Some("x"));
        let bar = Scope::of_tab(None, None, Some("t".into()));
        assert_eq!(bar.namespace.as_deref(), Some("t"));
        assert!(!Scope::of_tab(None, None, None).all);
    }

    #[test]
    fn all_namespaces_is_part_of_a_views_identity() {
        let info = context("c", "s", "/f");
        let request = ViewRequest::new(ViewKind::Overview);
        let everywhere = Scope {
            namespace: None,
            all: true,
        };
        let unscoped = Scope::default();
        let a = Favorite::for_view(&info, everywhere, "Overview", request.clone());
        let b = Favorite::for_view(&info, unscoped, "Overview", request);
        assert!(!a.same_target(&b));
        let json = serde_json::to_string(&a).unwrap();
        assert!(
            serde_json::from_str::<Favorite>(&json)
                .unwrap()
                .all_namespaces
        );
    }

    #[test]
    fn favorites_saved_before_views_still_load() {
        let old = r#"{"context":"c","file":"/f","namespace":"payments","kind":"deployments.apps"}"#;
        let favorite: Favorite = serde_json::from_str(old).unwrap();
        assert_eq!(favorite.namespace.as_deref(), Some("payments"));
        assert!(favorite.view.is_none());
        assert!(!favorite.all_namespaces);
        assert_eq!(favorite.label(), "payments");
    }

    #[test]
    fn kinds_map_to_gvrs() {
        let mut favorite = Favorite::new(&context("c", "s", "/f"), "ns");
        assert_eq!(favorite.gvr(), Gvr::new("", "v1", "pods"));
        favorite.kind = Some("deployments.apps".into());
        assert_eq!(favorite.gvr(), Gvr::new("apps", "v1", "deployments"));
    }

    /// Every favorite of these tests resolves to the cluster entry of its context.
    fn entry(favorite: &Favorite) -> Option<ClusterId> {
        Some(ClusterId::new(format!(
            "{}@{}",
            favorite.context,
            favorite.file.display()
        )))
    }

    #[test]
    fn add_toggle_move_and_rename() {
        let mut state = FavoritesState::default();
        let a = Favorite::new(&context("a", "s1", "/f1"), "payments");
        let b = Favorite::new(&context("b", "s2", "/f2"), "payments");
        let c = Favorite::new(&context("c", "s3", "/f3"), "checkout");
        assert!(state.add(a.clone(), &entry));
        assert!(!state.add(a.clone(), &entry));
        state.add(b.clone(), &entry);
        state.add(c.clone(), &entry);
        state.set_in_workspace(2, false);
        assert!(state.move_item(2, 0));
        assert_eq!(state.items[0].context, "c");
        assert_eq!(state.workspace_excluded, [0]);
        assert!(state.rename(1, Some("pay".into())));
        assert_eq!(state.items[1].label(), "pay");
        assert!(!state.toggle(b.clone(), &entry));
        assert_eq!(state.items.len(), 2);
        assert!(!state.move_item(5, 0));
        assert!(!state.remove(9));
    }

    #[test]
    fn removing_keeps_the_workspace_exclusions_on_the_same_favorites() {
        let mut state = FavoritesState::default();
        for name in ["a", "b", "c"] {
            state.add(Favorite::new(&context(name, "s", "/f"), "ns"), &entry);
        }
        state.set_in_workspace(2, false);
        state.remove(0);
        assert_eq!(state.workspace_excluded, [1]);
        assert_eq!(state.items[1].context, "c");
    }

    #[test]
    fn pinned_namespaces_belong_to_one_cluster_entry() {
        let mut state = FavoritesState::default();
        let a = context("a", "s1", "/f1");
        let b = context("b", "s2", "/f2");
        assert!(state.toggle_namespace(&a, "payments", &entry));
        assert!(state.toggle_namespace(&a, "checkout", &entry));
        assert!(state.toggle_namespace(&b, "payments", &entry));
        assert_eq!(
            state.pinned_namespaces(&a.id, &entry),
            ["payments", "checkout"]
        );
        assert_eq!(state.namespace_position(&b.id, "payments", &entry), Some(2));
        assert!(!state.toggle_namespace(&a, "payments", &entry));
        assert_eq!(state.pinned_namespaces(&a.id, &entry), ["checkout"]);
    }

    /// The format other versions (and the desktop) read and write.
    #[test]
    fn the_saved_format_is_unchanged() {
        let mut state = FavoritesState::default();
        state.toggle_namespace(&context("a", "https://s", "/f"), "payments", &entry);
        state.set_in_workspace(0, false);
        let json = serde_json::to_value(&state).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "items": [{"context": "a", "server": "https://s", "file": "/f", "namespace": "payments"}],
                "workspace_excluded": [0]
            })
        );
        assert_eq!(FavoritesState::KEY, "favorites");
    }
}
