//! The paint pass: widget repaint, canvases, and syncing hosts directly into
//! [`RenderWorld`].

use smallvec::SmallVec;

use crate::core::Point;
use crate::render::{ClipShape, CompositeStyle, LayerDescriptor, PaintSink, Shape, ShapePrimitive};
use crate::text::TextHost;
use crate::ui_runtime::scroll::node_scrollbar_parts;
use crate::ui_runtime::state::HostWorkFlags;
use crate::ui_runtime::{NodeView, UiRuntime};
use crate::widgets::roles::{EnvDeps, PreparePaintCx};
use xui_interface::{
    Affine, Bounds, ComputedColorStyle, ComputedStyle, DisplayStyle, NodeId, TextBackend,
    VisibilityStyle,
};

impl UiRuntime {
    #[inline(always)]
    pub(super) fn sync_render_scene(&mut self) {
        self.sync_render_dirty_subtree(self.root);
    }

    fn sync_render_dirty_subtree(&mut self, id: NodeId) {
        let relevant = HostWorkFlags::RENDER;
        let work = self.hosts[id].work;
        let subtree_work = self.hosts[id].subtree_work;
        if !work.intersects(relevant) && !subtree_work.intersects(relevant) {
            return;
        }
        if work.intersects(HostWorkFlags::SCENE) {
            self.sync_host_render_node(id);
        }
        if work.intersects(HostWorkFlags::SYNC_TRANSFORM) {
            self.sync_effective_transform(id);
        }
        let mut cursor = self.hosts.link(id).first_child;
        while let Some(child) = cursor {
            cursor = self.hosts.link(child).next_sibling;
            let child_work = self.hosts[child].work | self.hosts[child].subtree_work;
            if !child_work.intersects(relevant) {
                continue;
            }
            self.sync_render_dirty_subtree(child);
        }
    }

    fn sync_host_render_node(&mut self, id: NodeId) {
        let (local_origin, scroll, needs_scroll, clip_shape, layer_descriptor, visible, scrollbars) = {
            let host = &self.hosts[id];
            let layout = self.layout_tree.node(id);
            let (target, effective) = self.style_system.styles(id);
            let node = NodeView::new(id, host, layout, target, effective);
            let viewport = Bounds::from_origin_size(Point::zero(), layout.layout.size());
            let needs_scroll = effective.scroll.is_scrollable();
            let needs_clip = node.effective_style.paint.clip || needs_scroll;
            let clip_shape =
                needs_clip.then_some(if node.effective_style.paint.border_radius > 0.0 {
                    ClipShape::RoundedRect {
                        rect: viewport,
                        radius: node.effective_style.paint.border_radius,
                    }
                } else {
                    ClipShape::Rect(viewport)
                });

            (
                layout.layout.origin(),
                layout.scroll_offset,
                needs_scroll,
                clip_shape,
                layer_descriptor_from_style(node.effective_style, viewport),
                self.is_node_drawn(id),
                collect_scrollbars(node, viewport),
            )
        };

        let world = &mut self.render_system.world;
        world.set_local_origin(id, local_origin);
        world.set_visible(id, visible);
        world.set_clip(id, clip_shape);
        world.set_layer(id, layer_descriptor);
        world.set_scroll_offset(id, if needs_scroll { scroll } else { Point::zero() });
        world.set_scrollbars(id, scrollbars);
    }

    /// Re-derives `id`'s dynamic paint transform (`style.transform` + anchor offset).
    fn sync_effective_transform(&mut self, id: NodeId) {
        self.stats.transform_syncs += 1;
        let style = self.style_system.effective(id).transform;
        let offset = self.anchor_offset(id);
        if style == xui_interface::TransformStyle::IDENTITY && offset == Point::zero() {
            self.render_system.world.set_dynamic_transform(id, None);
            return;
        }
        let size = self.layout_tree.node(id).layout.size();
        // An anchor translates after the style transform, as if the container
        // had been laid out where the anchor put it.
        let transform = style
            .to_affine(size)
            .then(Affine::translate(offset.x, offset.y));
        self.render_system
            .world
            .set_dynamic_transform(id, Some(transform));
    }

    fn repaint(&mut self, id: NodeId) {
        self.stats.repaint_passes += 1;
        let layout = self.layout_tree.node(id).layout;
        let rect = Bounds::from_zero_size(layout.size());
        let style = self.style_system.effective(id).clone();
        let widget = self.hosts[id].widget.clone();
        let decorates = self.hosts[id]
            .caps
            .intersects(crate::caps::CapMask::DECORATION);

        let decoration = decorates.then(|| build_decoration(rect, &style));
        let mut sink = PaintSink::new();
        widget.render(id, rect, &style, &mut sink);

        self.render_system.world.set_decoration(id, decoration);
        self.render_system.world.set_content(id, sink);
    }

    pub(super) fn repaint_dirty_subtree(&mut self, id: NodeId) {
        let work = self.hosts[id].work;
        let subtree_work = self.hosts[id].subtree_work;
        if !work.intersects(HostWorkFlags::REBUILD_PAINT)
            && !subtree_work.intersects(HostWorkFlags::REBUILD_PAINT)
        {
            return;
        }

        if work.intersects(HostWorkFlags::REBUILD_PAINT) {
            self.repaint(id);
        }

        let mut cursor = self.hosts.link(id).first_child;
        while let Some(child) = cursor {
            cursor = self.hosts.link(child).next_sibling;
            let child_work = self.hosts[child].work | self.hosts[child].subtree_work;
            if !child_work.intersects(HostWorkFlags::REBUILD_PAINT) {
                continue;
            }
            self.repaint_dirty_subtree(child);
        }
    }

    /// Runs the unified post-layout [`PreparePaint`] pass across dirty branches.
    pub(super) fn prepare_dirty_paint<T: TextBackend>(&mut self, measurer: &mut TextHost<T>) {
        let font_epoch = measurer.font_epoch();
        if self.text_font_context.replace(font_epoch) != Some(font_epoch) {
            self.mark_env_dirty(EnvDeps::FONT_EPOCH, HostWorkFlags::PREPARE_PAINT);
        }
        if std::mem::take(&mut self.drawn_set_moved) {
            let woken: Vec<_> = self
                .env_nodes
                .iter()
                .filter_map(|(id, deps)| {
                    (deps.contains(EnvDeps::SUSPENDABLE)
                        && self.hosts[id].widget.is_paint_suspended()
                        && self.is_rendered(id))
                    .then_some(id)
                })
                .collect();
            for id in woken {
                self.mark_work(id, HostWorkFlags::PREPARE_PAINT);
            }
        }
        let root_drawn = is_drawn(self.style_system.effective(self.root));
        self.prepare_paint_subtree(self.root, root_drawn, measurer);
    }

    fn prepare_paint_subtree<T: TextBackend>(
        &mut self,
        id: NodeId,
        node_drawn: bool,
        measurer: &mut TextHost<T>,
    ) {
        let work = self.hosts[id].work;
        let subtree_work = self.hosts[id].subtree_work;
        if !work.contains(HostWorkFlags::PREPARE_PAINT)
            && !subtree_work.contains(HostWorkFlags::PREPARE_PAINT)
        {
            return;
        }
        if work.contains(HostWorkFlags::PREPARE_PAINT) {
            self.prepare_node_paint(id, node_drawn, measurer);
        }
        let mut cursor = self.hosts.link(id).first_child;
        while let Some(child) = cursor {
            cursor = self.hosts.link(child).next_sibling;
            let child_work = self.hosts[child].work | self.hosts[child].subtree_work;
            if !child_work.contains(HostWorkFlags::PREPARE_PAINT) {
                continue;
            }
            let child_drawn = node_drawn && self.is_node_drawn(child);
            self.prepare_paint_subtree(child, child_drawn, measurer);
        }
    }

    fn prepare_node_paint<T: TextBackend>(
        &mut self,
        id: NodeId,
        drawn: bool,
        measurer: &mut TextHost<T>,
    ) {
        let suspendable = self
            .env_nodes
            .get(id)
            .is_some_and(|deps| deps.contains(EnvDeps::SUSPENDABLE));
        if !drawn && suspendable {
            self.nodes_wanting_frame.remove(id);
            self.hosts[id].widget.suspend_paint();
            return;
        }

        let bounds = Bounds::from_zero_size(self.layout_tree.node(id).layout.size());
        let style = self.style_system.effective(id).clone();
        let theme = self.theme.clone();
        let scale_factor = self.scale_factor;
        let frame_time = self.frame_time;
        let gpu_context = self.gpu_context.clone();
        let widget = self.hosts[id].widget.clone();

        let outcome = widget.prepare_paint(PreparePaintCx {
            node_id: id,
            bounds,
            style: &style,
            theme: &theme,
            scale_factor,
            frame_time,
            gpu: gpu_context.as_ref(),
            measurer,
        });

        if outcome.wants_next_frame {
            self.nodes_wanting_frame
                .insert(id, HostWorkFlags::PREPARE_PAINT);
        } else {
            self.nodes_wanting_frame.remove(id);
        }
        if let Some((before, after)) = outcome.clamped_scroll {
            self.publish_scroll_metrics(id);
            self.interaction_system
                .record_clamped_scroll(id, before, after);
        }
        if outcome.repaint {
            self.mark_work(id, HostWorkFlags::REBUILD_PAINT);
        }
    }
}

/// Whether a node is drawn at all: neither hidden nor out of layout.
pub(super) fn is_drawn(style: &ComputedStyle) -> bool {
    style.paint.visibility == VisibilityStyle::Visible
        && style.layout.display == DisplayStyle::Visible
}

fn layer_descriptor_from_style(style: &ComputedStyle, bounds: Bounds) -> Option<LayerDescriptor> {
    let descriptor = LayerDescriptor {
        bounds: Some(bounds),
        backdrop_style: style.effect.backdrop.clone(),
        effects: style.effect.effects.clone(),
        composite: CompositeStyle {
            opacity: style.effect.opacity.clamp(0.0, 1.0),
            ..Default::default()
        },
        ..Default::default()
    };

    descriptor.requires_isolation().then_some(descriptor)
}

fn collect_scrollbars(node: NodeView<'_>, rect: Bounds) -> SmallVec<[ShapePrimitive; 2]> {
    let scroll = node.effective_style.scroll;
    let scrollbar = scroll.scrollbar;
    let parts = node_scrollbar_parts(node, rect);
    let mut out = SmallVec::new();
    for part in parts.into_iter().flatten() {
        if let Some(prim) =
            scrollbar_part_primitive(part.track, scrollbar.track_color, scrollbar.radius)
        {
            out.push(prim);
        }
        if let Some(thumb) = part.thumb
            && let Some(prim) =
                scrollbar_part_primitive(thumb, scrollbar.thumb_color, scrollbar.radius)
        {
            out.push(prim);
        }
    }
    out
}

fn scrollbar_part_primitive(
    rect: Bounds,
    color: ComputedColorStyle,
    radius: f32,
) -> Option<ShapePrimitive> {
    if rect.width() <= 0.0 || rect.height() <= 0.0 || !color.is_visible() {
        return None;
    }
    let shape = if radius > 0.0 {
        Shape::RoundedRect(radius)
    } else {
        Shape::Rect
    };
    Some(ShapePrimitive {
        bounds: rect,
        shape,
        fill: Some(color),
        stroke: None,
        shadow: None,
    })
}

fn build_decoration(rect: Bounds, style: &ComputedStyle) -> ShapePrimitive {
    let paint = style.paint;
    let shape = if paint.border_radius > 0.0 {
        Shape::RoundedRect(paint.border_radius)
    } else {
        Shape::Rect
    };
    ShapePrimitive {
        bounds: rect,
        shape,
        fill: Some(paint.background),
        stroke: paint.stroke,
        shadow: paint.shadow,
    }
}
