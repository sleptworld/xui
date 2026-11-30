//! Zero-copy borrowed frame view and subtree-skipping layer walker consumed by
//! render backends (`xui-vello`, `xui-skia`, `MockRenderBackend`).

use xui_interface::{Affine, Bounds, NodeId};

use super::damage::DamageRegion;
use super::world::{
    ClipId, ClipNode, DisplayOp, IsolatedLayer, LayerCacheId, LayerId, PaintPayload, RenderWorld,
};
use super::{ImagePrimitive, Primitive, ShapePrimitive, TextPrimitive, VectorPrimitive};

/// Borrowed, zero-allocation view over [`RenderWorld`] for one frame.
#[derive(Clone, Copy)]
pub struct FrameView<'a> {
    world: &'a RenderWorld,
}

impl<'a> std::fmt::Debug for FrameView<'a> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FrameView")
            .field("frame_number", &self.world.frame_number())
            .field("viewport", &self.world.viewport())
            .field("layer_count", &self.world.layer_order.len())
            .finish()
    }
}

impl<'a> FrameView<'a> {
    #[inline]
    pub(crate) fn new(world: &'a RenderWorld) -> Self {
        Self { world }
    }

    #[inline]
    pub fn frame_number(&self) -> u64 {
        self.world.frame_number()
    }

    #[inline]
    pub fn viewport(&self) -> Bounds {
        self.world.viewport()
    }

    #[inline]
    pub fn root_layer_id(&self) -> LayerId {
        self.world.root_layer()
    }

    #[inline]
    pub fn root_layer(&self) -> &'a IsolatedLayer {
        &self.world.layers[self.world.root_layer()]
    }

    #[inline]
    pub fn layer(&self, id: LayerId) -> Option<&'a IsolatedLayer> {
        self.world.layers.get(id)
    }

    #[inline]
    pub fn layer_of_node(&self, id: NodeId) -> Option<&'a IsolatedLayer> {
        self.world.layer_of_node(id)
    }

    /// Topological pre-order slice of all live layers (`root_layer` first).
    #[inline]
    pub fn layer_ids(&self) -> &'a [LayerId] {
        &self.world.layer_order
    }

    #[inline]
    pub fn layers(
        &self,
    ) -> impl DoubleEndedIterator<Item = &'a IsolatedLayer> + ExactSizeIterator + 'a {
        self.world
            .layer_order
            .iter()
            .map(|&id| &self.world.layers[id])
    }

    #[inline]
    pub fn clip(&self, id: ClipId) -> Option<&'a ClipNode> {
        self.world.clips.get(id)
    }

    #[inline]
    pub fn live_layer_caches(&self) -> &'a [LayerCacheId] {
        &self.world.live_layer_caches
    }

    #[inline]
    pub fn root_damage(&self) -> &'a DamageRegion {
        &self.root_layer().settled_damage
    }

    #[inline]
    pub fn layer_damage(&self, id: LayerId) -> &'a DamageRegion {
        static EMPTY: DamageRegion = DamageRegion::empty_const();
        self.world
            .layers
            .get(id)
            .map_or(&EMPTY, |layer| &layer.settled_damage)
    }

    /// Total number of simplified damage rectangles across all live layers.
    pub fn dirty_region_count(&self) -> usize {
        self.layers().map(|l| l.settled_damage.rects().len()).sum()
    }

    /// Walks `layer_id` in paint order, jumping past entire off-target subtrees
    /// in O(1) whenever `cull_rect` is `Some(rect)`.
    #[inline]
    pub fn walk_layer(&self, layer_id: LayerId, cull_rect: Option<Bounds>) -> LayerWalker<'a> {
        let ops = self
            .world
            .layers
            .get(layer_id)
            .map_or(&[][..], |l| l.ops.as_slice());
        LayerWalker {
            world: self.world,
            ops,
            pc: 0,
            sub_index: 0,
            cull_rect,
            culled_items: 0,
            culled_layers: 0,
        }
    }
}

/// Borrowed primitive reference yielded by [`LayerWalker`].
#[derive(Debug, Clone, Copy)]
pub enum DrawPrimitive<'a> {
    Shape(&'a ShapePrimitive),
    Vector(&'a VectorPrimitive),
    Image(&'a ImagePrimitive),
    Text(&'a TextPrimitive),
}

impl<'a> DrawPrimitive<'a> {
    #[inline]
    fn from_primitive(primitive: &'a Primitive) -> Option<Self> {
        match primitive {
            Primitive::Shape(v) => Some(Self::Shape(v)),
            Primitive::Vector(v) => Some(Self::Vector(v)),
            Primitive::Image(v) => Some(Self::Image(v)),
            Primitive::Text(v) => Some(Self::Text(v)),
            Primitive::Batch(_) => None,
        }
    }
}

/// One resolved draw item yielded by [`LayerWalker`].
#[derive(Debug, Clone, Copy)]
pub struct DrawItem<'a> {
    pub node: NodeId,
    pub transform: Affine,
    /// Unclipped transformed paint bounds in the enclosing layer's space.
    pub world_bounds: Bounds,
    /// Transformed paint bounds intersected with `clip` in the enclosing layer's space.
    pub visible_bounds: Bounds,
    pub clip: Option<ClipId>,
    pub primitive: DrawPrimitive<'a>,
}

/// One step in paint order inside an [`IsolatedLayer`].
#[derive(Debug, Clone, Copy)]
pub enum LayerStep<'a> {
    Draw(DrawItem<'a>),
    Layer(&'a IsolatedLayer),
}

/// Zero-allocation iterator over an [`IsolatedLayer`]'s display ops.
pub struct LayerWalker<'a> {
    world: &'a RenderWorld,
    ops: &'a [DisplayOp],
    pc: usize,
    /// Sub-item cursor inside multi-item `DrawGroup` or `DrawScrollbars`.
    sub_index: usize,
    cull_rect: Option<Bounds>,
    culled_items: usize,
    culled_layers: usize,
}

impl<'a> LayerWalker<'a> {
    /// Number of draw operations skipped by `cull_rect` during traversal.
    #[inline]
    pub fn culled_items(&self) -> usize {
        self.culled_items
    }

    /// Number of isolated child layers skipped by `cull_rect` during traversal.
    #[inline]
    pub fn culled_layers(&self) -> usize {
        self.culled_layers
    }
}

impl<'a> Iterator for LayerWalker<'a> {
    type Item = LayerStep<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        while let Some(&op) = self.ops.get(self.pc) {
            match op {
                DisplayOp::EnterSubtree {
                    node,
                    skip_to,
                    cullable,
                } => {
                    if cullable && let Some(cull) = self.cull_rect {
                        let hits = self
                            .world
                            .nodes
                            .get(node)
                            .and_then(|n| n.settled.subtree_bounds)
                            .is_some_and(|bounds| bounds.intersects(cull));
                        if !hits {
                            let end = (skip_to as usize).min(self.ops.len());
                            for skipped in &self.ops[self.pc + 1..end] {
                                match skipped {
                                    DisplayOp::DrawDecoration(_)
                                    | DisplayOp::DrawGroup { .. }
                                    | DisplayOp::DrawScrollbars(_) => self.culled_items += 1,
                                    DisplayOp::CompositeChild(_) => self.culled_layers += 1,
                                    DisplayOp::EnterSubtree { .. } => {}
                                }
                            }
                            self.pc = end;
                            self.sub_index = 0;
                            continue;
                        }
                    }
                    self.pc += 1;
                }

                DisplayOp::DrawDecoration(node_id) => {
                    self.pc += 1;
                    let Some(node) = self.world.nodes.get(node_id) else {
                        continue;
                    };
                    let Some(dec) = &node.decoration else {
                        continue;
                    };
                    let tf = node.settled.node_transform;
                    let wb = tf.transform_bounds(Primitive::Shape(*dec).paint_bounds());
                    let Some(vis) = clip_bounds_opt(wb, node.settled.clip_bounds) else {
                        continue;
                    };
                    if let Some(cull) = self.cull_rect
                        && !vis.intersects(cull)
                    {
                        self.culled_items += 1;
                        continue;
                    }
                    return Some(LayerStep::Draw(DrawItem {
                        node: node_id,
                        transform: tf,
                        world_bounds: wb,
                        visible_bounds: vis,
                        clip: node.settled.active_clip,
                        primitive: DrawPrimitive::Shape(dec),
                    }));
                }

                DisplayOp::DrawGroup {
                    node: node_id,
                    group_index,
                } => {
                    let Some(node) = self.world.nodes.get(node_id) else {
                        self.pc += 1;
                        self.sub_index = 0;
                        continue;
                    };
                    let Some(group) = node.groups.get(group_index as usize) else {
                        self.pc += 1;
                        self.sub_index = 0;
                        continue;
                    };
                    let base_clip = group.resolved_clip.or(node.settled.active_clip);
                    let base_clip_bounds = base_clip
                        .and_then(|cid| self.world.clips.get(cid))
                        .map(|c| c.world_bounds);
                    let group_tf = group.transform.then(node.settled.node_transform);

                    match &group.payload {
                        PaintPayload::Empty => {
                            self.pc += 1;
                            self.sub_index = 0;
                        }
                        PaintPayload::Single(prim) => {
                            self.pc += 1;
                            self.sub_index = 0;
                            if let Some(step) = self.emit_single(
                                node_id,
                                prim,
                                group_tf,
                                base_clip,
                                base_clip_bounds,
                            ) {
                                return Some(step);
                            }
                        }
                        PaintPayload::List(items) => {
                            while let Some(prim) = items.get(self.sub_index) {
                                self.sub_index += 1;
                                if let Some(step) = self.emit_single(
                                    node_id,
                                    prim,
                                    group_tf,
                                    base_clip,
                                    base_clip_bounds,
                                ) {
                                    return Some(step);
                                }
                            }
                            self.pc += 1;
                            self.sub_index = 0;
                        }
                        PaintPayload::Batch(batch) => {
                            let batch_tf = batch.transform().then(group_tf);
                            let items = batch.content.items();
                            while let Some(item) = items.get(self.sub_index) {
                                let idx = self.sub_index;
                                self.sub_index += 1;
                                let item_clip = group
                                    .batch_item_clips
                                    .get(idx)
                                    .copied()
                                    .flatten()
                                    .or(base_clip);
                                let item_clip_bounds = item_clip
                                    .and_then(|cid| self.world.clips.get(cid))
                                    .map(|c| c.world_bounds);
                                if let Some(step) = self.emit_single(
                                    node_id,
                                    &item.primitive,
                                    batch_tf,
                                    item_clip,
                                    item_clip_bounds,
                                ) {
                                    return Some(step);
                                }
                            }
                            self.pc += 1;
                            self.sub_index = 0;
                        }
                    }
                }

                DisplayOp::DrawScrollbars(node_id) => {
                    let Some(node) = self.world.nodes.get(node_id) else {
                        self.pc += 1;
                        self.sub_index = 0;
                        continue;
                    };
                    let tf = node.settled.node_transform;
                    let clip = node.settled.active_clip;
                    let clip_b = node.settled.clip_bounds;
                    while let Some(bar) = node.scrollbars.get(self.sub_index) {
                        self.sub_index += 1;
                        let wb = tf.transform_bounds(Primitive::Shape(*bar).paint_bounds());
                        let Some(vis) = clip_bounds_opt(wb, clip_b) else {
                            continue;
                        };
                        if let Some(cull) = self.cull_rect
                            && !vis.intersects(cull)
                        {
                            self.culled_items += 1;
                            continue;
                        }
                        return Some(LayerStep::Draw(DrawItem {
                            node: node_id,
                            transform: tf,
                            world_bounds: wb,
                            visible_bounds: vis,
                            clip,
                            primitive: DrawPrimitive::Shape(bar),
                        }));
                    }
                    self.pc += 1;
                    self.sub_index = 0;
                }

                DisplayOp::CompositeChild(child_layer_id) => {
                    self.pc += 1;
                    self.sub_index = 0;
                    let Some(child) = self.world.layers.get(child_layer_id) else {
                        continue;
                    };
                    if !child.placed_visible {
                        continue;
                    }
                    let plain = !child.program_reads_backdrop
                        && !(child.backdrop_isolation == super::BackdropIsolation::Passthrough
                            && child.reads_beneath);
                    if plain && let Some(cull) = self.cull_rect {
                        let vis = child.visual_expansion().apply_to_bounds(child.world_bounds);
                        if !vis.intersects(cull) {
                            self.culled_layers += 1;
                            continue;
                        }
                    }
                    return Some(LayerStep::Layer(child));
                }
            }
        }
        None
    }
}

impl<'a> LayerWalker<'a> {
    #[inline]
    fn emit_single(
        &mut self,
        node: NodeId,
        prim: &'a Primitive,
        transform: Affine,
        clip: Option<ClipId>,
        clip_bounds: Option<Bounds>,
    ) -> Option<LayerStep<'a>> {
        let draw_prim = DrawPrimitive::from_primitive(prim)?;
        let wb = transform.transform_bounds(prim.paint_bounds());
        let vis = clip_bounds_opt(wb, clip_bounds)?;
        if let Some(cull) = self.cull_rect
            && !vis.intersects(cull)
        {
            self.culled_items += 1;
            return None;
        }
        Some(LayerStep::Draw(DrawItem {
            node,
            transform,
            world_bounds: wb,
            visible_bounds: vis,
            clip,
            primitive: draw_prim,
        }))
    }
}

#[inline]
fn clip_bounds_opt(bounds: Bounds, clip: Option<Bounds>) -> Option<Bounds> {
    match clip {
        Some(c) => bounds & c,
        None => Some(bounds),
    }
}
