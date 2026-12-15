//! Retained vector drawing.
//!
//! Three things a canvas has to get right, kept separate here because folding
//! them into one retained scene is what made the old design awkward:
//!
//! **Where the drawing comes from.** [`CanvasContent::Scene`] is authored by
//! the caller before layout, so it can only use sizes the caller already knows.
//! [`CanvasContent::Painter`] is a closure evaluated *after* layout, handed the
//! node's measured size, its resolved style, the scale factor, and the frame's
//! time -- everything a drawing needs to fill the box it was actually given
//! instead of a box its author guessed at, and to be at the right point of an
//! animation while doing it.
//!
//! **How a change reaches the screen.** A canvas is a leaf: its content changes
//! nothing about layout or the component tree. So [`CanvasController`] marks its
//! host nodes directly through [`RepaintQueue`], and the runtime reports
//! that pending work from `is_dirty`. No component rebuilds, and the content
//! revision stays out of `props_hash` for the same reason.
//!
//! **What the renderer is asked to do.** Commands lower to render primitives in
//! runs of adjacent same-kind commands. Analytic shapes become instanced SDF
//! quads; only paths open a vector run, which is the one expensive kind. The
//! order a chart naturally emits in -- grid shapes, series paths, marker shapes,
//! labels -- costs exactly one vector run. Lowering happens once per compile,
//! so a repaint reuses the scenes it built, and with them every compiled path
//! the backend has cached.

use super::roles::{
    EnvDeps, HostBinding, PaintContent, PrepareOutcome, PreparePaint, PreparePaintCx,
};
use std::{cell::RefCell, fmt, rc::Rc, sync::Arc};

use crate::capability::CommitCx;
use crate::clock::FrameTime;
use crate::mailbox::{ControllerMailbox, MailboxBindings};
use crate::node::{Draft, WidgetT};
use crate::render::{
    BatchClip, BatchClipId, BatchContent, BatchItem, BatchPrimitive, ClipShape, PaintSink,
    Primitive, ShapePrimitive, TextPrimitive, VectorPrimitive,
};
use crate::text::TextLayoutHandle;
#[cfg(feature = "wgpu")]
use xui_interface::ExternalTextureHandle;
use xui_interface::{
    Affine, Bounds, Color, ComputedColorStyle, ComputedStrokeStyle, ComputedStyle,
    ExternalTextureId, NodeId, PathData, PathFill, PathStroke, Point, Sampling, Shape, Size,
    StrokeLineStyle, TextBackend, TextLayoutConstraints, TextLayoutInput, TextPaintProps,
    TextPaintStyle, TextProps, TextStroke, Theme, VectorCommand, VectorScene, WidgetUpdateFlags,
};

use xui_macros::widget;

/// Caller-chosen identity for a pickable region. See [`CanvasController::pick`].
pub type CanvasPickTag = u32;

/// Where a canvas's drawing comes from.
///
/// A retained scene is authored before layout runs, so it can only use sizes
/// the caller already knows -- which is why size-dependent drawings used to end
/// up with their dimensions hard-coded. A painter is evaluated *after* layout
/// with the node's measured size, so it can fill whatever box it was given, and
/// with the frame's time, so successive drawings animate against one clock.
#[derive(Clone)]
pub enum CanvasContent {
    Scene(VectorScene),
    Painter(Rc<dyn Fn(&mut CanvasPainter<'_>)>),
    /// Drawn by the application's own GPU code. See
    /// [`CanvasController::with_gpu_painter`].
    #[cfg(feature = "wgpu")]
    GpuPainter(Rc<dyn GpuPainter>),
}

impl CanvasContent {
    #[cfg(feature = "wgpu")]
    fn gpu_painter<S: 'static>(
        draw: impl Fn(&mut Option<S>, &mut CanvasGpuPainter<'_>) + 'static,
    ) -> Self {
        Self::GpuPainter(Rc::new(GpuPainterFn {
            draw,
            state: RefCell::new(None),
        }))
    }

    /// Whether a change in the node's measured size invalidates the drawing.
    fn is_size_dependent(&self) -> bool {
        match self {
            Self::Scene(_) => false,
            Self::Painter(_) => true,
            // The target is allocated to the node's measured size, so a resize
            // is a reallocation and a redraw.
            #[cfg(feature = "wgpu")]
            Self::GpuPainter(_) => true,
        }
    }
}

impl PartialEq for CanvasContent {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Scene(a), Self::Scene(b)) => a == b,
            (Self::Painter(a), Self::Painter(b)) => std::ptr::addr_eq(Rc::as_ptr(a), Rc::as_ptr(b)),
            #[cfg(feature = "wgpu")]
            (Self::GpuPainter(a), Self::GpuPainter(b)) => {
                std::ptr::addr_eq(Rc::as_ptr(a), Rc::as_ptr(b))
            }
            _ => false,
        }
    }
}

impl fmt::Debug for CanvasContent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Scene(scene) => f.debug_tuple("Scene").field(scene).finish(),
            Self::Painter(_) => f.write_str("Painter(..)"),
            #[cfg(feature = "wgpu")]
            Self::GpuPainter(_) => f.write_str("GpuPainter(..)"),
        }
    }
}

impl Default for CanvasContent {
    fn default() -> Self {
        Self::Scene(VectorScene::default())
    }
}

/// The GPU device a canvas GPU painter draws with.
///
/// Handed to the runtime by the renderer at startup, because it must be the
/// *renderer's* device: a texture from any other one cannot be composited
/// without a copy, which is the whole point of this path.
///
/// The renderer has one to share only when it was built for it -- under
/// `xui-winit` that is the `skia-wgpu` feature. Without it the type still
/// exists but cannot be built, and a GPU painter simply never runs.
#[derive(Clone)]
pub struct CanvasGpuContext {
    #[cfg(feature = "wgpu")]
    device: wgpu::Device,
    #[cfg(feature = "wgpu")]
    queue: wgpu::Queue,
}

#[cfg(feature = "wgpu")]
impl CanvasGpuContext {
    /// Wraps the renderer's device. Under `xui-skia`, the two handles come from
    /// `SkiaBackend::wgpu_context`.
    pub fn new(device: wgpu::Device, queue: wgpu::Queue) -> Self {
        Self { device, queue }
    }

    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }
}

impl fmt::Debug for CanvasGpuContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CanvasGpuContext")
    }
}

/// The format a canvas GPU target is allocated with, and the one a pipeline
/// drawing into it must declare.
///
/// sRGB rather than linear so that a shader writing `1.0` produces the same
/// colour as `Color::WHITE` elsewhere in the UI: the hardware encodes on write
/// and the renderer decodes on sample, so values round-trip instead of being
/// gamma-shifted by the compositing step.
#[cfg(feature = "wgpu")]
pub const CANVAS_GPU_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;

/// Usages a canvas GPU target is allocated with: the painter renders into it
/// and the renderer samples it.
#[cfg(feature = "wgpu")]
pub const CANVAS_GPU_USAGES: wgpu::TextureUsages =
    wgpu::TextureUsages::RENDER_ATTACHMENT.union(wgpu::TextureUsages::TEXTURE_BINDING);

/// Everything a drawing is given about the frame it is being drawn for.
///
/// Bundled rather than passed as a row of positional arguments because it is
/// the same set of facts for every kind of painter, and because it is the
/// natural home for anything later frames need to agree on -- [`Self::time`]
/// being the first of those.
#[derive(Clone, Copy)]
pub(crate) struct CanvasFrame<'a> {
    /// The node's measured size, in logical pixels.
    pub size: Size<f32>,
    pub style: &'a ComputedStyle,
    pub theme: &'a Rc<Theme>,
    pub scale_factor: f32,
    /// The text backend's font epoch. Metrics a painter measured are only
    /// good while it holds.
    pub font_epoch: u64,
    /// The frame's time, sampled once by the runtime. See
    /// [`CanvasPainter::time`].
    pub time: FrameTime,
    /// The renderer's device, when it has one to share. Only a GPU painter
    /// reads it, and that is the one kind of painter a build without `wgpu`
    /// cannot have.
    #[cfg_attr(not(feature = "wgpu"), allow(dead_code))]
    pub gpu: Option<&'a CanvasGpuContext>,
}

/// The GPU drawing surface handed to a [`CanvasContent::GpuPainter`] each draw.
///
/// The target is the framework's: allocated at the node's measured size in
/// physical pixels, reallocated when that changes, and composited into the
/// surrounding UI afterwards. A draw records a render pass into
/// [`Self::target`] and submits on [`Self::queue`]; nothing has to be
/// registered by hand.
///
/// The painter's own state -- pipelines, layouts, buffers -- is kept by the
/// canvas across draws; see [`CanvasController::with_gpu_painter`].
#[cfg(feature = "wgpu")]
pub struct CanvasGpuPainter<'a> {
    device: &'a wgpu::Device,
    queue: &'a wgpu::Queue,
    target: &'a wgpu::TextureView,
    size: Size<u32>,
    logical_size: Size<f32>,
    scale_factor: f32,
    style: &'a ComputedStyle,
    theme: &'a Theme,
    time: FrameTime,
    picks: Vec<CanvasPick>,
    repaint: bool,
    text: CanvasTextMeasurer<'a>,
}

#[cfg(feature = "wgpu")]
impl<'a> CanvasGpuPainter<'a> {
    /// Asks for another frame after this one.
    ///
    /// This is how a canvas animates: the painter says, each time it draws,
    /// whether it wants to draw again. The runtime schedules the next frame,
    /// the presenter paces it at vsync, and the loop stops the moment a draw
    /// goes by without asking.
    ///
    /// Per-frame rather than a flag left on somewhere, because the painter is
    /// the only place that knows whether the animation is finished:
    ///
    /// ```ignore
    /// let started = *shader.started.get_or_insert(gpu.time().timestamp());
    /// if gpu.time().timestamp() - started < Duration::from_secs(2) {
    ///     gpu.request_repaint();
    /// }
    /// ```
    ///
    /// Measured against [`Self::time`] rather than an `Instant` the painter
    /// captured itself. The two agree only while frames keep coming: a wall
    /// clock runs through an occluded window and a stalled frame, so a painter
    /// reading one resumes by jumping to wherever real time got to, while this
    /// one resumes where it stopped.
    ///
    /// A canvas that animates forever calls it unconditionally. Nothing else
    /// has to remember to turn it off.
    pub fn request_repaint(&mut self) -> &mut Self {
        self.repaint = true;
        self
    }
    /// The time of the frame being drawn. See [`CanvasPainter::time`].
    pub fn time(&self) -> FrameTime {
        self.time
    }

    /// The renderer's device. Pipelines and buffers must be created on it.
    pub fn device(&self) -> &'a wgpu::Device {
        self.device
    }

    /// The renderer's queue. Submitting here is enough -- the renderer samples
    /// the target on the same queue, so submission order does the ordering.
    pub fn queue(&self) -> &'a wgpu::Queue {
        self.queue
    }

    /// The colour attachment to render into, in [`CANVAS_GPU_FORMAT`].
    pub fn target(&self) -> &'a wgpu::TextureView {
        self.target
    }

    pub fn format(&self) -> wgpu::TextureFormat {
        CANVAS_GPU_FORMAT
    }

    /// The target's size in physical pixels -- the viewport a pipeline should
    /// assume.
    pub fn size(&self) -> Size<u32> {
        self.size
    }

    /// The node's measured size in logical pixels, which is the rectangle the
    /// result is composited into.
    pub fn logical_size(&self) -> Size<f32> {
        self.logical_size
    }

    pub fn scale_factor(&self) -> f32 {
        self.scale_factor
    }

    pub fn style(&self) -> &'a ComputedStyle {
        self.style
    }

    pub fn theme(&self) -> &'a Theme {
        self.theme
    }

    /// The layout geometry of `props` under `constraints`, in logical pixels,
    /// from the application's real text backend. Same as
    /// [`CanvasPainter::measure_text`].
    ///
    /// A GPU painter cannot place text in its target; this is for sizing what
    /// it draws around text -- a plot area that leaves room for labels a
    /// vector layer above it places, say. The two measure the same layout
    /// entry, so they agree.
    pub fn measure_text(
        &mut self,
        props: &TextProps,
        constraints: TextLayoutConstraints,
    ) -> CanvasTextMetrics {
        self.text.measure(props, constraints)
    }

    /// The text measurer itself. See [`CanvasTextMeasurer`].
    pub fn text_measurer(&mut self) -> &mut CanvasTextMeasurer<'a> {
        &mut self.text
    }

    /// Records a region that [`CanvasController::pick`] can hit-test, in
    /// logical pixels. Same semantics as [`CanvasPainter::pick`].
    pub fn pick(&mut self, tag: CanvasPickTag, bounds: Bounds) -> &mut Self {
        self.picks.push(CanvasPick { tag, bounds });
        self
    }
}

/// A canvas GPU painter, with its state type erased.
///
/// Implemented once, for the closure [`CanvasController::with_gpu_painter`]
/// takes. It exists so that [`CanvasContent`] can hold a painter without naming
/// the caller's state type.
#[cfg(feature = "wgpu")]
pub trait GpuPainter {
    fn draw(&self, painter: &mut CanvasGpuPainter<'_>);
}

/// A GPU painter's closure and the state it keeps between draws.
///
/// Living inside the `Rc` that holds the closure is what keeps it correct:
/// replacing a controller's content drops the state with it, so nothing has to
/// track which pipelines belonged to which painter.
#[cfg(feature = "wgpu")]
struct GpuPainterFn<S, Draw> {
    draw: Draw,
    state: RefCell<Option<S>>,
}

#[cfg(feature = "wgpu")]
impl<S, Draw> GpuPainter for GpuPainterFn<S, Draw>
where
    Draw: Fn(&mut Option<S>, &mut CanvasGpuPainter<'_>),
{
    fn draw(&self, painter: &mut CanvasGpuPainter<'_>) {
        (self.draw)(&mut self.state.borrow_mut(), painter);
    }
}

/// A pickable region recorded while painting.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CanvasPick {
    pub tag: CanvasPickTag,
    pub bounds: Bounds,
}

/// Geometry produced by shaping text for a canvas.
///
/// Values are in logical pixels and describe layout geometry, not rasterized
/// glyph (ink) bounds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CanvasTextMetrics {
    pub size: Size<f32>,
    pub first_baseline: Option<f32>,
    pub line_count: usize,
}

/// A shaped canvas text layout ready to be positioned and drawn.
///
/// Construct one with [`CanvasPainter::layout_text`]. Keeping measurement and
/// drawing in one value guarantees that both operations use the same wrapping
/// constraint and hit the same content-addressed layout entry.
#[derive(Debug)]
pub struct CanvasTextLayout {
    props: Arc<TextProps>,
    constraints: TextLayoutConstraints,
    metrics: CanvasTextMetrics,
}

impl CanvasTextLayout {
    pub fn metrics(&self) -> CanvasTextMetrics {
        self.metrics
    }

    pub fn constraints(&self) -> TextLayoutConstraints {
        self.constraints
    }

    /// Size of the layout box used when drawing at an origin.
    ///
    /// A definite width is preserved even when the visible text is narrower,
    /// so paragraph alignment behaves exactly as it did during shaping.
    pub fn box_size(&self) -> Size<f32> {
        let width = match self.constraints {
            TextLayoutConstraints::Definate(width) => width.max(0.0),
            TextLayoutConstraints::Unbound | TextLayoutConstraints::MinSize => {
                self.metrics.size.width
            }
        };
        Size::new(width, self.metrics.size.height)
    }
}

/// Shapes text against the application's real text backend, for any painter.
///
/// Both [`CanvasPainter`] and [`CanvasGpuPainter`] hand one out, so code that
/// lays out labels -- axis ticks, legends, the margin a plot reserves for
/// them -- takes `&mut CanvasTextMeasurer` and works under either painter.
/// Layouts are content-addressed in [`crate::text::TextHost`]: measuring here
/// and drawing the same props under the same constraint later shapes once.
pub struct CanvasTextMeasurer<'a> {
    measure: &'a mut dyn FnMut(&TextProps, TextLayoutConstraints) -> CanvasTextMetrics,
}

impl<'a> CanvasTextMeasurer<'a> {
    fn new(
        measure: &'a mut dyn FnMut(&TextProps, TextLayoutConstraints) -> CanvasTextMetrics,
    ) -> Self {
        Self { measure }
    }

    /// The layout geometry of `props` shaped under `constraints`.
    pub fn measure(
        &mut self,
        props: &TextProps,
        constraints: TextLayoutConstraints,
    ) -> CanvasTextMetrics {
        (self.measure)(props, constraints)
    }

    /// Shapes `props` and keeps it, with its constraint, ready for
    /// [`CanvasPainter::draw_text`].
    pub fn layout(
        &mut self,
        props: TextProps,
        constraints: TextLayoutConstraints,
    ) -> CanvasTextLayout {
        let metrics = self.measure(&props, constraints);
        CanvasTextLayout {
            props: Arc::new(props),
            constraints,
            metrics,
        }
    }
}

/// The drawing surface handed to a [`CanvasContent::Painter`].
///
/// Everything here is in canvas-local coordinates: the origin is the node's
/// top-left corner, and [`CanvasPainter::size`] is its measured size.
pub struct CanvasPainter<'a> {
    commands: Vec<VectorCommand>,
    picks: Vec<CanvasPick>,
    size: Size<f32>,
    style: &'a ComputedStyle,
    theme: &'a Theme,
    scale_factor: f32,
    time: FrameTime,
    repaint: bool,
    text: CanvasTextMeasurer<'a>,
}

impl<'a> CanvasPainter<'a> {
    fn new(
        frame: &CanvasFrame<'a>,
        measure_text: &'a mut dyn FnMut(&TextProps, TextLayoutConstraints) -> CanvasTextMetrics,
    ) -> Self {
        Self {
            commands: Vec::new(),
            picks: Vec::new(),
            size: frame.size,
            style: frame.style,
            theme: frame.theme,
            scale_factor: frame.scale_factor,
            time: frame.time,
            repaint: false,
            text: CanvasTextMeasurer::new(measure_text),
        }
    }

    /// The time of the frame being drawn.
    ///
    /// A drawing that moves reads its clock here rather than from an `Instant`
    /// of its own. This one is sampled once per frame by the runtime, so every
    /// drawing in a frame moves by the same step, and it advances only across
    /// frames that were actually produced, so an occluded window or a stalled
    /// frame is a pause rather than a jump.
    pub fn time(&self) -> FrameTime {
        self.time
    }

    /// Asks for another frame after this one.
    ///
    /// The vector counterpart of [`CanvasGpuPainter::request_repaint`], with
    /// the same contract: each drawing says whether it wants another, and the
    /// loop stops the moment one goes by without asking. Use it for a drawing
    /// that animates itself; [`CanvasController::invalidate`] is for the other
    /// direction, where something outside the painter changed.
    pub fn request_repaint(&mut self) -> &mut Self {
        self.repaint = true;
        self
    }

    /// The node's measured size. This is the whole point of a painter.
    pub fn size(&self) -> Size<f32> {
        self.size
    }

    pub fn width(&self) -> f32 {
        self.size.width
    }

    pub fn height(&self) -> f32 {
        self.size.height
    }

    /// The full drawing area, with its origin at zero.
    pub fn bounds(&self) -> Bounds {
        Bounds::from_origin_size(Point::new(0.0, 0.0), self.size)
    }

    /// The node's resolved style, so a drawing can follow the surrounding UI
    /// instead of hard-coding colors that a theme switch will not reach.
    pub fn style(&self) -> &ComputedStyle {
        self.style
    }

    pub fn theme(&self) -> &Theme {
        self.theme
    }

    /// The inherited text color, the canvas equivalent of `currentColor`.
    pub fn color(&self) -> Color {
        self.style.text.color
    }

    pub fn scale_factor(&self) -> f32 {
        self.scale_factor
    }

    /// The thinnest line that still lands on a whole device pixel.
    pub fn hairline(&self) -> f32 {
        1.0 / self.scale_factor.max(f32::EPSILON)
    }

    /// Snaps a coordinate to a device pixel edge, so a one-pixel rule does not
    /// smear across two rows.
    pub fn snap(&self, value: f32) -> f32 {
        let scale = self.scale_factor.max(f32::EPSILON);
        (value * scale).round() / scale
    }

    /// Draws an analytic shape. Cheaper than the equivalent path by an order of
    /// magnitude: shapes go to the instanced SDF pipeline instead of starting a
    /// vector run, and they carry gradients that [`PathFill`] cannot.
    pub fn shape(
        &mut self,
        bounds: Bounds,
        shape: Shape,
        fill: Option<ComputedColorStyle>,
        stroke: Option<ComputedStrokeStyle>,
    ) -> &mut Self {
        self.commands.push(VectorCommand::Shape {
            bounds,
            shape,
            fill,
            stroke,
        });
        self
    }

    pub fn rect(&mut self, bounds: Bounds, fill: impl Into<ComputedColorStyle>) -> &mut Self {
        self.shape(bounds, Shape::Rect, Some(fill.into()), None)
    }

    pub fn rounded_rect(
        &mut self,
        bounds: Bounds,
        radius: f32,
        fill: impl Into<ComputedColorStyle>,
    ) -> &mut Self {
        self.shape(bounds, Shape::RoundedRect(radius), Some(fill.into()), None)
    }

    pub fn circle(
        &mut self,
        center: Point,
        radius: f32,
        fill: impl Into<ComputedColorStyle>,
    ) -> &mut Self {
        let bounds = Bounds::from_origin_size(
            Point::new(center.x - radius, center.y - radius),
            Size::new(radius * 2.0, radius * 2.0),
        );
        self.shape(bounds, Shape::Circle, Some(fill.into()), None)
    }

    /// A straight rule. Prefer this over a two-point path: it never starts a
    /// vector run.
    pub fn line(&mut self, from: Point, to: Point, color: Color, width: f32) -> &mut Self {
        let bounds = Bounds::new(
            Point::new(from.x.min(to.x), from.y.min(to.y)),
            Point::new(from.x.max(to.x), from.y.max(to.y)),
        );
        self.shape(
            bounds,
            Shape::Line { from, to },
            None,
            Some(ComputedStrokeStyle {
                color: ComputedColorStyle::Solid(color),
                width,
                line_style: StrokeLineStyle::Solid,
            }),
        )
    }

    pub fn fill_path(&mut self, path: PathData, fill: PathFill) -> &mut Self {
        self.fill_path_with(path, Affine::IDENTITY, fill)
    }

    pub fn fill_path_with(
        &mut self,
        path: PathData,
        transform: Affine,
        fill: PathFill,
    ) -> &mut Self {
        self.commands.push(VectorCommand::FillPath {
            path,
            transform,
            fill,
        });
        self
    }

    pub fn stroke_path(&mut self, path: PathData, stroke: PathStroke) -> &mut Self {
        self.stroke_path_with(path, Affine::IDENTITY, stroke)
    }

    pub fn stroke_path_with(
        &mut self,
        path: PathData,
        transform: Affine,
        stroke: PathStroke,
    ) -> &mut Self {
        self.commands.push(VectorCommand::StrokePath {
            path,
            transform,
            stroke,
        });
        self
    }

    /// Places a text box wrapped to `bounds.width()`.
    ///
    /// Text layouts are content-addressed in [`crate::text::TextHost`], so
    /// labels hit the shaped-layout cache regardless of emission order or
    /// canvas layer.
    pub fn text(&mut self, bounds: Bounds, props: TextProps) -> &mut Self {
        self.text_with(bounds, props, Affine::IDENTITY)
    }

    /// [`CanvasPainter::text`] laid out in `bounds`, then placed by
    /// `transform`. The text is held to its box, which turns with it.
    pub fn text_with(&mut self, bounds: Bounds, props: TextProps, transform: Affine) -> &mut Self {
        self.commands.push(VectorCommand::TextBox {
            bounds,
            props: Arc::new(props),
            constraints: None,
            transform,
            stroke: TextStroke::NONE,
        });
        self
    }

    /// Shapes text without drawing it and returns its layout geometry.
    ///
    /// Measurement uses the application's real text backend and font fallback
    /// rules; [`CanvasPainter::draw_text`] reuses the shaped entry directly.
    pub fn layout_text(
        &mut self,
        props: TextProps,
        constraints: TextLayoutConstraints,
    ) -> CanvasTextLayout {
        self.text.layout(props, constraints)
    }

    /// The layout geometry of `props` under `constraints`, without keeping a
    /// layout to draw.
    pub fn measure_text(
        &mut self,
        props: &TextProps,
        constraints: TextLayoutConstraints,
    ) -> CanvasTextMetrics {
        self.text.measure(props, constraints)
    }

    /// The text measurer itself, for helpers shared with
    /// [`CanvasGpuPainter::text_measurer`].
    pub fn text_measurer(&mut self) -> &mut CanvasTextMeasurer<'a> {
        &mut self.text
    }

    /// Draws a previously shaped layout with its layout-box origin at `origin`.
    pub fn draw_text(&mut self, origin: Point, layout: CanvasTextLayout) -> &mut Self {
        self.draw_text_with(origin, layout, Affine::IDENTITY, TextStroke::NONE)
    }

    /// Draws a shaped layout with its box at `origin`, then places it by
    /// `transform`, in canvas space, every glyph outlined by `stroke`
    /// ([`TextStroke::NONE`] for none).
    ///
    /// The stroke is centred on each glyph's outline and drawn behind its
    /// fill, so `TextStroke::new(4.0, color)` shows a 2px outline around the
    /// text; with a transparent text color it is all that shows. Its ink
    /// reaches `width / 2` past the box, and a box that holds its text to it
    /// lets it.
    ///
    /// A y-axis title is a layout centred on a point and turned a quarter
    /// turn about it:
    ///
    /// ```ignore
    /// let size = layout.box_size();
    /// let origin = Point::new(center.x - size.width / 2.0, center.y - size.height / 2.0);
    /// painter.draw_text_with(
    ///     origin,
    ///     layout,
    ///     Affine::rotate_about(-FRAC_PI_2, center),
    ///     TextStroke::NONE,
    /// );
    /// ```
    pub fn draw_text_with(
        &mut self,
        origin: Point,
        layout: CanvasTextLayout,
        transform: Affine,
        stroke: TextStroke,
    ) -> &mut Self {
        let bounds = Bounds::from_origin_size(origin, layout.box_size());
        self.commands.push(VectorCommand::TextBox {
            bounds,
            props: layout.props,
            constraints: Some(layout.constraints),
            transform,
            stroke,
        });
        self
    }

    /// Clips everything drawn up to the matching [`CanvasPainter::pop_clip`]
    /// to `shape`, inside any clip already open.
    ///
    /// Any [`ClipShape`] -- a rectangle (a [`Bounds`] converts), a rounded
    /// one, or a path, which is how a rotated region is clipped. Marks that
    /// share a clip share one clip node, so a renderer that keeps a clip open
    /// across consecutive draws opens it once; a mark wholly outside the clip
    /// is not drawn at all.
    pub fn push_clip(&mut self, shape: impl Into<ClipShape>) -> &mut Self {
        self.commands.push(VectorCommand::PushClip(shape.into()));
        self
    }

    /// Closes the innermost [`CanvasPainter::push_clip`].
    pub fn pop_clip(&mut self) -> &mut Self {
        self.commands.push(VectorCommand::PopClip);
        self
    }

    /// Draws `draw` clipped to `shape`.
    pub fn with_clip(
        &mut self,
        shape: impl Into<ClipShape>,
        draw: impl FnOnce(&mut Self),
    ) -> &mut Self {
        self.push_clip(shape);
        draw(self);
        self.pop_clip()
    }

    /// Draws a GPU texture the application rendered itself.
    ///
    /// This is the wgpu path: render into a texture with your own pipeline --
    /// WGSL, compute, 3D, whatever the vector commands above cannot express --
    /// register it with the backend once, and place it here. The backend
    /// composites it with no copy, so it takes part in the surrounding drawing
    /// like any other image: clipped, transformed, blended, filtered.
    ///
    /// `id` must already be registered with the renderer (under `xui-skia`,
    /// `SkiaBackend::set_wgpu_texture`), and must stay stable across frames so
    /// the registration is reused. `revision` is what tells the renderer the
    /// *contents* changed -- bump it whenever you redraw into the texture, or
    /// the canvas will keep showing the frame it already painted.
    ///
    /// An unregistered id draws nothing rather than failing the frame: a
    /// texture that is not ready yet is a normal state during startup, and
    /// dropping a frame's worth of the whole canvas for it would be worse.
    pub fn texture(&mut self, id: ExternalTextureId, revision: u64, bounds: Bounds) -> &mut Self {
        self.texture_with(id, revision, bounds, 1.0, Sampling::Linear)
    }

    /// [`CanvasPainter::texture`] with an explicit opacity and sampling mode.
    pub fn texture_with(
        &mut self,
        id: ExternalTextureId,
        revision: u64,
        bounds: Bounds,
        opacity: f32,
        sampling: Sampling,
    ) -> &mut Self {
        self.commands.push(VectorCommand::Texture {
            id,
            // The caller registered this texture with the renderer itself.
            source: None,
            revision,
            bounds,
            opacity,
            sampling,
        });
        self
    }

    /// Records a region that [`CanvasController::pick`] can hit-test.
    ///
    /// Bounds-level, and last emitted wins, which is what a tooltip or a hover
    /// highlight needs. It is deliberately not exact path containment.
    pub fn pick(&mut self, tag: CanvasPickTag, bounds: Bounds) -> &mut Self {
        self.picks.push(CanvasPick { tag, bounds });
        self
    }
}

/// One run of adjacent commands that lower to a single render primitive.
///
/// Grouping is by *adjacency*, not by kind: authoring order is the paint order,
/// so a drawing that emits grid shapes, then a line path, then marker shapes,
/// then labels produces four primitives -- of which exactly one is a vector
/// run, the only expensive kind.
#[derive(Debug, Clone)]
///
/// Every run carries the clip open where it was drawn; a change of clip ends
/// a run.
enum CanvasBatch {
    Shapes(Vec<ShapePrimitive>, Option<Rc<CanvasClip>>),
    Vector(VectorScene, Option<Rc<CanvasClip>>),
    Text {
        handle: TextLayoutHandle,
        bounds: Bounds,
        props: std::sync::Arc<TextProps>,
        constraints: TextLayoutConstraints,
        transform: Affine,
        stroke: TextStroke,
        clip: Option<Rc<CanvasClip>>,
    },
}

/// A clip open while a canvas was drawn, in canvas space, inside `parent`.
///
/// Every run drawn under one push holds the same `Rc`, which is how lowering
/// gives them one [`BatchClip`].
#[derive(Debug, PartialEq)]
struct CanvasClip {
    shape: ClipShape,
    parent: Option<Rc<CanvasClip>>,
}

/// The clip table of a batch, built while lowering: one entry per distinct
/// canvas clip, with the area each leaves visible.
#[derive(Default)]
struct ClipTable {
    clips: Vec<BatchClip>,
    bounds: Vec<Bounds>,
    interned: Vec<(*const CanvasClip, BatchClipId)>,
}

impl ClipTable {
    fn push(
        &mut self,
        shape: ClipShape,
        transform: Affine,
        parent: Option<BatchClipId>,
    ) -> BatchClipId {
        let own = transform.transform_bounds(shape.local_bounds());
        let bounds = match parent {
            Some(parent) => (self.bounds[parent.index()] & own).unwrap_or(Bounds::ZERO),
            None => own,
        };
        let id = BatchClipId(self.clips.len() as u32);
        self.clips.push(BatchClip {
            shape,
            transform,
            parent,
        });
        self.bounds.push(bounds);
        id
    }

    fn intern(&mut self, clip: &Rc<CanvasClip>) -> BatchClipId {
        let key = Rc::as_ptr(clip);
        if let Some((_, id)) = self.interned.iter().find(|(ptr, _)| *ptr == key) {
            return *id;
        }
        let parent = clip.parent.as_ref().map(|parent| self.intern(parent));
        let id = self.push(clip.shape.clone(), Affine::IDENTITY, parent);
        self.interned.push((key, id));
        id
    }

    /// The clip an item painting at `bounds` draws under, or `None` when the
    /// clip leaves none of it visible.
    fn place(&self, bounds: Bounds, clip: Option<BatchClipId>) -> Option<Option<BatchClipId>> {
        let Some(clip) = clip else {
            return Some(None);
        };
        let visible = self.bounds[clip.index()];
        (visible.width() > 0.0 && visible.height() > 0.0 && bounds.intersects(visible))
            .then_some(Some(clip))
    }
}

/// The lowered form of a canvas's content, rebuilt only when the content, the
/// measured size, or the style actually changes -- never per repaint.
#[derive(Debug, Clone, Default)]
struct CompiledCanvas {
    batches: Vec<CanvasBatch>,
    size: Size<f32>,
    revision: u64,
    /// Bumped on every compile that actually rebuilt the batches.
    generation: u64,
    /// The batches lowered to one render primitive, built on first paint and
    /// kept until the next compile, so a canvas that only moves repaints
    /// without rebuilding its item list.
    content: RefCell<Option<Arc<BatchContent>>>,
}

impl CompiledCanvas {
    fn has_text(&self) -> bool {
        self.batches
            .iter()
            .any(|batch| matches!(batch, CanvasBatch::Text { .. }))
    }

    #[cfg(test)]
    fn text_boxes(
        &self,
    ) -> impl Iterator<Item = (TextLayoutHandle, Bounds, &TextProps, TextLayoutConstraints)> {
        self.batches.iter().filter_map(|batch| match batch {
            CanvasBatch::Text {
                handle,
                bounds,
                props,
                constraints,
                ..
            } => Some((*handle, *bounds, props.as_ref(), *constraints)),
            _ => None,
        })
    }

    fn text_handles(&self) -> impl Iterator<Item = TextLayoutHandle> + '_ {
        self.batches.iter().filter_map(|batch| match batch {
            CanvasBatch::Text { handle, .. } => Some(*handle),
            _ => None,
        })
    }

    fn content(&self) -> Arc<BatchContent> {
        let mut cached = self.content.borrow_mut();
        if let Some(content) = cached.as_ref() {
            return content.clone();
        }
        let content = Arc::new(self.lower());
        *cached = Some(content.clone());
        content
    }

    /// Every batch as items of one [`BatchPrimitive`], in canvas-local
    /// coordinates.
    fn lower(&self) -> BatchContent {
        let mut items = Vec::new();
        let mut table = ClipTable::default();
        for batch in &self.batches {
            match batch {
                CanvasBatch::Shapes(shapes, clip) => {
                    let clip = clip.as_ref().map(|clip| table.intern(clip));
                    items.extend(shapes.iter().filter_map(|shape| {
                        let primitive = Primitive::Shape(*shape);
                        let clip = table.place(primitive.paint_bounds(), clip)?;
                        Some(BatchItem::new(primitive).with_clip(clip))
                    }));
                }
                // The scene was built once at compile time, so its id -- and
                // with it every compiled path the backend has cached for it --
                // survives this repaint.
                CanvasBatch::Vector(scene, clip) => {
                    let clip = clip.as_ref().map(|clip| table.intern(clip));
                    let Some(clip) = table.place(scene.bounds(), clip) else {
                        continue;
                    };
                    items.push(
                        BatchItem::new(Primitive::Vector(VectorPrimitive {
                            scene: scene.clone(),
                            transform: Affine::IDENTITY,
                        }))
                        .with_clip(clip),
                    );
                }
                CanvasBatch::Text {
                    handle,
                    bounds,
                    props,
                    constraints,
                    transform,
                    stroke,
                    clip,
                } => {
                    let text = Primitive::Text(TextPrimitive {
                        bounds: *bounds,
                        handle: *handle,
                        vertical_align: props.paragraph.vertical_align,
                        paint: TextPaintProps::new(TextPaintStyle {
                            color: props.style.color,
                            font_size: props.style.font_size,
                            line_height: props.style.line_height,
                            decoration: props.style.decoration,
                            stroke: *stroke,
                        }),
                    });
                    let clip = clip.as_ref().map(|clip| table.intern(clip));
                    let item = BatchItem::new(text).with_transform(*transform);
                    let Some(mut clip) = table.place(item.unclipped_bounds(), clip) else {
                        continue;
                    };
                    // Only text wrapped to a width can be held to its box;
                    // unconstrained text is laid out at its natural size, so
                    // there is nothing to cut, and a clip costs a layer in
                    // Vello for every box that has one. The box is in the
                    // text's own space, so it turns with the text. It cuts
                    // overflowing text, not the stroke around what fits.
                    if let TextLayoutConstraints::Definate(_) = constraints {
                        let held = bounds.expand(stroke.overhang());
                        clip = Some(table.push(ClipShape::Rect(held), *transform, clip));
                    }
                    items.push(item.with_clip(clip));
                }
            }
        }
        BatchContent::with_clips(items, table.clips)
    }
}

/// Carries over each vector run whose commands did not change, so it keeps its
/// scene id and the backend's compiled form of it. Runs are matched by their
/// position among the vector runs, which is what an unchanged drawing keeps.
fn reuse_vector_scenes(previous: &[CanvasBatch], next: &mut [CanvasBatch]) {
    let mut previous = previous.iter().filter_map(|batch| match batch {
        CanvasBatch::Vector(scene, _) => Some(scene),
        _ => None,
    });
    for batch in next {
        let CanvasBatch::Vector(scene, _) = batch else {
            continue;
        };
        let Some(old) = previous.next() else {
            return;
        };
        if old.commands() == scene.commands() {
            *scene = old.clone();
        }
    }
}

fn compile_commands(
    commands: &[VectorCommand],
    mut shape_text: impl FnMut(&TextProps, TextLayoutConstraints) -> TextLayoutHandle,
) -> Vec<CanvasBatch> {
    let mut batches = Vec::new();
    let mut shapes: Vec<ShapePrimitive> = Vec::new();
    let mut vectors: Vec<VectorCommand> = Vec::new();
    // The clip in force; a push nests inside it, a pop returns to its parent.
    let mut clip: Option<Rc<CanvasClip>> = None;

    fn flush_shapes(
        batches: &mut Vec<CanvasBatch>,
        shapes: &mut Vec<ShapePrimitive>,
        clip: &Option<Rc<CanvasClip>>,
    ) {
        if !shapes.is_empty() {
            batches.push(CanvasBatch::Shapes(std::mem::take(shapes), clip.clone()));
        }
    }
    fn flush_vectors(
        batches: &mut Vec<CanvasBatch>,
        vectors: &mut Vec<VectorCommand>,
        clip: &Option<Rc<CanvasClip>>,
    ) {
        if !vectors.is_empty() {
            batches.push(CanvasBatch::Vector(
                VectorScene::new(std::mem::take(vectors)),
                clip.clone(),
            ));
        }
    }
    // At most one of the two runs is open at a time, so the order is moot.
    let flush = |batches: &mut Vec<CanvasBatch>,
                 shapes: &mut Vec<ShapePrimitive>,
                 vectors: &mut Vec<VectorCommand>,
                 clip: &Option<Rc<CanvasClip>>| {
        flush_shapes(batches, shapes, clip);
        flush_vectors(batches, vectors, clip);
    };

    for command in commands {
        match command {
            VectorCommand::Shape {
                bounds,
                shape,
                fill,
                stroke,
            } => {
                flush_vectors(&mut batches, &mut vectors, &clip);
                shapes.push(ShapePrimitive {
                    bounds: *bounds,
                    shape: *shape,
                    fill: *fill,
                    stroke: *stroke,
                    shadow: None,
                });
            }
            // Textures join the vector run rather than opening a batch of
            // their own: they are drawn by the same backend pass as paths, and
            // keeping them in one run preserves the order a drawing was
            // emitted in without costing an extra flush.
            VectorCommand::FillPath { .. }
            | VectorCommand::StrokePath { .. }
            | VectorCommand::Texture { .. } => {
                flush_shapes(&mut batches, &mut shapes, &clip);
                vectors.push(command.clone());
            }
            VectorCommand::TextBox {
                bounds,
                props,
                constraints,
                transform,
                stroke,
            } => {
                flush(&mut batches, &mut shapes, &mut vectors, &clip);
                let constraints = constraints
                    .unwrap_or_else(|| TextLayoutConstraints::max_width(bounds.width().max(0.0)));
                let handle = shape_text(props, constraints);
                batches.push(CanvasBatch::Text {
                    handle,
                    bounds: *bounds,
                    props: props.clone(),
                    constraints,
                    transform: *transform,
                    stroke: *stroke,
                    clip: clip.clone(),
                });
            }
            VectorCommand::PushClip(shape) => {
                flush(&mut batches, &mut shapes, &mut vectors, &clip);
                clip = Some(Rc::new(CanvasClip {
                    shape: shape.clone(),
                    parent: clip.take(),
                }));
            }
            VectorCommand::PopClip => {
                let Some(open) = clip.take() else {
                    continue;
                };
                flush(&mut batches, &mut shapes, &mut vectors, &Some(open.clone()));
                clip = open.parent.clone();
            }
        }
    }
    flush(&mut batches, &mut shapes, &mut vectors, &clip);
    batches
}

struct CanvasControllerState {
    content: CanvasContent,
    revision: u64,
    /// Every mounted node drawing this controller. Usually one; a controller
    /// shared by two canvases invalidates both.
    bindings: MailboxBindings,
    /// What the canvas that compiled last published. See
    /// [`CanvasController::pick`].
    picks: Vec<CanvasPick>,
    size: Size<f32>,
}

/// Shared retained content for a [`Canvas`].
///
/// Mutating a controller repaints every canvas bound to it on the next frame,
/// with no component rebuild involved.
#[derive(Clone)]
pub struct CanvasController {
    inner: Rc<RefCell<CanvasControllerState>>,
}

/// The same controller, not an equal one, as `same_handle`.
impl PartialEq for CanvasController {
    fn eq(&self, other: &Self) -> bool {
        self.same_handle(other)
    }
}

impl fmt::Debug for CanvasController {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.inner.borrow();
        f.debug_struct("CanvasController")
            .field("content", &state.content)
            .field("revision", &state.revision)
            .field("bindings", &state.bindings.len())
            .finish_non_exhaustive()
    }
}

impl CanvasController {
    pub fn new() -> Self {
        Self::with_content(CanvasContent::default())
    }

    pub fn with_scene(scene: VectorScene) -> Self {
        Self::with_content(CanvasContent::Scene(scene))
    }

    /// Builds a controller whose drawing is produced after layout, with the
    /// node's measured size.
    ///
    /// Hold this in a `use_ref` rather than rebuilding it each render: a new
    /// controller handle is a new identity, which forces a recompile.
    pub fn with_painter(painter: impl Fn(&mut CanvasPainter<'_>) + 'static) -> Self {
        Self::with_content(CanvasContent::Painter(Rc::new(painter)))
    }

    /// Builds a controller whose drawing is produced by the application's own
    /// GPU code, on the device the renderer runs on.
    ///
    /// The painter runs after layout with the node's measured size, again on
    /// resize and on [`CanvasController::invalidate`], and records a render
    /// pass into a target the framework allocated and composites afterwards.
    /// So a shader becomes a widget with no texture bookkeeping.
    ///
    /// It is handed `&mut Option<S>` -- state the canvas keeps between draws.
    /// Anything expensive belongs there, pipelines above all: creating one
    /// compiles a shader, which is milliseconds, and there is nothing about a
    /// pipeline that a resize invalidates. Only the render target is
    /// size-dependent, and the framework reallocates that.
    ///
    /// ```ignore
    /// CanvasController::with_gpu_painter(|state, gpu| {
    ///     let pipelines = state.get_or_insert_with(|| {
    ///         Pipelines::new(gpu.device(), gpu.format())
    ///     });
    ///
    ///     let mut encoder = gpu.device().create_command_encoder(&Default::default());
    ///     {
    ///         let mut pass = encoder.begin_render_pass(&/* gpu.target() */);
    ///         pass.set_pipeline(&pipelines.shader);
    ///         pass.draw(0..3, 0..1);
    ///     }
    ///     gpu.queue().submit([encoder.finish()]);
    /// })
    /// ```
    ///
    /// Because initialization happens inside the draw, it sees everything a
    /// draw sees -- the size, the style, the theme -- and rebuilding is just
    /// `*state = None`, which is what a format or theme change would need.
    ///
    /// Hold the controller in a `use_ref` rather than rebuilding it each
    /// render: a new controller is a new identity, which drops the state and
    /// reallocates the target.
    #[cfg(feature = "wgpu")]
    pub fn with_gpu_painter<S: 'static>(
        draw: impl Fn(&mut Option<S>, &mut CanvasGpuPainter<'_>) + 'static,
    ) -> Self {
        Self::with_content(CanvasContent::gpu_painter(draw))
    }

    pub fn with_content(content: CanvasContent) -> Self {
        Self {
            inner: Rc::new(RefCell::new(CanvasControllerState {
                content,
                revision: 1,
                bindings: MailboxBindings::default(),
                picks: Vec::new(),
                size: Size::new(0.0, 0.0),
            })),
        }
    }

    pub fn content(&self) -> CanvasContent {
        self.inner.borrow().content.clone()
    }

    /// The retained scene, or `None` when this controller draws with a painter.
    pub fn scene(&self) -> Option<VectorScene> {
        match &self.inner.borrow().content {
            CanvasContent::Scene(scene) => Some(scene.clone()),
            CanvasContent::Painter(_) => None,
            #[cfg(feature = "wgpu")]
            CanvasContent::GpuPainter(_) => None,
        }
    }

    pub fn revision(&self) -> u64 {
        self.inner.borrow().revision
    }

    pub fn same_handle(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.inner, &other.inner)
    }

    pub fn set_scene(&self, scene: VectorScene) {
        let unchanged = matches!(
            &self.inner.borrow().content,
            CanvasContent::Scene(current) if *current == scene
        );
        if unchanged {
            return;
        }
        self.inner.borrow_mut().content = CanvasContent::Scene(scene);
        self.invalidate();
    }

    pub fn set_painter(&self, painter: impl Fn(&mut CanvasPainter<'_>) + 'static) {
        self.inner.borrow_mut().content = CanvasContent::Painter(Rc::new(painter));
        self.invalidate();
    }

    /// Edits the retained scene in place. Does nothing for painter content,
    /// which has no scene to edit -- call [`CanvasController::invalidate`] to
    /// re-run the painter instead.
    pub fn update(&self, update: impl FnOnce(&mut VectorScene)) {
        let next = {
            let mut state = self.inner.borrow_mut();
            let CanvasContent::Scene(scene) = &mut state.content else {
                return;
            };
            let previous = scene.clone();
            update(scene);
            *scene != previous
        };
        if next {
            self.invalidate();
        }
    }

    pub fn clear(&self) {
        self.set_scene(VectorScene::default());
    }

    /// Marks every canvas drawing this controller for a repaint, re-running the
    /// painter if there is one.
    pub fn invalidate(&self) {
        let bindings = {
            let mut state = self.inner.borrow_mut();
            state.revision = state.revision.wrapping_add(1);
            state.bindings.clone()
        };
        bindings.push_dirty_all(WidgetUpdateFlags::PAINT_OUTPUT | WidgetUpdateFlags::TEXT_SHAPE);
    }

    /// The size the drawing was last compiled for.
    ///
    /// With several canvases drawing this controller, the one that compiled
    /// last; each canvas's own is on its state.
    pub fn size(&self) -> Size<f32> {
        self.inner.borrow().size
    }

    pub fn picks(&self) -> Vec<CanvasPick> {
        self.inner.borrow().picks.clone()
    }

    /// Hit-tests a point in canvas-local coordinates -- the `current_local`
    /// coordinate a pointer event on the canvas carries.
    ///
    /// The last region emitted that contains the point wins, matching paint
    /// order.
    ///
    /// Answers for the canvas that compiled last. A controller drawn by
    /// several canvases of different sizes has different regions on each:
    /// hit-test those from the canvas's own handler with
    /// [`crate::event_system::EventContext::canvas_pick`].
    pub fn pick(&self, point: Point) -> Option<CanvasPickTag> {
        self.inner
            .borrow()
            .picks
            .iter()
            .rev()
            .find(|pick| pick.bounds.contains(point))
            .map(|pick| pick.tag)
    }

    pub(crate) fn bind(&self, id: NodeId, mailbox: ControllerMailbox) {
        self.inner.borrow_mut().bindings.bind(id, mailbox);
    }

    pub(crate) fn unbind(&self, id: NodeId, mailbox: &ControllerMailbox) {
        self.inner.borrow_mut().bindings.unbind(id, mailbox);
    }

    fn publish_compiled(&self, size: Size<f32>, picks: Option<Vec<CanvasPick>>) {
        let mut state = self.inner.borrow_mut();
        state.size = size;
        if let Some(picks) = picks {
            state.picks = picks;
        }
    }

    /// Wraps this controller as a [`CanvasLayer`] for [`CanvasProps::layers`].
    pub fn layer(&self) -> CanvasLayer {
        CanvasLayer::new(self.clone())
    }
}

impl Default for CanvasController {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, PartialEq)]
enum CanvasLayerSource {
    Controller(CanvasController),
    Content(CanvasContent),
}

/// One composited layer of a [`Canvas`], painted in order from bottom to top.
///
/// A layer can be driven by a [`CanvasController`] (so invalidating or
/// animating that controller repaints only its own layer, without re-running
/// the component or any sibling GPU/vector layer) or authored inline with
/// [`CanvasLayer::painter`] / [`CanvasLayer::scene`] (so simple overlays follow
/// component renders directly without ceremony).
#[derive(Debug, Clone, PartialEq)]
pub struct CanvasLayer {
    source: CanvasLayerSource,
    key: Option<u64>,
    visible: bool,
    pickable: bool,
}

impl CanvasLayer {
    /// A layer backed by a [`CanvasController`].
    pub fn new(controller: CanvasController) -> Self {
        Self {
            source: CanvasLayerSource::Controller(controller),
            key: None,
            visible: true,
            pickable: true,
        }
    }

    /// A layer backed directly by [`CanvasContent`].
    pub fn content(content: CanvasContent) -> Self {
        Self {
            source: CanvasLayerSource::Content(content),
            key: None,
            visible: true,
            pickable: true,
        }
    }

    /// A static or pre-built vector scene layer.
    pub fn scene(scene: VectorScene) -> Self {
        Self::content(CanvasContent::Scene(scene))
    }

    /// An inline 2D painter layer evaluated after layout.
    ///
    /// Re-rendering the owning component with a fresh closure recompiles this
    /// layer while leaving unchanged sibling layers (such as a bottom GPU
    /// shader controller) untouched.
    pub fn painter(painter: impl Fn(&mut CanvasPainter<'_>) + 'static) -> Self {
        Self::content(CanvasContent::Painter(Rc::new(painter)))
    }

    /// A GPU painter layer.
    ///
    /// Hold this layer (or a [`CanvasController::with_gpu_painter`]) in
    /// `memo!` / `use_ref` so its pipeline state `S` survives component
    /// renders.
    #[cfg(feature = "wgpu")]
    pub fn gpu_painter<S: 'static>(
        draw: impl Fn(&mut Option<S>, &mut CanvasGpuPainter<'_>) + 'static,
    ) -> Self {
        Self::content(CanvasContent::gpu_painter(draw))
    }

    /// Assigns an explicit identity so inserting or removing sibling layers
    /// preserves this layer's compile cache, text slots, and GPU target.
    pub fn key(mut self, key: u64) -> Self {
        self.key = Some(key);
        self
    }

    /// Controls whether this layer is compiled, painted, and hit-tested.
    pub fn visible(mut self, visible: bool) -> Self {
        self.visible = visible;
        self
    }

    /// Controls whether regions recorded by this layer participate in
    /// [`crate::event_system::EventContext::canvas_pick`].
    pub fn pickable(mut self, pickable: bool) -> Self {
        self.pickable = pickable;
        self
    }

    pub fn layer_key(&self) -> Option<u64> {
        self.key
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    pub fn is_pickable(&self) -> bool {
        self.pickable
    }

    pub fn controller(&self) -> Option<&CanvasController> {
        match &self.source {
            CanvasLayerSource::Controller(controller) => Some(controller),
            CanvasLayerSource::Content(_) => None,
        }
    }
}

impl From<CanvasController> for CanvasLayer {
    fn from(controller: CanvasController) -> Self {
        Self::new(controller)
    }
}

impl From<&CanvasController> for CanvasLayer {
    fn from(controller: &CanvasController) -> Self {
        Self::new(controller.clone())
    }
}

impl From<CanvasContent> for CanvasLayer {
    fn from(content: CanvasContent) -> Self {
        Self::content(content)
    }
}

impl From<VectorScene> for CanvasLayer {
    fn from(scene: VectorScene) -> Self {
        Self::scene(scene)
    }
}

/// Ordered [`CanvasLayer`] stack for a [`Canvas`], painted from bottom (first)
/// to top (last).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CanvasLayers {
    /// `None` when the `layers` prop was omitted (so `controller` drives the
    /// canvas); `Some` when `layers` was explicitly configured.
    layers: Option<Vec<CanvasLayer>>,
}

impl CanvasLayers {
    pub fn new(layers: impl IntoIterator<Item = CanvasLayer>) -> Self {
        Self {
            layers: Some(layers.into_iter().collect()),
        }
    }

    pub const fn unset() -> Self {
        Self { layers: None }
    }

    pub fn empty() -> Self {
        Self {
            layers: Some(Vec::new()),
        }
    }

    pub fn is_explicit(&self) -> bool {
        self.layers.is_some()
    }

    pub fn as_slice(&self) -> &[CanvasLayer] {
        self.layers.as_deref().unwrap_or(&[])
    }

    pub fn len(&self) -> usize {
        self.as_slice().len()
    }

    pub fn is_empty(&self) -> bool {
        self.as_slice().is_empty()
    }

    pub fn iter(&self) -> std::slice::Iter<'_, CanvasLayer> {
        self.as_slice().iter()
    }
}

impl From<Vec<CanvasLayer>> for CanvasLayers {
    fn from(layers: Vec<CanvasLayer>) -> Self {
        Self {
            layers: Some(layers),
        }
    }
}

impl<const N: usize> From<[CanvasLayer; N]> for CanvasLayers {
    fn from(layers: [CanvasLayer; N]) -> Self {
        Self {
            layers: Some(layers.into()),
        }
    }
}

impl From<&[CanvasLayer]> for CanvasLayers {
    fn from(layers: &[CanvasLayer]) -> Self {
        Self {
            layers: Some(layers.to_vec()),
        }
    }
}

impl From<CanvasLayer> for CanvasLayers {
    fn from(layer: CanvasLayer) -> Self {
        Self {
            layers: Some(vec![layer]),
        }
    }
}

/// A surface painted by one [`CanvasController`] or a stack of [`CanvasLayer`]s:
/// retained vector scenes, immediate painters, text, and GPU shader targets,
/// composited bottom-to-top. It paints its picture only, so it selects no
/// decoration.
#[widget(
    style(
        box_size, margin, position, display, visibility, transform, effects, cursor
    ),
    behavior(
        focus,
        accessibility,
        shortcuts,
        motion,
        focus_binding,
        size_observation,
        droppable,
        events
    )
)]
#[props(derive(Debug, Clone, PartialEq))]
pub struct Canvas {
    /// Single-layer shorthand used when [`Self::layers`] is not set. Swapping
    /// in a different controller repaints and reshapes its text.
    #[default(CanvasController::new())]
    #[dirty(PAINT_OUTPUT | TEXT_SHAPE)]
    pub controller: CanvasController,

    /// Ordered layers painted from bottom (index 0) to top. When set, takes
    /// precedence over [`Self::controller`].
    #[default]
    #[dirty(PAINT_OUTPUT | TEXT_SHAPE)]
    pub layers: CanvasLayers,
}

impl WidgetT for Canvas {
    type State = CanvasState;

    fn create_state(props: &CanvasProps) -> CanvasState {
        CanvasState::from_props(props)
    }

    fn update(_: &CanvasProps, new: &CanvasProps, state: &mut CanvasState) -> WidgetUpdateFlags {
        state.sync_props(new);
        WidgetUpdateFlags::empty()
    }
}

pub fn canvas() -> Draft<Canvas> {
    Draft::new(CanvasProps::builder().build())
}

struct LayerState {
    source: CanvasLayerSource,
    /// Bumped whenever an inline `Content` layer's content is replaced.
    inline_revision: u64,
    key: Option<u64>,
    visible: bool,
    pickable: bool,
    compiled: CompiledCanvas,
    /// The target a GPU painter draws into, kept across compiles and
    /// reallocated when the node's physical size changes.
    #[cfg(feature = "wgpu")]
    gpu_target: Option<GpuTarget>,
    /// Bumped every time a GPU painter runs. The texture id is stable so the
    /// renderer keeps one import, which means new contents are invisible to
    /// scene diffing without this.
    #[cfg(feature = "wgpu")]
    gpu_revision: u64,
    /// Whether this layer's last painter asked to draw again.
    wants_repaint: bool,
    /// What this layer's drawing was last produced from.
    inputs: Option<CanvasInputs>,
    /// The regions this layer's last drawing recorded.
    picks: Vec<CanvasPick>,
}

impl LayerState {
    fn new(spec: CanvasLayer) -> Self {
        Self {
            source: spec.source,
            inline_revision: 1,
            key: spec.key,
            visible: spec.visible,
            pickable: spec.pickable,
            compiled: CompiledCanvas::default(),
            #[cfg(feature = "wgpu")]
            gpu_target: None,
            #[cfg(feature = "wgpu")]
            gpu_revision: 0,
            wants_repaint: false,
            inputs: None,
            picks: Vec::new(),
        }
    }

    fn controller(&self) -> Option<&CanvasController> {
        match &self.source {
            CanvasLayerSource::Controller(controller) => Some(controller),
            CanvasLayerSource::Content(_) => None,
        }
    }

    fn content_and_revision(&self) -> (CanvasContent, u64) {
        match &self.source {
            CanvasLayerSource::Controller(controller) => {
                (controller.content(), controller.revision())
            }
            CanvasLayerSource::Content(content) => (content.clone(), self.inline_revision),
        }
    }
}

/// A canvas's state while mounted: its per-layer compiled pictures, GPU
/// targets, and controller bindings.
pub struct CanvasState {
    layers: Vec<LayerState>,
    /// Set whenever layers are added, removed, or hidden/shown so
    /// `prepare_paint` refreshes the node's pinned text handles even when
    /// individual layers did not recompile.
    layers_changed: bool,
    size: Size<f32>,
    /// Set aside while not drawn: it was marked, but nothing would show what
    /// it drew. The runtime compiles it once it is drawn again.
    suspended: bool,
    /// The host node this widget is mounted on, and the channel its
    /// controllers invalidate through.
    binding: Option<(NodeId, ControllerMailbox)>,
}

/// Everything a painter's drawing is a function of, besides the frame's time,
/// which only an animating painter reads and which re-runs it anyway.
struct CanvasInputs {
    revision: u64,
    size: Size<f32>,
    style: ComputedStyle,
    theme: Rc<Theme>,
    scale_factor: f32,
    font_epoch: u64,
    has_gpu: bool,
}

impl CanvasInputs {
    fn of(revision: u64, frame: &CanvasFrame<'_>) -> Self {
        Self {
            revision,
            size: frame.size,
            style: frame.style.clone(),
            theme: frame.theme.clone(),
            scale_factor: frame.scale_factor,
            font_epoch: frame.font_epoch,
            has_gpu: frame.gpu.is_some(),
        }
    }

    fn matches(&self, revision: u64, frame: &CanvasFrame<'_>) -> bool {
        self.revision == revision
            && self.size == frame.size
            && self.scale_factor == frame.scale_factor
            && self.font_epoch == frame.font_epoch
            && self.has_gpu == frame.gpu.is_some()
            && (Rc::ptr_eq(&self.theme, frame.theme) || *self.theme == **frame.theme)
            && self.style == *frame.style
    }
}

/// A canvas GPU painter's render target.
#[cfg(feature = "wgpu")]
struct GpuTarget {
    id: ExternalTextureId,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    handle: ExternalTextureHandle,
    size: Size<u32>,
}

impl fmt::Debug for CanvasState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let total_batches: usize = self.layers.iter().map(|l| l.compiled.batches.len()).sum();
        f.debug_struct("CanvasState")
            .field("layers", &self.layers.len())
            .field("batches", &total_batches)
            .finish()
    }
}

fn specs_from_props(props: &CanvasProps) -> Vec<CanvasLayer> {
    if let Some(layers) = &props.layers.layers {
        layers.clone()
    } else {
        vec![CanvasLayer::new(props.controller.clone())]
    }
}

impl CanvasState {
    #[cfg(test)]
    pub(crate) fn new(controller: CanvasController) -> Self {
        Self::with_layers([CanvasLayer::new(controller)])
    }

    pub(crate) fn from_props(props: &CanvasProps) -> Self {
        Self::with_layer_specs(specs_from_props(props))
    }

    #[cfg(test)]
    pub(crate) fn with_layers(layers: impl Into<CanvasLayers>) -> Self {
        let layers: CanvasLayers = layers.into();
        Self::with_layer_specs(layers.layers.unwrap_or_default())
    }

    fn with_layer_specs(specs: Vec<CanvasLayer>) -> Self {
        Self {
            layers: specs.into_iter().map(LayerState::new).collect(),
            layers_changed: false,
            size: Size::new(0.0, 0.0),
            suspended: false,
            binding: None,
        }
    }
}

impl CanvasState {
    fn sync_props(&mut self, props: &CanvasProps) {
        self.sync_layers(specs_from_props(props));
    }

    #[cfg(test)]
    fn follow_controller(&mut self, next: &CanvasController) {
        self.sync_layers(vec![CanvasLayer::new(next.clone())]);
    }

    /// Reconciles `self.layers` against `next_specs`, keeping compile caches
    /// and GPU targets for layers matched by explicit key, controller handle,
    /// or unkeyed position.
    fn sync_layers(&mut self, next_specs: Vec<CanvasLayer>) {
        #[cfg(debug_assertions)]
        {
            let mut explicit_keys = std::collections::HashSet::new();
            for spec in &next_specs {
                if let Some(key) = spec.key {
                    debug_assert!(
                        explicit_keys.insert(key),
                        "canvas layer key {key} used twice on one canvas"
                    );
                }
            }
        }

        let old_controllers: Vec<CanvasController> = self
            .layers
            .iter()
            .filter_map(|layer| layer.controller().cloned())
            .collect();

        let mut old_pool: Vec<Option<LayerState>> = std::mem::take(&mut self.layers)
            .into_iter()
            .map(Some)
            .collect();
        let mut matched: Vec<Option<LayerState>> = (0..next_specs.len()).map(|_| None).collect();

        // Pass 1: explicit keys.
        for (idx, spec) in next_specs.iter().enumerate() {
            let Some(key) = spec.key else {
                continue;
            };
            if let Some(slot) = old_pool
                .iter_mut()
                .find(|entry| entry.as_ref().is_some_and(|old| old.key == Some(key)))
            {
                matched[idx] = slot.take();
            }
        }

        // Pass 2: unkeyed controller identity.
        for (idx, spec) in next_specs.iter().enumerate() {
            if matched[idx].is_some() || spec.key.is_some() {
                continue;
            }
            let CanvasLayerSource::Controller(controller) = &spec.source else {
                continue;
            };
            if let Some(slot) = old_pool.iter_mut().find(|entry| {
                entry.as_ref().is_some_and(|old| {
                    old.key.is_none()
                        && old
                            .controller()
                            .is_some_and(|old_ctrl| old_ctrl.same_handle(controller))
                })
            }) {
                matched[idx] = slot.take();
            }
        }

        // Pass 3: positional fallback for unkeyed layers.
        for (idx, spec) in next_specs.iter().enumerate() {
            if matched[idx].is_some() || spec.key.is_some() {
                continue;
            }
            if let Some(slot) = old_pool.get_mut(idx)
                && slot.as_ref().is_some_and(|old| old.key.is_none())
            {
                matched[idx] = slot.take();
            }
        }

        if old_pool.iter().any(Option::is_some) {
            self.layers_changed = true;
        }

        let mut next_layers = Vec::with_capacity(next_specs.len());
        for (spec, old) in next_specs.into_iter().zip(matched) {
            let layer = match old {
                Some(mut state) => {
                    state.key = spec.key;
                    state.pickable = spec.pickable;
                    if state.visible != spec.visible {
                        self.layers_changed = true;
                    }
                    if state.visible && !spec.visible && state.wants_repaint {
                        state.wants_repaint = false;
                        state.inputs = None;
                    }
                    state.visible = spec.visible;
                    if state.source != spec.source {
                        #[cfg(feature = "wgpu")]
                        {
                            let next_is_gpu = match &spec.source {
                                CanvasLayerSource::Controller(ctrl) => {
                                    matches!(ctrl.content(), CanvasContent::GpuPainter(_))
                                }
                                CanvasLayerSource::Content(content) => {
                                    matches!(content, CanvasContent::GpuPainter(_))
                                }
                            };
                            if !next_is_gpu {
                                state.gpu_target = None;
                            }
                        }
                        state.source = spec.source;
                        state.inline_revision = state.inline_revision.wrapping_add(1);
                        state.inputs = None;
                    }
                    state
                }
                None => {
                    self.layers_changed = true;
                    LayerState::new(spec)
                }
            };
            next_layers.push(layer);
        }
        self.layers = next_layers;

        if let Some((node_id, mailbox)) = &self.binding {
            for old_ctrl in &old_controllers {
                let still_present = self
                    .layers
                    .iter()
                    .filter_map(|layer| layer.controller())
                    .any(|ctrl| ctrl.same_handle(old_ctrl));
                if !still_present {
                    old_ctrl.unbind(*node_id, mailbox);
                }
            }
            for layer in &self.layers {
                if let Some(ctrl) = layer.controller() {
                    ctrl.bind(*node_id, mailbox.clone());
                }
            }
        }
    }

    /// Brings every visible layer up to date with `frame`. Returns whether any
    /// layer was rebuilt.
    pub(crate) fn compile(
        &mut self,
        frame: CanvasFrame<'_>,
        shape_text: &mut dyn FnMut(
            &TextProps,
            TextLayoutConstraints,
        ) -> (TextLayoutHandle, CanvasTextMetrics),
    ) -> bool {
        self.suspended = false;
        self.size = frame.size;
        let mut any_rebuilt = false;
        for layer in &mut self.layers {
            if !layer.visible {
                if layer.wants_repaint {
                    layer.wants_repaint = false;
                    layer.inputs = None;
                }
                continue;
            }
            any_rebuilt |= layer.compile(&frame, shape_text);
        }
        any_rebuilt
    }

    /// Hit-tests this canvas's visible, pickable layers from top to bottom.
    /// See [`CanvasController::pick`].
    pub(crate) fn pick(&self, point: Point) -> Option<CanvasPickTag> {
        for layer in self.layers.iter().rev() {
            if !layer.visible || !layer.pickable {
                continue;
            }
            if let Some(pick) = layer
                .picks
                .iter()
                .rev()
                .find(|pick| pick.bounds.contains(point))
            {
                return Some(pick.tag);
            }
        }
        None
    }

    /// Stops the animation loop for a canvas that is not drawn. Its drawing
    /// is redone, at whatever time it is by then, once it is drawn again.
    pub(crate) fn suspend(&mut self) {
        self.suspended = true;
        for layer in &mut self.layers {
            layer.wants_repaint = false;
            layer.inputs = None;
        }
    }

    pub(crate) fn is_suspended(&self) -> bool {
        self.suspended
    }

    /// Whether any visible layer's last drawing asked to be drawn again.
    pub(crate) fn wants_repaint(&self) -> bool {
        self.layers
            .iter()
            .any(|layer| layer.visible && layer.wants_repaint)
    }

    /// The texture the first GPU layer last drew into, if any. Exposed for
    /// tests and for callers that want to sample the canvas's own output.
    #[cfg(feature = "wgpu")]
    pub fn gpu_texture(&self) -> Option<&wgpu::Texture> {
        self.layers
            .iter()
            .find_map(|layer| layer.gpu_target.as_ref().map(|target| &target.texture))
    }

    /// The texture a specific layer's GPU painter last drew into, if any.
    #[cfg(feature = "wgpu")]
    pub fn layer_gpu_texture(&self, layer_index: usize) -> Option<&wgpu::Texture> {
        self.layers
            .get(layer_index)
            .and_then(|layer| layer.gpu_target.as_ref().map(|target| &target.texture))
    }

    pub(crate) fn bind(&mut self, id: NodeId, mailbox: ControllerMailbox) {
        for layer in &self.layers {
            if let Some(controller) = layer.controller() {
                controller.bind(id, mailbox.clone());
            }
        }
        self.binding = Some((id, mailbox));
    }

    fn visible_text_handles(&self) -> impl Iterator<Item = TextLayoutHandle> + '_ {
        self.layers
            .iter()
            .filter(|layer| layer.visible)
            .flat_map(|layer| layer.compiled.text_handles())
    }

    /// Every text box the visible layers place: its layout handle, its box,
    /// what it is shaped from, and the constraint it is shaped under.
    #[cfg(test)]
    pub(crate) fn text_boxes(
        &self,
    ) -> impl Iterator<Item = (TextLayoutHandle, Bounds, &TextProps, TextLayoutConstraints)> {
        self.layers
            .iter()
            .filter(|layer| layer.visible)
            .flat_map(|layer| layer.compiled.text_boxes())
    }
}

impl LayerState {
    fn compile(
        &mut self,
        frame: &CanvasFrame<'_>,
        shape_text: &mut dyn FnMut(
            &TextProps,
            TextLayoutConstraints,
        ) -> (TextLayoutHandle, CanvasTextMetrics),
    ) -> bool {
        let size = frame.size;
        let (content, revision) = self.content_and_revision();

        // A retained scene reads neither the size nor the style, so a resize or
        // a theme change must not rebuild it: rebuilding would mint new scene
        // ids and throw away every compiled path the backend has cached for
        // them, to arrive at exactly the same picture. Only a font epoch
        // change requires re-shaping a scene's text boxes.
        let unchanged = if content.is_size_dependent() {
            // A painter is a function of its inputs, so marking a canvas whose
            // inputs did not move -- a restyle that resolved to the same
            // style, a relayout that kept its size -- has nothing to redo. An
            // animating one is the exception: its time moved.
            !self.wants_repaint
                && self
                    .inputs
                    .as_ref()
                    .is_some_and(|inputs| inputs.matches(revision, frame))
        } else {
            self.compiled.generation != 0
                && self.compiled.revision == revision
                && (!self.compiled.has_text()
                    || self
                        .inputs
                        .as_ref()
                        .is_some_and(|inputs| inputs.font_epoch == frame.font_epoch))
        };
        if unchanged {
            self.compiled.size = size;
            if let Some(controller) = self.controller() {
                controller.publish_compiled(size, Some(self.picks.clone()));
            }
            return false;
        }
        self.inputs = Some(CanvasInputs::of(revision, frame));

        self.wants_repaint = false;
        let (mut batches, picks) = match content {
            CanvasContent::Scene(scene) => {
                let batches = compile_commands(scene.commands(), |props, constraints| {
                    shape_text(props, constraints).0
                });
                (batches, Vec::new())
            }
            CanvasContent::Painter(painter) => {
                let (commands, picks, repaint) = {
                    let mut measure_only =
                        |props: &TextProps, constraints| shape_text(props, constraints).1;
                    let mut painter_cx = CanvasPainter::new(frame, &mut measure_only);
                    painter(&mut painter_cx);
                    (painter_cx.commands, painter_cx.picks, painter_cx.repaint)
                };
                self.wants_repaint = repaint;
                let batches = compile_commands(&commands, |props, constraints| {
                    shape_text(props, constraints).0
                });
                (batches, picks)
            }
            // No device means the renderer is not on the shared-device path, so
            // there is nothing to draw with. An empty layer is the right
            // answer: the rest of the UI is unaffected, and the painter runs as
            // soon as a device does arrive.
            #[cfg(feature = "wgpu")]
            CanvasContent::GpuPainter(_) if frame.gpu.is_none() => (Vec::new(), Vec::new()),
            #[cfg(feature = "wgpu")]
            CanvasContent::GpuPainter(painter) => {
                let gpu = frame.gpu.expect("guarded by the arm above");
                let mut measure_only =
                    |props: &TextProps, constraints| shape_text(props, constraints).1;
                self.run_gpu_painter(&painter, gpu, frame, &mut measure_only)
            }
        };

        if let Some(controller) = self.controller() {
            controller.publish_compiled(size, Some(picks.clone()));
        }
        self.picks = picks;
        reuse_vector_scenes(&self.compiled.batches, &mut batches);
        self.compiled = CompiledCanvas {
            batches,
            size,
            revision,
            generation: self.compiled.generation.wrapping_add(1),
            content: RefCell::new(None),
        };
        true
    }

    /// Allocates the target if needed, runs the painter, and lowers the result
    /// to the single texture command that draws it.
    #[cfg(feature = "wgpu")]
    fn run_gpu_painter(
        &mut self,
        painter: &Rc<dyn GpuPainter>,
        gpu: &CanvasGpuContext,
        frame: &CanvasFrame<'_>,
        measure_text: &mut dyn FnMut(&TextProps, TextLayoutConstraints) -> CanvasTextMetrics,
    ) -> (Vec<CanvasBatch>, Vec<CanvasPick>) {
        let CanvasFrame {
            size,
            style,
            theme,
            scale_factor,
            ..
        } = *frame;
        // Physical pixels, rounded up so a fractional layout never loses a
        // column, and never zero -- wgpu rejects a zero-sized texture, and a
        // canvas can legitimately measure to nothing mid-layout.
        let physical = Size::new(
            ((size.width * scale_factor).ceil() as u32).max(1),
            ((size.height * scale_factor).ceil() as u32).max(1),
        );

        let stale = self
            .gpu_target
            .as_ref()
            .is_none_or(|target| target.size != physical);
        if stale {
            // The id outlives the texture: keeping it stable across resizes
            // means the renderer replaces one entry instead of leaking one per
            // size the window passed through.
            let id = self
                .gpu_target
                .as_ref()
                .map(|target| target.id)
                .unwrap_or_else(ExternalTextureId::next);
            let texture = gpu.device().create_texture(&wgpu::TextureDescriptor {
                label: Some("xui canvas gpu painter target"),
                size: wgpu::Extent3d {
                    width: physical.width,
                    height: physical.height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: CANVAS_GPU_FORMAT,
                usage: CANVAS_GPU_USAGES,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            self.gpu_target = Some(GpuTarget {
                id,
                handle: ExternalTextureHandle::new(texture.clone()),
                texture,
                view,
                size: physical,
            });
        }
        let target = self.gpu_target.as_ref().expect("just allocated");

        let mut painter_cx = CanvasGpuPainter {
            device: gpu.device(),
            queue: gpu.queue(),
            target: &target.view,
            size: physical,
            logical_size: size,
            scale_factor,
            style,
            theme,
            time: frame.time,
            picks: Vec::new(),
            repaint: false,
            text: CanvasTextMeasurer::new(measure_text),
        };
        painter.draw(&mut painter_cx);
        let picks = std::mem::take(&mut painter_cx.picks);
        self.wants_repaint = painter_cx.repaint;

        self.gpu_revision = self.gpu_revision.wrapping_add(1);
        let command = VectorCommand::Texture {
            id: target.id,
            source: Some(target.handle.clone()),
            revision: self.gpu_revision,
            bounds: Bounds::from_zero_size(size),
            opacity: 1.0,
            sampling: Sampling::Linear,
        };
        (
            compile_commands(&[command], |_, _| {
                unreachable!("a texture command places no text")
            }),
            picks,
        )
    }
}

impl HostBinding for CanvasState {
    fn bind_host(&mut self, node: NodeId, cx: &mut CommitCx<'_>) {
        self.bind(node, cx.mailbox.clone());
    }

    fn unbind_host(&mut self, node: NodeId, cx: &mut CommitCx<'_>) {
        for layer in &self.layers {
            if let Some(controller) = layer.controller() {
                controller.unbind(node, cx.mailbox);
            }
        }
        self.binding = None;
    }
}

impl PreparePaint for CanvasState {
    const ENV_DEPS: EnvDeps = EnvDeps::FONT_EPOCH
        .union(EnvDeps::THEME)
        .union(EnvDeps::SCALE)
        .union(EnvDeps::GPU)
        .union(EnvDeps::SUSPENDABLE);

    fn prepare_paint<T: TextBackend>(&mut self, cx: PreparePaintCx<'_, T>) -> PrepareOutcome {
        let font_epoch = cx.measurer.font_epoch();
        let rebuilt = {
            let measurer = &mut *cx.measurer;
            let mut shape_text = |props: &TextProps, constraints| {
                let input = TextLayoutInput::from_props(props.clone(), constraints, font_epoch);
                let (handle, metrics) = measurer.measure_paint(input);
                (
                    handle,
                    CanvasTextMetrics {
                        size: metrics.size,
                        first_baseline: metrics.first_baseline,
                        line_count: metrics.line_count,
                    },
                )
            };
            self.compile(
                CanvasFrame {
                    size: cx.bounds.size(),
                    style: cx.style,
                    theme: cx.theme,
                    scale_factor: cx.scale_factor,
                    font_epoch,
                    time: cx.frame_time,
                    gpu: cx.gpu,
                },
                &mut shape_text,
            )
        };
        if rebuilt || self.layers_changed {
            self.layers_changed = false;
            let handles: Vec<TextLayoutHandle> = self.visible_text_handles().collect();
            cx.measurer.set_painted_handles(cx.node_id, handles);
        }
        PrepareOutcome {
            repaint: true,
            wants_next_frame: self.wants_repaint(),
            clamped_scroll: None,
        }
    }

    fn suspend(&mut self) {
        CanvasState::suspend(self);
    }

    fn is_suspended(&self) -> bool {
        CanvasState::is_suspended(self)
    }
}

impl PaintContent for CanvasState {
    fn paint(
        &self,
        _node_id: xui_interface::NodeId,
        rect: Bounds,
        _style: &ComputedStyle,
        sink: &mut PaintSink,
    ) {
        // One clip and one batch group per visible layer, bottom to top, so
        // untouched layers share their `Arc<BatchContent>` across frames.
        sink.group(Some(ClipShape::Rect(rect)), Affine::IDENTITY, |group| {
            for layer in &self.layers {
                if !layer.visible {
                    continue;
                }
                let content = layer.compiled.content();
                if !content.items().is_empty() {
                    group.batch(BatchPrimitive::new(content, rect.origin()));
                }
            }
        });
    }
}

#[cfg(test)]
impl CanvasState {
    pub(crate) fn compiled_generation(&self) -> u64 {
        self.layer_compiled_generation(0)
    }

    pub(crate) fn layer_compiled_generation(&self, index: usize) -> u64 {
        self.layers
            .get(index)
            .map_or(0, |layer| layer.compiled.generation)
    }

    pub(crate) fn compiled_size(&self) -> Size<f32> {
        self.size
    }

    fn primary_batches(&self) -> &[CanvasBatch] {
        self.layers
            .first()
            .map_or(&[], |layer| layer.compiled.batches.as_slice())
    }

    fn invalidate_primary(&self) {
        if let Some(ctrl) = self.layers.first().and_then(LayerState::controller) {
            ctrl.invalidate();
        }
    }

    fn batch_kinds(&self) -> Vec<&'static str> {
        self.primary_batches()
            .iter()
            .map(|batch| match batch {
                CanvasBatch::Shapes(..) => "shapes",
                CanvasBatch::Vector(..) => "vector",
                CanvasBatch::Text { .. } => "text",
            })
            .collect()
    }

    fn vector_scene_ids(&self) -> Vec<xui_interface::VectorSceneId> {
        self.primary_batches()
            .iter()
            .filter_map(|batch| match batch {
                CanvasBatch::Vector(scene, _) => Some(scene.id()),
                _ => None,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::PaintPayload;
    use crate::style::Theme as StyleTheme;
    use slotmap::Key as _;
    use xui_interface::{PathBuilder, VectorSceneBuilder};

    fn line_path() -> PathData {
        let mut path = PathBuilder::new();
        path.move_to(Point::new(0.0, 0.0))
            .line_to(Point::new(10.0, 10.0));
        path.build()
    }

    fn test_host() -> crate::text::TextHost<crate::text::testing::ZeroTextBackend> {
        crate::text::TextHost::new(crate::text::testing::ZeroTextBackend)
    }

    fn compile(widget: &mut CanvasState, size: Size<f32>) {
        let mut host = test_host();
        compile_with_host(widget, size, FrameTime::ZERO, &mut host);
    }

    /// `compile`, with the frame's time chosen by the caller.
    fn compile_at(widget: &mut CanvasState, size: Size<f32>, time: FrameTime) {
        let mut host = test_host();
        compile_with_host(widget, size, time, &mut host);
    }

    fn compile_with_host(
        widget: &mut CanvasState,
        size: Size<f32>,
        time: FrameTime,
        host: &mut crate::text::TextHost<crate::text::testing::ZeroTextBackend>,
    ) {
        let theme = Rc::new(StyleTheme::default());
        let style = ComputedStyle::initial(&theme);
        let font_epoch = host.font_epoch();
        let mut shape_text = |props: &TextProps, constraints| {
            let input = TextLayoutInput::from_props(props.clone(), constraints, font_epoch);
            let (handle, m) = host.measure_paint(input);
            (
                handle,
                CanvasTextMetrics {
                    size: m.size,
                    first_baseline: m.first_baseline,
                    line_count: m.line_count,
                },
            )
        };
        widget.compile(
            CanvasFrame {
                size,
                style: &style,
                theme: &theme,
                scale_factor: 2.0,
                font_epoch,
                time,
                gpu: None,
            },
            &mut shape_text,
        );
    }

    #[test]
    fn adjacent_commands_of_one_kind_lower_to_a_single_primitive_batch() {
        // The order a chart naturally emits in: grid, series, markers, labels.
        let controller = CanvasController::with_painter(|p| {
            p.line(
                Point::new(0.0, 20.0),
                Point::new(100.0, 20.0),
                Color::BLACK,
                1.0,
            );
            p.line(
                Point::new(0.0, 40.0),
                Point::new(100.0, 40.0),
                Color::BLACK,
                1.0,
            );
            p.stroke_path(line_path(), PathStroke::new(Color::BLACK, 2.0));
            p.circle(Point::new(10.0, 20.0), 3.0, Color::WHITE);
            p.circle(Point::new(40.0, 40.0), 3.0, Color::WHITE);
            p.text(
                Bounds::from_origin_size((0.0, 80.0), (60.0, 16.0)),
                TextProps::new("label"),
            );
        });
        let mut widget = CanvasState::new(controller);
        compile(&mut widget, Size::new(100.0, 100.0));

        assert_eq!(
            widget.batch_kinds(),
            vec!["shapes", "vector", "shapes", "text"],
            "only one vector run, which is the only expensive kind"
        );
    }

    #[test]
    fn interleaving_kinds_is_what_costs_extra_vector_runs() {
        let controller = CanvasController::with_painter(|p| {
            p.stroke_path(line_path(), PathStroke::new(Color::BLACK, 1.0));
            p.circle(Point::new(1.0, 1.0), 1.0, Color::WHITE);
            p.stroke_path(line_path(), PathStroke::new(Color::WHITE, 1.0));
        });
        let mut widget = CanvasState::new(controller);
        compile(&mut widget, Size::new(100.0, 100.0));
        assert_eq!(widget.batch_kinds(), vec!["vector", "shapes", "vector"]);
    }

    #[test]
    fn a_repaint_reuses_the_scene_built_at_compile_time() {
        let controller = CanvasController::with_painter(|p| {
            p.stroke_path(line_path(), PathStroke::new(Color::BLACK, 1.0));
        });
        let mut widget = CanvasState::new(controller);
        compile(&mut widget, Size::new(100.0, 100.0));
        let scenes = widget.vector_scene_ids();

        let theme = Rc::new(StyleTheme::default());
        let style = ComputedStyle::initial(&theme);
        let rect = Bounds::from_origin_size((5.0, 7.0), (100.0, 100.0));
        for _ in 0..3 {
            let mut sink = PaintSink::new();
            widget.paint(xui_interface::NodeId::null(), rect, &style, &mut sink);
        }

        assert_eq!(
            widget.vector_scene_ids(),
            scenes,
            "painting must not mint a new scene id, or every backend path cache misses"
        );
    }

    #[test]
    fn a_painter_draws_against_the_measured_size() {
        let controller = CanvasController::with_painter(|p| {
            let width = p.width();
            p.rect(
                Bounds::from_origin_size((0.0, 0.0), (width, 4.0)),
                Color::BLACK,
            );
        });
        let mut widget = CanvasState::new(controller);

        compile(&mut widget, Size::new(300.0, 50.0));
        let full_width = |widget: &CanvasState| match &widget.primary_batches()[0] {
            CanvasBatch::Shapes(shapes, _) => shapes[0].bounds.width(),
            other => panic!("expected a shape batch, got {other:?}"),
        };
        assert_eq!(full_width(&widget), 300.0);

        compile(&mut widget, Size::new(520.0, 50.0));
        assert_eq!(full_width(&widget), 520.0);
        assert_eq!(widget.compiled_size(), Size::new(520.0, 50.0));
    }

    #[test]
    fn scale_factor_reaches_the_painter_for_hairlines_and_snapping() {
        let recorded = Rc::new(RefCell::new((0.0, 0.0)));
        let sink = recorded.clone();
        let controller = CanvasController::with_painter(move |p| {
            *sink.borrow_mut() = (p.hairline(), p.snap(10.3));
        });
        let mut widget = CanvasState::new(controller);
        compile(&mut widget, Size::new(100.0, 100.0));
        assert_eq!(*recorded.borrow(), (0.5, 10.5));
    }

    #[test]
    fn text_handles_are_content_addressed_across_reorders_and_duplicates() {
        let reversed = Rc::new(RefCell::new(false));
        let flip = reversed.clone();
        let controller = CanvasController::with_painter(move |p| {
            let bounds = Bounds::from_origin_size((0.0, 0.0), (40.0, 12.0));
            if *flip.borrow() {
                p.text(bounds, TextProps::new("second"));
                p.text(bounds, TextProps::new("first"));
                p.text(bounds, TextProps::new("first"));
            } else {
                p.text(bounds, TextProps::new("first"));
                p.text(bounds, TextProps::new("second"));
            }
        });
        let mut host = test_host();
        let mut widget = CanvasState::new(controller.clone());

        compile_with_host(
            &mut widget,
            Size::new(100.0, 100.0),
            FrameTime::ZERO,
            &mut host,
        );
        let first_pass: Vec<_> = widget.text_boxes().map(|(h, _, _, _)| h).collect();
        assert_eq!(first_pass.len(), 2);
        assert_ne!(first_pass[0], first_pass[1]);

        *reversed.borrow_mut() = true;
        controller.invalidate();
        compile_with_host(
            &mut widget,
            Size::new(100.0, 100.0),
            FrameTime::ZERO,
            &mut host,
        );
        let second_pass: Vec<_> = widget.text_boxes().map(|(h, _, _, _)| h).collect();
        assert_eq!(
            second_pass,
            vec![first_pass[1], first_pass[0], first_pass[0]],
            "reordering or duplicating labels reuses the exact content-addressed handles"
        );
    }

    #[test]
    fn laid_out_text_uses_measured_geometry_and_preserves_its_constraint() {
        let observed = Rc::new(RefCell::new(None));
        let sink = observed.clone();
        let controller = CanvasController::with_painter(move |p| {
            let layout = p.layout_text(
                TextProps::new("measured"),
                TextLayoutConstraints::max_width(80.0),
            );
            *sink.borrow_mut() = Some(layout.metrics());
            p.draw_text(Point::new(12.0, 20.0), layout);
        });
        let mut widget = CanvasState::new(controller);
        let theme = Rc::new(StyleTheme::default());
        let style = ComputedStyle::initial(&theme);
        let mut host = test_host();
        let mut shape_text = |props: &TextProps, constraints: TextLayoutConstraints| {
            assert_eq!(props.text.as_str(), "measured");
            assert_eq!(constraints, TextLayoutConstraints::max_width(80.0));
            let (handle, _) =
                host.measure_paint(TextLayoutInput::from_props(props.clone(), constraints, 0));
            (
                handle,
                CanvasTextMetrics {
                    size: Size::new(54.0, 18.0),
                    first_baseline: Some(13.0),
                    line_count: 1,
                },
            )
        };

        widget.compile(
            CanvasFrame {
                size: Size::new(200.0, 100.0),
                style: &style,
                theme: &theme,
                scale_factor: 2.0,
                font_epoch: 0,
                time: FrameTime::ZERO,
                gpu: None,
            },
            &mut shape_text,
        );

        assert_eq!(
            *observed.borrow(),
            Some(CanvasTextMetrics {
                size: Size::new(54.0, 18.0),
                first_baseline: Some(13.0),
                line_count: 1,
            })
        );
        let text_boxes: Vec<_> = widget.text_boxes().collect();
        let [(handle, bounds, _, constraints)] = text_boxes.as_slice() else {
            panic!("expected exactly one laid-out text box");
        };
        assert!(host.contains(*handle));
        assert_eq!(
            *bounds,
            Bounds::from_origin_size((12.0, 20.0), (80.0, 18.0))
        );
        assert_eq!(*constraints, TextLayoutConstraints::max_width(80.0));
    }

    #[test]
    fn picks_are_published_to_the_controller_with_paint_order_on_top() {
        let controller = CanvasController::with_painter(|p| {
            p.pick(7, Bounds::from_origin_size((0.0, 0.0), (100.0, 100.0)));
            p.pick(9, Bounds::from_origin_size((10.0, 10.0), (20.0, 20.0)));
        });
        let mut widget = CanvasState::new(controller.clone());
        compile(&mut widget, Size::new(100.0, 100.0));

        assert_eq!(controller.pick(Point::new(15.0, 15.0)), Some(9));
        assert_eq!(controller.pick(Point::new(80.0, 80.0)), Some(7));
        assert_eq!(controller.pick(Point::new(-1.0, 0.0)), None);
        assert_eq!(controller.size(), Size::new(100.0, 100.0));
    }

    #[test]
    fn editing_a_scene_bumps_the_revision_only_when_the_drawing_changed() {
        let scene = |color: Color| {
            let mut scene = VectorSceneBuilder::new();
            scene.fill_path(line_path(), Affine::IDENTITY, PathFill::new(color));
            scene.build()
        };

        let controller = CanvasController::with_scene(scene(Color::BLACK));
        let start = controller.revision();

        controller.set_scene(scene(Color::BLACK));
        assert_eq!(
            controller.revision(),
            start,
            "an identical scene is not a change, now that paths are content addressed"
        );

        controller.set_scene(scene(Color::WHITE));
        assert_eq!(controller.revision(), start + 1);

        controller.update(|scene| *scene = VectorScene::default());
        assert_eq!(controller.revision(), start + 2);
        controller.clear();
        assert_eq!(controller.revision(), start + 2);
    }

    #[test]
    fn update_does_nothing_to_painter_content_but_invalidate_still_redraws_it() {
        let runs = Rc::new(RefCell::new(0));
        let counter = runs.clone();
        let controller = CanvasController::with_painter(move |_| {
            *counter.borrow_mut() += 1;
        });
        let mut widget = CanvasState::new(controller.clone());
        compile(&mut widget, Size::new(10.0, 10.0));
        assert_eq!(*runs.borrow(), 1);

        let before = controller.revision();
        controller.update(|scene| *scene = VectorScene::default());
        assert_eq!(controller.revision(), before, "there is no scene to edit");

        controller.invalidate();
        assert_eq!(controller.revision(), before + 1);
        compile(&mut widget, Size::new(10.0, 10.0));
        assert_eq!(*runs.borrow(), 2);
    }

    #[test]
    fn a_painter_reads_the_frames_time_rather_than_a_clock_of_its_own() {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let recorder = seen.clone();
        let controller = CanvasController::with_painter(move |painter| {
            recorder.borrow_mut().push(painter.time());
        });
        let mut widget = CanvasState::new(controller.clone());

        let start = std::time::Instant::now();
        let mut clock = crate::clock::FrameClock::new();
        let first = clock.tick(start);
        let second = clock.tick(start + std::time::Duration::from_millis(16));

        compile_at(&mut widget, Size::new(10.0, 10.0), first);
        controller.invalidate();
        compile_at(&mut widget, Size::new(10.0, 10.0), second);

        let seen = seen.borrow();
        assert_eq!(seen.as_slice(), &[first, second]);
        assert_eq!(
            seen[1].timestamp() - seen[0].timestamp(),
            std::time::Duration::from_millis(16),
            "the painter advances by the frame step, not by however long the draw took"
        );
    }

    #[test]
    fn a_vector_painter_sustains_its_own_animation_and_stops_on_its_own() {
        // Asks for three more frames, then stops -- a finite animation.
        let remaining = Rc::new(RefCell::new(3));
        let countdown = remaining.clone();
        let controller = CanvasController::with_painter(move |painter| {
            let mut left = countdown.borrow_mut();
            if *left > 0 {
                *left -= 1;
                painter.request_repaint();
            }
        });
        let mut widget = CanvasState::new(controller.clone());

        for expected in [true, true, true] {
            controller.invalidate();
            compile(&mut widget, Size::new(10.0, 10.0));
            assert_eq!(widget.wants_repaint(), expected);
        }

        controller.invalidate();
        compile(&mut widget, Size::new(10.0, 10.0));
        assert!(
            !widget.wants_repaint(),
            "a drawing that stops asking must not leave the canvas scheduled forever"
        );
    }

    #[test]
    fn content_edits_leave_the_props_unchanged() {
        use crate::node::HostNode;

        let controller = CanvasController::with_scene(VectorScene::default());
        let before = CanvasProps::builder()
            .controller(controller.clone())
            .build();
        controller.set_scene({
            let mut scene = VectorSceneBuilder::new();
            scene.fill_path(line_path(), Affine::IDENTITY, PathFill::new(Color::BLACK));
            scene.build()
        });
        let after = CanvasProps::builder()
            .controller(controller.clone())
            .build();
        assert!(
            Canvas::props_dirty(&before, &after).is_empty(),
            "content reaches the host through the invalidation channel, not the props diff"
        );

        let replaced = CanvasProps::builder()
            .controller(CanvasController::new())
            .build();
        assert!(Canvas::props_dirty(&before, &replaced).contains(WidgetUpdateFlags::PAINT_OUTPUT));
    }

    #[test]
    fn swapping_the_controller_moves_the_host_binding_with_it() {
        let mailbox = ControllerMailbox::default();
        let node = xui_interface::NodeId::null();

        let first = CanvasController::new();
        let second = CanvasController::new();
        let mut widget = CanvasState::new(first.clone());
        widget.bind(node, mailbox.clone());

        widget.follow_controller(&second);

        first.invalidate();
        assert!(
            !mailbox.has_dirty(),
            "the replaced controller must stop marking a node it no longer draws"
        );

        second.invalidate();
        assert_eq!(mailbox.drain_dirty().len(), 1);
    }

    #[test]
    fn a_retained_scene_survives_a_resize_without_being_rebuilt() {
        let mut scene = VectorSceneBuilder::new();
        scene.stroke_path(
            line_path(),
            Affine::IDENTITY,
            PathStroke::new(Color::BLACK, 1.0),
        );
        let controller = CanvasController::with_scene(scene.build());
        let mut widget = CanvasState::new(controller.clone());

        compile(&mut widget, Size::new(100.0, 50.0));
        let generation = widget.compiled_generation();
        let scenes = widget.vector_scene_ids();

        compile(&mut widget, Size::new(400.0, 50.0));
        assert_eq!(
            widget.compiled_generation(),
            generation,
            "a scene does not read the size, so a resize is not a reason to rebuild it"
        );
        assert_eq!(widget.vector_scene_ids(), scenes);
        assert_eq!(controller.size(), Size::new(400.0, 50.0));

        let mut next = VectorSceneBuilder::new();
        next.stroke_path(
            line_path(),
            Affine::IDENTITY,
            PathStroke::new(Color::WHITE, 1.0),
        );
        controller.set_scene(next.build());
        compile(&mut widget, Size::new(400.0, 50.0));
        assert_eq!(widget.compiled_generation(), generation + 1);
    }

    /// Renders `widget` at `rect` and returns the batch under its clip.
    fn render_batch(widget: &CanvasState, rect: Bounds) -> (ClipShape, BatchPrimitive) {
        let theme = Rc::new(StyleTheme::default());
        let style = ComputedStyle::initial(&theme);
        let mut sink = PaintSink::new();
        widget.paint(xui_interface::NodeId::null(), rect, &style, &mut sink);

        let [group] = sink.groups() else {
            panic!(
                "a canvas draws from one group, got {} groups",
                sink.groups().len()
            );
        };
        let clip = group
            .clip
            .clone()
            .expect("canvas group should carry a clip");
        let PaintPayload::Batch(batch) = &group.payload else {
            panic!("expected a batch");
        };
        (clip, batch.clone())
    }

    #[test]
    fn a_line_moves_with_the_batch_origin_not_its_endpoints() {
        let controller = CanvasController::with_painter(|p| {
            p.line(
                Point::new(0.0, 10.0),
                Point::new(100.0, 10.0),
                Color::BLACK,
                1.0,
            );
        });
        let mut widget = CanvasState::new(controller);
        compile(&mut widget, Size::new(100.0, 50.0));

        let rect = Bounds::from_origin_size((20.0, 30.0), (100.0, 50.0));
        let (_, batch) = render_batch(&widget, rect);
        // Endpoints stay canvas-local; the batch transform places them, the
        // same way it places the bounds, so the two cannot disagree.
        let Primitive::Shape(shape) = &batch.content.items()[0].primitive else {
            panic!("expected a shape");
        };
        assert_eq!(
            shape.shape,
            Shape::Line {
                from: Point::new(0.0, 10.0),
                to: Point::new(100.0, 10.0),
            }
        );
        assert_eq!(batch.transform(), Affine::translate(20.0, 30.0));
    }

    #[test]
    fn render_clips_to_the_node_and_places_every_batch_at_its_origin() {
        let controller = CanvasController::with_painter(|p| {
            p.rect(
                Bounds::from_origin_size((0.0, 0.0), (10.0, 10.0)),
                Color::BLACK,
            );
            p.stroke_path(line_path(), PathStroke::new(Color::WHITE, 1.0));
            p.text(
                Bounds::from_origin_size((10.0, 12.0), (80.0, 24.0)),
                TextProps::new("canvas"),
            );
        });
        let mut widget = CanvasState::new(controller);
        compile(&mut widget, Size::new(100.0, 50.0));

        let rect = Bounds::from_origin_size((2.0, 3.0), (100.0, 50.0));
        let (clip, batch) = render_batch(&widget, rect);
        assert_eq!(clip, ClipShape::Rect(rect));
        assert_eq!(batch.origin, Point::new(2.0, 3.0));

        let items = batch.content.items();
        assert_eq!(items.len(), 3);
        let Primitive::Shape(shape) = &items[0].primitive else {
            panic!("first item should be a shape");
        };
        assert_eq!(
            shape.bounds,
            Bounds::from_origin_size((0.0, 0.0), (10.0, 10.0))
        );
        let Primitive::Vector(vector) = &items[1].primitive else {
            panic!("second item should be a vector run");
        };
        assert_eq!(vector.transform, Affine::IDENTITY);
        let Primitive::Text(text) = &items[2].primitive else {
            panic!("third item should be text");
        };
        assert!(!text.handle.is_null());
        let text_bounds = Bounds::from_origin_size((10.0, 12.0), (80.0, 24.0));
        assert_eq!(text.bounds, text_bounds);
        let clip = items[2]
            .clip
            .expect("a box wrapped to a width is held to it");
        assert_eq!(batch.content.clip(clip).shape, ClipShape::Rect(text_bounds));
    }

    #[test]
    fn the_scene_does_not_grow_with_the_drawing() {
        let controller = CanvasController::with_painter(|p| {
            for i in 0..500 {
                let x = i as f32;
                p.rect(Bounds::from_origin_size((x, 0.0), (1.0, 1.0)), Color::BLACK);
                p.text(
                    Bounds::from_origin_size((x, 2.0), (10.0, 10.0)),
                    TextProps::new("x"),
                );
            }
        });
        let mut widget = CanvasState::new(controller);
        compile(&mut widget, Size::new(600.0, 20.0));
        let (_, batch) = render_batch(&widget, Bounds::from_zero_size(Size::new(600.0, 20.0)));
        assert_eq!(batch.content.items().len(), 1000);
    }

    #[test]
    fn only_text_wrapped_to_a_width_is_clipped() {
        let controller = CanvasController::with_painter(|p| {
            let free = p.layout_text(TextProps::new("free"), TextLayoutConstraints::Unbound);
            p.draw_text(Point::new(0.0, 0.0), free);
            let wrapped = p.layout_text(
                TextProps::new("wrapped"),
                TextLayoutConstraints::max_width(40.0),
            );
            p.draw_text(Point::new(0.0, 20.0), wrapped);
        });
        let mut widget = CanvasState::new(controller);
        compile(&mut widget, Size::new(100.0, 50.0));
        let (_, batch) = render_batch(&widget, Bounds::from_zero_size(Size::new(100.0, 50.0)));
        let clips: Vec<_> = batch
            .content
            .items()
            .iter()
            .map(|item| item.clip.is_some())
            .collect();
        assert_eq!(clips, vec![false, true]);
    }

    #[test]
    fn marks_under_one_clip_share_it_and_marks_outside_it_are_dropped() {
        let plot = Bounds::from_origin_size((10.0, 10.0), (50.0, 30.0));
        let controller = CanvasController::with_painter(move |p| {
            p.with_clip(plot, |p| {
                // Inside, straddling the right edge, wholly outside.
                p.rect(
                    Bounds::from_origin_size((20.0, 20.0), (5.0, 5.0)),
                    Color::BLACK,
                );
                p.rect(
                    Bounds::from_origin_size((55.0, 20.0), (10.0, 5.0)),
                    Color::BLACK,
                );
                p.rect(
                    Bounds::from_origin_size((80.0, 20.0), (5.0, 5.0)),
                    Color::BLACK,
                );
                p.stroke_path(line_path(), PathStroke::new(Color::BLACK, 1.0));
            });
            p.rect(
                Bounds::from_origin_size((80.0, 20.0), (5.0, 5.0)),
                Color::BLACK,
            );
        });
        let mut widget = CanvasState::new(controller);
        compile(&mut widget, Size::new(100.0, 50.0));
        let (_, batch) = render_batch(&widget, Bounds::from_zero_size(Size::new(100.0, 50.0)));
        let clip = Some(BatchClipId(0));
        let clips: Vec<_> = batch.content.items().iter().map(|item| item.clip).collect();
        assert_eq!(clips, vec![clip, clip, clip, None]);
        assert_eq!(
            batch.content.clips(),
            &[BatchClip {
                shape: ClipShape::Rect(plot),
                transform: Affine::IDENTITY,
                parent: None,
            }]
        );
    }

    #[test]
    fn nested_clips_chain_and_an_unmatched_pop_is_ignored() {
        let outer = Bounds::from_origin_size((0.0, 0.0), (40.0, 40.0));
        let mut path = PathBuilder::new();
        path.move_to(Point::new(20.0, 20.0))
            .line_to(Point::new(60.0, 20.0))
            .line_to(Point::new(20.0, 60.0))
            .close();
        let inner = ClipShape::path(path.build());
        let pushed = inner.clone();
        let controller = CanvasController::with_painter(move |p| {
            p.pop_clip();
            p.push_clip(ClipShape::RoundedRect {
                rect: outer,
                radius: 4.0,
            });
            p.push_clip(pushed.clone());
            p.rect(
                Bounds::from_origin_size((0.0, 0.0), (100.0, 100.0)),
                Color::BLACK,
            );
            p.pop_clip();
            p.rect(
                Bounds::from_origin_size((0.0, 0.0), (100.0, 100.0)),
                Color::BLACK,
            );
            p.pop_clip();
            p.pop_clip();
            p.rect(
                Bounds::from_origin_size((0.0, 0.0), (100.0, 100.0)),
                Color::BLACK,
            );
        });
        let mut widget = CanvasState::new(controller);
        compile(&mut widget, Size::new(100.0, 100.0));
        let (_, batch) = render_batch(&widget, Bounds::from_zero_size(Size::new(100.0, 100.0)));
        let clips: Vec<_> = batch.content.items().iter().map(|item| item.clip).collect();
        assert_eq!(
            clips,
            vec![Some(BatchClipId(1)), Some(BatchClipId(0)), None]
        );
        let table = batch.content.clips();
        assert_eq!(table.len(), 2);
        assert_eq!(table[1].shape, inner);
        assert_eq!(table[1].parent, Some(BatchClipId(0)));
        assert_eq!(
            batch.content.clip_bounds(BatchClipId(1)),
            Bounds::from_origin_size((20.0, 20.0), (20.0, 20.0))
        );
    }

    #[test]
    fn rotated_text_is_held_to_its_box_turned_with_it() {
        let center = Point::new(10.0, 50.0);
        let turn = Affine::rotate_about(-std::f32::consts::FRAC_PI_2, center);
        let plot = Bounds::from_zero_size(Size::new(100.0, 100.0));
        let controller = CanvasController::with_painter(move |p| {
            p.with_clip(plot, |p| {
                let title = p.layout_text(
                    TextProps::new("y axis"),
                    TextLayoutConstraints::max_width(60.0),
                );
                let size = title.box_size();
                let origin = Point::new(center.x - size.width / 2.0, center.y - size.height / 2.0);
                p.draw_text_with(origin, title, turn, TextStroke::NONE);
            });
        });
        let mut widget = CanvasState::new(controller);
        compile(&mut widget, Size::new(100.0, 100.0));
        let (_, batch) = render_batch(&widget, Bounds::from_zero_size(Size::new(100.0, 100.0)));
        let [item] = batch.content.items() else {
            panic!("one text item");
        };
        assert_eq!(item.transform, turn);
        // The box clip, in the text's space and turned with it, inside the
        // canvas clip.
        let clip = batch.content.clip(item.clip.expect("a clipped item"));
        assert_eq!(clip.transform, turn);
        assert_eq!(clip.parent, Some(BatchClipId(0)));
        // A quarter turn: the item now paints taller than it is wide.
        let bounds = item.unclipped_bounds();
        assert!(bounds.height() > bounds.width(), "{bounds:?}");
    }

    #[test]
    fn a_text_stroke_reaches_the_text_primitive_and_its_bounds() {
        let ink = Rc::new(RefCell::new(Color::rgb(0.0, 0.0, 1.0)));
        let source = ink.clone();
        let controller = CanvasController::with_painter(move |p| {
            let label = p.layout_text(
                TextProps::new("outlined"),
                TextLayoutConstraints::max_width(60.0),
            );
            let stroke = TextStroke::new(4.0, *source.borrow());
            p.draw_text_with(Point::new(10.0, 10.0), label, Affine::IDENTITY, stroke);
        });
        let mut host = test_host();
        let mut widget = CanvasState::new(controller.clone());
        let rect = Bounds::from_zero_size(Size::new(100.0, 100.0));
        compile_with_host(&mut widget, rect.size(), FrameTime::ZERO, &mut host);
        let (_, before) = render_batch(&widget, rect);
        let [item] = before.content.items() else {
            panic!("one text item");
        };
        let Primitive::Text(text) = &item.primitive else {
            panic!("a text primitive");
        };
        assert_eq!(text.paint.style.stroke, TextStroke::new(4.0, *ink.borrow()));
        // Half the stroke reaches past the box, and the box clip lets it.
        assert_eq!(text.paint_bounds(), text.bounds.expand(2.0));
        assert_eq!(item.unclipped_bounds(), text.bounds.expand(2.0));
        let clip = before.content.clip(item.clip.expect("held to its box"));
        assert_eq!(clip.shape, ClipShape::Rect(text.bounds.expand(2.0)));

        // Another stroke color repaints the text and moves nothing.
        *ink.borrow_mut() = Color::rgb(1.0, 0.0, 0.0);
        controller.invalidate();
        compile_with_host(&mut widget, rect.size(), FrameTime::ZERO, &mut host);
        let (_, after) = render_batch(&widget, rect);
        assert_eq!(
            Primitive::Batch(before).diff(&Primitive::Batch(after)),
            crate::render::PrimitiveChange {
                geometry: false,
                paint: true,
            }
        );
    }

    #[test]
    fn a_recompile_that_changes_nothing_changes_no_primitive() {
        let label = Rc::new(RefCell::new("first"));
        let source = label.clone();
        let controller = CanvasController::with_painter(move |p| {
            p.stroke_path(line_path(), PathStroke::new(Color::BLACK, 1.0));
            p.text(
                Bounds::from_origin_size((0.0, 0.0), (40.0, 12.0)),
                TextProps::new("fixed"),
            );
            p.text(
                Bounds::from_origin_size((0.0, 20.0), (40.0, 12.0)),
                TextProps::new(*source.borrow()),
            );
        });
        let mut host = test_host();
        let mut widget = CanvasState::new(controller.clone());
        let rect = Bounds::from_zero_size(Size::new(100.0, 50.0));
        compile_with_host(&mut widget, rect.size(), FrameTime::ZERO, &mut host);
        let (_, before) = render_batch(&widget, rect);

        controller.invalidate();
        compile_with_host(&mut widget, rect.size(), FrameTime::ZERO, &mut host);
        let (_, same) = render_batch(&widget, rect);
        assert!(
            !Arc::ptr_eq(&before.content, &same.content),
            "the recompile rebuilt the items"
        );
        assert_eq!(
            Primitive::Batch(before.clone()).diff(&Primitive::Batch(same.clone())),
            Default::default(),
            "but an identical drawing is no change: text compares by content handle, \
             and an unchanged vector run keeps its scene"
        );

        *label.borrow_mut() = "second";
        controller.invalidate();
        compile_with_host(&mut widget, rect.size(), FrameTime::ZERO, &mut host);
        let (_, edited) = render_batch(&widget, rect);
        let handles = |batch: &BatchPrimitive| -> Vec<TextLayoutHandle> {
            batch
                .content
                .items()
                .iter()
                .filter_map(|item| match &item.primitive {
                    Primitive::Text(text) => Some(text.handle),
                    _ => None,
                })
                .collect()
        };
        let (old, new) = (handles(&same), handles(&edited));
        assert_eq!(
            old[0], new[0],
            "the untouched label keeps its layout handle"
        );
        assert_ne!(old[1], new[1], "the edited one gets a new layout handle");
    }

    #[test]
    fn a_recompile_keeps_the_scene_id_of_an_unchanged_vector_run() {
        let width = Rc::new(RefCell::new(1.0));
        let source = width.clone();
        let controller = CanvasController::with_painter(move |p| {
            p.stroke_path(line_path(), PathStroke::new(Color::BLACK, 1.0));
            p.rect(
                Bounds::from_origin_size((0.0, 0.0), (1.0, 1.0)),
                Color::BLACK,
            );
            p.stroke_path(line_path(), PathStroke::new(Color::BLACK, *source.borrow()));
        });
        let mut widget = CanvasState::new(controller.clone());
        compile(&mut widget, Size::new(10.0, 10.0));
        let first = widget.vector_scene_ids();

        *width.borrow_mut() = 2.0;
        controller.invalidate();
        compile(&mut widget, Size::new(10.0, 10.0));
        let second = widget.vector_scene_ids();
        assert_eq!(first[0], second[0]);
        assert_ne!(first[1], second[1]);
    }

    fn render_batches(widget: &CanvasState, rect: Bounds) -> Vec<BatchPrimitive> {
        let theme = Rc::new(StyleTheme::default());
        let style = ComputedStyle::initial(&theme);
        let mut sink = PaintSink::new();
        widget.paint(xui_interface::NodeId::null(), rect, &style, &mut sink);
        sink.groups()
            .iter()
            .map(|group| {
                assert_eq!(group.clip, Some(ClipShape::Rect(rect)));
                let PaintPayload::Batch(batch) = &group.payload else {
                    panic!("expected a batch payload per layer");
                };
                batch.clone()
            })
            .collect()
    }

    #[test]
    fn invalidating_a_top_layer_leaves_sibling_layers_untouched() {
        let base_runs = Rc::new(RefCell::new(0));
        let top_runs = Rc::new(RefCell::new(0));
        let base_counter = base_runs.clone();
        let top_counter = top_runs.clone();

        let base = CanvasController::with_painter(move |p| {
            *base_counter.borrow_mut() += 1;
            p.rect(Bounds::from_zero_size(p.size()), Color::BLACK);
        });
        let top = CanvasController::with_painter(move |p| {
            let run = {
                let mut n = top_counter.borrow_mut();
                *n += 1;
                *n
            };
            p.circle(Point::new(run as f32 * 10.0, 10.0), 4.0, Color::WHITE);
        });

        let mut widget = CanvasState::with_layers([base.layer(), top.layer()]);
        let rect = Bounds::from_zero_size(Size::new(100.0, 50.0));
        compile(&mut widget, rect.size());
        assert_eq!((*base_runs.borrow(), *top_runs.borrow()), (1, 1));
        let first_batches = render_batches(&widget, rect);
        assert_eq!(first_batches.len(), 2);

        top.invalidate();
        compile(&mut widget, rect.size());
        assert_eq!(
            *base_runs.borrow(),
            1,
            "the untouched base layer must not re-run its painter"
        );
        assert_eq!(*top_runs.borrow(), 2);
        assert_eq!(widget.layer_compiled_generation(0), 1);
        assert_eq!(widget.layer_compiled_generation(1), 2);

        let second_batches = render_batches(&widget, rect);
        assert!(
            Arc::ptr_eq(&first_batches[0].content, &second_batches[0].content),
            "the untouched base layer keeps its exact BatchContent allocation"
        );
        assert!(!Arc::ptr_eq(
            &first_batches[1].content,
            &second_batches[1].content
        ));
    }

    #[test]
    fn picks_hit_test_layers_top_to_bottom_and_respect_pickable_and_visible() {
        let base = CanvasController::with_painter(|p| {
            p.pick(1, Bounds::from_origin_size((0.0, 0.0), (100.0, 100.0)));
        });
        let middle = CanvasController::with_painter(|p| {
            p.pick(2, Bounds::from_origin_size((20.0, 20.0), (40.0, 40.0)));
        });
        let hud = CanvasController::with_painter(|p| {
            p.pick(3, Bounds::from_origin_size((0.0, 0.0), (100.0, 100.0)));
        });

        let mut widget =
            CanvasState::with_layers([base.layer(), middle.layer(), hud.layer().pickable(false)]);
        compile(&mut widget, Size::new(100.0, 100.0));

        assert_eq!(
            widget.pick(Point::new(30.0, 30.0)),
            Some(2),
            "non-pickable top HUD falls through to middle layer"
        );
        assert_eq!(widget.pick(Point::new(80.0, 80.0)), Some(1));

        widget.sync_layers(vec![
            base.layer(),
            middle.layer().visible(false),
            hud.layer().pickable(false),
        ]);
        compile(&mut widget, Size::new(100.0, 100.0));
        assert_eq!(
            widget.pick(Point::new(30.0, 30.0)),
            Some(1),
            "hidden layer neither paints nor intercepts picks"
        );
    }

    #[test]
    fn multiple_layers_deduplicate_shared_text_and_isolate_distinct_text() {
        let bottom = CanvasController::with_painter(|p| {
            p.text(
                Bounds::from_origin_size((0.0, 0.0), (40.0, 14.0)),
                TextProps::new("shared"),
            );
            p.text(
                Bounds::from_origin_size((0.0, 20.0), (40.0, 14.0)),
                TextProps::new("bottom-only"),
            );
        });
        let top = CanvasController::with_painter(|p| {
            p.text(
                Bounds::from_origin_size((50.0, 0.0), (40.0, 14.0)),
                TextProps::new("shared"),
            );
            p.text(
                Bounds::from_origin_size((50.0, 20.0), (40.0, 14.0)),
                TextProps::new("top-only"),
            );
        });

        let mut host = test_host();
        let mut widget = CanvasState::with_layers([bottom.layer(), top.layer()]);
        let rect = Bounds::from_zero_size(Size::new(100.0, 50.0));
        compile_with_host(&mut widget, rect.size(), FrameTime::ZERO, &mut host);

        let batches = render_batches(&widget, rect);
        let handles_of = |batch: &BatchPrimitive| -> Vec<_> {
            batch
                .content
                .items()
                .iter()
                .filter_map(|item| match &item.primitive {
                    Primitive::Text(text) => Some(text.handle),
                    _ => None,
                })
                .collect()
        };
        let bottom_handles = handles_of(&batches[0]);
        let top_handles = handles_of(&batches[1]);
        assert_eq!(
            bottom_handles[0], top_handles[0],
            "identical labels across layers share one content-addressed TextLayoutHandle"
        );
        assert_ne!(bottom_handles[1], top_handles[1]);

        top.invalidate();
        compile_with_host(&mut widget, rect.size(), FrameTime::ZERO, &mut host);
        let after = render_batches(&widget, rect);
        assert_eq!(handles_of(&after[1]), top_handles);
    }

    #[test]
    fn syncing_layers_updates_bindings_and_preserves_matched_caches() {
        let mailbox = ControllerMailbox::default();
        let node = xui_interface::NodeId::null();

        let bg_runs = Rc::new(RefCell::new(0));
        let fg_runs = Rc::new(RefCell::new(0));
        let bg_c = bg_runs.clone();
        let fg_c = fg_runs.clone();

        let bg = CanvasController::with_painter(move |p| {
            *bg_c.borrow_mut() += 1;
            p.rect(Bounds::from_zero_size(p.size()), Color::BLACK);
        });
        let fg = CanvasController::with_painter(move |p| {
            *fg_c.borrow_mut() += 1;
            p.circle(Point::new(10.0, 10.0), 3.0, Color::WHITE);
        });
        let grid = CanvasController::with_painter(|p| {
            p.line(
                Point::new(0.0, 0.0),
                Point::new(20.0, 20.0),
                Color::WHITE,
                1.0,
            );
        });

        let mut widget = CanvasState::with_layers([bg.layer(), fg.layer()]);
        widget.bind(node, mailbox.clone());
        compile(&mut widget, Size::new(50.0, 50.0));
        assert_eq!((*bg_runs.borrow(), *fg_runs.borrow()), (1, 1));

        // Insert `grid` between `bg` and `fg`, and add an inline overlay.
        widget.sync_layers(vec![
            bg.layer(),
            grid.layer(),
            fg.layer(),
            CanvasLayer::painter(|p| {
                p.circle(Point::new(25.0, 25.0), 2.0, Color::BLACK);
            }),
        ]);
        compile(&mut widget, Size::new(50.0, 50.0));
        assert_eq!(
            (*bg_runs.borrow(), *fg_runs.borrow()),
            (1, 1),
            "inserting a middle layer must not recompile existing controller layers"
        );

        grid.invalidate();
        assert_eq!(mailbox.drain_dirty().len(), 1);

        // Drop `grid`: it must unbind from the node's mailbox.
        widget.sync_layers(vec![bg.layer(), fg.layer()]);
        grid.invalidate();
        assert!(
            !mailbox.has_dirty(),
            "a removed layer's controller must unbind from the canvas host"
        );
    }

    /// The GPU painter path, on a real device.
    ///
    /// Covers the three invariants the design rests on: the painter gets a
    /// usable device and a target sized to the node, redrawing reuses the same
    /// texture (so the renderer keeps one import), and a resize reallocates it.
    #[cfg(feature = "wgpu")]
    mod gpu {
        use super::*;
        use std::cell::Cell;

        fn context() -> Option<CanvasGpuContext> {
            let instance =
                wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
            let adapter =
                pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::HighPerformance,
                    compatible_surface: None,
                    force_fallback_adapter: false,
                    apply_limit_buckets: false,
                }))
                .ok()?;
            let (device, queue) =
                pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                    label: Some("xui canvas gpu test"),
                    required_features: wgpu::Features::empty(),
                    required_limits: wgpu::Limits::default(),
                    memory_hints: wgpu::MemoryHints::Performance,
                    ..Default::default()
                }))
                .ok()?;
            Some(CanvasGpuContext::new(device, queue))
        }

        fn compile_gpu(widget: &mut CanvasState, size: Size<f32>, gpu: &CanvasGpuContext) {
            compile_gpu_at(widget, size, gpu, FrameTime::ZERO);
        }

        /// `compile_gpu`, with the frame's time chosen by the caller.
        fn compile_gpu_at(
            widget: &mut CanvasState,
            size: Size<f32>,
            gpu: &CanvasGpuContext,
            time: FrameTime,
        ) {
            let mut host = test_host();
            let theme = Rc::new(StyleTheme::default());
            let style = ComputedStyle::initial(&theme);
            let font_epoch = host.font_epoch();
            let mut shape_text = |props: &TextProps, constraints| {
                let input = TextLayoutInput::from_props(props.clone(), constraints, font_epoch);
                let (handle, m) = host.measure_paint(input);
                (
                    handle,
                    CanvasTextMetrics {
                        size: m.size,
                        first_baseline: m.first_baseline,
                        line_count: m.line_count,
                    },
                )
            };
            widget.compile(
                CanvasFrame {
                    size,
                    style: &style,
                    theme: &theme,
                    scale_factor: 2.0,
                    font_epoch,
                    time,
                    gpu: Some(gpu),
                },
                &mut shape_text,
            );
        }

        /// The single texture command a GPU painter lowers to.
        fn texture_command(widget: &CanvasState) -> VectorCommand {
            let batch = widget
                .primary_batches()
                .first()
                .expect("a gpu painter lowers to one batch");
            let CanvasBatch::Vector(scene, _) = batch else {
                panic!("a gpu painter lowers to a vector batch");
            };
            scene
                .commands()
                .first()
                .expect("one command in the batch")
                .clone()
        }

        #[test]
        fn a_gpu_painter_draws_into_a_target_sized_to_the_node() {
            let Some(gpu) = context() else {
                eprintln!("no wgpu adapter available, skipping");
                return;
            };
            let seen = Rc::new(Cell::new(None));
            let recorded = Rc::clone(&seen);
            let mut widget = CanvasState::new(CanvasController::with_gpu_painter(
                move |_state: &mut Option<()>, painter: &mut CanvasGpuPainter<'_>| {
                    recorded.set(Some(painter.size()));
                    // A real pipeline would render here; clearing is enough to
                    // prove the target and queue are usable.
                    let mut encoder = painter
                        .device()
                        .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
                    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: None,
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: painter.target(),
                            depth_slice: None,
                            resolve_target: None,
                            ops: wgpu::Operations {
                                load: wgpu::LoadOp::Clear(wgpu::Color::BLUE),
                                store: wgpu::StoreOp::Store,
                            },
                        })],
                        depth_stencil_attachment: None,
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
                    painter.queue().submit([encoder.finish()]);
                },
            ));

            compile_gpu(&mut widget, Size::new(30.0, 20.0), &gpu);

            // Logical size times the scale factor, in physical pixels.
            assert_eq!(seen.get(), Some(Size::new(60, 40)));
            let texture = widget.gpu_texture().expect("a target was allocated");
            assert_eq!((texture.width(), texture.height()), (60, 40));

            let VectorCommand::Texture { source, bounds, .. } = texture_command(&widget) else {
                panic!("a gpu painter lowers to a texture command");
            };
            assert!(
                source.is_some(),
                "the framework owns this target, so it travels with the command"
            );
            // Composited at the node's logical size, not the target's.
            assert_eq!(bounds.size(), Size::new(30.0, 20.0));
        }

        #[test]
        fn redrawing_reuses_the_texture_and_resizing_replaces_it() {
            let Some(gpu) = context() else {
                eprintln!("no wgpu adapter available, skipping");
                return;
            };
            let mut widget = CanvasState::new(CanvasController::with_gpu_painter(
                |_state: &mut Option<()>, _painter: &mut CanvasGpuPainter<'_>| {},
            ));

            compile_gpu(&mut widget, Size::new(10.0, 10.0), &gpu);
            let VectorCommand::Texture {
                id: first_id,
                source: first_source,
                revision: first_revision,
                ..
            } = texture_command(&widget)
            else {
                panic!("expected a texture command");
            };

            // Same size: the painter runs again, but into the same texture.
            widget.invalidate_primary();
            compile_gpu(&mut widget, Size::new(10.0, 10.0), &gpu);
            let VectorCommand::Texture {
                id: second_id,
                source: second_source,
                revision: second_revision,
                ..
            } = texture_command(&widget)
            else {
                panic!("expected a texture command");
            };
            assert_eq!(first_id, second_id, "the id is stable across redraws");
            assert_eq!(
                first_source, second_source,
                "the same texture, so the renderer keeps its import"
            );
            assert_ne!(
                first_revision, second_revision,
                "new contents have to be visible to scene diffing"
            );

            // A resize reallocates, which the renderer must notice.
            compile_gpu(&mut widget, Size::new(20.0, 10.0), &gpu);
            let VectorCommand::Texture {
                id: third_id,
                source: third_source,
                ..
            } = texture_command(&widget)
            else {
                panic!("expected a texture command");
            };
            assert_eq!(
                first_id, third_id,
                "the id outlives the texture, so the renderer replaces one entry"
            );
            assert_ne!(
                second_source, third_source,
                "a new texture object must re-import"
            );
        }

        /// The reason the canvas keeps state at all: creating a pipeline
        /// compiles a shader, so it must happen once, not once a frame -- and
        /// a resize, which reallocates the target, must not disturb it.
        #[test]
        fn state_survives_redraws_and_resizes() {
            let Some(gpu) = context() else {
                eprintln!("no wgpu adapter available, skipping");
                return;
            };
            let inits = Rc::new(Cell::new(0u32));
            let draws = Rc::new(Cell::new(0u32));
            let counted = Rc::clone(&inits);
            let drawn = Rc::clone(&draws);
            let mut widget = CanvasState::new(CanvasController::with_gpu_painter(
                move |state: &mut Option<u32>, _painter: &mut CanvasGpuPainter<'_>| {
                    // Stands in for a pipeline: built once, reached every draw.
                    let built = state.get_or_insert_with(|| {
                        counted.set(counted.get() + 1);
                        7
                    });
                    assert_eq!(*built, 7, "the same state reaches every draw");
                    drawn.set(drawn.get() + 1);
                },
            ));

            compile_gpu(&mut widget, Size::new(10.0, 10.0), &gpu);
            widget.invalidate_primary();
            compile_gpu(&mut widget, Size::new(10.0, 10.0), &gpu);
            // A resize reallocates the target, but nothing about a pipeline
            // depends on size, so the state has to come through untouched.
            compile_gpu(&mut widget, Size::new(20.0, 10.0), &gpu);

            assert_eq!(inits.get(), 1, "state must not be rebuilt per draw");
            assert_eq!(draws.get(), 3);
        }

        /// `*state = None` is the whole rebuild story -- what a format or theme
        /// change would use.
        #[test]
        fn clearing_the_state_rebuilds_it() {
            let Some(gpu) = context() else {
                eprintln!("no wgpu adapter available, skipping");
                return;
            };
            let inits = Rc::new(Cell::new(0u32));
            let counted = Rc::clone(&inits);
            let clear_next = Rc::new(Cell::new(false));
            let clear = Rc::clone(&clear_next);
            let mut widget = CanvasState::new(CanvasController::with_gpu_painter(
                move |state: &mut Option<u32>, _painter: &mut CanvasGpuPainter<'_>| {
                    if clear.replace(false) {
                        *state = None;
                    }
                    state.get_or_insert_with(|| {
                        counted.set(counted.get() + 1);
                        7
                    });
                },
            ));

            compile_gpu(&mut widget, Size::new(10.0, 10.0), &gpu);
            assert_eq!(inits.get(), 1);
            clear_next.set(true);
            widget.invalidate_primary();
            compile_gpu(&mut widget, Size::new(10.0, 10.0), &gpu);
            assert_eq!(inits.get(), 2, "clearing the state rebuilds it");
        }

        /// The pattern `request_repaint`'s documentation shows: a start stamped
        /// on the first draw, and every later draw measured against it.
        #[test]
        fn a_gpu_painter_times_itself_off_the_frame_it_is_drawn_for() {
            let Some(gpu) = context() else {
                eprintln!("no wgpu adapter available, skipping");
                return;
            };
            let elapsed = Rc::new(RefCell::new(Vec::new()));
            let recorded = Rc::clone(&elapsed);
            let mut widget = CanvasState::new(CanvasController::with_gpu_painter(
                move |state: &mut Option<std::time::Duration>,
                      painter: &mut CanvasGpuPainter<'_>| {
                    let started = *state.get_or_insert(painter.time().timestamp());
                    recorded
                        .borrow_mut()
                        .push(painter.time().timestamp() - started);
                    painter.request_repaint();
                },
            ));

            let start = std::time::Instant::now();
            let mut clock = crate::clock::FrameClock::new();
            let frames: Vec<_> = [0u64, 16, 32]
                .into_iter()
                .map(|millis| clock.tick(start + std::time::Duration::from_millis(millis)))
                .collect();
            for frame in frames {
                compile_gpu_at(&mut widget, Size::new(10.0, 10.0), &gpu, frame);
            }

            assert_eq!(
                elapsed.borrow().as_slice(),
                &[
                    std::time::Duration::ZERO,
                    std::time::Duration::from_millis(16),
                    std::time::Duration::from_millis(32),
                ]
            );
        }

        /// An animating canvas has to keep asking for the next frame, the way a
        /// running style animation does, or it repaints once and stops.
        #[test]
        fn a_painter_that_asks_keeps_animating_and_one_that_stops_does_not() {
            let Some(gpu) = context() else {
                eprintln!("no wgpu adapter available, skipping");
                return;
            };
            // Asks for three more frames, then stops -- a finite animation.
            let draws = Rc::new(Cell::new(0u32));
            let drawn = Rc::clone(&draws);
            let mut widget = CanvasState::new(CanvasController::with_gpu_painter(
                move |_state: &mut Option<()>, painter: &mut CanvasGpuPainter<'_>| {
                    let n = drawn.get() + 1;
                    drawn.set(n);
                    if n < 4 {
                        painter.request_repaint();
                    }
                },
            ));

            for frame in 1..=4 {
                compile_gpu(&mut widget, Size::new(10.0, 10.0), &gpu);
                assert_eq!(
                    widget.wants_repaint(),
                    frame < 4,
                    "frame {frame} should{} ask for another",
                    if frame < 4 { "" } else { " not" }
                );
            }
            assert_eq!(draws.get(), 4);
        }

        /// Nothing can be seen, so nothing should be drawn -- but the request
        /// has to survive, or revealing the window would leave a dead canvas.
        #[test]
        fn an_occluded_window_stops_the_animation_and_resuming_restarts_it() {
            let Some(gpu) = context() else {
                eprintln!("no wgpu adapter available, skipping");
                return;
            };
            let mut runtime = crate::ui_runtime::UiRuntime::default();
            let mut widget = CanvasState::new(CanvasController::with_gpu_painter(
                |_state: &mut Option<()>, painter: &mut CanvasGpuPainter<'_>| {
                    painter.request_repaint();
                },
            ));
            compile_gpu(&mut widget, Size::new(10.0, 10.0), &gpu);
            assert!(widget.wants_repaint());

            // Stand in for the compile pass recording what the painter asked.
            let id = runtime.root();
            runtime.request_next_frame(id, crate::ui_runtime::state::HostWorkFlags::PREPARE_PAINT);
            assert!(runtime.is_animating());

            runtime.set_window_visible(false);
            assert!(
                !runtime.is_animating(),
                "a hidden window must not keep asking for frames"
            );
            assert!(
                runtime.has_nodes_wanting_frame(),
                "but the request itself is kept, not cancelled"
            );

            runtime.set_window_visible(true);
            assert!(
                runtime.is_animating(),
                "the request survives being hidden, so revealing resumes it"
            );
        }

        /// The flag is per-draw, so a painter that asked once and then stopped
        /// must not leave the canvas scheduled forever.
        #[test]
        fn a_repaint_request_does_not_stick() {
            let Some(gpu) = context() else {
                eprintln!("no wgpu adapter available, skipping");
                return;
            };
            let ask = Rc::new(Cell::new(true));
            let asking = Rc::clone(&ask);
            let mut widget = CanvasState::new(CanvasController::with_gpu_painter(
                move |_state: &mut Option<()>, painter: &mut CanvasGpuPainter<'_>| {
                    if asking.get() {
                        painter.request_repaint();
                    }
                },
            ));

            compile_gpu(&mut widget, Size::new(10.0, 10.0), &gpu);
            assert!(widget.wants_repaint());
            ask.set(false);
            compile_gpu(&mut widget, Size::new(10.0, 10.0), &gpu);
            assert!(!widget.wants_repaint(), "the request must not carry over");
        }

        #[test]
        fn without_a_device_a_gpu_painter_draws_nothing() {
            let ran = Rc::new(Cell::new(false));
            let recorded = Rc::clone(&ran);
            let mut widget = CanvasState::new(CanvasController::with_gpu_painter(
                move |_state: &mut Option<()>, _painter: &mut CanvasGpuPainter<'_>| {
                    recorded.set(true);
                },
            ));
            compile(&mut widget, Size::new(10.0, 10.0));
            assert!(!ran.get(), "there is nothing to draw with");
            assert!(widget.primary_batches().is_empty());
        }

        #[test]
        fn bottom_gpu_shader_and_top_vector_overlay_compile_independently() {
            let Some(gpu) = context() else {
                eprintln!("no wgpu adapter available, skipping");
                return;
            };
            let gpu_draws = Rc::new(Cell::new(0u32));
            let overlay_draws = Rc::new(Cell::new(0u32));
            let gpu_count = Rc::clone(&gpu_draws);
            let overlay_count = Rc::clone(&overlay_draws);

            let shader = CanvasController::with_gpu_painter(
                move |state: &mut Option<u32>, painter: &mut CanvasGpuPainter<'_>| {
                    state.get_or_insert(42);
                    gpu_count.set(gpu_count.get() + 1);
                    painter.pick(10, Bounds::from_zero_size(painter.logical_size()));
                },
            );
            let markers = CanvasController::with_painter(move |p| {
                overlay_count.set(overlay_count.get() + 1);
                p.circle(Point::new(15.0, 15.0), 5.0, Color::WHITE);
                p.text(
                    Bounds::from_origin_size((4.0, 4.0), (40.0, 14.0)),
                    TextProps::new("M1"),
                );
                p.pick(20, Bounds::from_origin_size((10.0, 10.0), (10.0, 10.0)));
            });

            let mut widget = CanvasState::with_layers([shader.layer(), markers.layer()]);
            let rect = Bounds::from_zero_size(Size::new(40.0, 30.0));
            compile_gpu(&mut widget, rect.size(), &gpu);
            assert_eq!((gpu_draws.get(), overlay_draws.get()), (1, 1));
            assert!(widget.layer_gpu_texture(0).is_some());
            assert!(widget.layer_gpu_texture(1).is_none());

            let first_batches = render_batches(&widget, rect);
            assert_eq!(
                first_batches.len(),
                2,
                "bottom GPU texture batch followed by top 2D marker/text batch"
            );

            // Top marker hit-tests ahead of the full-canvas shader pick, while
            // points outside the marker fall through to the shader layer.
            assert_eq!(widget.pick(Point::new(15.0, 15.0)), Some(20));
            assert_eq!(widget.pick(Point::new(35.0, 25.0)), Some(10));

            // Invalidating the top marker layer must NOT re-run the bottom GPU
            // shader pass!
            markers.invalidate();
            compile_gpu(&mut widget, rect.size(), &gpu);
            assert_eq!(
                gpu_draws.get(),
                1,
                "marker invalidation must not re-execute the GPU shader layer"
            );
            assert_eq!(overlay_draws.get(), 2);

            let second_batches = render_batches(&widget, rect);
            assert!(Arc::ptr_eq(
                &first_batches[0].content,
                &second_batches[0].content
            ));

            // Conversely, invalidating the bottom GPU shader must NOT re-run
            // the top 2D marker painter!
            shader.invalidate();
            compile_gpu(&mut widget, rect.size(), &gpu);
            assert_eq!(gpu_draws.get(), 2);
            assert_eq!(
                overlay_draws.get(),
                2,
                "shader redraw must not re-run the top 2D overlay closure"
            );
        }
    }
}
