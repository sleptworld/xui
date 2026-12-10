//! Unified retained render world: single-copy primitive storage, sparse clip
//! and isolated-layer tables, incremental 3-tier tree sync, and push-based
//! damage accumulation.

use std::collections::HashSet;
use std::sync::Arc;

use bitflags::bitflags;
use slotmap::{SecondaryMap, SlotMap, new_key_type};
use smallvec::SmallVec;
use xui_interface::{Affine, Bounds, NodeId, Point};
use xui_render_graph::{CompositeInstance, ExternalResourceKind, SampleExpansion};

use super::damage::{DamagePolicy, DamageRegion};
use super::render_graph::BuiltLayerProgram;
use super::view::FrameView;
use super::{
    BackdropIsolation, BatchPrimitive, CachePolicy, ClipShape, CompositeStyle, ImagePrimitive,
    LayerDescriptor, Primitive, ShapePrimitive, TextPrimitive, VectorPrimitive,
};
use crate::ui_runtime::tree::HostTree;

new_key_type! {
    /// Handle of an isolated compositing layer inside [`RenderWorld`].
    pub struct LayerId;
    /// Handle of a resolved clip node inside [`RenderWorld`].
    pub struct ClipId;
    /// Explicit application-supplied key for [`CachePolicy`] layer caching.
    pub struct LayerCacheKey;
}

/// Stable cache identity of an isolated layer across frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LayerCacheId {
    Explicit(LayerCacheKey),
    Owner(NodeId),
}

/// Errors reported when compiling or validating layer render-graph programs.
#[derive(Debug, Clone, PartialEq)]
pub enum RenderError {
    DuplicateLayerCacheKey(LayerCacheKey),
    RenderGraph {
        node: NodeId,
        error: xui_render_graph::CompileError,
    },
    RenderGraphBinding {
        node: NodeId,
        error: xui_render_graph::BindingError,
    },
}

impl std::fmt::Display for RenderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DuplicateLayerCacheKey(key) => {
                write!(
                    f,
                    "layer cache key {key:?} is used more than once in one scene"
                )
            }
            Self::RenderGraph { node, error } => {
                write!(
                    f,
                    "failed to compile render graph for node {node:?}: {error}"
                )
            }
            Self::RenderGraphBinding { node, error } => {
                write!(f, "failed to bind render graph for node {node:?}: {error}")
            }
        }
    }
}

impl std::error::Error for RenderError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::RenderGraph { error, .. } => Some(error),
            Self::RenderGraphBinding { error, .. } => Some(error),
            Self::DuplicateLayerCacheKey(_) => None,
        }
    }
}

/// One resolved clip node in a layer's clip hierarchy.
#[derive(Debug, Clone)]
pub struct ClipNode {
    pub owner: NodeId,
    pub parent: Option<ClipId>,
    pub clip: ClipShape,
    pub world_transform: Affine,
    pub world_bounds: Bounds,
}

/// Payload of a [`PaintGroup`], kept inline for single-primitive widgets.
#[derive(Debug, Clone, PartialEq)]
pub enum PaintPayload {
    Empty,
    Single(Primitive),
    List(Vec<Primitive>),
    Batch(BatchPrimitive),
}

impl PaintPayload {
    pub fn is_empty(&self) -> bool {
        match self {
            Self::Empty => true,
            Self::Single(_) => false,
            Self::List(items) => items.is_empty(),
            Self::Batch(batch) => batch.content.items().is_empty(),
        }
    }

    pub fn local_paint_bounds(&self) -> Option<Bounds> {
        match self {
            Self::Empty => None,
            Self::Single(prim) => Some(prim.paint_bounds()),
            Self::List(items) => items
                .iter()
                .map(Primitive::paint_bounds)
                .reduce(Bounds::union),
            Self::Batch(batch) => (!batch.content.items().is_empty()).then(|| batch.paint_bounds()),
        }
    }
}

/// One sub-group of widget-emitted primitives, with optional local clip and offset.
#[derive(Debug, Clone)]
pub struct PaintGroup {
    pub clip: Option<ClipShape>,
    pub transform: Affine,
    pub payload: PaintPayload,
    pub(crate) resolved_clip: Option<ClipId>,
    /// One resolved clip per clip of a `Batch` payload, by its index there.
    /// Empty when the batch has no clips.
    pub(crate) batch_clips: Vec<ClipId>,
}

impl PaintGroup {
    fn new(clip: Option<ClipShape>, transform: Affine, payload: PaintPayload) -> Self {
        Self {
            clip,
            transform,
            payload,
            resolved_clip: None,
            batch_clips: Vec::new(),
        }
    }

    fn semantic_eq(&self, other: &Self) -> bool {
        self.clip == other.clip
            && self.transform == other.transform
            && self.payload == other.payload
    }

    /// Paint bounds in the owning node's local space (after `self.transform`
    /// and intersected with `self.clip`, which lives in the owning node's space).
    fn node_local_bounds(&self) -> Option<Bounds> {
        let raw = self.payload.local_paint_bounds()?;
        let transformed = self.transform.transform_bounds(raw);
        match &self.clip {
            Some(clip) => transformed & clip.local_bounds(),
            None => Some(transformed),
        }
    }
}

/// Builder for a clipped/transformed group inside [`PaintSink::group`].
///
/// What it is given stays in order. A batch is a payload of its own, so one
/// among primitives makes several, which share the group's clip and transform.
pub struct PaintGroupBuilder {
    payloads: SmallVec<[PaintPayload; 1]>,
}

impl PaintPayload {
    /// Adds `primitive` after what is held; a batch does not take one.
    fn push(&mut self, primitive: Primitive) {
        *self = match std::mem::replace(self, Self::Empty) {
            Self::Empty => Self::Single(primitive),
            Self::Single(first) => Self::List(vec![first, primitive]),
            Self::List(mut list) => {
                list.push(primitive);
                Self::List(list)
            }
            Self::Batch(_) => unreachable!("a primitive starts a payload after a batch"),
        };
    }
}

impl PaintGroupBuilder {
    #[inline]
    pub fn primitive(&mut self, primitive: Primitive) {
        match (primitive, self.payloads.last_mut()) {
            (Primitive::Batch(batch), _) => self.batch(batch),
            (other, Some(last)) if !matches!(last, PaintPayload::Batch(_)) => last.push(other),
            (other, _) => self.payloads.push(PaintPayload::Single(other)),
        }
    }

    #[inline]
    pub fn shape(&mut self, primitive: ShapePrimitive) {
        self.primitive(Primitive::Shape(primitive));
    }

    #[inline]
    pub fn text(&mut self, primitive: TextPrimitive) {
        self.primitive(Primitive::Text(primitive));
    }

    #[inline]
    pub fn image(&mut self, primitive: ImagePrimitive) {
        self.primitive(Primitive::Image(primitive));
    }

    #[inline]
    pub fn vector(&mut self, primitive: VectorPrimitive) {
        self.primitive(Primitive::Vector(primitive));
    }

    #[inline]
    pub fn batch(&mut self, batch: BatchPrimitive) {
        if !batch.content.items().is_empty() {
            self.payloads.push(PaintPayload::Batch(batch));
        }
    }
}

/// Direct, allocation-free sink widgets write their paint output into.
#[derive(Debug, Default)]
pub struct PaintSink {
    pub(crate) groups: SmallVec<[PaintGroup; 1]>,
}

impl PaintSink {
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn groups(&self) -> &[PaintGroup] {
        &self.groups
    }

    #[inline]
    pub fn primitive(&mut self, primitive: Primitive) {
        if let Primitive::Batch(batch) = primitive {
            self.batch(batch);
            return;
        }
        if let Some(last) = self.groups.last_mut()
            && last.clip.is_none()
            && last.transform == Affine::IDENTITY
            && !matches!(last.payload, PaintPayload::Batch(_))
        {
            last.payload.push(primitive);
            return;
        }
        self.groups.push(PaintGroup::new(
            None,
            Affine::IDENTITY,
            PaintPayload::Single(primitive),
        ));
    }

    #[inline]
    pub fn shape(&mut self, primitive: ShapePrimitive) {
        self.primitive(Primitive::Shape(primitive));
    }

    #[inline]
    pub fn text(&mut self, primitive: TextPrimitive) {
        self.primitive(Primitive::Text(primitive));
    }

    #[inline]
    pub fn image(&mut self, primitive: ImagePrimitive) {
        self.primitive(Primitive::Image(primitive));
    }

    #[inline]
    pub fn vector(&mut self, primitive: VectorPrimitive) {
        self.primitive(Primitive::Vector(primitive));
    }

    #[inline]
    pub fn batch(&mut self, batch: BatchPrimitive) {
        if !batch.content.items().is_empty() {
            self.groups.push(PaintGroup::new(
                None,
                Affine::IDENTITY,
                PaintPayload::Batch(batch),
            ));
        }
    }

    #[inline]
    pub fn group(
        &mut self,
        clip: Option<ClipShape>,
        transform: Affine,
        f: impl FnOnce(&mut PaintGroupBuilder),
    ) {
        let mut builder = PaintGroupBuilder {
            payloads: SmallVec::new(),
        };
        f(&mut builder);
        for payload in builder.payloads {
            self.groups
                .push(PaintGroup::new(clip.clone(), transform, payload));
        }
    }
}

/// Compact display-list instruction inside an [`IsolatedLayer`].
#[derive(Debug, Clone, Copy)]
pub(crate) enum DisplayOp {
    /// Marks the start of `node`'s subtree inside this layer. When `cullable`
    /// is true and `node`'s `subtree_bounds` does not intersect the active cull
    /// rect, the walker jumps straight to `skip_to` in O(1).
    EnterSubtree {
        node: NodeId,
        skip_to: u32,
        cullable: bool,
    },
    DrawDecoration(NodeId),
    DrawGroup {
        node: NodeId,
        group_index: u16,
    },
    DrawScrollbars(NodeId),
    CompositeChild(LayerId),
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ChildLayerOp {
    pub layer: LayerId,
    pub op_index: u32,
}

/// An isolated compositing layer (or the root window layer).
#[derive(Debug)]
pub struct IsolatedLayer {
    pub id: LayerId,
    pub owner: NodeId,
    pub parent: Option<LayerId>,
    pub is_root: bool,
    pub descriptor: LayerDescriptor,
    pub render_program: Option<BuiltLayerProgram>,
    pub composite: CompositeInstance,
    pub dynamic_opacity: Option<f32>,
    pub dynamic_transform: Option<Affine>,
    pub placement_spatial: Affine,
    pub placement_clip: Option<ClipId>,
    /// True when the layer's placed bounds are non-empty after clipping.
    pub placed_visible: bool,
    /// Clipped placement bounds in the parent layer's coordinate space.
    pub world_bounds: Bounds,
    /// Unexpanded content bounds in this layer's own coordinate space.
    pub content_bounds: Bounds,
    /// `content_bounds` expanded by `layer_visual_expansion()`.
    pub render_bounds: Bounds,
    pub cache_id: Option<LayerCacheId>,
    pub cache_policy: CachePolicy,
    pub backdrop_isolation: BackdropIsolation,
    pub effect_version: u64,
    pub program_reads_backdrop: bool,
    /// True when a backdrop reader inside this layer (directly or through a
    /// `Passthrough` child) samples what lies beneath this layer.
    pub reads_beneath: bool,
    pub(crate) settled_placed_bounds: Option<Bounds>,
    pub(crate) ops: Vec<DisplayOp>,
    pub(crate) child_layers: Vec<ChildLayerOp>,
    /// `(paint_slot, rect)` pairs accumulated since the last `acknowledge_frame`.
    pub(crate) unacked_damage: Vec<(u32, Bounds)>,
    /// Final simplified damage region for the current prepared frame.
    pub(crate) settled_damage: DamageRegion,
}

impl IsolatedLayer {
    fn new_root(id: LayerId, owner: NodeId, viewport: Bounds) -> Self {
        Self {
            id,
            owner,
            parent: None,
            is_root: true,
            descriptor: LayerDescriptor {
                backdrop_isolation: BackdropIsolation::Isolate,
                ..LayerDescriptor::default()
            },
            render_program: None,
            composite: CompositeInstance::default(),
            dynamic_opacity: None,
            dynamic_transform: None,
            placement_spatial: Affine::IDENTITY,
            placement_clip: None,
            placed_visible: true,
            world_bounds: viewport,
            content_bounds: Bounds::ZERO,
            render_bounds: viewport,
            cache_id: None,
            cache_policy: CachePolicy::None,
            backdrop_isolation: BackdropIsolation::Isolate,
            effect_version: 0,
            program_reads_backdrop: false,
            reads_beneath: false,
            settled_placed_bounds: Some(viewport),
            ops: Vec::new(),
            child_layers: Vec::new(),
            unacked_damage: Vec::new(),
            settled_damage: DamageRegion::default(),
        }
    }

    #[inline]
    pub fn visual_expansion(&self) -> SampleExpansion {
        self.render_program
            .as_ref()
            .map_or(SampleExpansion::ZERO, |p| {
                p.program().layer_visual_expansion()
            })
    }

    #[inline]
    pub fn backdrop_expansion(&self) -> SampleExpansion {
        self.render_program
            .as_ref()
            .map_or(SampleExpansion::ZERO, |p| {
                p.program().backdrop_input_expansion()
            })
    }

    pub(crate) fn push_damage(&mut self, slot: u32, rect: Bounds) {
        if rect.width() > 0.0 && rect.height() > 0.0 {
            self.unacked_damage.push((slot, rect));
        }
    }
}

bitflags! {
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    struct NodeDirty: u16 {
        const QUEUED          = 1 << 0;
        const TOPOLOGY        = 1 << 1;
        const VISIBILITY      = 1 << 2;
        const TRANSFORM       = 1 << 3;
        const CLIP            = 1 << 4;
        const LAYER_DESC      = 1 << 5;
        const LAYER_COMPOSITE = 1 << 6;
        const DECORATION      = 1 << 7;
        const CONTENT         = 1 << 8;
        const SCROLLBARS      = 1 << 9;
        const PAINT_FULL_NEW  = 1 << 10;

        const PAINT_ANY = Self::DECORATION.bits()
            | Self::CONTENT.bits()
            | Self::SCROLLBARS.bits()
            | Self::PAINT_FULL_NEW.bits();
        const SPATIAL_ANY = Self::TRANSFORM.bits() | Self::CLIP.bits();
        const STRUCTURAL_ANY = Self::TOPOLOGY.bits()
            | Self::VISIBILITY.bits()
            | Self::LAYER_DESC.bits();
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct SettledNode {
    pub drawn: bool,
    pub target_layer: LayerId,
    pub enclosing_layer: LayerId,
    pub paint_slot: u32,
    pub enclosing_slot: u32,
    pub node_transform: Affine,
    pub active_clip: Option<ClipId>,
    pub clip_bounds: Option<Bounds>,
    pub self_bounds: Option<Bounds>,
    pub subtree_bounds: Option<Bounds>,
}

impl SettledNode {
    fn empty(root_layer: LayerId) -> Self {
        Self {
            drawn: false,
            target_layer: root_layer,
            enclosing_layer: root_layer,
            paint_slot: 0,
            enclosing_slot: 0,
            node_transform: Affine::IDENTITY,
            active_clip: None,
            clip_bounds: None,
            self_bounds: None,
            subtree_bounds: None,
        }
    }
}

/// Per-host render state stored densely in [`RenderWorld`].
#[derive(Debug)]
pub struct NodeRender {
    pub visible: bool,
    pub local_transform: Affine,
    pub dynamic_transform: Option<Affine>,
    pub children_transform: Affine,
    pub clip_shape: Option<ClipShape>,
    pub(crate) resolved_clip: Option<ClipId>,
    pub layer_descriptor: Option<LayerDescriptor>,
    pub isolated_layer: Option<LayerId>,
    pub dynamic_composite: Option<(Option<f32>, Option<Affine>)>,
    pub decoration: Option<ShapePrimitive>,
    pub groups: SmallVec<[PaintGroup; 1]>,
    pub scrollbars: SmallVec<[ShapePrimitive; 2]>,

    pub(crate) settled: SettledNode,
    dirty: NodeDirty,
    /// Local-space bounds of newly mutated paint parts (for O(1) in-place paint updates).
    new_paint_damage: SmallVec<[Bounds; 2]>,
}

impl NodeRender {
    fn new(root_layer: LayerId) -> Self {
        Self {
            visible: true,
            local_transform: Affine::IDENTITY,
            dynamic_transform: None,
            children_transform: Affine::IDENTITY,
            clip_shape: None,
            resolved_clip: None,
            layer_descriptor: None,
            isolated_layer: None,
            dynamic_composite: None,
            decoration: None,
            groups: SmallVec::new(),
            scrollbars: SmallVec::new(),
            settled: SettledNode::empty(root_layer),
            dirty: NodeDirty::TOPOLOGY,
            new_paint_damage: SmallVec::new(),
        }
    }

    #[inline]
    fn effective_local_transform(&self) -> Affine {
        match self.dynamic_transform {
            Some(dyn_tf) => dyn_tf.then(self.local_transform),
            None => self.local_transform,
        }
    }
}

/// Single-authority retained render world replacing `RenderScene`,
/// `SceneCompiler`, `CompiledScene`, `FrameBuilder`, `BuiltFrame`, and
/// snapshot-based `DamageTracker`.
pub struct RenderWorld {
    root_node: NodeId,
    root_layer: LayerId,
    viewport: Bounds,
    frame_number: u64,
    pub(crate) nodes: SecondaryMap<NodeId, NodeRender>,
    pub(crate) clips: SlotMap<ClipId, ClipNode>,
    pub(crate) layers: SlotMap<LayerId, IsolatedLayer>,
    /// Topological pre-order of active layers (`root_layer` at index 0).
    pub(crate) layer_order: Vec<LayerId>,
    pub(crate) live_layer_caches: Vec<LayerCacheId>,
    dirty_nodes: Vec<NodeId>,
    needs_structural_sync: bool,
    has_unacked_damage: bool,
    explicit_cache_key_count: usize,
}

impl RenderWorld {
    pub fn new(root_node: NodeId) -> Self {
        let mut layers = SlotMap::with_key();
        let root_layer =
            layers.insert_with_key(|id| IsolatedLayer::new_root(id, root_node, Bounds::ZERO));
        let mut nodes = SecondaryMap::new();
        nodes.insert(root_node, NodeRender::new(root_layer));
        Self {
            root_node,
            root_layer,
            viewport: Bounds::ZERO,
            frame_number: 0,
            nodes,
            clips: SlotMap::with_key(),
            layers,
            layer_order: vec![root_layer],
            live_layer_caches: Vec::new(),
            dirty_nodes: vec![root_node],
            needs_structural_sync: true,
            has_unacked_damage: false,
            explicit_cache_key_count: 0,
        }
    }

    #[inline]
    pub fn root_node(&self) -> NodeId {
        self.root_node
    }

    #[inline]
    pub fn root_layer(&self) -> LayerId {
        self.root_layer
    }

    #[inline]
    pub fn viewport(&self) -> Bounds {
        self.viewport
    }

    #[inline]
    pub fn frame_number(&self) -> u64 {
        self.frame_number
    }

    #[inline]
    pub fn contains_node(&self, id: NodeId) -> bool {
        self.nodes.contains_key(id)
    }

    #[inline]
    pub fn node(&self, id: NodeId) -> Option<&NodeRender> {
        self.nodes.get(id)
    }

    #[inline]
    pub fn layer(&self, id: LayerId) -> Option<&IsolatedLayer> {
        self.layers.get(id)
    }

    #[inline]
    pub fn layer_of_node(&self, id: NodeId) -> Option<&IsolatedLayer> {
        let layer_id = self.nodes.get(id)?.isolated_layer?;
        self.layers.get(layer_id)
    }

    #[inline]
    pub fn clip(&self, id: ClipId) -> Option<&ClipNode> {
        self.clips.get(id)
    }

    /// Borrows the current settled state as a zero-copy [`FrameView`].
    #[inline]
    pub fn view(&self) -> FrameView<'_> {
        FrameView::new(self)
    }

    /// True if mutations or unacknowledged damage await presentation.
    #[inline]
    pub fn is_dirty(&self) -> bool {
        self.frame_number == 0
            || self.needs_structural_sync
            || !self.dirty_nodes.is_empty()
            || self.has_unacked_damage
    }

    fn queue_dirty(&mut self, id: NodeId, flags: NodeDirty) {
        let Some(node) = self.nodes.get_mut(id) else {
            return;
        };
        if flags.intersects(NodeDirty::STRUCTURAL_ANY) {
            self.needs_structural_sync = true;
        }
        let was_queued = node.dirty.contains(NodeDirty::QUEUED);
        node.dirty |= flags | NodeDirty::QUEUED;
        if !was_queued {
            self.dirty_nodes.push(id);
        }
    }

    fn push_layer_damage(&mut self, layer: LayerId, slot: u32, rect: Bounds) {
        if rect.width() <= 0.0 || rect.height() <= 0.0 {
            return;
        }
        if let Some(target) = self.layers.get_mut(layer) {
            target.push_damage(slot, rect);
            self.has_unacked_damage = true;
        }
    }

    /// Damages the whole viewport, though nothing in the scene changed.
    pub(crate) fn damage_viewport(&mut self) {
        self.push_layer_damage(self.root_layer, 0, self.viewport);
    }

    fn push_clipped_settled_local(&mut self, settled: &SettledNode, local_bounds: Bounds) {
        if !settled.drawn {
            return;
        }
        let world = settled.node_transform.transform_bounds(local_bounds);
        let visible = match settled.clip_bounds {
            Some(clip) => world & clip,
            None => Some(world),
        };
        if let Some(rect) = visible {
            self.push_layer_damage(settled.target_layer, settled.paint_slot, rect);
        }
    }

    // --- Lifecycle & Topology Mutations ------------------------------------

    pub fn create_node(&mut self, id: NodeId) {
        if self.nodes.contains_key(id) {
            return;
        }
        let mut render = NodeRender::new(self.root_layer);
        render.dirty.insert(NodeDirty::QUEUED);
        self.nodes.insert(id, render);
        self.dirty_nodes.push(id);
        self.needs_structural_sync = true;
    }

    pub fn mark_topology_changed(&mut self, id: NodeId) {
        self.queue_dirty(id, NodeDirty::TOPOLOGY);
    }

    pub fn notify_children_changed(&mut self) {
        self.needs_structural_sync = true;
    }

    pub fn remove_node(&mut self, id: NodeId) {
        let Some(mut node) = self.nodes.remove(id) else {
            return;
        };
        if let Some(clip_id) = node.resolved_clip.take() {
            self.clips.remove(clip_id);
        }
        for mut group in node.groups.drain(..) {
            if let Some(clip_id) = group.resolved_clip.take() {
                self.clips.remove(clip_id);
            }
            for item_clip in group.batch_clips.drain(..) {
                self.clips.remove(item_clip);
            }
        }
        if let Some(desc) = &node.layer_descriptor
            && desc.cache_key.is_some()
        {
            self.explicit_cache_key_count = self.explicit_cache_key_count.saturating_sub(1);
        }
        if let Some(layer_id) = node.isolated_layer.take() {
            if let Some(layer) = self.layers.remove(layer_id)
                && node.settled.drawn
                && let (Some(parent_layer), Some(placed)) =
                    (layer.parent, layer.settled_placed_bounds)
            {
                self.push_layer_damage(parent_layer, node.settled.enclosing_slot, placed);
            }
        } else if node.settled.drawn
            && let Some(self_bounds) = node.settled.self_bounds
        {
            self.push_layer_damage(
                node.settled.target_layer,
                node.settled.paint_slot,
                self_bounds,
            );
        }
        self.needs_structural_sync = true;
    }

    // --- Spatial, Clip, Visibility & Layer Mutations -----------------------

    pub fn set_visible(&mut self, id: NodeId, visible: bool) {
        let Some(node) = self.nodes.get_mut(id) else {
            return;
        };
        if node.visible == visible {
            return;
        }
        node.visible = visible;
        self.queue_dirty(id, NodeDirty::VISIBILITY);
    }

    pub fn set_local_transform(&mut self, id: NodeId, transform: Affine) {
        let Some(node) = self.nodes.get_mut(id) else {
            return;
        };
        if node.local_transform == transform {
            return;
        }
        node.local_transform = transform;
        self.queue_dirty(id, NodeDirty::TRANSFORM);
    }

    pub fn set_local_origin(&mut self, id: NodeId, origin: Point) {
        self.set_local_transform(id, Affine::translate(origin.x, origin.y));
    }

    pub fn set_dynamic_transform(&mut self, id: NodeId, transform: Option<Affine>) {
        let transform = transform.filter(|tf| *tf != Affine::IDENTITY);
        let Some(node) = self.nodes.get_mut(id) else {
            return;
        };
        if node.dynamic_transform == transform {
            return;
        }
        node.dynamic_transform = transform;
        self.queue_dirty(id, NodeDirty::TRANSFORM);
    }

    pub fn set_scroll_offset(&mut self, id: NodeId, scroll: Point) {
        let children_tf = if scroll == Point::zero() {
            Affine::IDENTITY
        } else {
            Affine::translate(-scroll.x, -scroll.y)
        };
        let Some(node) = self.nodes.get_mut(id) else {
            return;
        };
        if node.children_transform == children_tf {
            return;
        }
        node.children_transform = children_tf;
        self.queue_dirty(id, NodeDirty::TRANSFORM);
    }

    pub fn set_clip(&mut self, id: NodeId, clip: Option<ClipShape>) {
        let Some(node) = self.nodes.get_mut(id) else {
            return;
        };
        if node.clip_shape == clip {
            return;
        }
        if clip.is_none()
            && let Some(clip_id) = node.resolved_clip.take()
        {
            self.clips.remove(clip_id);
        }
        node.clip_shape = clip;
        self.queue_dirty(id, NodeDirty::CLIP);
    }

    pub fn set_layer(&mut self, id: NodeId, descriptor: Option<LayerDescriptor>) {
        let descriptor = descriptor.filter(LayerDescriptor::requires_isolation);
        let Some(node) = self.nodes.get_mut(id) else {
            return;
        };
        if node.layer_descriptor == descriptor {
            return;
        }
        let had_key = node
            .layer_descriptor
            .as_ref()
            .is_some_and(|d| d.cache_key.is_some());
        let has_key = descriptor.as_ref().is_some_and(|d| d.cache_key.is_some());
        if had_key && !has_key {
            self.explicit_cache_key_count = self.explicit_cache_key_count.saturating_sub(1);
        } else if !had_key && has_key {
            self.explicit_cache_key_count += 1;
        }

        // Fast path: updating ONLY dynamic composite values on an already-isolated
        // layer whose bounds, isolation, cache identity, and static graph style
        // all stayed identical.
        if let (Some(old), Some(new), Some(layer_id)) = (
            node.layer_descriptor.as_ref(),
            descriptor.as_ref(),
            node.isolated_layer,
        ) && old.bounds == new.bounds
            && old.cache_key == new.cache_key
            && old.cache_policy == new.cache_policy
            && old.backdrop_isolation == new.backdrop_isolation
            && old.force_offscreen == new.force_offscreen
            && old.has_same_render_graph_style(new)
            && old.render_graph_bindings() == new.render_graph_bindings()
        {
            let new_cloned = new.clone();
            node.layer_descriptor = descriptor;
            if let Some(layer) = self.layers.get_mut(layer_id) {
                layer.descriptor = new_cloned;
            }
            self.queue_dirty(id, NodeDirty::LAYER_COMPOSITE);
            return;
        }

        node.layer_descriptor = descriptor;
        self.queue_dirty(id, NodeDirty::LAYER_DESC);
    }

    pub fn set_layer_composite(&mut self, id: NodeId, composite: CompositeStyle) {
        let Some(mut desc) = self
            .nodes
            .get(id)
            .and_then(|node| node.layer_descriptor.clone())
        else {
            return;
        };
        desc.composite = composite;
        self.set_layer(id, Some(desc));
    }

    pub fn set_dynamic_composite(
        &mut self,
        id: NodeId,
        opacity: Option<f32>,
        transform: Option<Affine>,
    ) {
        let value = if opacity.is_none() && transform.is_none() {
            None
        } else {
            Some((opacity, transform))
        };
        let Some(node) = self.nodes.get_mut(id) else {
            return;
        };
        if node.dynamic_composite == value {
            return;
        }
        node.dynamic_composite = value;
        self.queue_dirty(id, NodeDirty::LAYER_COMPOSITE);
    }

    // --- Paint Mutations (O(1) In-Place Diff + Push Damage) ----------------

    pub fn set_decoration(&mut self, id: NodeId, decoration: Option<ShapePrimitive>) {
        let Some(node) = self.nodes.get(id) else {
            return;
        };
        if node.decoration == decoration {
            return;
        }
        let settled = node.settled;
        let already_dirty = node.dirty.contains(NodeDirty::DECORATION);
        let old_bounds = node
            .decoration
            .as_ref()
            .map(|d| Primitive::Shape(*d).paint_bounds());
        let new_bounds = decoration
            .as_ref()
            .map(|d| Primitive::Shape(*d).paint_bounds());

        if settled.drawn {
            if !already_dirty {
                if let Some(old_b) = old_bounds {
                    self.push_clipped_settled_local(&settled, old_b);
                }
                if let Some(new_b) = new_bounds {
                    self.nodes[id].new_paint_damage.push(new_b);
                }
            } else if let Some(self_b) = settled.self_bounds {
                self.push_layer_damage(settled.target_layer, settled.paint_slot, self_b);
                self.nodes[id].dirty.insert(NodeDirty::PAINT_FULL_NEW);
            }
        }
        self.nodes[id].decoration = decoration;
        self.queue_dirty(id, NodeDirty::DECORATION);
    }

    pub fn set_scrollbars(&mut self, id: NodeId, scrollbars: SmallVec<[ShapePrimitive; 2]>) {
        let Some(node) = self.nodes.get(id) else {
            return;
        };
        if node.scrollbars == scrollbars {
            return;
        }
        let settled = node.settled;
        let already_dirty = node.dirty.contains(NodeDirty::SCROLLBARS);
        if settled.drawn {
            if !already_dirty {
                let mut old_damage: SmallVec<[Bounds; 4]> = SmallVec::new();
                let mut new_damage: SmallVec<[Bounds; 4]> = SmallVec::new();
                let old_bars = &self.nodes[id].scrollbars;
                let max_len = old_bars.len().max(scrollbars.len());
                for i in 0..max_len {
                    match (old_bars.get(i), scrollbars.get(i)) {
                        (Some(a), Some(b)) if a == b => {}
                        (old_item, new_item) => {
                            if let Some(a) = old_item {
                                old_damage.push(Primitive::Shape(*a).paint_bounds());
                            }
                            if let Some(b) = new_item {
                                new_damage.push(Primitive::Shape(*b).paint_bounds());
                            }
                        }
                    }
                }
                for b in old_damage {
                    self.push_clipped_settled_local(&settled, b);
                }
                self.nodes[id].new_paint_damage.extend(new_damage);
            } else if let Some(self_b) = settled.self_bounds {
                self.push_layer_damage(settled.target_layer, settled.paint_slot, self_b);
                self.nodes[id].dirty.insert(NodeDirty::PAINT_FULL_NEW);
            }
        }
        self.nodes[id].scrollbars = scrollbars;
        self.queue_dirty(id, NodeDirty::SCROLLBARS);
    }

    pub fn set_content(&mut self, id: NodeId, mut sink: PaintSink) {
        let Some(node) = self.nodes.get(id) else {
            return;
        };
        if node.groups.len() == sink.groups.len()
            && node
                .groups
                .iter()
                .zip(&sink.groups)
                .all(|(a, b)| a.semantic_eq(b))
        {
            return;
        }

        let settled = node.settled;
        let already_dirty = node.dirty.contains(NodeDirty::CONTENT);
        if settled.drawn {
            if !already_dirty {
                let mut old_local: SmallVec<[Bounds; 4]> = SmallVec::new();
                let mut new_local: SmallVec<[Bounds; 4]> = SmallVec::new();
                diff_paint_groups(
                    &self.nodes[id].groups,
                    &sink.groups,
                    &mut old_local,
                    &mut new_local,
                );
                for b in old_local {
                    self.push_clipped_settled_local(&settled, b);
                }
                self.nodes[id].new_paint_damage.extend(new_local);
            } else if let Some(self_b) = settled.self_bounds {
                self.push_layer_damage(settled.target_layer, settled.paint_slot, self_b);
                self.nodes[id].dirty.insert(NodeDirty::PAINT_FULL_NEW);
            }
        }

        // Reuse existing group ClipIds where possible; free surplus ones.
        let old_groups = std::mem::take(&mut self.nodes[id].groups);
        for (idx, mut old_g) in old_groups.into_iter().enumerate() {
            if let Some(new_g) = sink.groups.get_mut(idx)
                && new_g.clip.is_some()
            {
                new_g.resolved_clip = old_g.resolved_clip.take();
            }
            if let Some(clip_id) = old_g.resolved_clip.take() {
                self.clips.remove(clip_id);
            }
            for item_clip in old_g.batch_clips.drain(..) {
                self.clips.remove(item_clip);
            }
        }
        self.nodes[id].groups = sink.groups;
        self.queue_dirty(id, NodeDirty::CONTENT);
    }

    // --- Frame Settlement & Damage Propagation -----------------------------

    /// Settles any pending scene/paint/spatial changes and returns a zero-copy
    /// [`FrameView`] when something needs presentation, or `Ok(None)` when the
    /// scene is completely clean.
    pub(crate) fn prepare_frame<D>(
        &mut self,
        hosts: &HostTree<D>,
        viewport: Bounds,
        policy: DamagePolicy,
    ) -> Result<Option<FrameView<'_>>, RenderError> {
        let initial_frame = self.frame_number == 0;
        let viewport_changed = self.viewport != viewport;

        if !initial_frame && !viewport_changed && !self.is_dirty() {
            return Ok(None);
        }

        if viewport_changed {
            let old_vp = self.viewport;
            self.viewport = viewport;
            if let Some(root_l) = self.layers.get_mut(self.root_layer) {
                root_l.world_bounds = viewport;
                root_l.render_bounds = viewport;
                root_l.settled_placed_bounds = Some(viewport);
            }
            if !initial_frame {
                self.push_layer_damage(self.root_layer, 0, old_vp);
                self.push_layer_damage(self.root_layer, 0, viewport);
            }
        }

        let dirty_list = std::mem::take(&mut self.dirty_nodes);
        let any_structural = initial_frame
            || self.needs_structural_sync
            || dirty_list.iter().any(|&id| {
                self.nodes
                    .get(id)
                    .is_some_and(|n| n.dirty.intersects(NodeDirty::STRUCTURAL_ANY))
            });
        let any_spatial = dirty_list.iter().any(|&id| {
            self.nodes
                .get(id)
                .is_some_and(|n| n.dirty.intersects(NodeDirty::SPATIAL_ANY))
        });
        let any_layer_composite = dirty_list.iter().any(|&id| {
            self.nodes
                .get(id)
                .is_some_and(|n| n.dirty.contains(NodeDirty::LAYER_COMPOSITE))
        });

        if any_structural {
            // Push old footprints of any live nodes that are moving, hiding,
            // reparenting, or changing layer isolation before rebuilding.
            if !initial_frame {
                for &id in &dirty_list {
                    let Some(node) = self.nodes.get(id) else {
                        continue;
                    };
                    if node
                        .dirty
                        .intersects(NodeDirty::STRUCTURAL_ANY | NodeDirty::SPATIAL_ANY)
                        && node.settled.drawn
                    {
                        self.push_old_subtree_footprint(id);
                    }
                }
            }

            // Ensure layer programs & explicit cache keys are valid before mutating ops.
            let valid = self.sync_isolated_layer_programs(hosts).and_then(|()| {
                if self.explicit_cache_key_count >= 2 {
                    self.validate_explicit_cache_keys(hosts)
                } else {
                    Ok(())
                }
            });
            if let Err(error) = valid {
                // Nothing was synced: what was queued is the next frame's. A
                // node still flagged as queued is not queued again, so one
                // dropped here would never be seen again.
                self.dirty_nodes = dirty_list;
                self.needs_structural_sync = true;
                return Err(error);
            }

            self.rebuild_tree(hosts, initial_frame);
            self.needs_structural_sync = false;
        } else if any_spatial || any_layer_composite {
            self.sync_spatial_and_composite(hosts, &dirty_list);
        } else {
            // Tier 1 Fast Path: O(dirty_nodes) in-place paint update!
            self.sync_paint_only(hosts, &dirty_list);
        }

        // Clear dirty flags on all processed live nodes.
        for id in dirty_list {
            if let Some(node) = self.nodes.get_mut(id) {
                node.dirty = NodeDirty::empty();
                node.new_paint_damage.clear();
            }
        }

        self.settle_all_damage(initial_frame, policy);
        self.frame_number = self.frame_number.wrapping_add(1).max(1);
        self.has_unacked_damage = self
            .layer_order
            .iter()
            .any(|&lid| !self.layers[lid].unacked_damage.is_empty());

        Ok(Some(FrameView::new(self)))
    }

    /// Marks the most recently prepared frame as presented, clearing accumulated
    /// unacknowledged damage.
    pub fn acknowledge_frame(&mut self) {
        for &lid in &self.layer_order {
            if let Some(layer) = self.layers.get_mut(lid) {
                layer.unacked_damage.clear();
            }
        }
        self.has_unacked_damage = false;
    }

    fn push_old_subtree_footprint(&mut self, id: NodeId) {
        let Some(node) = self.nodes.get(id) else {
            return;
        };
        let settled = node.settled;
        if !settled.drawn {
            return;
        }
        if let Some(layer_id) = node.isolated_layer
            && let Some(layer) = self.layers.get(layer_id)
        {
            if let (Some(parent_layer), Some(placed)) = (layer.parent, layer.settled_placed_bounds)
            {
                self.push_layer_damage(parent_layer, settled.enclosing_slot, placed);
            }
            return;
        }
        if let Some(sub_b) = settled.subtree_bounds {
            self.push_layer_damage(settled.target_layer, settled.paint_slot, sub_b);
        }
    }

    fn sync_isolated_layer_programs<D>(&mut self, hosts: &HostTree<D>) -> Result<(), RenderError> {
        let mut stack = vec![self.root_node];
        while let Some(id) = stack.pop() {
            let mut cursor = hosts.link(id).last_child;
            while let Some(child) = cursor {
                stack.push(child);
                cursor = hosts.link(child).prev_sibling;
            }
            if id == self.root_node {
                continue;
            }
            let Some(desc) = self.nodes[id].layer_descriptor.clone() else {
                // Tear down obsolete isolated layer if it lost isolation.
                if let Some(old_lid) = self.nodes[id].isolated_layer.take()
                    && let Some(removed) = self.layers.remove(old_lid)
                    && self.nodes[id].settled.drawn
                    && let (Some(parent_lid), Some(placed)) =
                        (removed.parent, removed.settled_placed_bounds)
                {
                    let slot = self.nodes[id].settled.enclosing_slot;
                    self.push_layer_damage(parent_lid, slot, placed);
                }
                continue;
            };

            let existing_lid = self.nodes[id].isolated_layer;
            let program = match existing_lid.and_then(|lid| self.layers.get(lid)) {
                Some(existing)
                    if existing.descriptor.has_same_render_graph_style(&desc)
                        && existing.render_program.is_some() =>
                {
                    let prev_prog = existing.render_program.as_ref().unwrap();
                    let bindings = desc
                        .render_graph_bindings()
                        .map_err(|error| RenderError::RenderGraphBinding { node: id, error })?;
                    if prev_prog.bindings() == &bindings {
                        prev_prog.clone()
                    } else {
                        xui_render_graph::BoundLayerProgram::new(
                            Arc::clone(prev_prog.program()),
                            bindings,
                        )
                        .map_err(|error| RenderError::RenderGraphBinding { node: id, error })?
                    }
                }
                _ => {
                    let compiled = desc
                        .compile_render_program()
                        .map(Arc::new)
                        .map_err(|error| RenderError::RenderGraph { node: id, error })?;
                    desc.bind_render_program(compiled)
                        .map_err(|error| RenderError::RenderGraphBinding { node: id, error })?
                }
            };

            let reads_backdrop = program
                .program()
                .external_resource(ExternalResourceKind::Backdrop)
                .is_some();
            let cache_id = Some(match desc.cache_key {
                Some(key) => LayerCacheId::Explicit(key),
                None => LayerCacheId::Owner(id),
            });

            if let Some(lid) = existing_lid
                && let Some(layer) = self.layers.get_mut(lid)
            {
                let effect_changed = !layer.descriptor.has_same_render_graph_style(&desc)
                    || layer.backdrop_isolation != desc.backdrop_isolation
                    || layer
                        .render_program
                        .as_ref()
                        .is_none_or(|p| p.bindings() != program.bindings());
                if effect_changed {
                    layer.effect_version = layer.effect_version.wrapping_add(1);
                }
                layer.descriptor = desc.clone();
                layer.render_program = Some(program);
                layer.cache_id = cache_id;
                layer.cache_policy = desc.cache_policy;
                layer.backdrop_isolation = desc.backdrop_isolation;
                layer.program_reads_backdrop = reads_backdrop;
            } else {
                let lid = self.layers.insert_with_key(|lid| IsolatedLayer {
                    id: lid,
                    owner: id,
                    parent: None,
                    is_root: false,
                    descriptor: desc.clone(),
                    render_program: Some(program),
                    composite: desc.composite.render_graph_instance(),
                    dynamic_opacity: None,
                    dynamic_transform: None,
                    placement_spatial: Affine::IDENTITY,
                    placement_clip: None,
                    placed_visible: false,
                    world_bounds: Bounds::ZERO,
                    content_bounds: Bounds::ZERO,
                    render_bounds: Bounds::ZERO,
                    cache_id,
                    cache_policy: desc.cache_policy,
                    backdrop_isolation: desc.backdrop_isolation,
                    effect_version: 1,
                    program_reads_backdrop: reads_backdrop,
                    reads_beneath: false,
                    settled_placed_bounds: None,
                    ops: Vec::new(),
                    child_layers: Vec::new(),
                    unacked_damage: Vec::new(),
                    settled_damage: DamageRegion::default(),
                });
                self.nodes[id].isolated_layer = Some(lid);
            }
        }
        Ok(())
    }

    fn validate_explicit_cache_keys<D>(&self, hosts: &HostTree<D>) -> Result<(), RenderError> {
        let mut seen = HashSet::new();
        for id in hosts.subtree(self.root_node) {
            if let Some(node) = self.nodes.get(id)
                && node.isolated_layer.is_some()
                && let Some(desc) = &node.layer_descriptor
                && let Some(key) = desc.cache_key
                && !seen.insert(key)
            {
                return Err(RenderError::DuplicateLayerCacheKey(key));
            }
        }
        Ok(())
    }

    // --- Tier 3: Full Structural Tree Sync ---------------------------------

    fn rebuild_tree<D>(&mut self, hosts: &HostTree<D>, initial_frame: bool) {
        self.layer_order.clear();
        self.live_layer_caches.clear();
        self.layer_order.push(self.root_layer);
        if let Some(root_l) = self.layers.get_mut(self.root_layer) {
            root_l.ops.clear();
            root_l.child_layers.clear();
            root_l.reads_beneath = false;
        }

        let root_visible = self.nodes[self.root_node].visible;
        if root_visible {
            let out = self.walk_rebuild(
                hosts,
                self.root_node,
                self.root_layer,
                Affine::IDENTITY,
                None,
                initial_frame,
            );
            if let Some(root_l) = self.layers.get_mut(self.root_layer) {
                root_l.content_bounds = out.bounds.unwrap_or(Bounds::ZERO);
                root_l.reads_beneath = out.has_backdrop_reader;
            }
        } else {
            self.mark_subtree_undrawn(hosts, self.root_node);
            if let Some(root_l) = self.layers.get_mut(self.root_layer) {
                root_l.content_bounds = Bounds::ZERO;
            }
        }

        // Propagate `reads_beneath` bottom-up across Passthrough layers.
        self.recompute_reads_beneath();
    }

    fn mark_subtree_undrawn<D>(&mut self, hosts: &HostTree<D>, root: NodeId) {
        for id in hosts.subtree(root) {
            if let Some(node) = self.nodes.get_mut(id) {
                node.settled.drawn = false;
                node.settled.self_bounds = None;
                node.settled.subtree_bounds = None;
                if let Some(lid) = node.isolated_layer
                    && let Some(layer) = self.layers.get_mut(lid)
                {
                    layer.placed_visible = false;
                    layer.settled_placed_bounds = None;
                }
            }
        }
    }

    fn walk_rebuild<D>(
        &mut self,
        hosts: &HostTree<D>,
        id: NodeId,
        enclosing_layer: LayerId,
        incoming_transform: Affine,
        incoming_clip: Option<ClipId>,
        initial_frame: bool,
    ) -> SubtreeWalkOut {
        if !self.nodes[id].visible {
            self.mark_subtree_undrawn(hosts, id);
            return SubtreeWalkOut::EMPTY;
        }

        let was_drawn = self.nodes[id].settled.drawn;
        let was_dirty_structural_or_spatial = self.nodes[id]
            .dirty
            .intersects(NodeDirty::STRUCTURAL_ANY | NodeDirty::SPATIAL_ANY);
        let node_transform = self.nodes[id]
            .effective_local_transform()
            .then(incoming_transform);

        // 1. Resolve this node's own clip in `enclosing_layer`.
        let own_clip = self.resolve_node_clip(id, node_transform, incoming_clip);

        // 2. Check if this node opens an IsolatedLayer (non-root).
        let isolated = if id == self.root_node {
            None
        } else {
            self.nodes[id].isolated_layer
        };

        if let Some(layer_id) = isolated {
            self.layer_order.push(layer_id);
            let cache_info = {
                let layer = &mut self.layers[layer_id];
                layer.parent = Some(enclosing_layer);
                layer.placement_spatial = node_transform;
                layer.placement_clip = own_clip;
                layer.ops.clear();
                layer.child_layers.clear();
                layer.reads_beneath = false;
                (layer.cache_policy, layer.cache_id)
            };
            if cache_info.0 != CachePolicy::None
                && let Some(cid) = cache_info.1
            {
                self.live_layer_caches.push(cid);
            }

            let inner = self.populate_node_contents(
                hosts,
                id,
                layer_id,
                node_transform,
                None,
                initial_frame,
                was_drawn,
                was_dirty_structural_or_spatial,
            );

            // Finalize child layer bounds & composite placement into `enclosing_layer`.
            let (placed_bounds, child_reads_backdrop_or_passthrough) =
                self.finalize_isolated_layer(id, layer_id, inner, initial_frame, was_drawn);

            let enclosing_slot = self.layers[enclosing_layer].ops.len() as u32;
            self.nodes[id].settled.enclosing_layer = enclosing_layer;
            self.nodes[id].settled.enclosing_slot = enclosing_slot;

            if let Some(world_bounds) = placed_bounds {
                self.layers[enclosing_layer]
                    .child_layers
                    .push(ChildLayerOp {
                        layer: layer_id,
                        op_index: enclosing_slot,
                    });
                self.layers[enclosing_layer]
                    .ops
                    .push(DisplayOp::CompositeChild(layer_id));

                let visual = self.layers[layer_id]
                    .visual_expansion()
                    .apply_to_bounds(world_bounds);
                if !initial_frame && (!was_drawn || was_dirty_structural_or_spatial) {
                    self.push_layer_damage(enclosing_layer, enclosing_slot, world_bounds);
                }
                return SubtreeWalkOut {
                    bounds: Some(visual),
                    has_backdrop_reader: child_reads_backdrop_or_passthrough,
                };
            }

            return SubtreeWalkOut {
                bounds: None,
                has_backdrop_reader: child_reads_backdrop_or_passthrough,
            };
        }

        // Inline node inside `enclosing_layer`: wrap in `EnterSubtree` so off-screen
        // or undamaged subtrees jump past all descendants in O(1).
        let enter_idx = self.layers[enclosing_layer].ops.len();
        self.layers[enclosing_layer]
            .ops
            .push(DisplayOp::EnterSubtree {
                node: id,
                skip_to: 0,
                cullable: true,
            });
        self.nodes[id].settled.enclosing_layer = enclosing_layer;
        self.nodes[id].settled.enclosing_slot = enter_idx as u32;

        let out = self.populate_node_contents(
            hosts,
            id,
            enclosing_layer,
            node_transform,
            own_clip,
            initial_frame,
            was_drawn,
            was_dirty_structural_or_spatial,
        );

        let end_idx = self.layers[enclosing_layer].ops.len() as u32;
        if end_idx == (enter_idx as u32) + 1 {
            // Subtree emitted zero draw/layer ops: pop the empty EnterSubtree!
            self.layers[enclosing_layer].ops.pop();
        } else {
            self.layers[enclosing_layer].ops[enter_idx] = DisplayOp::EnterSubtree {
                node: id,
                skip_to: end_idx,
                cullable: !out.has_backdrop_reader,
            };
        }

        out
    }

    #[allow(clippy::too_many_arguments)]
    fn populate_node_contents<D>(
        &mut self,
        hosts: &HostTree<D>,
        id: NodeId,
        target_layer: LayerId,
        node_transform: Affine,
        active_clip: Option<ClipId>,
        initial_frame: bool,
        was_drawn: bool,
        push_full_self: bool,
    ) -> SubtreeWalkOut {
        let clip_bounds = active_clip.map(|cid| self.clips[cid].world_bounds);
        let paint_slot = self.layers[target_layer].ops.len() as u32;

        let self_bounds = self.resolve_node_paint_and_emit_ops(
            id,
            target_layer,
            node_transform,
            active_clip,
            clip_bounds,
            true,
        );

        let children_tf = self.nodes[id].children_transform.then(node_transform);
        let mut subtree_bounds = self_bounds;
        let mut has_backdrop_reader = false;

        let mut cursor = hosts.link(id).first_child;
        while let Some(child) = cursor {
            cursor = hosts.link(child).next_sibling;
            let child_out = self.walk_rebuild(
                hosts,
                child,
                target_layer,
                children_tf,
                active_clip,
                initial_frame,
            );
            subtree_bounds = union_opt(subtree_bounds, child_out.bounds);
            has_backdrop_reader |= child_out.has_backdrop_reader;
        }

        if !self.nodes[id].scrollbars.is_empty() {
            self.layers[target_layer]
                .ops
                .push(DisplayOp::DrawScrollbars(id));
        }

        // Push new paint damage for this node if needed.
        if !initial_frame {
            if !was_drawn
                || push_full_self
                || self.nodes[id].dirty.contains(NodeDirty::PAINT_FULL_NEW)
            {
                if let Some(self_b) = self_bounds {
                    self.push_layer_damage(target_layer, paint_slot, self_b);
                }
            } else if self.nodes[id].dirty.intersects(NodeDirty::PAINT_ANY) {
                let local_rects: SmallVec<[Bounds; 2]> =
                    self.nodes[id].new_paint_damage.iter().copied().collect();
                for local_r in local_rects {
                    let world = node_transform.transform_bounds(local_r);
                    let visible = match clip_bounds {
                        Some(cb) => world & cb,
                        None => Some(world),
                    };
                    if let Some(r) = visible {
                        self.push_layer_damage(target_layer, paint_slot, r);
                    }
                }
            }
        }

        let node = &mut self.nodes[id];
        node.settled.drawn = true;
        node.settled.target_layer = target_layer;
        node.settled.paint_slot = paint_slot;
        node.settled.node_transform = node_transform;
        node.settled.active_clip = active_clip;
        node.settled.clip_bounds = clip_bounds;
        node.settled.self_bounds = self_bounds;
        node.settled.subtree_bounds = subtree_bounds;

        SubtreeWalkOut {
            bounds: subtree_bounds,
            has_backdrop_reader,
        }
    }

    fn finalize_isolated_layer(
        &mut self,
        id: NodeId,
        layer_id: LayerId,
        inner: SubtreeWalkOut,
        initial_frame: bool,
        was_drawn: bool,
    ) -> (Option<Bounds>, bool) {
        let dyn_comp = self.nodes[id].dynamic_composite;
        let placement_clip_bounds = self.layers[layer_id]
            .placement_clip
            .map(|cid| self.clips[cid].world_bounds);

        let layer = &mut self.layers[layer_id];
        let prev_content_bounds = layer.content_bounds;
        let prev_render_bounds = layer.render_bounds;
        let prev_placed_bounds = layer.settled_placed_bounds;
        let prev_composite = layer.composite;

        let desc_bounds = layer
            .descriptor
            .bounds
            .map(|b| layer.placement_spatial.transform_bounds(b));
        let content_bounds = desc_bounds.or(inner.bounds).unwrap_or(Bounds::ZERO);
        let render_bounds = layer.visual_expansion().apply_to_bounds(content_bounds);

        let mut comp_style = layer.descriptor.composite;
        if let Some((dyn_op, dyn_tf)) = dyn_comp {
            if let Some(op) = dyn_op {
                comp_style.opacity = op;
            }
            if let Some(tf) = dyn_tf {
                comp_style.transform = tf;
            }
        }
        let composite = comp_style.render_graph_instance();
        let transformed = composite.transform.transform_bounds(render_bounds);
        let placed_bounds = match placement_clip_bounds {
            Some(clip_b) => transformed & clip_b,
            None => Some(transformed),
        };

        layer.content_bounds = content_bounds;
        layer.render_bounds = render_bounds;
        layer.composite = composite;
        layer.placed_visible = placed_bounds.is_some();
        layer.world_bounds = placed_bounds.unwrap_or(Bounds::ZERO);
        layer.settled_placed_bounds = placed_bounds;
        layer.reads_beneath = inner.has_backdrop_reader;

        let (parent_lid, bubbles_backdrop) = {
            let parent_lid = layer.parent;
            let bubbles_backdrop = layer.program_reads_backdrop
                || (layer.backdrop_isolation == BackdropIsolation::Passthrough
                    && layer.reads_beneath);
            if !initial_frame && (!was_drawn || content_bounds != prev_content_bounds) {
                layer.push_damage(0, prev_render_bounds);
                layer.push_damage(0, render_bounds);
            }
            (parent_lid, bubbles_backdrop)
        };

        if !initial_frame {
            let effect_or_comp_changed = composite != prev_composite
                || render_bounds != prev_render_bounds
                || placed_bounds != prev_placed_bounds
                || self.nodes[id]
                    .dirty
                    .intersects(NodeDirty::LAYER_DESC | NodeDirty::LAYER_COMPOSITE);
            if effect_or_comp_changed && let Some(parent_lid) = parent_lid {
                let slot = self.nodes[id].settled.enclosing_slot;
                if let Some(old_p) = prev_placed_bounds {
                    self.push_layer_damage(parent_lid, slot, old_p);
                }
                if let Some(new_p) = placed_bounds {
                    self.push_layer_damage(parent_lid, slot, new_p);
                }
            }
        }

        (placed_bounds, bubbles_backdrop)
    }

    fn recompute_reads_beneath(&mut self) {
        for &lid in self.layer_order.iter().rev() {
            let mut reads = false;
            let children = self.layers[lid].child_layers.clone();
            for child_op in children {
                let child = &self.layers[child_op.layer];
                if child.program_reads_backdrop
                    || (child.backdrop_isolation == BackdropIsolation::Passthrough
                        && child.reads_beneath)
                {
                    reads = true;
                    break;
                }
            }
            self.layers[lid].reads_beneath = reads;
        }
    }

    // --- Tier 2: Spatial / Clip / Layer-Composite Subtree Sync -------------

    fn sync_spatial_and_composite<D>(&mut self, hosts: &HostTree<D>, dirty_list: &[NodeId]) {
        // 1. Handle pure `LAYER_COMPOSITE` updates on isolated layers (e.g. scrolling
        //    or fading a cached layer without touching its internal nodes!).
        for &id in dirty_list {
            let Some(node) = self.nodes.get(id) else {
                continue;
            };
            if !node.settled.drawn {
                continue;
            }
            if node.dirty.contains(NodeDirty::LAYER_COMPOSITE)
                && !node.dirty.intersects(NodeDirty::SPATIAL_ANY)
                && let Some(lid) = node.isolated_layer
            {
                let dyn_comp = node.dynamic_composite;
                let slot = node.settled.enclosing_slot;
                let placement_clip_bounds = self.layers[lid]
                    .placement_clip
                    .map(|cid| self.clips[cid].world_bounds);
                let (parent_lid, old_placed, new_placed, became_visibility_flip) = {
                    let layer = &mut self.layers[lid];
                    let old_placed = layer.settled_placed_bounds;
                    let mut comp_style = layer.descriptor.composite;
                    if let Some((dyn_op, dyn_tf)) = dyn_comp {
                        if let Some(op) = dyn_op {
                            comp_style.opacity = op;
                        }
                        if let Some(tf) = dyn_tf {
                            comp_style.transform = tf;
                        }
                    }
                    let composite = comp_style.render_graph_instance();
                    let transformed = composite.transform.transform_bounds(layer.render_bounds);
                    let new_placed = match placement_clip_bounds {
                        Some(cb) => transformed & cb,
                        None => Some(transformed),
                    };
                    let vis_flip = old_placed.is_some() != new_placed.is_some();
                    layer.composite = composite;
                    layer.placed_visible = new_placed.is_some();
                    layer.world_bounds = new_placed.unwrap_or(Bounds::ZERO);
                    layer.settled_placed_bounds = new_placed;
                    (layer.parent, old_placed, new_placed, vis_flip)
                };
                if became_visibility_flip {
                    // Placement clipped completely in or out: rebuild parent ops cleanly.
                    self.rebuild_tree(hosts, false);
                    return;
                }
                if let Some(parent_lid) = parent_lid {
                    if let Some(old_p) = old_placed {
                        self.push_layer_damage(parent_lid, slot, old_p);
                    }
                    if let Some(new_p) = new_placed {
                        self.push_layer_damage(parent_lid, slot, new_p);
                        let visual = self.layers[lid].visual_expansion().apply_to_bounds(new_p);
                        if let Some(parent_host) = hosts.parent(id) {
                            self.widen_ancestor_bounds(hosts, parent_host, parent_lid, visual);
                        }
                    }
                }
            }
        }

        // 2. Refresh subtrees rooted at top-most spatial/clip dirty nodes.
        let mut roots: Vec<NodeId> = Vec::new();
        for &id in dirty_list {
            let Some(node) = self.nodes.get(id) else {
                continue;
            };
            if !node.settled.drawn || !node.dirty.intersects(NodeDirty::SPATIAL_ANY) {
                continue;
            }
            let has_spatial_ancestor = hosts.ancestors(id).skip(1).any(|anc| {
                self.nodes
                    .get(anc)
                    .is_some_and(|n| n.dirty.intersects(NodeDirty::SPATIAL_ANY))
            });
            if !has_spatial_ancestor {
                roots.push(id);
            }
        }

        // Handle any standalone paint-only dirty nodes outside `roots`.
        let paint_only: Vec<NodeId> = dirty_list
            .iter()
            .copied()
            .filter(|&id| {
                self.nodes.get(id).is_some_and(|n| {
                    n.settled.drawn
                        && n.dirty.intersects(NodeDirty::PAINT_ANY)
                        && !hosts.ancestors(id).any(|anc| roots.contains(&anc))
                })
            })
            .collect();
        if !paint_only.is_empty() {
            self.sync_paint_only(hosts, &paint_only);
        }

        for root in roots {
            // Push old subtree footprint before refreshing transforms.
            self.push_old_subtree_footprint(root);

            let (enclosing_layer, incoming_tf, incoming_clip) = match hosts.parent(root) {
                Some(parent) => {
                    let p = &self.nodes[parent];
                    (
                        p.settled.target_layer,
                        p.children_transform.then(p.settled.node_transform),
                        p.settled.active_clip,
                    )
                }
                None => (self.root_layer, Affine::IDENTITY, None),
            };

            let mut needs_full_rebuild = false;
            let new_bounds = self.refresh_spatial_subtree(
                hosts,
                root,
                enclosing_layer,
                incoming_tf,
                incoming_clip,
                &mut needs_full_rebuild,
            );
            if needs_full_rebuild {
                self.rebuild_tree(hosts, false);
                return;
            }
            if let Some(b) = new_bounds {
                let slot = self.nodes[root].settled.enclosing_slot;
                self.push_layer_damage(enclosing_layer, slot, b);
                if let Some(parent) = hosts.parent(root) {
                    self.widen_ancestor_bounds(hosts, parent, enclosing_layer, b);
                }
            }
        }
    }

    fn refresh_spatial_subtree<D>(
        &mut self,
        hosts: &HostTree<D>,
        id: NodeId,
        enclosing_layer: LayerId,
        incoming_tf: Affine,
        incoming_clip: Option<ClipId>,
        needs_full_rebuild: &mut bool,
    ) -> Option<Bounds> {
        if !self.nodes[id].visible || !self.nodes[id].settled.drawn {
            return None;
        }
        let had_clip = self.nodes[id].resolved_clip.is_some();
        let wants_clip = self.nodes[id].clip_shape.is_some();
        if had_clip != wants_clip {
            // Adding/removing a host clip changes group/child clip chains; let
            // structural rebuild re-bind cleanly.
            *needs_full_rebuild = true;
            return None;
        }

        let node_tf = self.nodes[id].effective_local_transform().then(incoming_tf);
        let own_clip = self.resolve_node_clip(id, node_tf, incoming_clip);

        if id != self.root_node
            && let Some(layer_id) = self.nodes[id].isolated_layer
        {
            self.layers[layer_id].placement_spatial = node_tf;
            self.layers[layer_id].placement_clip = own_clip;

            let self_bounds =
                self.resolve_node_paint_and_emit_ops(id, layer_id, node_tf, None, None, false);
            let children_tf = self.nodes[id].children_transform.then(node_tf);
            let mut sub_bounds = self_bounds;
            let mut cursor = hosts.link(id).first_child;
            while let Some(child) = cursor {
                cursor = hosts.link(child).next_sibling;
                let cb = self.refresh_spatial_subtree(
                    hosts,
                    child,
                    layer_id,
                    children_tf,
                    None,
                    needs_full_rebuild,
                );
                if *needs_full_rebuild {
                    return None;
                }
                sub_bounds = union_opt(sub_bounds, cb);
            }
            self.nodes[id].settled.node_transform = node_tf;
            self.nodes[id].settled.self_bounds = self_bounds;
            self.nodes[id].settled.subtree_bounds = sub_bounds;

            let (placed, _) = self.finalize_isolated_layer(
                id,
                layer_id,
                SubtreeWalkOut {
                    bounds: sub_bounds,
                    has_backdrop_reader: self.layers[layer_id].reads_beneath,
                },
                false,
                true,
            );
            return placed.map(|p| self.layers[layer_id].visual_expansion().apply_to_bounds(p));
        }

        let had_ops_before = self.nodes[id].settled.subtree_bounds.is_some()
            || self.nodes[id].decoration.is_some()
            || !self.nodes[id].groups.is_empty()
            || !self.nodes[id].scrollbars.is_empty();

        let clip_bounds = own_clip.map(|cid| self.clips[cid].world_bounds);
        let self_bounds = self.resolve_node_paint_and_emit_ops(
            id,
            enclosing_layer,
            node_tf,
            own_clip,
            clip_bounds,
            false,
        );
        // Check if scrollbar op presence changed (e.g. scrolling revealed/hid scrollbars).
        if self.nodes[id].dirty.intersects(NodeDirty::PAINT_ANY) {
            *needs_full_rebuild = true;
            return None;
        }
        let _ = had_ops_before;

        let children_tf = self.nodes[id].children_transform.then(node_tf);
        let mut sub_bounds = self_bounds;
        let mut cursor = hosts.link(id).first_child;
        while let Some(child) = cursor {
            cursor = hosts.link(child).next_sibling;
            let cb = self.refresh_spatial_subtree(
                hosts,
                child,
                enclosing_layer,
                children_tf,
                own_clip,
                needs_full_rebuild,
            );
            if *needs_full_rebuild {
                return None;
            }
            sub_bounds = union_opt(sub_bounds, cb);
        }

        let node = &mut self.nodes[id];
        node.settled.node_transform = node_tf;
        node.settled.active_clip = own_clip;
        node.settled.clip_bounds = clip_bounds;
        node.settled.self_bounds = self_bounds;
        node.settled.subtree_bounds = sub_bounds;
        sub_bounds
    }

    // --- Tier 1: O(dirty_nodes) Paint-Only Sync ----------------------------

    fn sync_paint_only<D>(&mut self, hosts: &HostTree<D>, dirty_list: &[NodeId]) {
        let mut structural_fallback = false;
        for &id in dirty_list {
            let Some(node) = self.nodes.get(id) else {
                continue;
            };
            if !node.settled.drawn {
                continue;
            }
            // Check whether op count for this node could have changed (e.g.
            // decoration toggled None <-> Some, group count changed, or scrollbars
            // toggled empty <-> non-empty). In-place updates where shape/text/batch
            // keeps the same op structure run in O(1)!
            let settled = node.settled;
            let target_layer = settled.target_layer;
            if !self.node_matches_existing_ops(id, target_layer) {
                structural_fallback = true;
                break;
            }

            let self_bounds = self.resolve_node_paint_and_emit_ops(
                id,
                target_layer,
                settled.node_transform,
                settled.active_clip,
                settled.clip_bounds,
                false,
            );

            // Push new paint damage rects.
            if self.nodes[id].dirty.contains(NodeDirty::PAINT_FULL_NEW) {
                if let Some(sb) = self_bounds {
                    self.push_layer_damage(target_layer, settled.paint_slot, sb);
                }
            } else {
                let local_rects: SmallVec<[Bounds; 2]> =
                    self.nodes[id].new_paint_damage.iter().copied().collect();
                for local_r in local_rects {
                    let world = settled.node_transform.transform_bounds(local_r);
                    let visible = match settled.clip_bounds {
                        Some(cb) => world & cb,
                        None => Some(world),
                    };
                    if let Some(r) = visible {
                        self.push_layer_damage(target_layer, settled.paint_slot, r);
                    }
                }
            }

            self.nodes[id].settled.self_bounds = self_bounds;
            if let Some(sb) = self_bounds {
                self.widen_ancestor_bounds(hosts, id, target_layer, sb);
            }

            // If `target_layer` is an off-screen IsolatedLayer with implicit bounds
            // (`descriptor.bounds.is_none()`), check if its content_bounds grew.
            if !self.layers[target_layer].is_root
                && self.layers[target_layer].descriptor.bounds.is_none()
            {
                structural_fallback = true;
                break;
            }
        }

        if structural_fallback {
            self.rebuild_tree(hosts, false);
        }
    }

    /// Verifies that `id`'s current decoration/groups/scrollbars match the
    /// `DisplayOp`s already recorded at `paint_slot` in `target_layer`.
    fn node_matches_existing_ops(&self, id: NodeId, target_layer: LayerId) -> bool {
        let node = &self.nodes[id];
        let ops = &self.layers[target_layer].ops;
        let mut cursor = node.settled.paint_slot as usize;

        if node.decoration.is_some() {
            if !matches!(ops.get(cursor), Some(DisplayOp::DrawDecoration(n)) if *n == id) {
                return false;
            }
            cursor += 1;
        } else if matches!(ops.get(cursor), Some(DisplayOp::DrawDecoration(n)) if *n == id) {
            return false;
        }

        for g_idx in 0..node.groups.len() {
            let expected = g_idx as u16;
            if !matches!(
                ops.get(cursor),
                Some(DisplayOp::DrawGroup { node: n, group_index })
                    if *n == id && *group_index == expected
            ) {
                return false;
            }
            cursor += 1;
        }
        if matches!(ops.get(cursor), Some(DisplayOp::DrawGroup { node: n, .. }) if *n == id) {
            return false;
        }

        // Scrollbars sit at the end of `id`'s EnterSubtree span (or end of layer if `id` owns `target_layer`).
        let end = if node.isolated_layer == Some(target_layer) {
            ops.len()
        } else {
            let enter = node.settled.enclosing_slot as usize;
            match ops.get(enter) {
                Some(DisplayOp::EnterSubtree {
                    node: n, skip_to, ..
                }) if *n == id => *skip_to as usize,
                _ => return false,
            }
        };
        let has_bar_op =
            end > 0 && matches!(ops.get(end - 1), Some(DisplayOp::DrawScrollbars(n)) if *n == id);
        has_bar_op == (!node.scrollbars.is_empty())
    }

    fn widen_ancestor_bounds<D>(
        &mut self,
        hosts: &HostTree<D>,
        start: NodeId,
        layer_id: LayerId,
        bounds: Bounds,
    ) {
        let mut cur = Some(start);
        while let Some(id) = cur {
            let Some(node) = self.nodes.get_mut(id) else {
                break;
            };
            if node.settled.target_layer != layer_id {
                break;
            }
            match node.settled.subtree_bounds {
                Some(existing) if contains_bounds(existing, bounds) => break,
                Some(existing) => node.settled.subtree_bounds = Some(existing.union(bounds)),
                None => node.settled.subtree_bounds = Some(bounds),
            }
            if node.isolated_layer == Some(layer_id) {
                break;
            }
            cur = hosts.parent(id);
        }
    }

    // --- Clip & Paint Bounds Helpers ---------------------------------------

    fn resolve_node_clip(
        &mut self,
        id: NodeId,
        node_transform: Affine,
        parent_clip: Option<ClipId>,
    ) -> Option<ClipId> {
        let Some(shape) = self.nodes[id].clip_shape.clone() else {
            if let Some(old_cid) = self.nodes[id].resolved_clip.take() {
                self.clips.remove(old_cid);
            }
            return parent_clip;
        };
        let previous = self.nodes[id].resolved_clip;
        let cid = self.upsert_clip(previous, id, shape, node_transform, parent_clip);
        self.nodes[id].resolved_clip = Some(cid);
        Some(cid)
    }

    /// Resolves one clip: `shape` placed by `world_transform`, inside
    /// `parent`, its world bounds cut to the parent's. Written into
    /// `previous`'s slot when that is still live, so a clip keeps its id from
    /// frame to frame; inserted otherwise.
    ///
    /// Every clip node is made here -- a node's own clip, a paint group's, and
    /// each clip of a batch -- so they differ only in the parent and transform
    /// their caller picks.
    fn upsert_clip(
        &mut self,
        previous: Option<ClipId>,
        owner: NodeId,
        shape: ClipShape,
        world_transform: Affine,
        parent: Option<ClipId>,
    ) -> ClipId {
        let own = world_transform.transform_bounds(shape.local_bounds());
        let world_bounds = match parent {
            Some(pid) => (self.clips[pid].world_bounds & own).unwrap_or(Bounds::ZERO),
            None => own,
        };
        let node = ClipNode {
            owner,
            parent,
            clip: shape,
            world_transform,
            world_bounds,
        };
        match previous {
            Some(cid) if self.clips.contains_key(cid) => {
                self.clips[cid] = node;
                cid
            }
            _ => self.clips.insert(node),
        }
    }

    fn resolve_node_paint_and_emit_ops(
        &mut self,
        id: NodeId,
        target_layer: LayerId,
        node_transform: Affine,
        active_clip: Option<ClipId>,
        clip_bounds: Option<Bounds>,
        emit_ops: bool,
    ) -> Option<Bounds> {
        let mut self_bounds: Option<Bounds> = None;

        // 1. Decoration
        if let Some(dec) = self.nodes[id].decoration {
            if emit_ops {
                self.layers[target_layer]
                    .ops
                    .push(DisplayOp::DrawDecoration(id));
            }
            let world = node_transform.transform_bounds(Primitive::Shape(dec).paint_bounds());
            let vis = match clip_bounds {
                Some(cb) => world & cb,
                None => Some(world),
            };
            self_bounds = union_opt(self_bounds, vis);
        }

        // 2. Content groups
        let group_count = self.nodes[id].groups.len();
        for g_idx in 0..group_count {
            if emit_ops {
                self.layers[target_layer].ops.push(DisplayOp::DrawGroup {
                    node: id,
                    group_index: g_idx as u16,
                });
            }
            let (g_clip_shape, g_tf) = {
                let g = &self.nodes[id].groups[g_idx];
                (g.clip.clone(), g.transform)
            };

            // Group clip is defined in `node`'s local space (`node_transform`).
            let g_clip_id = match g_clip_shape {
                Some(shape) => {
                    let previous = self.nodes[id].groups[g_idx].resolved_clip;
                    let cid = self.upsert_clip(previous, id, shape, node_transform, active_clip);
                    self.nodes[id].groups[g_idx].resolved_clip = Some(cid);
                    Some(cid)
                }
                None => {
                    if let Some(old_cid) = self.nodes[id].groups[g_idx].resolved_clip.take() {
                        self.clips.remove(old_cid);
                    }
                    active_clip
                }
            };
            let g_clip_bounds = g_clip_id.map(|cid| self.clips[cid].world_bounds);
            let draw_tf = g_tf.then(node_transform);

            // Resolve per-item clips if this group is a Batch with clipped items.
            let maybe_batch = match &self.nodes[id].groups[g_idx].payload {
                PaintPayload::Batch(batch) => Some(batch.clone()),
                _ => None,
            };
            let batch_bounds = if let Some(batch) = maybe_batch {
                let batch_tf = batch.transform().then(draw_tf);
                let content = &batch.content;
                // One clip node per clip of the batch, reused across frames
                // by index; an item points at its clip's node, so items that
                // share a clip share the node too.
                let mut existing =
                    std::mem::take(&mut self.nodes[id].groups[g_idx].batch_clips).into_iter();
                let mut next_clips: Vec<ClipId> = Vec::with_capacity(content.clips().len());
                for clip in content.clips() {
                    let parent = match clip.parent {
                        Some(parent) => Some(next_clips[parent.index()]),
                        None => g_clip_id,
                    };
                    next_clips.push(self.upsert_clip(
                        existing.next(),
                        id,
                        clip.shape.clone(),
                        clip.transform.then(batch_tf),
                        parent,
                    ));
                }
                for leftover in existing {
                    self.clips.remove(leftover);
                }
                let bounds = if next_clips.is_empty() {
                    let wb = draw_tf.transform_bounds(batch.paint_bounds());
                    match g_clip_bounds {
                        Some(cb) => wb & cb,
                        None => Some(wb),
                    }
                } else {
                    content.items().iter().fold(None, |union_b, item| {
                        let eff_clip = item
                            .clip
                            .map(|clip| self.clips[next_clips[clip.index()]].world_bounds)
                            .or(g_clip_bounds);
                        let item_wb = batch_tf.transform_bounds(item.unclipped_bounds());
                        let vis = match eff_clip {
                            Some(cb) => item_wb & cb,
                            None => Some(item_wb),
                        };
                        union_opt(union_b, vis)
                    })
                };
                self.nodes[id].groups[g_idx].batch_clips = next_clips;
                bounds
            } else {
                for leftover in self.nodes[id].groups[g_idx].batch_clips.drain(..) {
                    self.clips.remove(leftover);
                }
                self.nodes[id].groups[g_idx]
                    .payload
                    .local_paint_bounds()
                    .and_then(|raw| {
                        let wb = draw_tf.transform_bounds(raw);
                        match g_clip_bounds {
                            Some(cb) => wb & cb,
                            None => Some(wb),
                        }
                    })
            };

            self_bounds = union_opt(self_bounds, batch_bounds);
        }

        // 3. Scrollbars (drawn after children, but in `node_transform` & `active_clip`).
        for bar in &self.nodes[id].scrollbars {
            let wb = node_transform.transform_bounds(Primitive::Shape(*bar).paint_bounds());
            let vis = match clip_bounds {
                Some(cb) => wb & cb,
                None => Some(wb),
            };
            self_bounds = union_opt(self_bounds, vis);
        }

        self_bounds
    }

    // --- Cross-Layer & Backdrop Damage Settlement --------------------------

    fn settle_all_damage(&mut self, initial_frame: bool, policy: DamagePolicy) {
        if initial_frame {
            for &lid in &self.layer_order {
                let layer = &mut self.layers[lid];
                let rb = layer.render_bounds;
                layer.unacked_damage.clear();
                layer.push_damage(0, rb);
                let mut full = DamageRegion::full(rb);
                full.simplify_with(policy, Some(rb));
                layer.settled_damage = full;
            }
            return;
        }

        // 1. Bottom-up pass: settle each layer's own + child damage, including
        //    same-layer sibling backdrop expansion and Passthrough prefix damage.
        for idx in (0..self.layer_order.len()).rev() {
            let lid = self.layer_order[idx];
            self.settle_single_layer(lid);
        }

        // 2. Simplify every layer's settled damage under `policy`.
        for &lid in &self.layer_order {
            let layer = &mut self.layers[lid];
            let rb = layer.render_bounds;
            layer.settled_damage.simplify_with(policy, Some(rb));
        }
    }

    fn settle_single_layer(&mut self, lid: LayerId) {
        let has_backdrop_children = self.layers[lid].reads_beneath;
        if !has_backdrop_children {
            // Fast path (99% of layers): no child reads backdrop!
            let mut region = DamageRegion::default();
            for &(_, rect) in &self.layers[lid].unacked_damage {
                region.add(rect);
            }
            let child_count = self.layers[lid].child_layers.len();
            for c_idx in 0..child_count {
                let child_lid = self.layers[lid].child_layers[c_idx].layer;
                let child = &self.layers[child_lid];
                if !child.placed_visible || child.settled_damage.is_empty() {
                    continue;
                }
                let tf = child.composite.transform;
                let wb = child.world_bounds;
                let child_dmg = child.settled_damage.clone();
                region.add_transformed(&child_dmg, tf, wb);
            }
            let expansion = self.layers[lid].visual_expansion();
            let rb = self.layers[lid].render_bounds;
            region.expand_sample(expansion, rb);
            self.layers[lid].settled_damage = region;
            return;
        }

        // Order-aware sweep when at least one child reads backdrop (directly or
        // via Passthrough).
        let mut sorted_own = self.layers[lid].unacked_damage.clone();
        sorted_own.sort_by_key(|&(slot, _)| slot);
        let children = self.layers[lid].child_layers.clone();

        let mut own_cursor = 0usize;
        let mut accumulated = DamageRegion::default();

        for child_op in children {
            while let Some(&(slot, rect)) = sorted_own.get(own_cursor) {
                if slot > child_op.op_index {
                    break;
                }
                accumulated.add(rect);
                own_cursor += 1;
            }

            let child_lid = child_op.layer;
            if !self.layers[child_lid].placed_visible {
                continue;
            }

            let mut child_in_parent = DamageRegion::default();
            {
                let child = &self.layers[child_lid];
                if !child.settled_damage.is_empty() {
                    child_in_parent.add_transformed(
                        &child.settled_damage,
                        child.composite.transform,
                        child.world_bounds,
                    );
                }
                if child.program_reads_backdrop && !accumulated.is_empty() {
                    child_in_parent.extend(
                        accumulated.backdrop_damage(child.world_bounds, child.backdrop_expansion()),
                    );
                }
            }

            // Passthrough inherited backdrop damage into nested backdrop readers.
            if self.layers[child_lid].backdrop_isolation == BackdropIsolation::Passthrough
                && self.layers[child_lid].reads_beneath
                && !accumulated.is_empty()
            {
                let inherited_delta = self.propagate_passthrough_backdrop(child_lid, &accumulated);
                if !inherited_delta.is_empty() {
                    let tf = self.layers[child_lid].composite.transform;
                    let wb = self.layers[child_lid].world_bounds;
                    child_in_parent.add_transformed(&inherited_delta, tf, wb);
                }
            }

            accumulated.extend(child_in_parent);
        }

        while let Some(&(_, rect)) = sorted_own.get(own_cursor) {
            accumulated.add(rect);
            own_cursor += 1;
        }

        let expansion = self.layers[lid].visual_expansion();
        let rb = self.layers[lid].render_bounds;
        accumulated.expand_sample(expansion, rb);
        self.layers[lid].settled_damage = accumulated;
    }

    /// Propagates `parent_damage` into `Passthrough` layer `lid`, expanding at
    /// any backdrop-reading descendants, adding the resulting delta to `lid`'s
    /// `settled_damage`, and returning that delta in `lid`'s coordinate space.
    fn propagate_passthrough_backdrop(
        &mut self,
        lid: LayerId,
        parent_damage: &DamageRegion,
    ) -> DamageRegion {
        let incoming = {
            let layer = &self.layers[lid];
            parent_damage.through_prefix_placement(
                layer.composite.transform,
                layer.world_bounds,
                layer.backdrop_expansion(),
                layer.render_bounds,
            )
        };
        if incoming.is_empty() {
            return DamageRegion::default();
        }

        let children = self.layers[lid].child_layers.clone();
        let mut delta = DamageRegion::default();
        let mut running = incoming;

        for child_op in children {
            let child_lid = child_op.layer;
            if !self.layers[child_lid].placed_visible {
                continue;
            }
            if self.layers[child_lid].program_reads_backdrop {
                let wb = self.layers[child_lid].world_bounds;
                let exp = self.layers[child_lid].backdrop_expansion();
                let bd = running.backdrop_damage(wb, exp);
                if !bd.is_empty() {
                    delta.extend(bd.clone());
                    running.extend(bd);
                }
            }
            if self.layers[child_lid].backdrop_isolation == BackdropIsolation::Passthrough
                && self.layers[child_lid].reads_beneath
            {
                let sub_delta = self.propagate_passthrough_backdrop(child_lid, &running);
                if !sub_delta.is_empty() {
                    let tf = self.layers[child_lid].composite.transform;
                    let wb = self.layers[child_lid].world_bounds;
                    let mut transformed = DamageRegion::default();
                    transformed.add_transformed(&sub_delta, tf, wb);
                    delta.extend(transformed.clone());
                    running.extend(transformed);
                }
            }
        }

        if !delta.is_empty() {
            let expansion = self.layers[lid].visual_expansion();
            let rb = self.layers[lid].render_bounds;
            delta.expand_sample(expansion, rb);
            self.layers[lid].settled_damage.extend(delta.clone());
        }
        delta
    }
}

#[derive(Debug, Clone, Copy)]
struct SubtreeWalkOut {
    bounds: Option<Bounds>,
    has_backdrop_reader: bool,
}

impl SubtreeWalkOut {
    const EMPTY: Self = Self {
        bounds: None,
        has_backdrop_reader: false,
    };
}

#[inline]
fn union_opt(a: Option<Bounds>, b: Option<Bounds>) -> Option<Bounds> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.union(b)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

#[inline]
fn contains_bounds(outer: Bounds, inner: Bounds) -> bool {
    outer.min.x <= inner.min.x
        && outer.min.y <= inner.min.y
        && outer.max.x >= inner.max.x
        && outer.max.y >= inner.max.y
}

/// Fine-grained local-space diff between old and new `PaintGroup` slices,
/// including per-item diffing for `Canvas`'s [`BatchPrimitive`].
fn diff_paint_groups(
    old_groups: &[PaintGroup],
    new_groups: &[PaintGroup],
    old_local: &mut SmallVec<[Bounds; 4]>,
    new_local: &mut SmallVec<[Bounds; 4]>,
) {
    let max_len = old_groups.len().max(new_groups.len());
    for i in 0..max_len {
        match (old_groups.get(i), new_groups.get(i)) {
            (Some(a), Some(b))
                if a.clip == b.clip
                    && a.transform == b.transform
                    && let (PaintPayload::Batch(old_b), PaintPayload::Batch(new_b)) =
                        (&a.payload, &b.payload) =>
            {
                if old_b != new_b {
                    diff_batch_items(a, old_b, new_b, old_local, new_local);
                }
            }
            (Some(a), Some(b)) if a.semantic_eq(b) => {}
            (old_item, new_item) => {
                if let Some(a) = old_item
                    && let Some(b) = a.node_local_bounds()
                {
                    old_local.push(b);
                }
                if let Some(b) = new_item
                    && let Some(bounds) = b.node_local_bounds()
                {
                    new_local.push(bounds);
                }
            }
        }
    }
}

fn diff_batch_items(
    group: &PaintGroup,
    old_batch: &BatchPrimitive,
    new_batch: &BatchPrimitive,
    old_local: &mut SmallVec<[Bounds; 4]>,
    new_local: &mut SmallVec<[Bounds; 4]>,
) {
    let group_clip = group.clip.as_ref().map(ClipShape::local_bounds);
    let old_tf = old_batch.transform().then(group.transform);
    let new_tf = new_batch.transform().then(group.transform);
    let origin_moved = old_batch.origin != new_batch.origin;

    if origin_moved && Arc::ptr_eq(&old_batch.content, &new_batch.content) {
        if let Some(b) = clip_opt(
            old_tf.transform_bounds(old_batch.content.paint_bounds()),
            group_clip,
        ) {
            old_local.push(b);
        }
        if let Some(b) = clip_opt(
            new_tf.transform_bounds(new_batch.content.paint_bounds()),
            group_clip,
        ) {
            new_local.push(b);
        }
        return;
    }

    let old_items = old_batch.content.items();
    let new_items = new_batch.content.items();
    // A clip that moved changes what every item under it shows, though the
    // items themselves compare equal.
    let clips_changed = old_batch.content.clips() != new_batch.content.clips();
    let max_len = old_items.len().max(new_items.len());
    for idx in 0..max_len {
        let old_item = old_items.get(idx);
        let new_item = new_items.get(idx);
        if !origin_moved
            && !clips_changed
            && let (Some(a), Some(b)) = (old_item, new_item)
            && a == b
        {
            continue;
        }
        if let Some(a) = old_item {
            let ib = old_batch.content.item_paint_bounds(a);
            if ib.width() > 0.0
                && ib.height() > 0.0
                && let Some(clipped) = clip_opt(old_tf.transform_bounds(ib), group_clip)
            {
                old_local.push(clipped);
            }
        }
        if let Some(b) = new_item {
            let ib = new_batch.content.item_paint_bounds(b);
            if ib.width() > 0.0
                && ib.height() > 0.0
                && let Some(clipped) = clip_opt(new_tf.transform_bounds(ib), group_clip)
            {
                new_local.push(clipped);
            }
        }
    }
}

#[inline]
fn clip_opt(bounds: Bounds, clip: Option<Bounds>) -> Option<Bounds> {
    match clip {
        Some(c) => bounds & c,
        None => Some(bounds),
    }
}

#[cfg(test)]
mod tests {
    use slotmap::KeyData;
    use xui_interface::{Color, ComputedColorStyle};

    use super::*;
    use crate::render::{
        BatchClip, BatchClipId, BatchContent, BatchItem, DrawPrimitive, LayerStep, RenderTree,
        Shape,
    };

    const VIEWPORT: Bounds = Bounds::new(Point::new(0.0, 0.0), Point::new(100.0, 100.0));

    fn square(x: f32, y: f32) -> ShapePrimitive {
        ShapePrimitive {
            bounds: Bounds::from_origin_size((x, y), (10.0, 10.0)),
            shape: Shape::Rect,
            fill: Some(ComputedColorStyle::Solid(Color::BLACK)),
            stroke: None,
            shadow: None,
        }
    }

    fn keyed(key: u64) -> LayerDescriptor {
        LayerDescriptor {
            cache_key: Some(LayerCacheKey::from(KeyData::from_ffi((1 << 32) | key))),
            force_offscreen: true,
            ..LayerDescriptor::default()
        }
    }

    fn batch(origin: Point, clip: Option<Bounds>) -> BatchPrimitive {
        let item = BatchItem::new(Primitive::Shape(square(0.0, 0.0)))
            .with_clip(clip.map(|_| BatchClipId(0)));
        let clips = clip
            .map(|rect| BatchClip {
                shape: ClipShape::Rect(rect),
                transform: Affine::IDENTITY,
                parent: None,
            })
            .into_iter()
            .collect();
        BatchPrimitive::new(
            Arc::new(BatchContent::with_clips(vec![item], clips)),
            origin,
        )
    }

    /// Every shape the root layer draws, where it ends up, in paint order.
    fn drawn(tree: &RenderTree) -> Vec<(Bounds, Option<Bounds>)> {
        let view = tree.view();
        view.walk_layer(view.root_layer_id(), None)
            .filter_map(|step| match step {
                LayerStep::Draw(draw) => match draw.primitive {
                    DrawPrimitive::Shape(shape) => Some((
                        draw.transform.transform_bounds(shape.bounds),
                        draw.clip.map(|id| view.clip(id).unwrap().world_bounds),
                    )),
                    _ => None,
                },
                _ => None,
            })
            .collect()
    }

    /// A frame that cannot be prepared leaves its changes to the next one, and
    /// the nodes it had queued can be queued again.
    #[test]
    fn a_failed_frame_loses_no_change() {
        let mut tree = RenderTree::new();
        let root = tree.root();
        let node = tree.insert_primitive(Primitive::Shape(square(0.0, 0.0)));
        let (a, b) = (tree.insert_layer(keyed(1)), tree.insert_layer(keyed(2)));
        for (layer, x) in [(a, 40.0), (b, 60.0)] {
            let child = tree.insert_primitive(Primitive::Shape(square(x, 40.0)));
            tree.append_child(layer, child);
        }
        for id in [node, a, b] {
            tree.append_child(root, id);
        }
        tree.frame(VIEWPORT).unwrap();

        tree.update_layer_descriptor(b, keyed(1));
        tree.update_primitive(node, Primitive::Shape(square(20.0, 0.0)));
        assert!(matches!(
            tree.frame(VIEWPORT),
            Err(RenderError::DuplicateLayerCacheKey(_))
        ));

        tree.update_layer_descriptor(b, keyed(2));
        let frame = tree.frame(VIEWPORT).unwrap();
        for x in [0.0, 20.0] {
            assert!(
                frame.root_damage().intersects(square(x, 0.0).bounds),
                "the change made before the failure was not damaged at {x}"
            );
        }

        tree.update_primitive(node, Primitive::Shape(square(70.0, 0.0)));
        let frame = tree.frame(VIEWPORT).unwrap();
        for x in [20.0, 70.0] {
            assert!(
                frame.root_damage().intersects(square(x, 0.0).bounds),
                "a change made after the failure was not damaged at {x}"
            );
        }
    }

    /// A group takes primitives and batches in any order and keeps them all,
    /// each with its own transform and clip.
    #[test]
    fn a_group_keeps_batches_and_primitives_in_order() {
        let item_clip = Bounds::from_origin_size((0.0, 0.0), (5.0, 5.0));
        let clip = Bounds::from_origin_size((0.0, 0.0), (90.0, 90.0));
        let mut tree = RenderTree::new();
        let node = tree.insert_group();
        tree.append_child(tree.root(), node);
        tree.paint(node, |sink| {
            sink.group(Some(ClipShape::Rect(clip)), Affine::IDENTITY, |group| {
                group.shape(square(0.0, 0.0));
                group.batch(batch(Point::new(20.0, 0.0), Some(item_clip)));
                group.shape(square(40.0, 0.0));
                group.batch(batch(Point::new(60.0, 0.0), None));
                group.batch(batch(Point::new(80.0, 0.0), None));
            });
        });
        tree.frame(VIEWPORT).unwrap();
        let at = |x| Bounds::from_origin_size((x, 0.0), (10.0, 10.0));
        let drawn = drawn(&tree);
        assert_eq!(
            drawn.iter().map(|(bounds, _)| *bounds).collect::<Vec<_>>(),
            [0.0, 20.0, 40.0, 60.0, 80.0].map(at)
        );
        for (bounds, found) in drawn {
            let found = found.expect("the group's clip");
            let expected = if bounds == at(20.0) {
                Bounds::from_origin_size((20.0, 0.0), (5.0, 5.0))
            } else {
                clip
            };
            assert_eq!(found, expected, "the clip of the shape at {bounds:?}");
        }
    }

    /// Batch clips become one clip node each, chained to their parents and,
    /// at the top, to the group's clip; items under one clip share its node.
    #[test]
    fn batch_clips_chain_into_shared_clip_nodes() {
        let group_clip = Bounds::from_origin_size((0.0, 0.0), (90.0, 90.0));
        let outer = Bounds::from_origin_size((0.0, 0.0), (50.0, 50.0));
        let inner = Bounds::from_origin_size((5.0, 5.0), (10.0, 10.0));
        let clip = |rect, parent| BatchClip {
            shape: ClipShape::Rect(rect),
            transform: Affine::IDENTITY,
            parent,
        };
        let content = BatchContent::with_clips(
            vec![
                BatchItem::new(Primitive::Shape(square(0.0, 0.0))).with_clip(Some(BatchClipId(1))),
                BatchItem::new(Primitive::Shape(square(20.0, 0.0))).with_clip(Some(BatchClipId(0))),
                BatchItem::new(Primitive::Shape(square(30.0, 0.0))).with_clip(Some(BatchClipId(0))),
            ],
            vec![clip(outer, None), clip(inner, Some(BatchClipId(0)))],
        );
        let mut tree = RenderTree::new();
        let node = tree.insert_group();
        tree.append_child(tree.root(), node);
        tree.paint(node, |sink| {
            sink.group(
                Some(ClipShape::Rect(group_clip)),
                Affine::IDENTITY,
                |group| {
                    group.batch(BatchPrimitive::new(Arc::new(content), Point::new(0.0, 0.0)));
                },
            );
        });
        tree.frame(VIEWPORT).unwrap();
        let view = tree.view();
        let clips: Vec<_> = view
            .walk_layer(view.root_layer_id(), None)
            .filter_map(|step| match step {
                LayerStep::Draw(draw) => draw.clip,
                _ => None,
            })
            .collect();
        assert_eq!(clips.len(), 3);
        assert_eq!(clips[1], clips[2], "one clip, one node");
        let inner_node = view.clip(clips[0]).unwrap();
        assert_eq!(inner_node.world_bounds, inner);
        assert_eq!(inner_node.parent, Some(clips[1]));
        let outer_node = view.clip(clips[1]).unwrap();
        assert_eq!(outer_node.world_bounds, outer);
        let group_node = view
            .clip(outer_node.parent.expect("the group's clip"))
            .unwrap();
        assert_eq!(group_node.clip, ClipShape::Rect(group_clip));
    }

    #[test]
    fn multi_batch_groups_diff_changed_layers_per_item() {
        let clip = VIEWPORT;
        let bg = Arc::new(BatchContent::new(vec![BatchItem::new(Primitive::Shape(
            ShapePrimitive {
                bounds: VIEWPORT,
                shape: Shape::Rect,
                fill: Some(ComputedColorStyle::Solid(Color::BLACK)),
                stroke: None,
                shadow: None,
            },
        ))]));
        let overlay = |marker_x: f32| {
            Arc::new(BatchContent::new(vec![
                BatchItem::new(Primitive::Shape(square(0.0, 0.0))),
                BatchItem::new(Primitive::Shape(square(marker_x, 80.0))),
            ]))
        };

        let mut tree = RenderTree::new();
        let node = tree.insert_group();
        tree.append_child(tree.root(), node);
        tree.paint(node, |sink| {
            sink.group(Some(ClipShape::Rect(clip)), Affine::IDENTITY, |group| {
                group.batch(BatchPrimitive::new(bg.clone(), Point::new(0.0, 0.0)));
                group.batch(BatchPrimitive::new(overlay(50.0), Point::new(0.0, 0.0)));
            });
        });
        tree.frame(VIEWPORT).unwrap();

        tree.paint(node, |sink| {
            sink.group(Some(ClipShape::Rect(clip)), Affine::IDENTITY, |group| {
                group.batch(BatchPrimitive::new(bg.clone(), Point::new(0.0, 0.0)));
                group.batch(BatchPrimitive::new(overlay(70.0), Point::new(0.0, 0.0)));
            });
        });
        let frame = tree.frame(VIEWPORT).unwrap();
        let damage = frame.root_damage();

        assert!(damage.intersects(square(50.0, 80.0).bounds));
        assert!(damage.intersects(square(70.0, 80.0).bounds));
        assert!(
            !damage.intersects(Bounds::from_origin_size((20.0, 20.0), (10.0, 10.0))),
            "neither the untouched bottom batch nor the unchanged top item should be damaged"
        );
    }
}
