//! Favorites: namespaces (optionally a kind and label selector) or any view (a tab's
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

use gpui::{App, AppContext as _, Context, Entity, EventEmitter, Global};
use kubyl_core::{ActiveContext, ClusterId, TabHandle, ViewKind};
use kubyl_kube::kubeconfig::ContextInfo;
use kubyl_settings::State;

pub use kubyl_explorer_core::favorites::{Favorite, FavoritesState, Scope, resolve};

/// Emitted whenever the list changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FavoritesChanged;

/// The app's favorites. Views observe [`Favorites::global`]. The list and its rules are
/// [`FavoritesState`] (`kubyl_explorer_core`); this holds it in an entity and saves every change.
pub struct Favorites {
    state: FavoritesState,
}

impl EventEmitter<FavoritesChanged> for Favorites {}

struct GlobalFavorites(Entity<Favorites>);

impl Global for GlobalFavorites {}

impl Favorites {
    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<GlobalFavorites>().0.clone()
    }

    /// Like [`Self::global`], before the explorer is initialized (tests of other crates).
    pub fn try_global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalFavorites>().map(|g| g.0.clone())
    }

    pub(crate) fn install(cx: &mut App) {
        let state = State::get::<FavoritesState>(cx);
        let entity = cx.new(|_| Self { state });
        cx.set_global(GlobalFavorites(entity));
    }

    pub fn items(&self) -> &[Favorite] {
        &self.state.items
    }

    pub fn is_excluded_from_workspace(&self, index: usize) -> bool {
        self.state.workspace_excluded.contains(&index)
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        State::set(cx, &self.state);
        cx.emit(FavoritesChanged);
        cx.notify();
    }

    /// Where `favorite` is saved: the same place, or the same view, namespace and kind in the
    /// cluster entry it resolves to (the kubeconfig moved, the context was renamed).
    pub fn position(&self, favorite: &Favorite, cx: &App) -> Option<usize> {
        self.state.position(favorite, &|f| cluster_of(f, cx))
    }

    /// Adds a favorite unless the same one exists. Returns whether it was added.
    pub fn add(&mut self, favorite: Favorite, cx: &mut Context<Self>) -> bool {
        let added = self.state.add(favorite, &|f| cluster_of(f, cx));
        if added {
            self.changed(cx);
        }
        added
    }

    /// Adds or removes a favorite. Returns whether it's a favorite now.
    pub fn toggle(&mut self, favorite: Favorite, cx: &mut Context<Self>) -> bool {
        let now = self.state.toggle(favorite, &|f| cluster_of(f, cx));
        self.changed(cx);
        now
    }

    pub fn remove(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.state.remove(index) {
            self.changed(cx);
        }
    }

    /// Moves the favorite at `from` so it ends up at `to` (drag to reorder).
    pub fn move_item(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        if self.state.move_item(from, to) {
            self.changed(cx);
        }
    }

    pub fn rename(&mut self, index: usize, alias: Option<String>, cx: &mut Context<Self>) {
        if self.state.rename(index, alias) {
            self.changed(cx);
        }
    }

    pub fn set_in_workspace(&mut self, index: usize, included: bool, cx: &mut Context<Self>) {
        self.state.set_in_workspace(index, included);
        self.changed(cx);
    }

    /// The favorite of `namespace` on the cluster entry `cluster` (saved with any of its
    /// contexts), without a kind or selector: the namespace switcher's star.
    pub fn namespace_position(
        &self,
        cluster: &ClusterId,
        namespace: &str,
        cx: &App,
    ) -> Option<usize> {
        self.state
            .namespace_position(cluster, namespace, &|f| cluster_of(f, cx))
    }

    /// Adds or removes the namespace favorite of a cluster entry. Returns whether it's a
    /// favorite now.
    pub fn toggle_namespace(
        &mut self,
        context: &ContextInfo,
        namespace: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let now = self
            .state
            .toggle_namespace(context, namespace, &|f| cluster_of(f, cx));
        self.changed(cx);
        now
    }
}

/// The favorite that opens `tab` again: its view request, in the cluster and namespace the tab
/// shows. `None` for tabs that can't be restored, have no cluster (the welcome tab, a
/// kubeconfig file) or aren't worth pinning.
pub fn from_tab(tab: &dyn TabHandle, cx: &App) -> Option<Favorite> {
    let request = tab.view_request(cx)?;
    // Not worth pinning: the welcome tab and settings, local files, and sessions that would
    // start a shell or a file transfer on a pod name that goes stale.
    if matches!(
        request.kind,
        ViewKind::Welcome | ViewKind::Settings | ViewKind::Terminal | ViewKind::Files
    ) || request.path.is_some()
        || request.kind == crate::favorites_view_kind()
    {
        return None;
    }
    let context = tab.tab_context(cx);
    let active = ActiveContext::global(cx);
    let cluster = context
        .as_ref()
        .map(|c| c.cluster.clone())
        .or_else(|| request.target.as_ref().map(|t| t.cluster.clone()))
        .filter(|c| !c.as_str().is_empty())
        .or_else(|| active.cluster.as_ref().map(|c| c.id.clone()))?;
    let manager = kubyl_kube::ConnectionManager::try_global(cx)?;
    let info = manager.read(cx).context(&cluster)?.clone();
    // A cluster-scoped kind (Nodes) has no namespace, whatever the title bar shows.
    let cluster_scoped = request.target.as_ref().is_some_and(|target| {
        manager
            .read(cx)
            .discovery(&cluster)
            .and_then(|d| d.by_gvr(&target.gvr).map(|r| !r.namespaced))
            .unwrap_or(false)
    });
    let scope = if cluster_scoped {
        Scope::default()
    } else {
        Scope::of_tab(
            context.map(|c| c.namespace),
            request.target.as_ref().map(|t| t.namespace.clone()),
            active.namespace.as_ref().map(|n| n.to_string()),
        )
    };
    Some(Favorite::for_view(
        &info,
        scope,
        tab.title(cx).to_string(),
        request,
    ))
}

/// The cluster entry a favorite resolves to right now (the group of a grouped context).
pub fn cluster_of(favorite: &Favorite, cx: &App) -> Option<ClusterId> {
    let manager = kubyl_kube::ConnectionManager::try_global(cx)?;
    let manager = manager.read(cx);
    resolve(favorite, manager.all_contexts()).map(|c| manager.resolve(&c.id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kubyl_kube::auth::AuthMethod;
    use kubyl_kube::kubeconfig::{CaSource, SourceKind};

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

    #[gpui::test]
    fn add_toggle_move_and_rename(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        cx.update(|cx| {
            kubyl_settings::init_with_dir(cx, dir.path());
            Favorites::install(cx);
        });
        let favorites = cx.update(|cx| Favorites::global(cx));
        let a = Favorite::new(&context("a", "s1", "/f1"), "payments");
        let b = Favorite::new(&context("b", "s2", "/f2"), "payments");
        let c = Favorite::new(&context("c", "s3", "/f3"), "checkout");
        favorites.update(cx, |f, cx| {
            assert!(f.add(a.clone(), cx));
            assert!(!f.add(a.clone(), cx));
            f.add(b.clone(), cx);
            f.add(c.clone(), cx);
            f.set_in_workspace(2, false, cx);
            f.move_item(2, 0, cx);
            assert_eq!(f.items()[0].context, "c");
            assert!(f.is_excluded_from_workspace(0));
            f.rename(1, Some("pay".into()), cx);
            assert_eq!(f.items()[1].label(), "pay");
            assert!(!f.toggle(b.clone(), cx));
            assert_eq!(f.items().len(), 2);
        });
        cx.update(|cx| {
            let saved = State::get::<FavoritesState>(cx);
            assert_eq!(saved.items.len(), 2);
            assert_eq!(saved.workspace_excluded, [0]);
        });
    }
}
