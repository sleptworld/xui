use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use vello::{
    AaConfig, AaSupport, RenderParams, Renderer, RendererOptions,
    peniko::color::{AlphaColor, Srgb},
};
use xui_core::render::damage::{DamageCostModel, DamageOptimizer, DamagePolicy, DamageSample};
use xui_core::render::{BackdropIsolation, FrameView, RenderBackend};
use xui_core::text::TextHost;
use xui_interface::{
    Bounds, Color, NodeLifecycleEvent, PlatformError, Point, Size, TextBackend, WindowId,
};
use xui_render_graph::SampleExpansion;
use xui_shell::{SurfaceBackend, SurfaceTarget};
use xui_wgpu_text::{AtlasOptions, TextBatch, TextRenderer};

use crate::{
    VelloBackendError, WgpuContext,
    encode::{BitmapText, ClipMask, Inherit, Surface, SurfaceOp, Unsupported, encode_frame},
    filter::{ENCODED_FORMAT, FilterRenderer, Finish, Placed, PlanTextures, Slot, WORK_FORMAT},
    gpu_timer::{GpuTimer, TIMER_FEATURES},
    image::ImageCache,
    layer_cache::LayerCache,
    paths::PathCache,
    text::FontCache,
    texture::ExternalTextures,
};

/// Where a target's last stage is drawn.
enum Dest {
    Root,
    Slot(Slot),
}

/// Vello renders into this; the blit pass reads it.
const SCENE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// A rectangle is a whole Vello render, a fixed cost no amount of pixels in
/// reach comes close to: measured on an Apple GPU, some 750 us against about
/// 1 us per thousand pixels.
const VELLO_DAMAGE: DamagePolicy = DamagePolicy {
    merge_cost_pixels: 750_000.0,
    max_rects: 4,
    full_repaint_ratio: 0.70,
};

/// What a rectangle costs when tuning starts; what a pixel does follows from
/// it and the policy's merge cost.
const VELLO_RECT_US: f64 = 750.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VelloBackendOptions {
    pub clear_color: Color,
    /// Bytes of decoded image pixels kept between frames. The least recently
    /// used go first, so an image scrolled out of view and back keeps its
    /// upload for as long as the budget allows.
    pub image_cache_budget_bytes: u64,
    /// Bytes of font files kept loaded.
    pub font_cache_budget_bytes: u64,
    /// Bytes of GPU textures kept for layer filters between frames.
    pub filter_texture_budget_bytes: u64,
    /// Bytes of cached layer content kept for layers that ask to be cached
    /// when it pays (`CachePolicy::Auto`), the least recently used going
    /// first. A layer that always wants it (`Always`) is not counted.
    ///
    /// For the whole backend, every window together: a window's frame keeps
    /// what is left of the budget after what the other windows' caches hold,
    /// which each gives up at its own next frame.
    pub layer_cache_budget_bytes: u64,
    /// Draw text from glyph bitmaps (`xui-wgpu-text`) when the text backend
    /// can render them, rather than as outlines through Vello. Text that is
    /// rotated, skewed, very large, or cut by a clip other than rectangles is
    /// outlines either way.
    pub bitmap_text: bool,
    /// Pages of the bitmap text atlas. A text that does not fit even at the
    /// atlas's limit is drawn as outlines for that frame.
    pub glyph_atlas: AtlasOptions,
    /// How damage is merged before it is drawn, in physical pixels. Its merge
    /// cost is where tuning starts, and stays there without it.
    pub damage_policy: DamagePolicy,
    /// Tune the merge cost to what repaints are measured to take. Only where
    /// the GPU can be timed: the time to submit one says nothing about pixels.
    /// Off by default: where the default cost was measured, tuning does not
    /// beat it. It is for hardware whose costs are far from that.
    pub tune_damage: bool,
}

impl Default for VelloBackendOptions {
    fn default() -> Self {
        Self {
            clear_color: Color::rgba(0.08, 0.09, 0.11, 1.0),
            image_cache_budget_bytes: 128 * 1024 * 1024,
            font_cache_budget_bytes: 256 * 1024 * 1024,
            filter_texture_budget_bytes: crate::filter::DEFAULT_POOL_BUDGET,
            layer_cache_budget_bytes: 128 * 1024 * 1024,
            bitmap_text: true,
            glyph_atlas: AtlasOptions::default(),
            damage_policy: VELLO_DAMAGE,
            tune_damage: false,
        }
    }
}

/// What an app's own GPU painters ask of the device, beyond what xui needs:
/// a canvas painter that samples arrays of textures, say. A device that
/// cannot give all of it is opened without any of it, so a painter checks
/// `device.features()` before relying on them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DeviceNeeds {
    pub features: wgpu::Features,
    pub limits: wgpu::Limits,
}

/// Opens `adapter`'s device as `plain` describes it, with `needs` on top
/// where the adapter can give them.
async fn open_device(
    adapter: &wgpu::Adapter,
    plain: wgpu::DeviceDescriptor<'_>,
    needs: &DeviceNeeds,
) -> Result<(wgpu::Device, wgpu::Queue), wgpu::RequestDeviceError> {
    if *needs != DeviceNeeds::default() && adapter.features().contains(needs.features) {
        let asked = wgpu::DeviceDescriptor {
            required_features: needs.features | plain.required_features,
            required_limits: needs.limits.clone(),
            ..plain.clone()
        };
        if let Ok(opened) = adapter.request_device(&asked).await {
            return Ok(opened);
        }
    }
    adapter.request_device(&plain).await
}

/// What tuning, if asked for, needs of `adapter`: all of it or nothing.
fn timer_features(adapter: &wgpu::Adapter, options: &VelloBackendOptions) -> wgpu::Features {
    if options.tune_damage && adapter.features().contains(TIMER_FEATURES) {
        TIMER_FEATURES
    } else {
        wgpu::Features::empty()
    }
}

/// A partial repaint, waiting for the GPU's share of its time.
struct TimedRepaint {
    rects: usize,
    pixels: u64,
    cpu_us: f64,
}

/// The damage policy, and what tunes it.
struct DamageTuning {
    optimizer: DamageOptimizer,
    timer: Option<GpuTimer<TimedRepaint>>,
    /// Partial repaints so far: past the first few, one in
    /// [`Self::INTERVAL`] is timed.
    partial: u64,
}

impl DamageTuning {
    const EAGER: u64 = 64;
    const INTERVAL: u64 = 8;

    fn new(device: &wgpu::Device, queue: &wgpu::Queue, options: &VelloBackendOptions) -> Self {
        let policy = options.damage_policy;
        let merge_cost = f64::from(policy.merge_cost_pixels).max(1.0);
        Self {
            optimizer: DamageOptimizer::new(
                policy,
                DamageCostModel {
                    frame_us: VELLO_RECT_US,
                    rect_us: VELLO_RECT_US,
                    kilopixel_us: VELLO_RECT_US / merge_cost * 1000.0,
                },
            ),
            timer: options
                .tune_damage
                .then(|| GpuTimer::new(device, queue))
                .flatten(),
            partial: 0,
        }
    }

    /// Learns from whatever time has come back.
    fn collect(&mut self, device: &wgpu::Device) {
        if let Some((repaint, gpu_us)) = self.timer.as_mut().and_then(|timer| timer.take(device)) {
            self.optimizer.observe(DamageSample {
                rects: repaint.rects,
                pixels: repaint.pixels as f64,
                cost_us: repaint.cpu_us + gpu_us,
            });
        }
    }

    /// Starts timing a partial repaint, if it is one's turn.
    fn begin(&mut self, context: &WgpuContext, frame: &wgpu::Texture) -> bool {
        self.partial += 1;
        let Some(timer) = &self.timer else {
            return false;
        };
        let turn = self.partial <= Self::EAGER || self.partial.is_multiple_of(Self::INTERVAL);
        if !turn || !timer.idle() {
            return false;
        }
        timer.begin(&context.device, &context.queue, frame);
        true
    }

    fn end(&mut self, context: &WgpuContext, frame: &wgpu::Texture, repaint: TimedRepaint) {
        if let Some(timer) = &mut self.timer {
            timer.end(&context.device, &context.queue, frame, repaint);
        }
    }
}

/// How much of each frame was drawn, for diagnosing and for tests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameStats {
    /// Frames submitted.
    pub frames: u64,
    /// Frames in which nothing had changed, so nothing was drawn.
    pub unchanged: u64,
    /// The part of the last frame that was drawn, in physical pixels, as
    /// `[x0, y0, x1, y1]`; all zero when the frame was unchanged.
    pub last_region: [i32; 4],
    /// Pixels drawn in the last frame, and in all frames so far.
    pub last_pixels: u64,
    pub total_pixels: u64,
}

impl FrameStats {
    fn area(region: [i32; 4]) -> u64 {
        (region[2] - region[0]).max(0) as u64 * (region[3] - region[1]).max(0) as u64
    }
}

/// What the backend is holding on to, for diagnosing memory and for tests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ResourceStats {
    /// Oriented images cached, and their pixel bytes.
    pub image_entries: u64,
    pub image_bytes: u64,
    /// Images built from source pixels since the backend started. An image
    /// found in the cache does not count, so this stays put while a scene is
    /// merely redrawn.
    pub image_builds: u64,
    pub path_entries: u64,
    pub path_segments: u64,
    pub font_entries: usize,
    pub font_bytes: u64,
    /// Textures pooled for layer filters, and their bytes.
    pub filter_textures: usize,
    pub filter_texture_bytes: u64,
    pub mask_entries: u64,
    /// Cached layers, and the bytes of their content textures.
    pub layer_cache_entries: usize,
    pub layer_cache_bytes: u64,
    /// Since the backend started: a cached layer drawn from its texture (whole
    /// or patched), drawn afresh, and drawn only where it changed.
    pub layer_cache_hits: u64,
    pub layer_cache_misses: u64,
    pub layer_cache_patches: u64,
    /// The same, for a cached layer's filtered result: composited as kept
    /// (whole or patched), recomputed whole, and recomputed only where its
    /// content changed.
    pub layer_cache_filtered_hits: u64,
    pub layer_cache_filtered_misses: u64,
    pub layer_cache_filtered_patches: u64,
    /// Glyph bitmaps in the text atlas, inkless ones included, and the atlas
    /// pages (textures) holding them.
    pub glyph_atlas_entries: usize,
    pub glyph_atlas_pages: usize,
}

struct SceneTarget {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    /// Only a presenting backend blits the target, so only it has one.
    bind_group: Option<wgpu::BindGroup>,
    size: (u32, u32),
}

/// Everything that exists only when the backend draws to a window.
struct Presenter {
    /// Asked, before each acquire, whether the window's edge is being dragged.
    /// See [`VelloBackend::acquire`].
    window: Arc<dyn SurfaceTarget>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    blit_pipeline: wgpu::RenderPipeline,
    blit_layout: wgpu::BindGroupLayout,
}

impl Presenter {
    /// While the window's edge is being dragged, the frame has to reach the
    /// screen in the same Core Animation transaction as the new window
    /// geometry; Metal's asynchronous present lands a transaction late and the
    /// content jitters against the edge. wgpu reads the layer's
    /// `presentsWithTransaction` when the drawable is acquired and then
    /// presents it by hand once the GPU work is scheduled, so only the flag has
    /// to be set here. Outside a drag the asynchronous path is cheaper. Same
    /// policy as `xui-skia`'s Metal presenter.
    #[cfg(target_os = "macos")]
    fn sync_present_mode(&self) {
        let with_transaction = self.window.in_live_resize();
        // SAFETY: the hal surface is only read here, and the layer flag is
        // what wgpu-hal itself consults on the next acquire.
        if let Some(surface) = unsafe { self.surface.as_hal::<wgpu::hal::api::Metal>() } {
            let layer = surface.render_layer().lock();
            if layer.presentsWithTransaction() != with_transaction {
                layer.setPresentsWithTransaction(with_transaction);
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn sync_present_mode(&self) {}
}

pub struct VelloBackend<T: TextBackend> {
    /// The window being drawn: the one the last frame began for.
    surface: WindowSurface,
    /// Its id; `None` until the shell says which window the backend was
    /// made on, or for a [headless](Self::headless) backend.
    window: Option<WindowId>,
    /// Every other window's surface, waiting for a frame of its own.
    parked: HashMap<WindowId, WindowSurface>,
    /// What a window's surface is made with, beside the device; `None` for a
    /// headless backend, which draws no window.
    gpu: Option<Gpu>,
    context: WgpuContext,
    renderer: Renderer,
    fonts: FontCache<T::FontId>,
    /// Bitmap text, made on the first frame that has some.
    text_renderer: Option<TextRenderer<T::FontId>>,
    images: ImageCache,
    paths: PathCache,
    filters: FilterRenderer,
    frame_stats: FrameStats,
    damage: DamageTuning,
    textures: ExternalTextures,
    options: VelloBackendOptions,
    reported: Unsupported,
    _text: std::marker::PhantomData<fn() -> T>,
}

/// The adapter a backend's device was opened on, and the instance it came
/// from: what a window's surface is created against.
struct Gpu {
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
}

/// One window's share of a backend: where its frames go, and what is kept
/// of the last ones drawn there. Everything else -- the device, glyphs,
/// images, paths, fonts, the texture pool -- the backend has for every window.
struct WindowSurface {
    /// `None` for a headless backend, which renders to its scene texture
    /// and never presents.
    presenter: Option<Presenter>,
    size_px: (u32, u32),
    target: Option<SceneTarget>,
    layer_cache: LayerCache,
    force_full: bool,
    /// The text backend's font epoch at this window's last frame; a change
    /// redraws everything.
    font_epoch: Option<u64>,
    /// A frame was drawn that the window has not been given yet.
    needs_present: bool,
    presented: bool,
    scale_factor: f32,
}

impl WindowSurface {
    fn new(presenter: Option<Presenter>, size_px: (u32, u32), scale_factor: f32) -> Self {
        Self {
            presenter,
            size_px,
            target: None,
            layer_cache: LayerCache::default(),
            force_full: true,
            font_epoch: None,
            needs_present: true,
            presented: false,
            scale_factor,
        }
    }

    /// Forgets what is on screen, so the next frame is drawn in full.
    fn invalidate(&mut self, filters: &mut FilterRenderer) {
        self.layer_cache.clear(filters);
        self.force_full = true;
    }
}

impl<T: TextBackend> VelloBackend<T> {
    pub fn new(window: Arc<dyn SurfaceTarget>) -> Result<Self, VelloBackendError> {
        Self::new_with_options(window, VelloBackendOptions::default())
    }

    pub fn new_with_options(
        window: Arc<dyn SurfaceTarget>,
        options: VelloBackendOptions,
    ) -> Result<Self, VelloBackendError> {
        Self::new_with_device(window, options, &DeviceNeeds::default())
    }

    /// [`Self::new_with_options`], on a device that also gives the app's
    /// painters what `needs` asks, where the adapter can.
    pub fn new_with_device(
        window: Arc<dyn SurfaceTarget>,
        options: VelloBackendOptions,
        needs: &DeviceNeeds,
    ) -> Result<Self, VelloBackendError> {
        pollster::block_on(Self::new_async(window, options, needs))
    }

    async fn new_async(
        window: Arc<dyn SurfaceTarget>,
        options: VelloBackendOptions,
        needs: &DeviceNeeds,
    ) -> Result<Self, VelloBackendError> {
        let size = window.surface_size();
        let scale_factor = window.scale_factor() as f32;
        let (instance, surface, adapter) = open_surface(&window).await?;
        let (device, queue) = open_device(
            &adapter,
            wgpu::DeviceDescriptor {
                label: Some("xui-vello device"),
                memory_hints: wgpu::MemoryHints::Performance,
                required_features: timer_features(&adapter, &options),
                ..Default::default()
            },
            needs,
        )
        .await?;

        let config = surface_config(&adapter, &surface, size)?;
        surface.configure(&device, &config);

        let renderer = new_renderer(&device)?;
        let damage = DamageTuning::new(&device, &queue, &options);
        let filters = FilterRenderer::new(&device, options.filter_texture_budget_bytes);
        let (blit_pipeline, blit_layout) = create_blit_pipeline(&device, config.format);
        let size_px = (config.width, config.height);
        let presenter = Presenter {
            window,
            surface,
            config,
            blit_pipeline,
            blit_layout,
        };

        Ok(Self {
            surface: WindowSurface::new(Some(presenter), size_px, scale_factor),
            window: None,
            parked: HashMap::new(),
            gpu: Some(Gpu { instance, adapter }),
            context: WgpuContext { device, queue },
            renderer,
            fonts: FontCache::new(options.font_cache_budget_bytes),
            text_renderer: None,
            images: ImageCache::new(options.image_cache_budget_bytes),
            paths: PathCache::default(),
            filters,
            frame_stats: FrameStats::default(),
            damage,
            textures: ExternalTextures::default(),
            options,
            reported: Unsupported::default(),
            _text: std::marker::PhantomData,
        })
    }

    /// A backend with no window: frames render to an offscreen texture that
    /// [`Self::read_pixels_rgba8`] reads back. This is what lets a test (or a
    /// screenshot tool) compare pixels without a display.
    ///
    /// Falls back to a software adapter when no GPU is available.
    pub fn headless(
        scale_factor: f32,
        options: VelloBackendOptions,
    ) -> Result<Self, VelloBackendError> {
        Self::headless_with_device(scale_factor, options, &DeviceNeeds::default())
    }

    /// [`Self::headless`], on a device that also gives the app's painters
    /// what `needs` asks, where the adapter can.
    pub fn headless_with_device(
        scale_factor: f32,
        options: VelloBackendOptions,
        needs: &DeviceNeeds,
    ) -> Result<Self, VelloBackendError> {
        pollster::block_on(Self::headless_async(scale_factor, options, needs))
    }

    async fn headless_async(
        scale_factor: f32,
        options: VelloBackendOptions,
        needs: &DeviceNeeds,
    ) -> Result<Self, VelloBackendError> {
        let instance = any_instance();
        let adapter = match instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                ..Default::default()
            })
            .await
        {
            Ok(adapter) => adapter,
            Err(_) => {
                instance
                    .request_adapter(&wgpu::RequestAdapterOptions {
                        force_fallback_adapter: true,
                        ..Default::default()
                    })
                    .await?
            }
        };
        let (device, queue) = open_device(
            &adapter,
            wgpu::DeviceDescriptor {
                label: Some("xui-vello headless device"),
                required_features: timer_features(&adapter, &options),
                ..Default::default()
            },
            needs,
        )
        .await?;
        let renderer = new_renderer(&device)?;
        let damage = DamageTuning::new(&device, &queue, &options);
        let filters = FilterRenderer::new(&device, options.filter_texture_budget_bytes);
        Ok(Self {
            surface: WindowSurface::new(None, (1, 1), scale_factor),
            window: None,
            parked: HashMap::new(),
            gpu: None,
            context: WgpuContext { device, queue },
            renderer,
            fonts: FontCache::new(options.font_cache_budget_bytes),
            text_renderer: None,
            images: ImageCache::new(options.image_cache_budget_bytes),
            paths: PathCache::default(),
            filters,
            frame_stats: FrameStats::default(),
            damage,
            textures: ExternalTextures::default(),
            options,
            reported: Unsupported::default(),
            _text: std::marker::PhantomData,
        })
    }

    /// The last rendered frame as tightly packed RGBA8, row 0 at the top.
    ///
    /// The values are sRGB-encoded and straight (not premultiplied) alpha is
    /// not guaranteed: the frame is opaque whenever the clear colour is.
    pub fn read_pixels_rgba8(&mut self) -> Result<Vec<u8>, VelloBackendError> {
        self.filters.flush(&self.context.queue);
        let target = self
            .surface
            .target
            .as_ref()
            .ok_or(VelloBackendError::NoFrame)?;
        read_texture(&self.context, &target.texture, target.size)
    }

    /// Everything any frame so far asked for that this backend skipped.
    pub const fn unsupported(&self) -> Unsupported {
        self.reported
    }

    /// What the caches are holding. Evictions are applied at the end of each
    /// frame, so this is exact between frames.
    pub fn resource_stats(&self) -> ResourceStats {
        let (filter_textures, filter_texture_bytes) = self.filters.pool_size();
        // Every window's, as the budget is.
        let (layer_cache_entries, layer_cache_bytes) = std::iter::once(&self.surface)
            .chain(self.parked.values())
            .map(|surface| surface.layer_cache.size(&self.filters))
            .fold((0, 0), |(entries, bytes), (more, more_bytes)| {
                (entries + more, bytes + more_bytes)
            });
        let counts = self.surface.layer_cache.counts();
        ResourceStats {
            image_entries: self.images.entries(),
            image_bytes: self.images.bytes(),
            image_builds: self.images.misses(),
            path_entries: self.paths.entries(),
            path_segments: self.paths.segments(),
            font_entries: self.fonts.len(),
            font_bytes: self.fonts.bytes(),
            filter_textures,
            filter_texture_bytes,
            mask_entries: self.filters.mask_count(),
            layer_cache_entries,
            layer_cache_bytes,
            layer_cache_hits: counts.hits,
            layer_cache_misses: counts.misses,
            layer_cache_patches: counts.patches,
            layer_cache_filtered_hits: counts.filtered_hits,
            layer_cache_filtered_misses: counts.filtered_misses,
            layer_cache_filtered_patches: counts.filtered_patches,
            glyph_atlas_entries: self
                .text_renderer
                .as_ref()
                .map_or(0, |renderer| renderer.atlas().len()),
            glyph_atlas_pages: self
                .text_renderer
                .as_ref()
                .map_or(0, |renderer| renderer.atlas().page_count()),
        }
    }

    pub const fn frame_size_px(&self) -> (u32, u32) {
        self.surface.size_px
    }

    /// The device and queue this backend renders on. A canvas GPU painter must
    /// create its textures here.
    pub fn wgpu_context(&self) -> WgpuContext {
        self.context.clone()
    }

    /// Makes `window`'s surface the one frames go to. The surface the
    /// backend was made on is taken to be the first window asked for, if the
    /// shell never said whose it is.
    fn select(&mut self, window: WindowId) -> Result<(), VelloBackendError> {
        match self.window {
            Some(active) if active == window => Ok(()),
            None => {
                self.window = Some(window);
                Ok(())
            }
            Some(active) => {
                let next = self
                    .parked
                    .remove(&window)
                    .ok_or(VelloBackendError::UnknownWindow)?;
                let previous = std::mem::replace(&mut self.surface, next);
                self.parked.insert(active, previous);
                self.window = Some(window);
                Ok(())
            }
        }
    }

    /// A surface on `window`, configured as the one the backend was made on,
    /// for frames of window `id`.
    fn attach(
        &mut self,
        id: WindowId,
        window: Arc<dyn SurfaceTarget>,
    ) -> Result<(), VelloBackendError> {
        let gpu = self
            .gpu
            .as_ref()
            .ok_or(VelloBackendError::UnsupportedSurface)?;
        let size = window.surface_size();
        let scale_factor = window.scale_factor() as f32;
        let surface = gpu.instance.create_surface(window.clone())?;
        if !gpu.adapter.is_surface_supported(&surface) {
            return Err(VelloBackendError::UnsupportedSurface);
        }
        let config = surface_config(&gpu.adapter, &surface, size)?;
        let device = &self.context.device;
        surface.configure(device, &config);
        let (blit_pipeline, blit_layout) = create_blit_pipeline(device, config.format);
        let size_px = (config.width, config.height);
        let presenter = Presenter {
            window,
            surface,
            config,
            blit_pipeline,
            blit_layout,
        };
        self.parked.insert(
            id,
            WindowSurface::new(Some(presenter), size_px, scale_factor),
        );
        Ok(())
    }

    fn ensure_target(&mut self) {
        let size = self.surface.size_px;
        if self
            .surface
            .target
            .as_ref()
            .is_some_and(|target| target.size == size)
        {
            return;
        }
        let device = &self.context.device;
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("xui-vello scene"),
            size: wgpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: SCENE_FORMAT,
            usage: wgpu::TextureUsages::STORAGE_BINDING
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = self.surface.presenter.as_ref().map(|presenter| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("xui-vello blit"),
                layout: &presenter.blit_layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                }],
            })
        });
        self.surface.target = Some(SceneTarget {
            texture,
            view,
            bind_group,
            size,
        });
        // A new texture holds nothing: the whole frame has to be drawn into it.
        self.invalidate();
    }

    /// Forgets what is on screen, so the next frame is drawn in full. Needed
    /// when something outside the scene changed it: the window's contents were
    /// lost, or a caller knows a setting (a theme, a font) changed everywhere.
    pub fn invalidate(&mut self) {
        self.surface.invalidate(&mut self.filters);
    }

    /// How damage is merged now, in physical pixels, and whether what
    /// repaints take is tuning it.
    pub fn damage_tuning(&self) -> (DamagePolicy, bool) {
        (self.damage.optimizer.policy(), self.damage.timer.is_some())
    }

    /// What the last frames drew.
    pub const fn frame_stats(&self) -> FrameStats {
        self.frame_stats
    }

    fn acquire(&mut self) -> Result<Option<wgpu::SurfaceTexture>, VelloBackendError> {
        let presenter = self.surface.presenter.as_ref().expect("presenting backend");
        presenter.sync_present_mode();
        for attempt in 0..2 {
            match presenter.surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(frame)
                | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => return Ok(Some(frame)),
                wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost
                    if attempt == 0 =>
                {
                    presenter
                        .surface
                        .configure(&self.context.device, &presenter.config);
                }
                wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                    return Ok(None);
                }
                _ => return Err(VelloBackendError::AcquireSurface),
            }
        }
        Err(VelloBackendError::AcquireSurface)
    }

    /// Draws `surface` into `dest`.
    ///
    /// A surface that is one band of 2D content, on an opaque clear colour
    /// and followed by nothing but text, is one Vello render straight into
    /// `dest`, with the text drawn over it there. Anything else is composed
    /// here (see [`Self::compose`]) and written out as Vello writes. Both
    /// blend the same way, on encoded values, so which one a frame takes
    /// changes nothing it shows.
    fn render_surface(
        &mut self,
        surface: Surface,
        dest: Dest,
        clear: Color,
    ) -> Result<(), VelloBackendError> {
        let surface_extent = surface.extent;
        if let Some((SurfaceOp::Band(scene), text)) = surface.ops.split_first()
            && (text.is_empty()
                || (opaque(clear) && text.iter().all(|op| matches!(op, SurfaceOp::Text(_)))))
        {
            self.filters.flush(&self.context.queue);
            {
                let view = match dest {
                    Dest::Root => &self.surface.target.as_ref().expect("target").view,
                    Dest::Slot(slot) => self.filters.view(slot),
                };
                self.renderer.render_to_texture(
                    &self.context.device,
                    &self.context.queue,
                    scene,
                    view,
                    &render_params(surface_extent, clear),
                )?;
            }
            let batches = text.iter().filter_map(|op| match op {
                SurfaceOp::Text(batch) => Some(batch),
                _ => None,
            });
            self.draw_text(dest, surface_extent, ENCODED_FORMAT, batches);
            return Ok(());
        }
        let composed = self.compose(surface, clear, None)?;
        let device = &self.context.device;
        match dest {
            Dest::Root => {
                let view = &self.surface.target.as_ref().expect("target").view;
                self.filters
                    .finish(device, composed, Finish::View(view), surface_extent);
            }
            Dest::Slot(slot) => {
                self.filters
                    .finish(device, composed, Finish::Slot(slot), surface_extent)
            }
        }
        Ok(())
    }

    /// Draws text `batches` over `dest` (active size `extent` in `format`).
    fn draw_text<'b>(
        &mut self,
        dest: Dest,
        extent: (u32, u32),
        format: wgpu::TextureFormat,
        batches: impl IntoIterator<Item = &'b TextBatch>,
    ) {
        if extent.0 == 0 || extent.1 == 0 {
            return;
        }
        if self.text_renderer.is_none() {
            return;
        }
        let mut batches = batches
            .into_iter()
            .filter(|batch| !batch.is_empty())
            .peekable();
        if batches.peek().is_none() {
            return;
        }
        let _ = self.filters.encoder_mut(&self.context.device);
        let Self {
            surface, filters, ..
        } = self;
        let view = match dest {
            Dest::Root => &surface.target.as_ref().expect("target").view,
            Dest::Slot(slot) => filters.view(slot),
        };
        // Borrow encoder apart from `filters.view(slot)` by re-splitting only
        // when `dest` is `Dest::Slot`: better yet, acquire view handle clone!
        let view = view.clone();
        let encoder = self.filters.encoder_mut(&self.context.device);
        let renderer = self.text_renderer.as_ref().expect("checked above");
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("xui-vello text"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_viewport(0.0, 0.0, extent.0 as f32, extent.1 as f32, 0.0, 1.0);
        pass.set_scissor_rect(0, 0, extent.0, extent.1);
        for batch in batches {
            renderer.render(&mut pass, batch, format);
        }
    }

    /// Composes `surface` in paint order, from `clear`, and returns it
    /// premultiplied, in the work space.
    fn compose(
        &mut self,
        surface: Surface,
        clear: Color,
        inherited: Option<Placed>,
    ) -> Result<Slot, VelloBackendError> {
        let Surface {
            origin_px,
            extent,
            ops,
        } = surface;
        let mut composed: Option<Slot> = None;
        for op in ops {
            let device = &self.context.device;
            let queue = &self.context.queue;
            let below = |filters: &mut FilterRenderer, composed: Option<Slot>| {
                composed.unwrap_or_else(|| filters.clear(device, extent, color_array(clear)))
            };
            composed = Some(match op {
                SurfaceOp::Band(scene) => {
                    let band = self.filters.acquire(device, extent);
                    let base = if composed.is_none() {
                        clear
                    } else {
                        Color::TRANSPARENT
                    };
                    self.filters.flush(queue);
                    self.renderer.render_to_texture(
                        device,
                        queue,
                        &scene,
                        self.filters.view(band),
                        &render_params(extent, base),
                    )?;
                    match composed {
                        None => self.filters.premultiplied(device, band, extent),
                        Some(below) => self.filters.band_over(device, band, below, extent),
                    }
                }
                SurfaceOp::Text(batch) => {
                    let below = below(&mut self.filters, composed);
                    self.draw_text(Dest::Slot(below), extent, WORK_FORMAT, [&batch]);
                    below
                }
                SurfaceOp::Texture { draw, clip_mask } => {
                    let below = below(&mut self.filters, composed);
                    let mask = self.render_clip_mask(clip_mask)?;
                    let out =
                        self.filters
                            .texture_over(&self.context.device, below, &draw, mask, extent);
                    if let Some(mask) = mask {
                        self.filters.release(mask.slot);
                    }
                    out
                }
                SurfaceOp::Layer(job) => {
                    let destination = Placed {
                        slot: below(&mut self.filters, composed),
                        origin: origin_px,
                    };
                    let reads_beneath = job.plan.backdrop().is_some() || job.inherit.is_some();
                    let seen = match inherited {
                        Some(beneath) if reads_beneath => Some(Placed {
                            slot: self
                                .filters
                                .over(device, destination.slot, beneath.slot, extent),
                            origin: origin_px,
                        }),
                        _ => None,
                    };
                    let backdrop = seen.unwrap_or(destination);
                    let beneath_content = match &job.inherit {
                        Some(inherit) => {
                            let first = job
                                .content
                                .first()
                                .expect("inheriting layer draws one content surface");
                            Some(self.inherited_backdrop(
                                inherit,
                                backdrop,
                                job.backdrop_mask.as_ref(),
                                first,
                            )?)
                        }
                        None => None,
                    };
                    let (content, content_origin, cached) = match job.cache {
                        None => {
                            let single = job
                                .content
                                .into_iter()
                                .next()
                                .expect("uncached layer draws one content surface");
                            let content_origin = single.origin_px;
                            (
                                self.compose(single, Color::TRANSPARENT, beneath_content)?,
                                content_origin,
                                false,
                            )
                        }
                        Some(use_) => {
                            let mut drawn = Vec::with_capacity(job.content.len());
                            for patch_surface in job.content {
                                let origin = patch_surface.origin_px;
                                let slot = self.compose(patch_surface, Color::TRANSPARENT, None)?;
                                drawn.push((slot, origin));
                            }
                            let slot = self.surface.layer_cache.apply(
                                &self.context.device,
                                &mut self.filters,
                                use_,
                                drawn,
                            );
                            (slot, (use_.rect.x, use_.rect.y), true)
                        }
                    };
                    let (content, content_origin) =
                        match (job.cache, job.cache.and_then(|use_| use_.filter)) {
                            (Some(use_), Some(filter_use)) => {
                                let mut filtered = Vec::with_capacity(job.filter.len());
                                for filter in &job.filter {
                                    let region = filter.region;
                                    let origin = (region.x, region.y);
                                    let slot = self.filters.clear(
                                        &self.context.device,
                                        (region.width, region.height),
                                        [0.0; 4],
                                    );
                                    self.filters.execute_plan(
                                        &self.context.device,
                                        &self.context.queue,
                                        &filter.plan,
                                        &PlanTextures {
                                            destination: Placed { slot, origin },
                                            layer_content: Some(Placed {
                                                slot: content,
                                                origin: content_origin,
                                            }),
                                            backdrop: None,
                                            backdrop_mask: None,
                                            layer_masks: &job.layer_masks,
                                            clips: &[],
                                            clip_mask: None,
                                        },
                                        self.surface.scale_factor,
                                    )?;
                                    filtered.push((slot, origin));
                                }
                                let slot = self.surface.layer_cache.apply_filtered(
                                    &self.context.device,
                                    &mut self.filters,
                                    use_.id,
                                    filter_use,
                                    filtered,
                                );
                                (slot, (filter_use.rect.x, filter_use.rect.y))
                            }
                            _ => (content, content_origin),
                        };
                    let clip_mask = self.render_clip_mask(job.clip_mask)?;
                    let result = self.filters.execute_plan(
                        &self.context.device,
                        &self.context.queue,
                        &job.plan,
                        &PlanTextures {
                            destination,
                            layer_content: Some(Placed {
                                slot: content,
                                origin: content_origin,
                            }),
                            backdrop: Some(backdrop),
                            backdrop_mask: job.backdrop_mask.as_ref(),
                            layer_masks: &job.layer_masks,
                            clips: &job.clips,
                            clip_mask,
                        },
                        self.surface.scale_factor,
                    );
                    if !cached {
                        self.filters.release(content);
                    }
                    for spent in [seen, beneath_content].into_iter().flatten() {
                        self.filters.release(spent.slot);
                    }
                    if let Some(mask) = clip_mask {
                        self.filters.release(mask.slot);
                    }
                    result?;
                    destination.slot
                }
            });
        }
        Ok(match composed {
            Some(slot) => slot,
            None => self
                .filters
                .clear(&self.context.device, extent, color_array(clear)),
        })
    }

    fn inherited_backdrop(
        &mut self,
        inherit: &Inherit,
        backdrop: Placed,
        backdrop_mask: Option<&xui_interface::ImageData>,
        content: &Surface,
    ) -> Result<Placed, VelloBackendError> {
        let (device, queue) = (&self.context.device, &self.context.queue);
        let traversed = match &inherit.backdrop_only {
            Some(plan) => {
                let copy = Placed {
                    slot: self.filters.duplicate(device, backdrop.slot),
                    origin: backdrop.origin,
                };
                self.filters.execute_plan(
                    device,
                    queue,
                    plan,
                    &PlanTextures {
                        destination: copy,
                        layer_content: None,
                        backdrop: Some(backdrop),
                        backdrop_mask,
                        layer_masks: &[],
                        clips: &[],
                        clip_mask: None,
                    },
                    self.surface.scale_factor,
                )?;
                Some(copy)
            }
            None => None,
        };
        let out = Placed {
            slot: self.filters.clear(device, content.extent, [0.0; 4]),
            origin: content.origin_px,
        };
        let result = self.filters.execute_plan(
            device,
            queue,
            &inherit.into_layer,
            &PlanTextures {
                destination: out,
                layer_content: Some(traversed.unwrap_or(backdrop)),
                backdrop: None,
                backdrop_mask: None,
                layer_masks: &[],
                clips: &[],
                clip_mask: None,
            },
            self.surface.scale_factor,
        );
        if let Some(copy) = traversed {
            self.filters.release(copy.slot);
        }
        result.map(|()| out)
    }

    /// Renders a clip's coverage, drawn by Vello, for the compositor to read.
    fn render_clip_mask(
        &mut self,
        mask: Option<ClipMask>,
    ) -> Result<Option<Placed>, VelloBackendError> {
        let Some(mask) = mask else {
            return Ok(None);
        };
        let slot = self.filters.acquire(&self.context.device, mask.extent);
        self.filters.flush(&self.context.queue);
        self.renderer.render_to_texture(
            &self.context.device,
            &self.context.queue,
            &mask.scene,
            self.filters.view(slot),
            &render_params(mask.extent, Color::TRANSPARENT),
        )?;
        Ok(Some(Placed {
            slot,
            origin: mask.origin_px,
        }))
    }

    /// Registers a `wgpu::Texture` under `id`, for a canvas to draw with
    /// `CanvasPainter::texture`.
    ///
    /// The texture must come from [`Self::wgpu_context`]'s device, declare
    /// `TEXTURE_BINDING`, and hold premultiplied alpha. It is sampled where it
    /// is, never copied; an sRGB format is read as such. Redrawing into the same
    /// texture needs no call here: bump the command's `revision`. Call again
    /// with the same id only when the texture object changes, as on a resize.
    pub fn set_wgpu_texture(
        &mut self,
        id: xui_interface::ExternalTextureId,
        texture: &wgpu::Texture,
    ) {
        self.textures.set(id, texture);
    }

    /// Drops a registration made by [`Self::set_wgpu_texture`]. A canvas still
    /// naming the id draws nothing there.
    pub fn remove_texture(&mut self, id: xui_interface::ExternalTextureId) -> bool {
        self.textures.remove(id)
    }

    /// Computes the set of physical partial-repaint regions `(draw, copy)` for
    /// `frame`, decoupling the temporary surface `draw` area (expanded around
    /// backdrop-reading layers so blur kernels see unblurred neighbours) from
    /// the exact dirty `copy` rectangle written into `SceneTarget`.
    fn damaged_regions(&mut self, frame: &FrameView<'_>, size: (u32, u32)) -> Vec<RepaintRegion> {
        let whole = [0, 0, size.0 as i32, size.1 as i32];
        if whole[2] <= 0 || whole[3] <= 0 {
            return Vec::new();
        }
        if std::mem::take(&mut self.surface.force_full) {
            return vec![RepaintRegion {
                draw: whole,
                copy: whole,
            }];
        }

        let logical_rects = frame.root_damage().rects();
        if logical_rects.is_empty() {
            return Vec::new();
        }

        let scale = self.surface.scale_factor;
        let mut copy_rects: Vec<[i32; 4]> = Vec::with_capacity(logical_rects.len());
        for bounds in logical_rects {
            // One pixel of margin: antialiased edges reach past the exact bounds.
            let r = [
                ((bounds.min.x * scale).floor() as i32 - 1).max(0),
                ((bounds.min.y * scale).floor() as i32 - 1).max(0),
                ((bounds.max.x * scale).ceil() as i32 + 1).min(whole[2]),
                ((bounds.max.y * scale).ceil() as i32 + 1).min(whole[3]),
            ];
            if r[2] > r[0] && r[3] > r[1] {
                copy_rects.push(r);
            }
        }
        if copy_rects.is_empty() {
            return Vec::new();
        }
        coalesce_physical_rects(&mut copy_rects);

        let full_px = FrameStats::area(whole);
        let copy_px: u64 = copy_rects.iter().copied().map(FrameStats::area).sum();
        if copy_px * 100 >= full_px * 70 {
            return vec![RepaintRegion {
                draw: whole,
                copy: whole,
            }];
        }

        let readers = collect_root_backdrop_readers(frame, scale, whole);
        let mut regions = Vec::with_capacity(copy_rects.len());
        for copy in copy_rects {
            let mut draw = copy;
            if !readers.is_empty() {
                for _ in 0..readers.len() {
                    let prev = draw;
                    for reader in &readers {
                        let ix0 = draw[0].max(reader.bounds[0]);
                        let iy0 = draw[1].max(reader.bounds[1]);
                        let ix1 = draw[2].min(reader.bounds[2]);
                        let iy1 = draw[3].min(reader.bounds[3]);
                        if ix0 < ix1 && iy0 < iy1 {
                            draw[0] = draw[0].min((ix0 - reader.pad[0]).max(whole[0]));
                            draw[1] = draw[1].min((iy0 - reader.pad[1]).max(whole[1]));
                            draw[2] = draw[2].max((ix1 + reader.pad[2]).min(whole[2]));
                            draw[3] = draw[3].max((iy1 + reader.pad[3]).min(whole[3]));
                        }
                    }
                    if draw == prev {
                        break;
                    }
                }
            }
            regions.push(RepaintRegion { draw, copy });
        }

        let draw_px: u64 = regions.iter().map(|r| FrameStats::area(r.draw)).sum();
        if draw_px >= full_px {
            return vec![RepaintRegion {
                draw: whole,
                copy: whole,
            }];
        }
        regions
    }

    /// Copies a freshly drawn region (from `src_offset` of `slot`) into the persistent frame.
    fn copy_into_target(
        &mut self,
        slot: Slot,
        src_offset: (u32, u32),
        extent: (u32, u32),
        at: (i32, i32),
    ) {
        if extent.0 == 0 || extent.1 == 0 {
            return;
        }
        let _ = self.filters.encoder_mut(&self.context.device);
        let Self {
            surface, filters, ..
        } = self;
        let target_tex = surface.target.as_ref().expect("target").texture.clone();
        let src_tex = filters.texture(slot).clone();
        filters
            .encoder_mut(&self.context.device)
            .copy_texture_to_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &src_tex,
                    mip_level: 0,
                    origin: wgpu::Origin3d {
                        x: src_offset.0,
                        y: src_offset.1,
                        z: 0,
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyTextureInfo {
                    texture: &target_tex,
                    mip_level: 0,
                    origin: wgpu::Origin3d {
                        x: at.0 as u32,
                        y: at.1 as u32,
                        z: 0,
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::Extent3d {
                    width: extent.0,
                    height: extent.1,
                    depth_or_array_layers: 1,
                },
            );
    }

    fn report(&mut self, found: Unsupported) {
        macro_rules! once {
            ($($field:ident),*) => {$(
                if found.$field && !self.reported.$field {
                    log::warn!("xui-vello: `{}` is not drawn yet", stringify!($field));
                }
            )*};
        }
        once!(missing_font, layer_effect, layer_mask);
        self.reported.merge(found);
    }
}

impl<T: TextBackend> VelloBackend<T> {
    fn submit_frame(
        &mut self,
        frame: &FrameView<'_>,
        text: &mut TextHost<T>,
    ) -> Result<(), VelloBackendError> {
        self.filters.begin_frame();
        self.surface.layer_cache.begin_frame();
        let size = self
            .surface
            .target
            .as_ref()
            .expect("begin_frame ensures a target")
            .size;

        // Fonts are not part of the scene: a different set shapes differently.
        let font_epoch = Some(text.font_epoch());
        if self.surface.font_epoch != font_epoch {
            self.surface.font_epoch = font_epoch;
            self.invalidate();
        }

        self.frame_stats.frames += 1;
        let regions = self.damaged_regions(frame, size);
        self.damage.collect(&self.context.device);

        let others: u64 = self
            .parked
            .values()
            .map(|surface| surface.layer_cache.size(&self.filters).1)
            .sum();
        let budget = self.options.layer_cache_budget_bytes.saturating_sub(others);

        if regions.is_empty() {
            // Still evict cached layers that were removed or changed off-screen.
            self.surface
                .layer_cache
                .finish_frame(frame, &mut self.filters, budget);
            self.frame_stats.unchanged += 1;
            self.frame_stats.last_region = [0; 4];
            self.frame_stats.last_pixels = 0;
            return Ok(());
        }

        let copy_union = regions.iter().fold(regions[0].copy, |acc, r| {
            [
                acc[0].min(r.copy[0]),
                acc[1].min(r.copy[1]),
                acc[2].max(r.copy[2]),
                acc[3].max(r.copy[3]),
            ]
        });
        let pixels: u64 = regions.iter().map(|r| FrameStats::area(r.copy)).sum();
        self.frame_stats.last_region = copy_union;
        self.frame_stats.last_pixels = pixels;
        self.frame_stats.total_pixels += pixels;
        self.surface.needs_present = true;

        let whole = [0, 0, size.0 as i32, size.1 as i32];
        let drawn = TimedRepaint {
            rects: regions.len(),
            pixels: regions.iter().map(|r| FrameStats::area(r.draw)).sum(),
            cpu_us: 0.0,
        };
        let target = self.surface.target.as_ref().expect("target");
        let timed = regions.iter().all(|r| r.draw != whole)
            && self.damage.begin(&self.context, &target.texture);
        let started = Instant::now();

        let rasterizer = if self.options.bitmap_text {
            text.backend().rasterizer().cloned()
        } else {
            None
        };
        if let Some(renderer) = &mut self.text_renderer
            && rasterizer.is_some()
        {
            renderer.begin_frame(text.font_epoch());
        }

        let mut encoded_surfaces = Vec::with_capacity(regions.len());
        for reg in &regions {
            let device = &self.context.device;
            let bitmap = rasterizer.as_deref().map(|rasterizer| {
                let renderer = self.text_renderer.get_or_insert_with(|| {
                    let mut r = TextRenderer::new(
                        device,
                        &[ENCODED_FORMAT, WORK_FORMAT],
                        self.options.glyph_atlas,
                    );
                    r.begin_frame(text.font_epoch());
                    r
                });
                BitmapText {
                    renderer,
                    rasterizer,
                    device,
                    queue: &self.context.queue,
                }
            });
            let (surface, found) = encode_frame(
                frame,
                self.surface.scale_factor,
                reg.draw,
                device.limits().max_texture_dimension_2d,
                &self.surface.layer_cache,
                text,
                &mut self.fonts,
                &self.images,
                &mut self.textures,
                &self.paths,
                bitmap,
            );
            self.report(found);
            encoded_surfaces.push((surface, *reg));
        }

        if let Some(renderer) = &mut self.text_renderer {
            renderer.upload(&self.context.device, &self.context.queue);
        }

        let clear = self.options.clear_color;
        if encoded_surfaces.len() == 1
            && encoded_surfaces[0].1.draw == whole
            && encoded_surfaces[0].1.copy == whole
        {
            let (surface, _) = encoded_surfaces.pop().unwrap();
            self.render_surface(surface, Dest::Root, clear)?;
        } else {
            for (surface, reg) in encoded_surfaces {
                let draw_extent = (
                    (reg.draw[2] - reg.draw[0]) as u32,
                    (reg.draw[3] - reg.draw[1]) as u32,
                );
                let copy_extent = (
                    (reg.copy[2] - reg.copy[0]) as u32,
                    (reg.copy[3] - reg.copy[1]) as u32,
                );
                let src_offset = (
                    (reg.copy[0] - reg.draw[0]) as u32,
                    (reg.copy[1] - reg.draw[1]) as u32,
                );
                let slot = self.filters.acquire(&self.context.device, draw_extent);
                self.render_surface(surface, Dest::Slot(slot), clear)?;
                self.copy_into_target(slot, src_offset, copy_extent, (reg.copy[0], reg.copy[1]));
                self.filters.release(slot);
            }
        }
        self.filters.flush(&self.context.queue);
        if timed {
            let cpu_us = started.elapsed().as_secs_f64() * 1e6;
            let target = self.surface.target.as_ref().expect("target");
            self.damage.end(
                &self.context,
                &target.texture,
                TimedRepaint { cpu_us, ..drawn },
            );
        }

        self.surface
            .layer_cache
            .finish_frame(frame, &mut self.filters, budget);
        self.images.settle();
        self.paths.settle();
        Ok(())
    }
}

impl<T: TextBackend> RenderBackend<TextHost<T>> for VelloBackend<T> {
    type Error = VelloBackendError;

    fn damage_policy(&self, window: WindowId) -> DamagePolicy {
        // Parked unless it is the active one, or the first ever asked about.
        let surface = self.parked.get(&window).unwrap_or(&self.surface);
        self.damage
            .optimizer
            .policy()
            .to_logical(surface.scale_factor)
    }

    fn begin_frame(&mut self, window: WindowId, size: Size<f32>) -> Result<(), Self::Error> {
        self.select(window)?;
        self.surface.presented = false;
        let width = (size.width * self.surface.scale_factor).round().max(1.0) as u32;
        let height = (size.height * self.surface.scale_factor).round().max(1.0) as u32;
        if (width, height) != self.surface.size_px {
            self.surface.size_px = (width, height);
            if let Some(presenter) = &mut self.surface.presenter {
                presenter.config.width = width;
                presenter.config.height = height;
                presenter
                    .surface
                    .configure(&self.context.device, &presenter.config);
            }
        }
        self.ensure_target();
        Ok(())
    }

    fn submit(&mut self, frame: &FrameView<'_>, text: &mut TextHost<T>) -> Result<(), Self::Error> {
        let submitted = self.submit_frame(frame, text);
        if submitted.is_err() {
            // What was drawn of it is anyone's guess, in the frame and in the
            // cached layers alike.
            self.invalidate();
        }
        submitted
    }

    fn end_frame(&mut self) -> Result<(), Self::Error> {
        if self.surface.presenter.is_none() || !self.surface.needs_present {
            // Nothing new to show: the window still has the last frame.
            self.surface.presented = true;
            return Ok(());
        }
        let Some(frame) = self.acquire()? else {
            return Ok(());
        };
        let presenter = self.surface.presenter.as_ref().expect("presenting backend");
        let target = self
            .surface
            .target
            .as_ref()
            .expect("begin_frame ensures a target");
        let bind_group = target.bind_group.as_ref().expect("presenting target");
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder =
            self.context
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("xui-vello blit"),
                });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("xui-vello blit"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&presenter.blit_pipeline);
            pass.set_bind_group(0, bind_group, &[]);
            pass.draw(0..3, 0..1);
        }
        self.context.queue.submit([encoder.finish()]);
        self.context.queue.present(frame);
        self.surface.needs_present = false;
        self.surface.presented = true;
        Ok(())
    }

    fn did_present(&self) -> bool {
        self.surface.presented
    }

    fn resize(&mut self, _window: WindowId, _size: Size<f32>) -> Result<(), Self::Error> {
        // `begin_frame` reconfigures from the size it is given.
        Ok(())
    }

    fn set_factor(&mut self, window: WindowId, factor: f32) -> Result<(), Self::Error> {
        let Self {
            surface,
            window: active,
            parked,
            filters,
            ..
        } = self;
        let surface = if active.is_none_or(|active| active == window) {
            surface
        } else {
            parked
                .get_mut(&window)
                .ok_or(VelloBackendError::UnknownWindow)?
        };
        surface.scale_factor = factor;
        surface.invalidate(filters);
        Ok(())
    }

    fn remove_surface(&mut self, window: WindowId) {
        if let Some(mut parked) = self.parked.remove(&window) {
            parked.layer_cache.clear(&mut self.filters);
            return;
        }
        if self.window != Some(window) {
            return;
        }
        // The window last drawn: another takes its place, so the backend
        // never holds a closed window's surface.
        let next = self.parked.keys().next().copied();
        match next.and_then(|next| Some((next, self.parked.remove(&next)?))) {
            Some((next, surface)) => {
                let mut closed = std::mem::replace(&mut self.surface, surface);
                closed.layer_cache.clear(&mut self.filters);
                self.window = Some(next);
            }
            None => {
                self.surface.layer_cache.clear(&mut self.filters);
                self.surface = WindowSurface::new(None, (1, 1), self.surface.scale_factor);
                self.window = None;
            }
        }
    }

    fn handle_node_lifecycle(&mut self, _event: &NodeLifecycleEvent) {}
}

/// An instance of whichever API wgpu prefers, or `WGPU_BACKEND` names.
fn any_instance() -> wgpu::Instance {
    wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env())
}

/// The surface of `window`, with an adapter that can draw it.
///
/// On Windows through Direct3D 12 if that can, unless `WGPU_BACKEND` says what to
/// use. The compositor takes a window's frames from DXGI, and drivers do not
/// always get a Vulkan or an OpenGL swapchain's there: with the display off --
/// a machine used from afar -- they are dropped, the window stays blank, and
/// presenting does not wait.
async fn open_surface(
    window: &Arc<dyn SurfaceTarget>,
) -> Result<(wgpu::Instance, wgpu::Surface<'static>, wgpu::Adapter), VelloBackendError> {
    #[cfg(windows)]
    if std::env::var_os("WGPU_BACKEND").is_none() {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle_from_env();
        descriptor.backends = wgpu::Backends::DX12;
        match open_surface_on(wgpu::Instance::new(descriptor), window).await {
            // The rasterizer that is there without a GPU, which another API may
            // well know of.
            Ok((.., adapter)) if adapter.get_info().device_type == wgpu::DeviceType::Cpu => {}
            Ok(opened) => return Ok(opened),
            Err(error) => log::info!("not drawing with Direct3D 12: {error}"),
        }
    }
    open_surface_on(any_instance(), window).await
}

async fn open_surface_on(
    instance: wgpu::Instance,
    window: &Arc<dyn SurfaceTarget>,
) -> Result<(wgpu::Instance, wgpu::Surface<'static>, wgpu::Adapter), VelloBackendError> {
    let surface = instance.create_surface(window.clone())?;
    let adapter = instance
        .request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        })
        .await?;
    let features = adapter.get_texture_format_features(SCENE_FORMAT);
    if !features
        .allowed_usages
        .contains(wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING)
    {
        return Err(VelloBackendError::UnsupportedVectorTarget);
    }
    Ok((instance, surface, adapter))
}

/// The configuration a window's surface is presented with, at `size`.
fn surface_config(
    adapter: &wgpu::Adapter,
    surface: &wgpu::Surface<'static>,
    size: xui_shell::PhysicalSize,
) -> Result<wgpu::SurfaceConfiguration, VelloBackendError> {
    let mut config = surface
        .get_default_config(adapter, size.width.max(1), size.height.max(1))
        .ok_or(VelloBackendError::UnsupportedSurface)?;
    // Vello's output is already sRGB-encoded, so present through a
    // non-sRGB format and let the blit copy bytes through unchanged.
    let formats = surface.get_capabilities(adapter).formats;
    let linear = config.format.remove_srgb_suffix();
    config.format = if formats.contains(&linear) {
        linear
    } else {
        formats
            .iter()
            .copied()
            .find(|format| !format.is_srgb())
            .unwrap_or(config.format)
    };
    config.present_mode = wgpu::PresentMode::AutoVsync;
    config.usage = wgpu::TextureUsages::RENDER_ATTACHMENT;
    Ok(config)
}

/// Draws every window on one device, with one set of caches.
impl<T: TextBackend> SurfaceBackend for VelloBackend<T> {
    fn supports_surfaces(&self) -> bool {
        self.gpu.is_some()
    }

    fn bind_primary(&mut self, window: WindowId) {
        if self.window.is_none() {
            self.window = Some(window);
        }
    }

    fn attach_surface(
        &mut self,
        window: WindowId,
        surface: Arc<dyn SurfaceTarget>,
    ) -> Result<(), PlatformError> {
        self.attach(window, surface)
            .map_err(|error| PlatformError::new(error.to_string()))
    }
}

/// Whether a band drawn on `clear` covers every pixel, so its straight alpha
/// is premultiplied too.
fn opaque(clear: Color) -> bool {
    clear.a >= 1.0
}

/// Vello's parameters for one band of `extent` on `base`.
fn render_params(extent: (u32, u32), base: Color) -> RenderParams {
    RenderParams {
        base_color: AlphaColor::<Srgb>::new(color_array(base)),
        width: extent.0,
        height: extent.1,
        antialiasing_method: AaConfig::Area,
    }
}

fn color_array(color: Color) -> [f32; 4] {
    [color.r, color.g, color.b, color.a]
}

fn new_renderer(device: &wgpu::Device) -> Result<Renderer, VelloBackendError> {
    Ok(Renderer::new(
        device,
        RendererOptions {
            antialiasing_support: AaSupport::area_only(),
            ..RendererOptions::default()
        },
    )?)
}

fn create_blit_pipeline(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
) -> (wgpu::RenderPipeline, wgpu::BindGroupLayout) {
    let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("xui-vello blit layout"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: false },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        }],
    });
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("xui-vello blit"),
        source: wgpu::ShaderSource::Wgsl(include_str!("blit.wgsl").into()),
    });
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("xui-vello blit"),
        bind_group_layouts: &[Some(&layout)],
        immediate_size: 0,
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("xui-vello blit"),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            compilation_options: Default::default(),
            targets: &[Some(format.into())],
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    });
    (pipeline, layout)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RepaintRegion {
    draw: [i32; 4],
    copy: [i32; 4],
}

#[derive(Debug, Clone, Copy)]
struct RootBackdropReader {
    bounds: [i32; 4],
    pad: [i32; 4],
}

fn coalesce_physical_rects(rects: &mut Vec<[i32; 4]>) {
    let mut i = 0;
    while i < rects.len() {
        let mut merged = false;
        let a = rects[i];
        for j in (i + 1)..rects.len() {
            let b = rects[j];
            if a[0] <= b[2] && a[2] >= b[0] && a[1] <= b[3] && a[3] >= b[1] {
                rects[i] = [
                    a[0].min(b[0]),
                    a[1].min(b[1]),
                    a[2].max(b[2]),
                    a[3].max(b[3]),
                ];
                rects.swap_remove(j);
                merged = true;
                break;
            }
        }
        if !merged {
            i += 1;
        }
    }
}

fn transform_expansion(tf: xui_interface::Affine, exp: SampleExpansion) -> SampleExpansion {
    if exp == SampleExpansion::ZERO {
        return SampleExpansion::ZERO;
    }
    let origin = tf.transform_point(Point::zero());
    let local = Bounds::new(
        Point::new(-exp.left, -exp.top),
        Point::new(exp.right, exp.bottom),
    );
    let mapped = tf.transform_bounds(local);
    SampleExpansion {
        left: (origin.x - mapped.min.x).max(0.0),
        top: (origin.y - mapped.min.y).max(0.0),
        right: (mapped.max.x - origin.x).max(0.0),
        bottom: (mapped.max.y - origin.y).max(0.0),
    }
}

/// Collects every active backdrop-reading layer reachable from `root_layer`
/// directly or exclusively through `Passthrough` ancestors, mapped into root
/// physical pixels together with its kernel sample expansion.
fn collect_root_backdrop_readers(
    frame: &FrameView<'_>,
    scale: f32,
    whole: [i32; 4],
) -> Vec<RootBackdropReader> {
    let root_id = frame.root_layer_id();
    let mut out = Vec::new();
    for layer in frame.layers() {
        if layer.is_root || !layer.placed_visible || !layer.program_reads_backdrop {
            continue;
        }
        let mut area = layer.world_bounds;
        let mut reach = layer.backdrop_expansion();
        let mut cur_parent = layer.parent;
        let mut reaches_root = false;

        while let Some(pid) = cur_parent {
            if pid == root_id {
                reaches_root = true;
                break;
            }
            let Some(anc) = frame.layer(pid) else {
                break;
            };
            if anc.backdrop_isolation != BackdropIsolation::Passthrough || !anc.placed_visible {
                break;
            }
            let Some(clipped) = anc.composite.transform.transform_bounds(area) & anc.world_bounds
            else {
                break;
            };
            area = clipped;
            reach = transform_expansion(anc.composite.transform, reach)
                .then(anc.backdrop_expansion())
                .then(anc.visual_expansion());
            cur_parent = anc.parent;
        }

        if !reaches_root {
            continue;
        }
        let b = [
            ((area.min.x * scale).floor() as i32).max(whole[0]),
            ((area.min.y * scale).floor() as i32).max(whole[1]),
            ((area.max.x * scale).ceil() as i32).min(whole[2]),
            ((area.max.y * scale).ceil() as i32).min(whole[3]),
        ];
        if b[2] <= b[0] || b[3] <= b[1] {
            continue;
        }
        let pad = [
            (reach.left * scale).ceil() as i32 + 1,
            (reach.top * scale).ceil() as i32 + 1,
            (reach.right * scale).ceil() as i32 + 1,
            (reach.bottom * scale).ceil() as i32 + 1,
        ];
        out.push(RootBackdropReader { bounds: b, pad });
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn blit_shader_parses_as_wgsl() {
        naga::front::wgsl::parse_str(include_str!("blit.wgsl")).expect("blit.wgsl");
    }
}

/// A texture's pixels as tightly packed rows.
pub(crate) fn read_texture(
    context: &WgpuContext,
    texture: &wgpu::Texture,
    (width, height): (u32, u32),
) -> Result<Vec<u8>, VelloBackendError> {
    let device = &context.device;
    // Rows in a buffer copy are padded to a 256-byte multiple.
    let unpadded = width * 4;
    let padded = unpadded.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("xui-vello readback"),
        size: padded as u64 * height as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("xui-vello readback"),
    });
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded),
                rows_per_image: Some(height),
            },
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    context.queue.submit([encoder.finish()]);

    let (sender, receiver) = std::sync::mpsc::channel();
    buffer
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |result| {
            let _ = sender.send(result);
        });
    device
        .poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        })
        .map_err(|error| VelloBackendError::Readback(error.to_string()))?;
    receiver
        .recv()
        .map_err(|error| VelloBackendError::Readback(error.to_string()))?
        .map_err(|error| VelloBackendError::Readback(error.to_string()))?;

    let mapped = buffer
        .slice(..)
        .get_mapped_range()
        .map_err(|error| VelloBackendError::Readback(error.to_string()))?;
    let mut pixels = Vec::with_capacity((unpadded * height) as usize);
    for row in mapped.chunks_exact(padded as usize) {
        pixels.extend_from_slice(&row[..unpadded as usize]);
    }
    drop(mapped);
    buffer.unmap();
    Ok(pixels)
}
