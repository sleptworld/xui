//! The overlay model: what is stacked over a window's content, in what
//! order, and what it does to input. `UiRuntime` keeps one per window.

use crate::diagnostics::invariant;
use std::fmt;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};

use rustc_hash::FxHashMap;
use xui_interface::NodeId;

#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
pub struct OverlayScopeId(u32);

impl OverlayScopeId {
    fn next() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
pub struct OverlayEntryId(u32);

impl OverlayEntryId {
    fn next() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// A tier of overlays at the root of every window's, for portals that belong
/// above everything else -- or below -- whatever overlay they are written in:
/// toasts, a HUD.
///
/// Without one a portal stacks with the overlay it is written in, if any,
/// right over it; and its `z_index` orders it only among those. With one it
/// goes in the tier, at the root, and its `z_index` orders it among the
/// tier's. Tiers are ordered against each other, and against the portals
/// written outside any overlay, by their own `z_index`.
///
/// Declared once, as a constant; two tiers are the same tier when their name
/// and `z_index` are.
///
/// ```ignore
/// pub const TOASTS: OverlayTier = OverlayTier::new("toasts", 4000);
/// view! { portal(tier: TOASTS) { .. } }
/// ```
#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
pub struct OverlayTier {
    name: &'static str,
    z_index: i32,
}

impl OverlayTier {
    pub const fn new(name: &'static str, z_index: i32) -> Self {
        Self { name, z_index }
    }

    pub fn name(&self) -> &'static str {
        self.name
    }

    pub fn z_index(&self) -> i32 {
        self.z_index
    }
}

/// One item in an overlay scope's paint order.
#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
pub enum OverlayChild {
    Scope(OverlayScopeId),
    Entry(OverlayEntryId),
}

#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
pub struct OverlayEntryOptions {
    pub z_index: i32,
    pub hit_test: bool,
    pub modal: bool,
}

impl Default for OverlayEntryOptions {
    fn default() -> Self {
        Self {
            z_index: 0,
            hit_test: true,
            modal: false,
        }
    }
}

/// Why a Portal is being asked to close.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DismissReason {
    /// A pointer went down outside it, or on a layer painted below it.
    PointerOutside,
    /// Escape was pressed and nothing focused handled it.
    Escape,
}

/// A Portal's `on_dismiss` handler. Compared by identity, like event handlers.
#[derive(Clone)]
pub struct DismissHandler(Rc<dyn Fn(DismissReason)>);

impl DismissHandler {
    pub fn new(handler: impl Fn(DismissReason) + 'static) -> Self {
        Self(Rc::new(handler))
    }

    pub fn call(&self, reason: DismissReason) {
        (self.0)(reason)
    }
}

impl PartialEq for DismissHandler {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for DismissHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DismissHandler").finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub struct OverlayScope {
    id: OverlayScopeId,
    parent: Option<OverlayScopeId>,
    children: Vec<OverlayChild>,
    z_index: i32,
    insertion_order: u64,
}

impl OverlayScope {
    pub fn id(&self) -> OverlayScopeId {
        self.id
    }

    pub fn parent(&self) -> Option<OverlayScopeId> {
        self.parent
    }

    /// Children in back-to-front paint order.
    pub fn children(&self) -> &[OverlayChild] {
        &self.children
    }

    pub fn z_index(&self) -> i32 {
        self.z_index
    }
}

#[derive(Debug)]
pub struct OverlayEntry {
    id: OverlayEntryId,
    scope: OverlayScopeId,
    layer: NodeId,
    on_dismiss: Option<DismissHandler>,
    /// What opened it, if anything: a press there is not outside it.
    trigger: Option<NodeId>,
    z_index: i32,
    insertion_order: u64,
    hit_test: bool,
    modal: bool,
    /// Where the entries of portals written in this one's content are stacked.
    nested: Option<OverlayScopeId>,
    /// It is on its way out: still painted, but no longer there for input.
    closing: bool,
}

impl OverlayEntry {
    pub fn id(&self) -> OverlayEntryId {
        self.id
    }

    pub fn scope(&self) -> OverlayScopeId {
        self.scope
    }

    /// The runtime's host the content is mounted in ([`overlay_layer`]).
    pub fn layer(&self) -> NodeId {
        self.layer
    }

    /// The host that opened it: pressing it is not pressing outside, since
    /// that is how a trigger closes what it opened -- dismissing on the press
    /// would only have the click open it again.
    pub fn trigger(&self) -> Option<NodeId> {
        self.trigger
    }

    /// What to call when the entry should close; see [`DismissReason`].
    pub fn on_dismiss(&self) -> Option<&DismissHandler> {
        self.on_dismiss.as_ref()
    }

    pub fn z_index(&self) -> i32 {
        self.z_index
    }

    pub fn hit_test(&self) -> bool {
        self.hit_test
    }

    pub fn modal(&self) -> bool {
        self.modal
    }

    /// Whether it is closing: painted while its content plays its way out,
    /// but neither hit, nor modal, nor dismissable, nor focusable.
    pub fn closing(&self) -> bool {
        self.closing
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayModelError {
    ScopeNotFound(OverlayScopeId),
    EntryNotFound(OverlayEntryId),
    LayerAlreadyMounted(NodeId),
    CannotRemoveRootScope,
}

/// The overlays of one window: scopes forming nested stacking contexts, and
/// the entries in them, each a Portal's layer (`widgets::overlay`'s
/// `overlay_layer`), the host its content is under. The component tree stays
/// their logical owner; this records their paint order -- the order of the
/// layers under the runtime's overlayer host -- and what they do to input:
/// whether they are hit, whether they block what is below, and how they close.
///
/// Where an entry sits on screen is not recorded here. A Portal with an anchor
/// hands its layer to `ui_runtime::anchor::AnchorSystem` instead.
#[derive(Debug)]
pub struct OverlaySystem {
    root_scope: OverlayScopeId,
    scopes: FxHashMap<OverlayScopeId, OverlayScope>,
    entries: FxHashMap<OverlayEntryId, OverlayEntry>,
    entry_by_layer: FxHashMap<NodeId, OverlayEntryId>,
    /// The scope of each tier used so far, under the root scope.
    tiers: FxHashMap<OverlayTier, OverlayScopeId>,
    next_insertion_order: u64,
}

impl OverlaySystem {
    pub fn new() -> Self {
        let root_scope = OverlayScopeId::next();
        let mut scopes = FxHashMap::default();
        scopes.insert(
            root_scope,
            OverlayScope {
                id: root_scope,
                parent: None,
                children: Vec::new(),
                z_index: 0,
                insertion_order: 0,
            },
        );

        Self {
            root_scope,
            scopes,
            entries: FxHashMap::default(),
            entry_by_layer: FxHashMap::default(),
            tiers: FxHashMap::default(),
            next_insertion_order: 1,
        }
    }

    pub fn root_scope(&self) -> OverlayScopeId {
        self.root_scope
    }

    pub fn scope(&self, id: OverlayScopeId) -> Option<&OverlayScope> {
        self.scopes.get(&id)
    }

    pub fn entry(&self, id: OverlayEntryId) -> Option<&OverlayEntry> {
        self.entries.get(&id)
    }

    pub fn entry_for_layer(&self, layer: NodeId) -> Option<OverlayEntryId> {
        self.entry_by_layer.get(&layer).copied()
    }

    /// The entry whose layer is `layer`.
    pub fn entry_in(&self, layer: NodeId) -> Option<&OverlayEntry> {
        self.entries.get(self.entry_by_layer.get(&layer)?)
    }

    pub fn layers_in_paint_order(&self) -> Vec<NodeId> {
        let mut roots = Vec::with_capacity(self.entries.len());
        self.collect_layers(self.root_scope, &mut roots);
        roots
    }

    pub fn create_scope(
        &mut self,
        parent: OverlayScopeId,
        z_index: i32,
    ) -> Result<OverlayScopeId, OverlayModelError> {
        if !self.scopes.contains_key(&parent) {
            return Err(OverlayModelError::ScopeNotFound(parent));
        }

        let id = OverlayScopeId::next();
        let insertion_order = self.take_insertion_order();
        self.scopes.insert(
            id,
            OverlayScope {
                id,
                parent: Some(parent),
                children: Vec::new(),
                z_index,
                insertion_order,
            },
        );
        self.scopes
            .get_mut(&parent)
            .expect("parent scope was checked")
            .children
            .push(OverlayChild::Scope(id));
        self.sort_scope(parent);
        Ok(id)
    }

    pub fn insert_entry(
        &mut self,
        scope: OverlayScopeId,
        layer: NodeId,
        options: OverlayEntryOptions,
    ) -> Result<OverlayEntryId, OverlayModelError> {
        if !self.scopes.contains_key(&scope) {
            return Err(OverlayModelError::ScopeNotFound(scope));
        }
        if self.entry_by_layer.contains_key(&layer) {
            return Err(OverlayModelError::LayerAlreadyMounted(layer));
        }

        let id = OverlayEntryId::next();
        let insertion_order = self.take_insertion_order();
        self.entries.insert(
            id,
            OverlayEntry {
                id,
                scope,
                layer,
                on_dismiss: None,
                trigger: None,
                closing: false,
                z_index: options.z_index,
                insertion_order,
                hit_test: options.hit_test,
                modal: options.modal,
                nested: None,
            },
        );
        self.entry_by_layer.insert(layer, id);
        self.scopes
            .get_mut(&scope)
            .expect("entry scope was checked")
            .children
            .push(OverlayChild::Entry(id));
        self.sort_scope(scope);
        Ok(id)
    }

    /// The scope of tier `tier`, made the first time it is asked for. Kept
    /// while the window is, empty or not: a tier is a constant of the app.
    pub fn tier_scope(&mut self, tier: OverlayTier) -> OverlayScopeId {
        if let Some(&scope) = self.tiers.get(&tier) {
            return scope;
        }
        let scope = self
            .create_scope(self.root_scope, tier.z_index)
            .expect("the root scope is there");
        self.tiers.insert(tier, scope);
        scope
    }

    /// The scope for what is written in `id`'s content: painted right over the
    /// entry, and under whatever is over it.
    pub fn nested_scope(
        &mut self,
        id: OverlayEntryId,
    ) -> Result<OverlayScopeId, OverlayModelError> {
        let entry = self
            .entries
            .get(&id)
            .ok_or(OverlayModelError::EntryNotFound(id))?;
        if let Some(scope) = entry.nested {
            return Ok(scope);
        }
        let (parent, z_index, order) = (entry.scope, entry.z_index, entry.insertion_order);
        let scope = self.create_scope(parent, z_index)?;
        // Where the entry is in its scope; sorting puts it right after.
        self.scopes
            .get_mut(&scope)
            .expect("scope was created")
            .insertion_order = order;
        self.entries.get_mut(&id).expect("entry was checked").nested = Some(scope);
        self.sort_scope(parent);
        Ok(scope)
    }

    pub fn update_scope_z_index(
        &mut self,
        id: OverlayScopeId,
        z_index: i32,
    ) -> Result<(), OverlayModelError> {
        let scope = self
            .scopes
            .get_mut(&id)
            .ok_or(OverlayModelError::ScopeNotFound(id))?;
        scope.z_index = z_index;
        let parent = scope.parent;
        if let Some(parent) = parent {
            self.sort_scope(parent);
        }
        Ok(())
    }

    pub fn update_entry_options(
        &mut self,
        id: OverlayEntryId,
        options: OverlayEntryOptions,
    ) -> Result<(), OverlayModelError> {
        let entry = self
            .entries
            .get_mut(&id)
            .ok_or(OverlayModelError::EntryNotFound(id))?;
        entry.z_index = options.z_index;
        entry.hit_test = options.hit_test;
        entry.modal = options.modal;
        let (scope, nested) = (entry.scope, entry.nested);
        if let Some(nested) = nested.and_then(|nested| self.scopes.get_mut(&nested)) {
            nested.z_index = options.z_index;
        }
        self.sort_scope(scope);
        Ok(())
    }

    pub fn set_entry_trigger(
        &mut self,
        id: OverlayEntryId,
        trigger: Option<NodeId>,
    ) -> Result<(), OverlayModelError> {
        self.entries
            .get_mut(&id)
            .ok_or(OverlayModelError::EntryNotFound(id))?
            .trigger = trigger;
        Ok(())
    }

    /// Starts closing entry `id`; see [`OverlayEntry::closing`]. There is no
    /// way back: an overlay shown again is another entry.
    pub fn close_entry(&mut self, id: OverlayEntryId) -> Result<(), OverlayModelError> {
        self.entries
            .get_mut(&id)
            .ok_or(OverlayModelError::EntryNotFound(id))?
            .closing = true;
        Ok(())
    }

    pub fn set_entry_dismiss(
        &mut self,
        id: OverlayEntryId,
        on_dismiss: Option<DismissHandler>,
    ) -> Result<(), OverlayModelError> {
        self.entries
            .get_mut(&id)
            .ok_or(OverlayModelError::EntryNotFound(id))?
            .on_dismiss = on_dismiss;
        Ok(())
    }

    /// Removes entry `id` and what is stacked in it, and returns their layers
    /// back to front: those stacked in it, then its own.
    pub fn remove_entry(&mut self, id: OverlayEntryId) -> Result<Vec<NodeId>, OverlayModelError> {
        let mut layers = Vec::new();
        self.remove_entry_into(id, &mut layers)?;
        Ok(layers)
    }

    fn remove_entry_into(
        &mut self,
        id: OverlayEntryId,
        layers: &mut Vec<NodeId>,
    ) -> Result<(), OverlayModelError> {
        let entry = self
            .entries
            .remove(&id)
            .ok_or(OverlayModelError::EntryNotFound(id))?;
        self.entry_by_layer.remove(&entry.layer);
        if let Some(nested) = entry.nested {
            layers.extend(self.remove_scope(nested)?);
        }
        if let Some(scope) = self.scopes.get_mut(&entry.scope) {
            scope
                .children
                .retain(|child| *child != OverlayChild::Entry(id));
        }
        layers.push(entry.layer);
        Ok(())
    }

    /// Removes a complete stacking-context subtree and returns its Portal
    /// layers in back-to-front order.
    pub fn remove_scope(&mut self, id: OverlayScopeId) -> Result<Vec<NodeId>, OverlayModelError> {
        if id == self.root_scope {
            return Err(OverlayModelError::CannotRemoveRootScope);
        }
        let parent = self
            .scopes
            .get(&id)
            .ok_or(OverlayModelError::ScopeNotFound(id))?
            .parent;
        let mut layers = Vec::new();
        self.remove_scope_descendants(id, &mut layers);
        if let Some(parent) = parent.and_then(|parent| self.scopes.get_mut(&parent)) {
            parent
                .children
                .retain(|child| *child != OverlayChild::Scope(id));
        }
        Ok(layers)
    }

    fn remove_scope_descendants(&mut self, id: OverlayScopeId, layers: &mut Vec<NodeId>) {
        let children = self
            .scopes
            .get(&id)
            .map(|scope| scope.children.clone())
            .unwrap_or_default();
        for child in children {
            match child {
                OverlayChild::Scope(scope) => self.remove_scope_descendants(scope, layers),
                OverlayChild::Entry(entry) => {
                    let removed = self.remove_entry_into(entry, layers);
                    debug_assert!(removed.is_ok(), "a scope's child entry is registered");
                }
            }
        }
        self.scopes.remove(&id);
    }

    fn collect_layers(&self, id: OverlayScopeId, roots: &mut Vec<NodeId>) {
        let Some(scope) = invariant!(
            self.scopes.get(&id),
            "collect_layers: overlay scope {id:?} is not registered"
        ) else {
            return;
        };
        for child in &scope.children {
            match *child {
                OverlayChild::Scope(scope) => self.collect_layers(scope, roots),
                OverlayChild::Entry(entry) => roots.push(self.entries[&entry].layer),
            }
        }
    }

    fn take_insertion_order(&mut self) -> u64 {
        let order = self.next_insertion_order;
        self.next_insertion_order = self.next_insertion_order.wrapping_add(1);
        order
    }

    fn sort_scope(&mut self, id: OverlayScopeId) {
        let Some(scope) = invariant!(
            self.scopes.get(&id),
            "sort_scope: overlay scope {id:?} is not registered"
        ) else {
            return;
        };
        let mut children = scope.children.clone();
        children.sort_by_key(|child| match child {
            OverlayChild::Scope(id) => {
                let scope = &self.scopes[id];
                (scope.z_index, scope.insertion_order, 1)
            }
            OverlayChild::Entry(id) => {
                let entry = &self.entries[id];
                (entry.z_index, entry.insertion_order, 0)
            }
        });
        self.scopes
            .get_mut(&id)
            .expect("scope existed while sorting")
            .children = children;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use slotmap::SlotMap;

    #[test]
    fn scopes_and_entries_are_kept_in_stacking_order() {
        let mut overlay = OverlaySystem::new();
        let mut nodes = SlotMap::<NodeId, ()>::with_key();
        let root = overlay.root_scope();
        let front_scope = overlay.create_scope(root, 10).unwrap();
        let back = overlay
            .insert_entry(root, nodes.insert(()), OverlayEntryOptions::default())
            .unwrap();
        let front = overlay
            .insert_entry(
                root,
                nodes.insert(()),
                OverlayEntryOptions {
                    z_index: 10,
                    ..Default::default()
                },
            )
            .unwrap();

        assert_eq!(
            overlay.scope(root).unwrap().children(),
            &[
                OverlayChild::Entry(back),
                OverlayChild::Scope(front_scope),
                OverlayChild::Entry(front),
            ]
        );
    }

    #[test]
    fn removing_a_scope_cleans_up_all_nested_entries() {
        let mut overlay = OverlaySystem::new();
        let mut nodes = SlotMap::<NodeId, ()>::with_key();
        let root = overlay.root_scope();
        let scope = overlay.create_scope(root, 0).unwrap();
        let nested = overlay.create_scope(scope, 0).unwrap();
        let layer = nodes.insert(());
        let entry = overlay
            .insert_entry(nested, layer, OverlayEntryOptions::default())
            .unwrap();

        assert_eq!(overlay.remove_scope(scope).unwrap(), vec![layer]);
        assert!(overlay.scope(scope).is_none());
        assert!(overlay.scope(nested).is_none());
        assert!(overlay.entry(entry).is_none());
        assert!(overlay.scope(root).unwrap().children().is_empty());
    }

    #[test]
    fn removing_an_entry_hands_back_the_layers_stacked_in_it() {
        let mut overlay = OverlaySystem::new();
        let mut nodes = SlotMap::<NodeId, ()>::with_key();
        let root = overlay.root_scope();
        let (outer_layer, inner_layer, innermost_layer) =
            (nodes.insert(()), nodes.insert(()), nodes.insert(()));
        let options = OverlayEntryOptions::default();
        let outer = overlay.insert_entry(root, outer_layer, options).unwrap();
        let in_outer = overlay.nested_scope(outer).unwrap();
        let inner = overlay
            .insert_entry(in_outer, inner_layer, options)
            .unwrap();
        let in_inner = overlay.nested_scope(inner).unwrap();
        let innermost = overlay
            .insert_entry(in_inner, innermost_layer, options)
            .unwrap();

        assert_eq!(
            overlay.remove_entry(outer).unwrap(),
            vec![innermost_layer, inner_layer, outer_layer]
        );
        for entry in [outer, inner, innermost] {
            assert!(overlay.entry(entry).is_none());
        }
        for layer in [outer_layer, inner_layer, innermost_layer] {
            assert_eq!(overlay.entry_for_layer(layer), None);
        }
        assert!(overlay.scope(in_outer).is_none());
        assert!(overlay.scope(in_inner).is_none());
        assert!(overlay.layers_in_paint_order().is_empty());
    }
}
