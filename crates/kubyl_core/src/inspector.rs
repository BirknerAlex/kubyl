//! Details a view shows in the right dock's Details panel (the one inspector) instead of a
//! Kubernetes object's: a Helm release, a kubeconfig context…
//!
//! The view that owns the selection sets [`Inspector`] when its selection changes (or it gets
//! focus), and clears it when the selection goes. The Details panel (`kubyl_explorer`) shows
//! the custom details while they are [visible](Inspector::current), else the selected object.
//!
//! ```ignore
//! // In the owning view (`Context<ReleasesView>`):
//! let view = self.inspector.get_or_insert_with(|| delegate(cx, Self::render_details)).clone();
//! Inspector::show(cx, CustomDetails::new(row.name.clone(), view).icon(IconName::Anchor.path()));
//! ```

use gpui::{
    AnyElement, AnyView, AnyWeakEntity, App, AppContext as _, Context, EntityId, Global,
    IntoElement, Render, SharedString, Subscription, WeakEntity, Window, div,
};

use crate::context::ActiveView;
use crate::registry::ViewRequest;

/// What the Details panel shows for a selection that isn't a Kubernetes object.
#[derive(Clone)]
pub struct CustomDetails {
    /// The panel's tab title (the selected item's name).
    pub title: SharedString,
    /// Asset path of the tab icon.
    pub icon: Option<SharedString>,
    /// The details. Renders itself; [`delegate`] makes one from a method of the owning view.
    pub view: AnyView,
    /// The tab the details belong to: they show only while it is the active tab
    /// ([`ActiveView`]). `None` shows them whatever tab is active.
    pub scope: Option<ViewRequest>,
    owner: Option<(EntityId, AnyWeakEntity)>,
}

impl CustomDetails {
    pub fn new(title: impl Into<SharedString>, view: AnyView) -> Self {
        Self {
            title: title.into(),
            icon: None,
            view,
            scope: None,
            owner: None,
        }
    }

    pub fn icon(mut self, icon: impl Into<SharedString>) -> Self {
        self.icon = Some(icon.into());
        self
    }

    pub fn scope(mut self, scope: Option<ViewRequest>) -> Self {
        self.scope = scope;
        self
    }

    /// The entity that set the details.
    pub fn owner(&self) -> Option<EntityId> {
        self.owner.as_ref().map(|(id, _)| *id)
    }
}

/// The custom details of the focused view, if any (a global).
#[derive(Default)]
pub struct Inspector(Option<CustomDetails>);

impl Global for Inspector {}

impl Inspector {
    /// Shows `details`, owned by the view of `cx`. They stay until the owner clears them, sets
    /// others, or is released.
    ///
    /// Details scoped to a tab that isn't the active one are not set (a background tab must not
    /// replace the active tab's details): the owner shows them again when its tab becomes
    /// active (observe [`ActiveView`]). Returns whether they were set.
    pub fn show<V: 'static>(cx: &mut Context<V>, mut details: CustomDetails) -> bool {
        if let (Some(scope), Some(active)) = (&details.scope, ActiveView::get(cx))
            && scope != active
        {
            return false;
        }
        let entity = cx.entity();
        details.owner = Some((entity.entity_id(), entity.downgrade().into()));
        cx.set_global(Self(Some(details)));
        true
    }

    /// Clears the details if the view of `cx` set them.
    pub fn clear<V: 'static>(cx: &mut Context<V>) {
        let id = cx.entity_id();
        Self::clear_owned_by(cx, id);
    }

    /// Clears the details if `owner` set them.
    pub fn clear_owned_by(cx: &mut App, owner: EntityId) {
        let owned = cx
            .try_global::<Self>()
            .and_then(|i| i.0.as_ref())
            .is_some_and(|d| d.owner() == Some(owner));
        if owned {
            cx.set_global(Self(None));
        }
    }

    /// The details to show now: set, their owner alive and their tab active.
    pub fn current(cx: &App) -> Option<&CustomDetails> {
        let details = cx.try_global::<Self>()?.0.as_ref()?;
        let alive = details
            .owner
            .as_ref()
            .is_none_or(|(_, owner)| owner.upgrade().is_some());
        // Without an active tab (no workspace yet, tests) scoped details show too.
        let in_scope = match (&details.scope, ActiveView::get(cx)) {
            (Some(scope), Some(active)) => scope == active,
            _ => true,
        };
        (alive && in_scope).then_some(details)
    }
}

/// A view that renders `render` of `owner`: lets a view put part of itself (its details) into
/// the Details panel while keeping one state and its actions. Re-renders when `owner` notifies.
pub fn delegate<V: 'static>(
    cx: &mut Context<V>,
    render: fn(&mut V, &mut Window, &mut Context<V>) -> AnyElement,
) -> AnyView {
    let owner = cx.entity();
    cx.new(|cx| Delegate {
        owner: owner.downgrade(),
        render,
        _observer: cx.observe(&owner, |_, _, cx| cx.notify()),
    })
    .into()
}

struct Delegate<V: 'static> {
    owner: WeakEntity<V>,
    render: fn(&mut V, &mut Window, &mut Context<V>) -> AnyElement,
    _observer: Subscription,
}

impl<V: 'static> Render for Delegate<V> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let render = self.render;
        self.owner
            .update(cx, |owner, cx| render(owner, window, cx))
            .unwrap_or_else(|_| div().into_any_element())
    }
}

pub(crate) fn init(cx: &mut App) {
    cx.default_global::<Inspector>();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ViewKind;
    use gpui::{Entity, TestAppContext};

    struct Owner;

    impl Render for Owner {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    fn details(owner: &Entity<Owner>, scope: Option<ViewRequest>, cx: &mut TestAppContext) {
        owner.update(cx, |_, cx| {
            let view = delegate(cx, |_, _, _| div().into_any_element());
            Inspector::show(cx, CustomDetails::new("web", view).scope(scope));
        });
    }

    #[gpui::test]
    fn details_follow_owner_and_scope(cx: &mut TestAppContext) {
        cx.update(|cx| {
            init(cx);
            cx.default_global::<ActiveView>();
        });
        let owner = cx.new(|_| Owner);
        let other = cx.new(|_| Owner);
        let scope = ViewRequest::new(ViewKind::Custom("clusters".into()));

        details(&owner, Some(scope.clone()), cx);
        // No active tab yet: shown.
        cx.update(|cx| assert_eq!(Inspector::current(cx).unwrap().title, "web"));
        // Another tab activated: hidden, and a background tab can't replace them.
        let other_tab = ViewRequest::new(ViewKind::Custom("pods".into()));
        cx.update(|cx| cx.set_global(ActiveView(Some(other_tab.clone()))));
        cx.update(|cx| assert!(Inspector::current(cx).is_none()));
        details(&other, Some(scope.clone()), cx);
        cx.update(|cx| {
            let owner_id = owner.entity_id();
            let set = cx.global::<Inspector>().0.as_ref().and_then(|d| d.owner());
            assert_eq!(set, Some(owner_id));
        });
        cx.update(|cx| cx.set_global(ActiveView(Some(scope.clone()))));
        cx.update(|cx| assert_eq!(Inspector::current(cx).unwrap().title, "web"));

        // Only the owner clears them.
        other.update(cx, |_, cx| Inspector::clear(cx));
        cx.update(|cx| assert!(Inspector::current(cx).is_some()));
        owner.update(cx, |_, cx| Inspector::clear(cx));
        cx.update(|cx| assert!(Inspector::current(cx).is_none()));

        // A released owner's details go.
        details(&owner, None, cx);
        cx.update(|cx| assert!(Inspector::current(cx).is_some()));
        drop(owner);
        cx.run_until_parked();
        cx.update(|cx| assert!(Inspector::current(cx).is_none()));
    }
}
