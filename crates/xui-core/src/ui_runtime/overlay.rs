//! The runtime half of [`crate::overlay`]: one [`OverlaySystem`] per window,
//! ordering Portal layers under the root overlayer and keeping their input and
//! focus state keyed directly by layer `NodeId`.

use rustc_hash::FxHashMap;
use slotmap::{SlotMap, SparseSecondaryMap, new_key_type};
use xui_interface::NodeId;

use crate::focus::FocusHandle;
use crate::overlay::{DismissHandler, OverlayEntryOptions, OverlayFocus, OverlayTier};

new_key_type! {
    struct ScopeId;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Child {
    Scope(ScopeId),
    Layer(NodeId),
}

#[derive(Debug)]
struct OverlayScope {
    parent: Option<ScopeId>,
    children: Vec<Child>,
    z_index: i32,
    insertion_order: u64,
}

/// The focus an entry takes when it opens and gives back when it closes;
/// driven by `ui_runtime/focus.rs`.
#[derive(Debug, Default)]
pub(crate) struct EntryFocus {
    /// `portal(initial_focus: ..)`: what a trap focuses when it opens.
    pub initial: Option<FocusHandle>,
    /// `portal(restore_focus: ..)`: where focus goes when it closes.
    pub restore: Option<FocusHandle>,
    /// What had focus when it opened, or when it became the trap.
    pub came_from: Option<NodeId>,
    /// A focus request that its trap kept out while it was open: where focus
    /// goes when it closes, ahead of everything else.
    pub requested: Option<NodeId>,
    /// It has been shown taking focus, and `came_from` says what had it then.
    pub opened: bool,
    /// It has been the active trap since it last became one, and was given
    /// its initial focus then.
    pub trapping: bool,
}

#[derive(Debug)]
pub(crate) struct OverlayEntry {
    scope: ScopeId,
    on_dismiss: Option<DismissHandler>,
    /// What opened it, if anything: a press there is not outside it.
    trigger: Option<NodeId>,
    /// The host the portal is written under, independently of its anchor
    /// or stacking tier. It may outlive that host; callers filter on read.
    owner: NodeId,
    z_index: i32,
    insertion_order: u64,
    hit_test: bool,
    modal: bool,
    focus: OverlayFocus,
    /// Where portals written inside this one's content are stacked.
    nested: Option<ScopeId>,
    pub(crate) focus_state: EntryFocus,
}

impl OverlayEntry {
    pub(crate) fn trigger(&self) -> Option<NodeId> {
        self.trigger
    }

    pub(crate) fn owner(&self) -> NodeId {
        self.owner
    }

    /// The effective focus policy, with `Auto` resolved against the entry's
    /// current options. Visibility is checked by the runtime.
    pub(crate) fn focus(&self) -> OverlayFocus {
        match self.focus {
            OverlayFocus::Auto if self.modal => OverlayFocus::Trap,
            OverlayFocus::Auto if self.hit_test => OverlayFocus::Flow,
            OverlayFocus::Auto => OverlayFocus::Ignore,
            focus => focus,
        }
    }

    pub(crate) fn on_dismiss(&self) -> Option<&DismissHandler> {
        self.on_dismiss.as_ref()
    }

    pub(crate) fn hit_test(&self) -> bool {
        self.hit_test
    }

    pub(crate) fn modal(&self) -> bool {
        self.modal
    }
}

/// The overlays of one window: scopes forming nested stacking contexts, and
/// the entries in them, each keyed directly by its Portal `layer` (`NodeId`).
#[derive(Debug)]
pub(crate) struct OverlaySystem {
    root_scope: ScopeId,
    scopes: SlotMap<ScopeId, OverlayScope>,
    entries: SparseSecondaryMap<NodeId, OverlayEntry>,
    tiers: FxHashMap<OverlayTier, ScopeId>,
    next_insertion_order: u64,
}

impl OverlaySystem {
    pub(crate) fn new() -> Self {
        let mut scopes = SlotMap::with_key();
        let root_scope = scopes.insert(OverlayScope {
            parent: None,
            children: Vec::new(),
            z_index: 0,
            insertion_order: 0,
        });
        Self {
            root_scope,
            scopes,
            entries: SparseSecondaryMap::default(),
            tiers: FxHashMap::default(),
            next_insertion_order: 1,
        }
    }

    /// # Preconditions
    /// - `layer` is a mounted overlay layer.
    #[inline]
    pub(crate) fn entry(&self, layer: NodeId) -> &OverlayEntry {
        &self.entries[layer]
    }

    /// # Preconditions
    /// - `layer` is a mounted overlay layer.
    #[inline]
    pub(crate) fn entry_mut(&mut self, layer: NodeId) -> &mut OverlayEntry {
        &mut self.entries[layer]
    }

    pub(crate) fn layers_in_paint_order(&self) -> Vec<NodeId> {
        let mut out = Vec::with_capacity(self.entries.len());
        self.collect_layers(self.root_scope, &mut out);
        out
    }

    pub(crate) fn insert(
        &mut self,
        layer: NodeId,
        owner: NodeId,
        tier: Option<OverlayTier>,
        parent_layer: Option<NodeId>,
        options: OverlayEntryOptions,
    ) {
        debug_assert!(!self.entries.contains_key(layer));
        let scope = match tier {
            Some(tier) => self.tier_scope(tier),
            None => match parent_layer {
                Some(parent) => self.nested_scope(parent),
                None => self.root_scope,
            },
        };
        let insertion_order = self.take_insertion_order();
        self.entries.insert(
            layer,
            OverlayEntry {
                scope,
                on_dismiss: None,
                trigger: None,
                owner,
                z_index: options.z_index,
                insertion_order,
                hit_test: options.hit_test,
                modal: options.modal,
                focus: options.focus,
                nested: None,
                focus_state: EntryFocus::default(),
            },
        );
        self.scopes[scope].children.push(Child::Layer(layer));
        self.sort_scope(scope);
    }

    pub(crate) fn update_options(&mut self, layer: NodeId, options: OverlayEntryOptions) {
        let entry = &mut self.entries[layer];
        entry.z_index = options.z_index;
        entry.hit_test = options.hit_test;
        entry.modal = options.modal;
        entry.focus = options.focus;
        let (scope, nested) = (entry.scope, entry.nested);
        if let Some(nested) = nested {
            self.scopes[nested].z_index = options.z_index;
        }
        self.sort_scope(scope);
    }

    pub(crate) fn set_trigger(&mut self, layer: NodeId, trigger: Option<NodeId>) {
        self.entries[layer].trigger = trigger;
    }

    pub(crate) fn set_focus_targets(
        &mut self,
        layer: NodeId,
        initial: Option<FocusHandle>,
        restore: Option<FocusHandle>,
    ) {
        let state = &mut self.entries[layer].focus_state;
        state.initial = initial;
        state.restore = restore;
    }

    pub(crate) fn set_dismiss(&mut self, layer: NodeId, on_dismiss: Option<DismissHandler>) {
        self.entries[layer].on_dismiss = on_dismiss;
    }

    /// Removes `layer` and anything stacked in it, returning their layers
    /// back-to-front: those stacked in it, then `layer` itself.
    pub(crate) fn remove(&mut self, layer: NodeId) -> Vec<NodeId> {
        let mut layers = Vec::new();
        self.remove_into(layer, &mut layers);
        layers
    }

    fn remove_into(&mut self, layer: NodeId, layers: &mut Vec<NodeId>) {
        let entry = self
            .entries
            .remove(layer)
            .expect("remove: overlay layer is mounted");
        if let Some(nested) = entry.nested {
            self.remove_scope(nested, layers);
        }
        if let Some(scope) = self.scopes.get_mut(entry.scope) {
            scope.children.retain(|child| *child != Child::Layer(layer));
        }
        layers.push(layer);
    }

    fn remove_scope(&mut self, id: ScopeId, layers: &mut Vec<NodeId>) {
        let scope = self.scopes.remove(id).expect("nested scope is registered");
        if let Some(parent) = scope.parent.and_then(|parent| self.scopes.get_mut(parent)) {
            parent.children.retain(|child| *child != Child::Scope(id));
        }
        for child in scope.children {
            // Any nested `Child::Scope` inside `id` belongs to a sibling
            // `Child::Layer` in `scope.children` and is removed by its
            // `remove_into` call.
            if let Child::Layer(layer) = child {
                self.remove_into(layer, layers);
            }
        }
    }

    fn tier_scope(&mut self, tier: OverlayTier) -> ScopeId {
        if let Some(&scope) = self.tiers.get(&tier) {
            return scope;
        }
        let scope = self.create_scope(self.root_scope, tier.z_index());
        self.tiers.insert(tier, scope);
        scope
    }

    /// The scope for portals written in `layer`'s content: painted right over
    /// `layer`, and under whatever is over it.
    fn nested_scope(&mut self, layer: NodeId) -> ScopeId {
        if let Some(scope) = self.entries[layer].nested {
            return scope;
        }
        let entry = &self.entries[layer];
        let (parent, z_index, order) = (entry.scope, entry.z_index, entry.insertion_order);
        let scope = self.create_scope(parent, z_index);
        self.scopes[scope].insertion_order = order;
        self.entries[layer].nested = Some(scope);
        self.sort_scope(parent);
        scope
    }

    fn create_scope(&mut self, parent: ScopeId, z_index: i32) -> ScopeId {
        let insertion_order = self.take_insertion_order();
        let id = self.scopes.insert(OverlayScope {
            parent: Some(parent),
            children: Vec::new(),
            z_index,
            insertion_order,
        });
        self.scopes[parent].children.push(Child::Scope(id));
        self.sort_scope(parent);
        id
    }

    fn collect_layers(&self, id: ScopeId, out: &mut Vec<NodeId>) {
        for &child in &self.scopes[id].children {
            match child {
                Child::Scope(scope) => self.collect_layers(scope, out),
                Child::Layer(layer) => out.push(layer),
            }
        }
    }

    fn sort_scope(&mut self, id: ScopeId) {
        let mut children = std::mem::take(&mut self.scopes[id].children);
        children.sort_by_key(|&child| match child {
            Child::Scope(scope) => {
                let s = &self.scopes[scope];
                (s.z_index, s.insertion_order, 1)
            }
            Child::Layer(layer) => {
                let e = &self.entries[layer];
                (e.z_index, e.insertion_order, 0)
            }
        });
        self.scopes[id].children = children;
    }

    fn take_insertion_order(&mut self) -> u64 {
        let order = self.next_insertion_order;
        self.next_insertion_order = self.next_insertion_order.wrapping_add(1);
        order
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiers_and_entries_are_kept_in_stacking_order() {
        const TIER: OverlayTier = OverlayTier::new("front", 10);
        let mut overlay = OverlaySystem::new();
        let mut nodes = SlotMap::<NodeId, ()>::with_key();
        let owner = nodes.insert(());
        let tier_layer = nodes.insert(());
        let back = nodes.insert(());
        let front = nodes.insert(());

        overlay.insert(
            tier_layer,
            owner,
            Some(TIER),
            None,
            OverlayEntryOptions::default(),
        );
        overlay.insert(back, owner, None, None, OverlayEntryOptions::default());
        overlay.insert(
            front,
            owner,
            None,
            None,
            OverlayEntryOptions {
                z_index: 10,
                ..Default::default()
            },
        );

        // At equal z_index (10), an entry in the root scope paints before a
        // tier scope of z_index 10? Wait: `(z_index, insertion_order, 0/1)`
        // orders by insertion_order first (`tier` inserted at 1, `front` at 3).
        assert_eq!(
            overlay.layers_in_paint_order(),
            vec![back, tier_layer, front]
        );
    }

    #[test]
    fn removing_an_entry_hands_back_the_layers_stacked_in_it() {
        let mut overlay = OverlaySystem::new();
        let mut nodes = SlotMap::<NodeId, ()>::with_key();
        let owner = nodes.insert(());
        let (outer, inner, innermost) = (nodes.insert(()), nodes.insert(()), nodes.insert(()));
        let options = OverlayEntryOptions::default();

        overlay.insert(outer, owner, None, None, options);
        overlay.insert(inner, outer, None, Some(outer), options);
        overlay.insert(innermost, inner, None, Some(inner), options);

        assert_eq!(overlay.remove(outer), vec![innermost, inner, outer]);
        assert!(overlay.layers_in_paint_order().is_empty());
        assert_eq!(overlay.scopes.len(), 1, "only root_scope remains");
    }
}
