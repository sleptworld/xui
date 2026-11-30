//! Standalone `HostTree<()> + RenderWorld` builder for headless backend tests
//! and standalone render scenes without spinning up a full `App` / `UiRuntime`.

use xui_interface::{Affine, Bounds, NodeId};

use super::damage::DamagePolicy;
use super::view::FrameView;
use super::world::{PaintSink, RenderError, RenderWorld};
use super::{ClipShape, CompositeStyle, LayerDescriptor, Primitive};
use crate::ui_runtime::tree::{HostTree, NodeAlloc};

/// Lightweight standalone render tree combining topology (`HostTree<()>`) and
/// [`RenderWorld`].
pub struct RenderTree {
    hosts: HostTree<()>,
    root: NodeId,
    world: RenderWorld,
    policy: DamagePolicy,
}

impl Default for RenderTree {
    fn default() -> Self {
        Self::new()
    }
}

impl RenderTree {
    pub fn new() -> Self {
        Self::with_policy(DamagePolicy::default())
    }

    pub fn with_policy(policy: DamagePolicy) -> Self {
        let mut hosts = HostTree::with_ids(NodeAlloc::new(0, 0));
        let root = hosts.insert_with_key(|_| ());
        let world = RenderWorld::new(root);
        Self {
            hosts,
            root,
            world,
            policy,
        }
    }

    #[inline]
    pub fn root(&self) -> NodeId {
        self.root
    }

    #[inline]
    pub fn world(&self) -> &RenderWorld {
        &self.world
    }

    #[inline]
    pub fn world_mut(&mut self) -> &mut RenderWorld {
        &mut self.world
    }

    #[inline]
    pub fn policy(&self) -> DamagePolicy {
        self.policy
    }

    #[inline]
    pub fn set_policy(&mut self, policy: DamagePolicy) {
        self.policy = policy;
    }

    /// Borrows the current settled [`FrameView`] without mutating state.
    #[inline]
    pub fn view(&self) -> FrameView<'_> {
        self.world.view()
    }

    // --- Convenience Node Creation & Linking -------------------------------

    pub fn insert_group(&mut self) -> NodeId {
        let id = self.hosts.insert_with_key(|_| ());
        self.world.create_node(id);
        id
    }

    pub fn insert_transform(&mut self, transform: Affine) -> NodeId {
        let id = self.insert_group();
        self.world.set_local_transform(id, transform);
        id
    }

    pub fn insert_clip(&mut self, shape: ClipShape) -> NodeId {
        let id = self.insert_group();
        self.world.set_clip(id, Some(shape));
        id
    }

    pub fn insert_layer(&mut self, descriptor: LayerDescriptor) -> NodeId {
        let id = self.insert_group();
        self.world.set_layer(id, Some(descriptor));
        id
    }

    pub fn insert_primitive(&mut self, primitive: Primitive) -> NodeId {
        let id = self.insert_group();
        let mut sink = PaintSink::new();
        sink.primitive(primitive);
        self.world.set_content(id, sink);
        id
    }

    pub fn append_child(&mut self, parent: NodeId, child: NodeId) {
        if self.hosts.detach(child).is_some() {
            self.world.notify_children_changed();
        }
        self.hosts.insert(parent, child, None);
        self.world.mark_topology_changed(child);
        self.world.notify_children_changed();
    }

    pub fn insert_child_before(&mut self, parent: NodeId, child: NodeId, before: Option<NodeId>) {
        if self.hosts.detach(child).is_some() {
            self.world.notify_children_changed();
        }
        self.hosts.insert(parent, child, before);
        self.world.mark_topology_changed(child);
        self.world.notify_children_changed();
    }

    pub fn insert_child(&mut self, parent: NodeId, index: usize, child: NodeId) {
        let before = self.hosts.children(parent).nth(index);
        self.insert_child_before(parent, child, before);
    }

    pub fn set_child(&mut self, parent: NodeId, child: Option<NodeId>) {
        let existing: Vec<_> = self.hosts.children(parent).collect();
        for old in existing {
            self.detach(old);
        }
        if let Some(child) = child {
            self.append_child(parent, child);
        }
    }

    pub fn detach(&mut self, child: NodeId) {
        if self.hosts.detach(child).is_some() {
            self.world.mark_topology_changed(child);
            self.world.notify_children_changed();
        }
    }

    pub fn remove_subtree(&mut self, id: NodeId) {
        if id == self.root {
            return;
        }
        if self.hosts.detach(id).is_some() {
            self.world.notify_children_changed();
        }
        let removal: Vec<_> = self.hosts.subtree(id).collect();
        for removed in removal.into_iter().rev() {
            self.world.remove_node(removed);
            self.hosts.remove(removed);
        }
    }

    // --- Convenience In-Place Updates --------------------------------------

    pub fn update_primitive(&mut self, id: NodeId, primitive: Primitive) {
        let mut sink = PaintSink::new();
        sink.primitive(primitive);
        self.world.set_content(id, sink);
    }

    pub fn paint(&mut self, id: NodeId, f: impl FnOnce(&mut PaintSink)) {
        let mut sink = PaintSink::new();
        f(&mut sink);
        self.world.set_content(id, sink);
    }

    pub fn update_transform(&mut self, id: NodeId, transform: Affine) {
        self.world.set_local_transform(id, transform);
    }

    pub fn set_dynamic_transform(&mut self, id: NodeId, transform: Option<Affine>) {
        self.world.set_dynamic_transform(id, transform);
    }

    pub fn update_clip(&mut self, id: NodeId, shape: ClipShape) {
        self.world.set_clip(id, Some(shape));
    }

    pub fn update_layer_descriptor(&mut self, id: NodeId, descriptor: LayerDescriptor) {
        self.world.set_layer(id, Some(descriptor));
    }

    pub fn update_layer_composite(&mut self, id: NodeId, composite: CompositeStyle) {
        self.world.set_layer_composite(id, composite);
    }

    pub fn set_visible(&mut self, id: NodeId, visible: bool) {
        self.world.set_visible(id, visible);
    }

    // --- Frame Settlement --------------------------------------------------

    /// Prepares the next frame for `viewport`, acknowledges it so `settled_damage`
    /// reflects exactly the mutations since the previous `frame()` call, and
    /// returns its zero-copy [`FrameView`].
    pub fn frame(&mut self, viewport: Bounds) -> Result<FrameView<'_>, RenderError> {
        let produced = self
            .world
            .prepare_frame(&self.hosts, viewport, self.policy)?
            .is_some();
        if produced {
            self.world.acknowledge_frame();
        } else {
            // Clear `settled_damage` on every layer so consecutive unchanged
            // `frame()` calls report empty damage!
            for &lid in &self.world.layer_order {
                if let Some(layer) = self.world.layers.get_mut(lid) {
                    layer.settled_damage = super::damage::DamageRegion::default();
                }
            }
        }
        Ok(self.world.view())
    }
}
