//! The per-frame walk over [`FrameView`]: image preparation, then recursive
//! layer and item drawing with O(1) subtree culling.

use skia_safe::{Canvas, Surface};
use xui_core::render::{BackdropIsolation, ClipId, DrawPrimitive, FrameView, LayerId, LayerStep};
use xui_core::text::TextHost;
use xui_interface::{Affine, Bounds, Color, ImageTransform, TextBackend};
use xui_render_graph::LayerProgramEntry;

use super::{
    SkiaBackend,
    convert::sk_matrix,
    image::{CachedSourceImage, RasterImage, image_bytes, make_image},
    paint::sk_color,
    surface::{configure_canvas, damage_region},
    vector::{apply_clip_shape, draw_shape, draw_vector},
};
use crate::{
    SkiaBackendError,
    cache::{Acquired, SurfaceLease},
    damage::DamageRegion,
};

impl<T: TextBackend> SkiaBackend<T> {
    /// Walks every layer once to upload any newly changed `ImagePrimitive` pixels.
    fn prepare_frame_images(&mut self, frame: &FrameView<'_>) -> Result<(), SkiaBackendError> {
        for &layer_id in frame.layer_ids() {
            for step in frame.walk_layer(layer_id, None) {
                if let LayerStep::Draw(draw) = step
                    && let DrawPrimitive::Image(image) = draw.primitive
                {
                    self.prepare_image(image)?;
                }
            }
        }
        Ok(())
    }

    /// Uploads a primitive's pixels if the cache does not already hold them.
    pub(super) fn prepare_image(
        &mut self,
        primitive: &xui_core::render::ImagePrimitive,
    ) -> Result<(), SkiaBackendError> {
        if primitive.data.size.width == 0 || primitive.data.size.height == 0 {
            return Ok(());
        }
        let stale = self
            .source_images
            .get(&primitive.image)
            .is_none_or(|cached| cached.data_id != primitive.data.id().raw());
        if stale {
            self.source_images.insert(
                primitive.image.clone(),
                CachedSourceImage {
                    data_id: primitive.data.id().raw(),
                    image: make_image(&primitive.data, ImageTransform::default())?,
                    bytes: image_bytes(&primitive.data),
                },
            );
        }
        Ok(())
    }

    pub(super) fn draw_frame(
        &mut self,
        surface: &mut Surface,
        frame: &FrameView<'_>,
        damage: &DamageRegion,
        text: &mut TextHost<T>,
    ) -> Result<(), SkiaBackendError> {
        self.prepare_frame_images(frame)?;
        let viewport =
            Bounds::from_zero_size(self.frame_size_px().to_f32().unwrap() / self.scale_factor);
        if !damage.is_empty() {
            self.redraw_layer_region(
                surface,
                viewport,
                frame,
                frame.root_layer_id(),
                None,
                damage,
                self.options.clear_color,
                text,
            )?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn redraw_layer_region(
        &mut self,
        target: &mut Surface,
        target_bounds: Bounds,
        frame: &FrameView<'_>,
        layer_id: LayerId,
        inherited_backdrop: Option<&RasterImage>,
        damage: &DamageRegion,
        clear_color: Color,
        text: &mut TextHost<T>,
    ) -> Result<(), SkiaBackendError> {
        let region = damage_region(target, target_bounds, self.scale_factor, damage);
        if region.is_empty() {
            return Ok(());
        }
        let canvas = target.canvas();
        let save = canvas.save();
        canvas.reset_matrix();
        canvas.clip_region(&region, None);
        canvas.clear(sk_color(clear_color));
        self.draw_layer(
            target,
            target_bounds,
            frame,
            layer_id,
            inherited_backdrop,
            damage,
            text,
        )?;
        target.canvas().restore_to_count(save);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_layer(
        &mut self,
        target: &mut Surface,
        target_bounds: Bounds,
        frame: &FrameView<'_>,
        layer_id: LayerId,
        inherited_backdrop: Option<&RasterImage>,
        damage: &DamageRegion,
        text: &mut TextHost<T>,
    ) -> Result<(), SkiaBackendError> {
        if frame.layer(layer_id).is_none() {
            return Err(SkiaBackendError::InvalidFrame(format!(
                "missing layer {layer_id:?}"
            )));
        }
        self.frame_stats.layer_draws += 1;
        let cull = self.options.optimizations.cull;
        let cull_envelope = cull.then(|| damage.bounds()).flatten();

        let mut walker = frame.walk_layer(layer_id, cull_envelope);
        while let Some(step) = walker.next() {
            match step {
                LayerStep::Draw(draw) => {
                    if cull && !damage.intersects(draw.visible_bounds) {
                        self.frame_stats.items_culled += 1;
                        continue;
                    }
                    self.frame_stats.primitive_draws += 1;
                    let canvas = target.canvas();
                    let save = canvas.save();
                    configure_canvas(canvas, target_bounds, self.scale_factor);
                    self.apply_clip_chain(canvas, frame, draw.clip, Affine::IDENTITY)?;
                    let transform = draw.transform;
                    match draw.primitive {
                        DrawPrimitive::Shape(value) => {
                            draw_shape(canvas, &mut self.gradients, value, transform, 1.0)
                        }
                        DrawPrimitive::Vector(value) => {
                            let commands = self.compiled_vector_scene(&value.scene);
                            draw_vector(
                                canvas,
                                &commands,
                                &self.external_textures,
                                value.transform,
                                transform,
                                1.0,
                            )
                        }
                        DrawPrimitive::Image(value) => {
                            self.draw_image(canvas, value, transform, 1.0)?
                        }
                        DrawPrimitive::Text(value) => {
                            self.draw_text(canvas, value, transform, 1.0, text)?
                        }
                    }
                    canvas.restore_to_count(save);
                }
                LayerStep::Layer(child_layer) => {
                    let program_needs_backdrop = child_layer.program_reads_backdrop;
                    let child_bounds = child_layer.render_bounds;
                    let child_needs_backdrop = child_layer.backdrop_isolation
                        == BackdropIsolation::Passthrough
                        && child_layer.reads_beneath;
                    let plain = !program_needs_backdrop && !child_needs_backdrop;
                    let visible_bounds = child_layer
                        .visual_expansion()
                        .apply_to_bounds(child_layer.world_bounds);
                    if cull && plain && !damage.intersects(visible_bounds) {
                        self.frame_stats.layer_instances_culled += 1;
                        continue;
                    }
                    let backdrop = if program_needs_backdrop || child_needs_backdrop {
                        self.frame_stats.backdrop_materializations += 1;
                        let prefix = self.snapshot_target(target, target_bounds);
                        Some(match inherited_backdrop {
                            Some(inherited) => {
                                self.composite_images(inherited, &prefix, target_bounds)?
                            }
                            None => prefix,
                        })
                    } else {
                        self.frame_stats.backdrop_materializations_avoided += 1;
                        None
                    };
                    let child_backdrop = if child_needs_backdrop {
                        let backdrop = backdrop.as_ref().ok_or_else(|| {
                            SkiaBackendError::InvalidFrame(
                                "a passthrough layer lost its inherited backdrop".into(),
                            )
                        })?;
                        let traversed = self.execute_backdrop_only(
                            frame,
                            child_layer,
                            backdrop,
                            child_layer.content_bounds,
                        )?;
                        child_layer
                            .composite
                            .transform
                            .invert()
                            .map(|inverse| self.transform_image(&traversed, inverse, child_bounds))
                            .transpose()?
                    } else {
                        None
                    };

                    let mut lease = match self.layer_cache.acquire(child_layer, self.scale_factor) {
                        Acquired::Hit(lease) => lease,
                        Acquired::Miss {
                            cache_id,
                            width,
                            height,
                        } => SurfaceLease {
                            surface: self.new_surface_px(width, height)?,
                            reused: false,
                            cache_id,
                        },
                    };
                    let child_damage = if lease.reused && cull {
                        frame.layer_damage(child_layer.id).clone()
                    } else {
                        DamageRegion::full(child_bounds)
                    };
                    if !child_damage.is_empty() {
                        self.redraw_layer_region(
                            &mut lease.surface,
                            child_bounds,
                            frame,
                            child_layer.id,
                            child_backdrop.as_ref(),
                            &child_damage,
                            Color::TRANSPARENT,
                            text,
                        )?;
                        if lease.cache_id.is_some() {
                            self.layer_cache.record_update(
                                lease.reused && child_damage.bounds() != Some(child_bounds),
                            );
                        }
                    }
                    let child_image = self.snapshot_target(&mut lease.surface, child_bounds);
                    let spent = self
                        .layer_cache
                        .release(child_layer, self.scale_factor, lease);
                    self.execute_instance(
                        target,
                        target_bounds,
                        frame,
                        child_layer,
                        &child_image,
                        backdrop.as_ref().unwrap_or(&child_image),
                        LayerProgramEntry::Complete,
                    )?;
                    drop(child_image);
                    if let Some(surface) = spent {
                        self.recycle_surface(surface);
                    }
                }
            }
        }
        self.frame_stats.items_culled += walker.culled_items() as u64;
        self.frame_stats.layer_instances_culled += walker.culled_layers() as u64;
        Ok(())
    }

    /// Applies a clip chain outermost-first without allocating.
    pub(super) fn apply_clip_chain(
        &self,
        canvas: &Canvas,
        frame: &FrameView<'_>,
        clip: Option<ClipId>,
        placement: Affine,
    ) -> Result<(), SkiaBackendError> {
        let Some(id) = clip else {
            return Ok(());
        };
        let value = frame
            .clip(id)
            .ok_or_else(|| SkiaBackendError::InvalidFrame(format!("missing clip chain {id:?}")))?;
        self.apply_clip_chain(canvas, frame, value.parent, placement)?;
        let matrix = sk_matrix(value.world_transform.then(placement));
        apply_clip_shape(canvas, &value.clip, &matrix);
        Ok(())
    }
}
