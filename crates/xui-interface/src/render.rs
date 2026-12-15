use crate::{
    Bounds, Color, ComputedColorStyle, ComputedStrokeStyle, ComputedTextStyle, LineHeight,
    PaintRuns, ParagraphLayout, Point, Rect, Size, TextDecoration, TextLayoutConstraints,
    TextProps, TextRange, TextStroke,
};
use std::{
    any::Any,
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    ops::Range,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Affine {
    pub xx: f32,
    pub yx: f32,
    pub xy: f32,
    pub yy: f32,
    pub dx: f32,
    pub dy: f32,
}

impl Affine {
    pub const IDENTITY: Self = Self {
        xx: 1.0,
        yx: 0.0,
        xy: 0.0,
        yy: 1.0,
        dx: 0.0,
        dy: 0.0,
    };

    pub const fn new(xx: f32, yx: f32, xy: f32, yy: f32, dx: f32, dy: f32) -> Self {
        Self {
            xx,
            yx,
            xy,
            yy,
            dx,
            dy,
        }
    }

    pub const fn translate(x: f32, y: f32) -> Self {
        Self::new(1.0, 0.0, 0.0, 1.0, x, y)
    }

    pub const fn scale(x: f32, y: f32) -> Self {
        Self::new(x, 0.0, 0.0, y, 0.0, 0.0)
    }

    /// A rotation by `radians`, clockwise on screen (y points down).
    pub fn rotate(radians: f32) -> Self {
        let (sin, cos) = radians.sin_cos();
        Self::new(cos, sin, -sin, cos, 0.0, 0.0)
    }

    /// A rotation by `radians` about `center`.
    pub fn rotate_about(radians: f32, center: Point) -> Self {
        Self::translate(-center.x, -center.y)
            .then(Self::rotate(radians))
            .then(Self::translate(center.x, center.y))
    }

    pub fn then(self, next: Self) -> Self {
        Self::new(
            next.xx * self.xx + next.xy * self.yx,
            next.yx * self.xx + next.yy * self.yx,
            next.xx * self.xy + next.xy * self.yy,
            next.yx * self.xy + next.yy * self.yy,
            next.xx * self.dx + next.xy * self.dy + next.dx,
            next.yx * self.dx + next.yy * self.dy + next.dy,
        )
    }

    pub fn transform_point(self, point: Point) -> Point {
        Point::new(
            self.xx * point.x + self.xy * point.y + self.dx,
            self.yx * point.x + self.yy * point.y + self.dy,
        )
    }

    pub fn transform_rect(self, rect: Rect) -> Rect {
        let points = [
            self.transform_point(Point::new(rect.x, rect.y)),
            self.transform_point(Point::new(rect.x + rect.width, rect.y)),
            self.transform_point(Point::new(rect.x, rect.y + rect.height)),
            self.transform_point(Point::new(rect.x + rect.width, rect.y + rect.height)),
        ];
        let min_x = points
            .iter()
            .map(|point| point.x)
            .fold(f32::INFINITY, f32::min);
        let min_y = points
            .iter()
            .map(|point| point.y)
            .fold(f32::INFINITY, f32::min);
        let max_x = points
            .iter()
            .map(|point| point.x)
            .fold(f32::NEG_INFINITY, f32::max);
        let max_y = points
            .iter()
            .map(|point| point.y)
            .fold(f32::NEG_INFINITY, f32::max);
        Rect::new(min_x, min_y, max_x - min_x, max_y - min_y)
    }

    pub fn transform_bounds(self, rect: Bounds) -> Bounds {
        let points = [
            self.transform_point(rect.min),
            self.transform_point(Point::new(rect.max.x, rect.min.y)),
            self.transform_point(Point::new(rect.min.x, rect.max.y)),
            self.transform_point(rect.max),
        ];
        let min_x = points
            .iter()
            .map(|point| point.x)
            .fold(f32::INFINITY, f32::min);
        let min_y = points
            .iter()
            .map(|point| point.y)
            .fold(f32::INFINITY, f32::min);
        let max_x = points
            .iter()
            .map(|point| point.x)
            .fold(f32::NEG_INFINITY, f32::max);
        let max_y = points
            .iter()
            .map(|point| point.y)
            .fold(f32::NEG_INFINITY, f32::max);
        Bounds::new(Point::new(min_x, min_y), Point::new(max_x, max_y))
    }

    pub fn is_translation(self) -> bool {
        self.xx == 1.0 && self.xy == 0.0 && self.yx == 0.0 && self.yy == 1.0
    }

    pub fn is_axis_aligned(self) -> bool {
        self.xy == 0.0 && self.yx == 0.0
    }

    /// Inverse of this transform, or `None` when it has none that is usable.
    ///
    /// Singularity is judged by the determinant being exactly zero rather than
    /// by an epsilon threshold, because an epsilon large enough to catch a
    /// blow-up also rejects legitimate small scales: a uniform scale of `s` has
    /// determinant `s * s`, so an `f32::EPSILON` cutoff would reject everything
    /// below roughly `3.4e-4` and break transforms animating out of zero. The
    /// real concern is an inverse that is not representable, and checking the
    /// six output components for finiteness catches that directly -- including
    /// the NaN inputs an `abs() <= EPSILON` comparison silently lets through.
    pub fn invert(self) -> Option<Self> {
        let determinant = self.xx * self.yy - self.xy * self.yx;
        if !determinant.is_finite() || determinant == 0.0 {
            return None;
        }
        let inverse = determinant.recip();
        let xx = self.yy * inverse;
        let yx = -self.yx * inverse;
        let xy = -self.xy * inverse;
        let yy = self.xx * inverse;
        let dx = -(xx * self.dx + xy * self.dy);
        let dy = -(yx * self.dx + yy * self.dy);
        [xx, yx, xy, yy, dx, dy]
            .iter()
            .all(|value| value.is_finite())
            .then(|| Self::new(xx, yx, xy, yy, dx, dy))
    }
}

impl Default for Affine {
    fn default() -> Self {
        Self::IDENTITY
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PathSegment {
    MoveTo(Point),
    LineTo(Point),
    QuadraticTo {
        control: Point,
        to: Point,
    },
    CubicTo {
        control1: Point,
        control2: Point,
        to: Point,
    },
    Close,
}

/// Content address of a path's segment list.
///
/// Deliberately not a counter. The backends cache `PathDataId -> BezPath`, and
/// `PathData`'s equality is this id: with a counter, a scene rebuilt from the
/// same data produced all-new ids, so every cache lookup missed and every
/// rebuilt path was re-tessellated. Hashing the segments makes an identical
/// path identical, which is what both the caches and the scene diff assume.
///
/// This is a 64-bit hash, so a collision would make two different paths compare
/// equal and paint the first one twice. At realistic path counts that sits far
/// below the noise floor of everything else in a frame.
#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
pub struct PathDataId(u64);

impl PathDataId {
    fn of(segments: &[PathSegment]) -> Self {
        let mut hasher = DefaultHasher::new();
        segments.len().hash(&mut hasher);
        for segment in segments {
            hash_path_segment(segment, &mut hasher);
        }
        Self(hasher.finish())
    }
}

fn hash_point<H: Hasher>(point: Point, hasher: &mut H) {
    point.x.to_bits().hash(hasher);
    point.y.to_bits().hash(hasher);
}

fn hash_path_segment<H: Hasher>(segment: &PathSegment, hasher: &mut H) {
    match *segment {
        PathSegment::MoveTo(point) => {
            0u8.hash(hasher);
            hash_point(point, hasher);
        }
        PathSegment::LineTo(point) => {
            1u8.hash(hasher);
            hash_point(point, hasher);
        }
        PathSegment::QuadraticTo { control, to } => {
            2u8.hash(hasher);
            hash_point(control, hasher);
            hash_point(to, hasher);
        }
        PathSegment::CubicTo {
            control1,
            control2,
            to,
        } => {
            3u8.hash(hasher);
            hash_point(control1, hasher);
            hash_point(control2, hasher);
            hash_point(to, hasher);
        }
        PathSegment::Close => 4u8.hash(hasher),
    }
}

#[derive(Debug, Clone)]
pub struct PathData {
    id: PathDataId,
    segments: Arc<[PathSegment]>,
    bounds: Bounds,
}

impl PathData {
    pub fn id(&self) -> PathDataId {
        self.id
    }
    pub fn segments(&self) -> &[PathSegment] {
        &self.segments
    }
    pub fn is_empty(&self) -> bool {
        self.segments.is_empty()
    }

    /// Conservative control-hull bounds. Curves may occupy less space, never
    /// more, which makes this suitable for culling and conservative visual bounds.
    pub fn bounds(&self) -> Bounds {
        self.bounds
    }
}

/// Equality is the content address, so two independently built paths with the
/// same segments compare equal and the scene diff reports no geometry change.
impl PartialEq for PathData {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

#[derive(Debug, Default)]
pub struct PathBuilder {
    segments: Vec<PathSegment>,
}

impl PathBuilder {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn move_to(&mut self, point: Point) -> &mut Self {
        self.segments.push(PathSegment::MoveTo(point));
        self
    }
    pub fn line_to(&mut self, point: Point) -> &mut Self {
        self.segments.push(PathSegment::LineTo(point));
        self
    }
    pub fn quadratic_to(&mut self, control: Point, to: Point) -> &mut Self {
        self.segments.push(PathSegment::QuadraticTo { control, to });
        self
    }
    pub fn cubic_to(&mut self, control1: Point, control2: Point, to: Point) -> &mut Self {
        self.segments.push(PathSegment::CubicTo {
            control1,
            control2,
            to,
        });
        self
    }
    pub fn close(&mut self) -> &mut Self {
        self.segments.push(PathSegment::Close);
        self
    }

    /// Ends the current subpath so the next command starts a fresh one.
    fn start_subpath(&mut self) {
        if !self.segments.is_empty() && !matches!(self.segments.last(), Some(PathSegment::Close)) {
            self.close();
        }
    }

    /// Appends an elliptical arc as cubic segments, connecting from the current
    /// point with a line when a subpath is already open.
    ///
    /// Angles are radians from the positive x axis; a positive `sweep` turns
    /// toward the positive y axis, which is clockwise on screen. Each quarter
    /// turn becomes one cubic, whose worst-case deviation from the true ellipse
    /// is about 2.7e-4 of the radius -- under a pixel until the radius passes
    /// ~3700px, and the reason `PathSegment` still has no arc variant.
    pub fn arc(&mut self, center: Point, radii: (f32, f32), start: f32, sweep: f32) -> &mut Self {
        let (rx, ry) = radii;
        if !rx.is_finite() || !ry.is_finite() || !start.is_finite() || !sweep.is_finite() {
            return self;
        }

        let (sin_start, cos_start) = start.sin_cos();
        let first = Point::new(center.x + rx * cos_start, center.y + ry * sin_start);
        let open = !matches!(self.segments.last(), None | Some(PathSegment::Close));
        if open {
            self.line_to(first);
        } else {
            self.move_to(first);
        }

        if sweep == 0.0 {
            return self;
        }

        // A single cubic degrades past a quarter turn, so split the sweep into
        // equal pieces no larger than 90 degrees.
        let steps = (sweep.abs() / std::f32::consts::FRAC_PI_2).ceil().max(1.0);
        let delta = sweep / steps;
        let kappa = 4.0 / 3.0 * (delta / 4.0).tan();
        let mut angle = start;
        for _ in 0..steps as u32 {
            let next = angle + delta;
            let (sin0, cos0) = angle.sin_cos();
            let (sin1, cos1) = next.sin_cos();
            let from = Point::new(center.x + rx * cos0, center.y + ry * sin0);
            let to = Point::new(center.x + rx * cos1, center.y + ry * sin1);
            self.cubic_to(
                Point::new(from.x - kappa * rx * sin0, from.y + kappa * ry * cos0),
                Point::new(to.x + kappa * rx * sin1, to.y - kappa * ry * cos1),
                to,
            );
            angle = next;
        }
        self
    }

    /// Appends a closed ellipse as a new subpath.
    pub fn ellipse(&mut self, center: Point, radii: (f32, f32)) -> &mut Self {
        self.start_subpath();
        self.arc(center, radii, 0.0, std::f32::consts::TAU);
        self.close()
    }

    /// Appends a closed circle as a new subpath.
    pub fn circle(&mut self, center: Point, radius: f32) -> &mut Self {
        self.ellipse(center, (radius, radius))
    }

    /// Appends a closed rectangle as a new subpath.
    pub fn rect(&mut self, bounds: Bounds) -> &mut Self {
        self.start_subpath();
        self.move_to(Point::new(bounds.min.x, bounds.min.y))
            .line_to(Point::new(bounds.max.x, bounds.min.y))
            .line_to(Point::new(bounds.max.x, bounds.max.y))
            .line_to(Point::new(bounds.min.x, bounds.max.y))
            .close()
    }

    /// Appends a closed rounded rectangle as a new subpath. The radius is
    /// clamped to half the shorter side.
    ///
    /// The straight edges come from each `arc`'s own leading `line_to`, so the
    /// path carries no zero-length segments for round caps to flare out on.
    pub fn rounded_rect(&mut self, bounds: Bounds, radius: f32) -> &mut Self {
        let limit = bounds.width().min(bounds.height()) * 0.5;
        let radius = radius.clamp(0.0, limit.max(0.0));
        if radius <= 0.0 {
            return self.rect(bounds);
        }
        self.start_subpath();
        let (x0, y0) = (bounds.min.x, bounds.min.y);
        let (x1, y1) = (bounds.max.x, bounds.max.y);
        let quarter = std::f32::consts::FRAC_PI_2;
        let radii = (radius, radius);
        self.move_to(Point::new(x0 + radius, y0))
            .arc(
                Point::new(x1 - radius, y0 + radius),
                radii,
                -quarter,
                quarter,
            )
            .arc(Point::new(x1 - radius, y1 - radius), radii, 0.0, quarter)
            .arc(
                Point::new(x0 + radius, y1 - radius),
                radii,
                quarter,
                quarter,
            )
            .arc(
                Point::new(x0 + radius, y0 + radius),
                radii,
                2.0 * quarter,
                quarter,
            )
            .close()
    }

    /// Appends a polyline through `points` as a new subpath.
    pub fn polyline(&mut self, points: impl IntoIterator<Item = Point>) -> &mut Self {
        let mut points = points.into_iter();
        let Some(first) = points.next() else {
            return self;
        };
        self.start_subpath();
        self.move_to(first);
        for point in points {
            self.line_to(point);
        }
        self
    }

    pub fn is_empty(&self) -> bool {
        self.segments.is_empty()
    }
    pub fn build(self) -> PathData {
        let bounds = path_segment_bounds(&self.segments);
        PathData {
            id: PathDataId::of(&self.segments),
            segments: self.segments.into(),
            bounds,
        }
    }
}

fn path_segment_bounds(segments: &[PathSegment]) -> Bounds {
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    let mut include = |point: Point| {
        min_x = min_x.min(point.x);
        min_y = min_y.min(point.y);
        max_x = max_x.max(point.x);
        max_y = max_y.max(point.y);
    };
    for segment in segments {
        match *segment {
            PathSegment::MoveTo(point) | PathSegment::LineTo(point) => include(point),
            PathSegment::QuadraticTo { control, to } => {
                include(control);
                include(to);
            }
            PathSegment::CubicTo {
                control1,
                control2,
                to,
            } => {
                include(control1);
                include(control2);
                include(to);
            }
            PathSegment::Close => {}
        }
    }
    if min_x.is_finite() {
        Bounds::new(Point::new(min_x, min_y), Point::new(max_x, max_y))
    } else {
        Bounds::ZERO
    }
}

#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
pub enum FillRule {
    NonZero,
    EvenOdd,
}

#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
pub enum LineCap {
    Butt,
    Square,
    Round,
}

#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
pub enum LineJoin {
    Miter,
    Bevel,
    Round,
}

/// The longest dash pattern a [`PathStroke`] can carry.
///
/// Six covers everything CSS-style dashing expresses (dash, dot, dash-dot,
/// dash-dot-dot). Storing them inline keeps `PathStroke` `Copy` and keeps a
/// per-stroke heap allocation out of scene building, which for a chart happens
/// once per line.
pub const MAX_DASH_INTERVALS: usize = 6;

/// On/off lengths for a dashed stroke, in path units.
///
/// Dashing belongs to the stroke rather than the geometry: both backends dash
/// natively (kurbo `Stroke::with_dashes`, Skia `PathEffect::dash`), so a dashed
/// line is one path plus a paint property. Splitting it into a run of short
/// solid segments by hand instead multiplies the segment count, breaks caps and
/// joins at every dash boundary, and gives the path a new content address on
/// every phase change -- which costs a full re-tessellation per frame when the
/// dash is animated.
#[derive(Debug, Clone, Copy)]
pub struct Dash {
    intervals: [f32; MAX_DASH_INTERVALS],
    len: u8,
    /// How far into the pattern the first dash starts. Animate this for
    /// marching ants or a line that draws itself on; the path never changes,
    /// so its compiled geometry stays cached.
    pub offset: f32,
}

impl Dash {
    /// Intervals alternate on, off, on, ... Anything past
    /// [`MAX_DASH_INTERVALS`] is dropped, as are negative and non-finite
    /// lengths, which leaves the stroke solid rather than hanging the
    /// backend's dash walker.
    pub fn new(intervals: &[f32]) -> Self {
        let mut stored = [0.0; MAX_DASH_INTERVALS];
        let mut len = 0;
        for value in intervals.iter().copied().take(MAX_DASH_INTERVALS) {
            if !value.is_finite() || value < 0.0 {
                return Self::solid();
            }
            stored[len] = value;
            len += 1;
        }
        Self {
            intervals: stored,
            len: len as u8,
            offset: 0.0,
        }
    }

    /// Equal-length dashes and gaps.
    pub const fn even(on: f32, off: f32) -> Self {
        let mut intervals = [0.0; MAX_DASH_INTERVALS];
        intervals[0] = on;
        intervals[1] = off;
        Self {
            intervals,
            len: 2,
            offset: 0.0,
        }
    }

    const fn solid() -> Self {
        Self {
            intervals: [0.0; MAX_DASH_INTERVALS],
            len: 0,
            offset: 0.0,
        }
    }

    pub const fn offset(mut self, offset: f32) -> Self {
        self.offset = offset;
        self
    }

    pub fn intervals(&self) -> &[f32] {
        &self.intervals[..self.len as usize]
    }

    /// A pattern with no positive interval would dash into nothing, so callers
    /// paint the stroke solid instead.
    pub fn is_visible(&self) -> bool {
        self.len > 0 && self.intervals().iter().any(|value| *value > 0.0)
    }
}

impl PartialEq for Dash {
    fn eq(&self, other: &Self) -> bool {
        self.intervals() == other.intervals() && self.offset == other.offset
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PathFill {
    pub color: Color,
    pub rule: FillRule,
}

impl PathFill {
    pub const fn new(color: Color) -> Self {
        Self {
            color,
            rule: FillRule::NonZero,
        }
    }
    pub const fn rule(mut self, rule: FillRule) -> Self {
        self.rule = rule;
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PathStroke {
    pub color: Color,
    pub width: f32,
    pub cap: LineCap,
    pub join: LineJoin,
    pub dash: Option<Dash>,
}

impl PathStroke {
    pub const fn new(color: Color, width: f32) -> Self {
        Self {
            color,
            width,
            cap: LineCap::Butt,
            join: LineJoin::Miter,
            dash: None,
        }
    }
    pub const fn cap(mut self, cap: LineCap) -> Self {
        self.cap = cap;
        self
    }
    pub const fn join(mut self, join: LineJoin) -> Self {
        self.join = join;
        self
    }
    pub const fn dash(mut self, dash: Dash) -> Self {
        self.dash = Some(dash);
        self
    }
    pub const fn dashed(self, on: f32, off: f32) -> Self {
        self.dash(Dash::even(on, off))
    }

    /// The dash the backend should apply, or `None` when the stroke is solid.
    pub fn effective_dash(&self) -> Option<&Dash> {
        self.dash.as_ref().filter(|dash| dash.is_visible())
    }
}

/// The outline a clip keeps what is drawn inside of.
#[derive(Debug, Clone, PartialEq)]
pub enum ClipShape {
    Rect(Bounds),
    RoundedRect { rect: Bounds, radius: f32 },
    Path { path: PathData, bounds: Bounds },
}

impl ClipShape {
    /// A clip to `path`, bounded by the path's own bounds.
    pub fn path(path: PathData) -> Self {
        let bounds = path.bounds();
        Self::Path { path, bounds }
    }

    pub fn local_bounds(&self) -> Bounds {
        match self {
            Self::Rect(rect) | Self::RoundedRect { rect, .. } => *rect,
            Self::Path { bounds, .. } => *bounds,
        }
    }
}

impl From<Bounds> for ClipShape {
    fn from(rect: Bounds) -> Self {
        Self::Rect(rect)
    }
}

/// A primitive the renderer can draw analytically, without tessellating a path.
///
/// Lives in the interface crate rather than the render crate because a canvas
/// scene needs to name it: these are the shapes the SDF pipeline draws as
/// instanced quads, which is a different order of cost from a vector run.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Shape {
    Rect,
    RoundedRect(f32),
    Circle,
    Ellipse,
    Line { from: Point, to: Point },
}

#[derive(Debug, Clone, PartialEq)]
pub enum VectorCommand {
    /// An analytic shape. Lowered to the SDF pipeline, so it costs one
    /// instanced quad and -- unlike a path -- carries gradients for free.
    Shape {
        bounds: Bounds,
        shape: Shape,
        fill: Option<ComputedColorStyle>,
        stroke: Option<ComputedStrokeStyle>,
    },
    FillPath {
        path: PathData,
        transform: Affine,
        fill: PathFill,
    },
    StrokePath {
        path: PathData,
        transform: Affine,
        stroke: PathStroke,
    },
    /// Text laid out in `bounds`, then placed by `transform`.
    ///
    /// `bounds` is the layout box in the text's own space; `transform` maps
    /// that space into the scene's, so a rotated axis title is a box at the
    /// origin and a rotation about it.
    TextBox {
        bounds: Bounds,
        props: Arc<TextProps>,
        constraints: Option<TextLayoutConstraints>,
        transform: Affine,
        /// The line drawn around every glyph, behind its fill. Its ink
        /// reaches `stroke.width / 2` past `bounds`.
        stroke: TextStroke,
    },
    /// Clips every command up to the matching [`VectorCommand::PopClip`] to
    /// `shape`, inside any clip already open.
    ///
    /// Resolved by the canvas when it lowers its commands: a vector run handed
    /// to a backend never carries one.
    PushClip(ClipShape),
    /// Closes the innermost [`VectorCommand::PushClip`]. One with no clip open
    /// is ignored.
    PopClip,
    /// A GPU texture the application rendered itself, drawn by reference.
    ///
    /// The backend resolves `id` against textures registered with it, so this
    /// crate stays free of any graphics API: what the id refers to is a
    /// `wgpu::Texture` under `xui-skia`'s `wgpu` feature, and could be
    /// something else under another backend.
    Texture {
        id: ExternalTextureId,
        /// The texture itself, when the framework owns it.
        ///
        /// A canvas GPU painter allocates its own target and sends it along
        /// here, so nothing has to be registered by hand. `None` means the
        /// application registered the texture with the renderer itself and
        /// `id` is the only way to find it.
        source: Option<ExternalTextureHandle>,
        /// Bumped by the caller whenever the texture's *contents* change.
        ///
        /// The id is deliberately stable across frames, so the backend can keep
        /// one registration alive rather than re-importing every frame. That
        /// makes a redraw of the same texture invisible to scene diffing --
        /// nothing about the command moved -- and a canvas that animates would
        /// simply never repaint. This field is what makes the change visible.
        revision: u64,
        bounds: Bounds,
        opacity: f32,
        sampling: Sampling,
    },
}

/// A backend-specific texture handle, type-erased so this crate stays free of
/// any graphics API.
///
/// The renderer downcasts it to whatever it understands -- a `wgpu::Texture`
/// under `xui-skia`'s `wgpu` feature. Compared by pointer: two handles are the
/// same texture only when they are the same allocation, which is what lets
/// `VectorCommand` keep its derived `PartialEq`.
#[derive(Clone)]
pub struct ExternalTextureHandle(Arc<dyn Any + Send + Sync>);

impl ExternalTextureHandle {
    pub fn new(texture: impl Any + Send + Sync) -> Self {
        Self(Arc::new(texture))
    }

    pub fn downcast_ref<T: Any>(&self) -> Option<&T> {
        self.0.downcast_ref::<T>()
    }
}

impl PartialEq for ExternalTextureHandle {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl std::fmt::Debug for ExternalTextureHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ExternalTextureHandle(..)")
    }
}

/// Identifies a GPU texture registered with the renderer.
///
/// Allocate one per texture the application intends to draw and keep it: the
/// backend caches its import against this id, so a fresh id every frame would
/// re-import every frame. Signal new *contents* with `VectorCommand::Texture`'s
/// `revision` instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ExternalTextureId(pub u64);

impl ExternalTextureId {
    /// A process-unique id, for callers with nowhere natural to get one.
    pub fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

impl VectorCommand {
    /// Where the command paints, or `None` for one that paints nothing itself.
    fn bounds(&self) -> Option<Bounds> {
        Some(match self {
            Self::Shape { bounds, stroke, .. } => bounds.expand(
                stroke
                    .map(|stroke| stroke.width.max(0.0) * 0.5)
                    .unwrap_or(0.0),
            ),
            Self::FillPath {
                path, transform, ..
            } => transform.transform_bounds(path.bounds()),
            Self::StrokePath {
                path,
                transform,
                stroke,
            } => transform.transform_bounds(path.bounds().expand(stroke.width.max(0.0) * 0.5)),
            Self::TextBox {
                bounds,
                transform,
                stroke,
                ..
            } => transform.transform_bounds(bounds.expand(stroke.overhang())),
            Self::Texture { bounds, .. } => *bounds,
            Self::PushClip(_) | Self::PopClip => return None,
        })
    }

    fn diff(&self, next: &Self) -> VectorSceneChange {
        match (self, next) {
            (
                Self::Shape {
                    bounds: a_bounds,
                    shape: a_shape,
                    fill: a_fill,
                    stroke: a_stroke,
                },
                Self::Shape {
                    bounds: b_bounds,
                    shape: b_shape,
                    fill: b_fill,
                    stroke: b_stroke,
                },
            ) => {
                let outline = |stroke: &Option<ComputedStrokeStyle>| {
                    stroke.map(|stroke| (stroke.width, stroke.line_style))
                };
                VectorSceneChange {
                    geometry: a_bounds != b_bounds
                        || a_shape != b_shape
                        || outline(a_stroke) != outline(b_stroke),
                    paint: a_fill != b_fill
                        || a_stroke.map(|stroke| stroke.color)
                            != b_stroke.map(|stroke| stroke.color),
                }
            }
            (
                Self::FillPath {
                    path: a_path,
                    transform: a_transform,
                    fill: a_fill,
                },
                Self::FillPath {
                    path: b_path,
                    transform: b_transform,
                    fill: b_fill,
                },
            ) => VectorSceneChange {
                geometry: a_path != b_path
                    || a_transform != b_transform
                    || a_fill.rule != b_fill.rule,
                paint: a_fill.color != b_fill.color,
            },
            (
                Self::StrokePath {
                    path: a_path,
                    transform: a_transform,
                    stroke: a_stroke,
                },
                Self::StrokePath {
                    path: b_path,
                    transform: b_transform,
                    stroke: b_stroke,
                },
            ) => VectorSceneChange {
                geometry: a_path != b_path
                    || a_transform != b_transform
                    || a_stroke.width != b_stroke.width
                    || a_stroke.cap != b_stroke.cap
                    || a_stroke.join != b_stroke.join
                    || a_stroke.dash != b_stroke.dash,
                paint: a_stroke.color != b_stroke.color,
            },
            (
                Self::TextBox {
                    bounds: a_bounds,
                    props: a_props,
                    constraints: a_constraints,
                    transform: a_transform,
                    stroke: a_stroke,
                },
                Self::TextBox {
                    bounds: b_bounds,
                    props: b_props,
                    constraints: b_constraints,
                    transform: b_transform,
                    stroke: b_stroke,
                },
            ) => VectorSceneChange {
                // A wider stroke reaches further: the bounds move.
                geometry: a_bounds != b_bounds
                    || a_transform != b_transform
                    || a_constraints != b_constraints
                    || a_stroke.overhang() != b_stroke.overhang()
                    || text_layout_props_differ(a_props, b_props),
                paint: a_props.style.color != b_props.style.color
                    || a_props.style.decoration != b_props.style.decoration
                    || a_stroke != b_stroke,
            },
            (
                Self::Texture {
                    id: a_id,
                    source: a_source,
                    revision: a_revision,
                    bounds: a_bounds,
                    opacity: a_opacity,
                    sampling: a_sampling,
                },
                Self::Texture {
                    id: b_id,
                    source: b_source,
                    revision: b_revision,
                    bounds: b_bounds,
                    opacity: b_opacity,
                    sampling: b_sampling,
                },
            ) => VectorSceneChange {
                geometry: a_id != b_id || a_bounds != b_bounds || a_sampling != b_sampling,
                // A new revision is new pixels in the same rectangle: repaint,
                // but nothing about the geometry moved. A different handle is
                // a different texture object -- a resize reallocates one --
                // which the renderer has to re-import.
                paint: a_id != b_id
                    || a_revision != b_revision
                    || a_source != b_source
                    || a_opacity != b_opacity,
            },
            (Self::PushClip(a), Self::PushClip(b)) => VectorSceneChange {
                geometry: a != b,
                paint: false,
            },
            (Self::PopClip, Self::PopClip) => VectorSceneChange::default(),
            _ => VectorSceneChange {
                geometry: true,
                paint: true,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VectorSceneChange {
    pub geometry: bool,
    pub paint: bool,
}

#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
pub struct VectorSceneId(u64);

impl VectorSceneId {
    fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

#[derive(Debug, Clone)]
pub struct VectorScene {
    id: VectorSceneId,
    commands: Arc<[VectorCommand]>,
    bounds: Bounds,
}

impl VectorScene {
    pub fn new(commands: impl Into<Arc<[VectorCommand]>>) -> Self {
        let commands = commands.into();
        let bounds = commands
            .iter()
            .filter_map(VectorCommand::bounds)
            .reduce(Bounds::union)
            .unwrap_or(Bounds::ZERO);
        Self {
            id: VectorSceneId::next(),
            commands,
            bounds,
        }
    }

    pub fn id(&self) -> VectorSceneId {
        self.id
    }

    pub fn commands(&self) -> &[VectorCommand] {
        &self.commands
    }

    pub fn bounds(&self) -> Bounds {
        self.bounds
    }

    pub fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }

    pub fn diff(&self, next: &Self) -> VectorSceneChange {
        if self == next {
            return VectorSceneChange::default();
        }
        if self.commands.len() != next.commands.len() {
            return VectorSceneChange {
                geometry: true,
                paint: true,
            };
        }
        self.commands.iter().zip(next.commands.iter()).fold(
            VectorSceneChange::default(),
            |mut change, (current, next)| {
                let command_change = current.diff(next);
                change.geometry |= command_change.geometry;
                change.paint |= command_change.paint;
                change
            },
        )
    }
}

impl PartialEq for VectorScene {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id || self.commands == other.commands
    }
}

impl Default for VectorScene {
    fn default() -> Self {
        Self::new(Arc::<[VectorCommand]>::from([]))
    }
}

#[derive(Debug, Default)]
pub struct VectorSceneBuilder {
    commands: Vec<VectorCommand>,
}

impl VectorSceneBuilder {
    pub fn new() -> Self {
        Self::default()
    }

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

    pub fn fill_path(&mut self, path: PathData, transform: Affine, fill: PathFill) -> &mut Self {
        self.commands.push(VectorCommand::FillPath {
            path,
            transform,
            fill,
        });
        self
    }

    pub fn stroke_path(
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

    pub fn text_box(&mut self, bounds: Bounds, props: TextProps) -> &mut Self {
        self.text_box_with(bounds, props, Affine::IDENTITY)
    }

    /// A text box laid out in `bounds`, then placed by `transform`.
    pub fn text_box_with(
        &mut self,
        bounds: Bounds,
        props: TextProps,
        transform: Affine,
    ) -> &mut Self {
        self.commands.push(VectorCommand::TextBox {
            bounds,
            props: Arc::new(props),
            constraints: None,
            transform,
            stroke: TextStroke::NONE,
        });
        self
    }

    /// Clips the commands up to the matching [`Self::pop_clip`] to `shape`.
    pub fn push_clip(&mut self, shape: impl Into<ClipShape>) -> &mut Self {
        self.commands.push(VectorCommand::PushClip(shape.into()));
        self
    }

    pub fn pop_clip(&mut self) -> &mut Self {
        self.commands.push(VectorCommand::PopClip);
        self
    }

    pub fn build(self) -> VectorScene {
        VectorScene::new(Arc::<[VectorCommand]>::from(self.commands))
    }
}

fn text_layout_props_differ(current: &TextProps, next: &TextProps) -> bool {
    current.text != next.text
        || current.style.font_family != next.style.font_family
        || current.style.font_size != next.style.font_size
        || current.style.font_weight != next.style.font_weight
        || current.style.font_style != next.style.font_style
        || current.style.line_height != next.style.line_height
        || current.style.letter_spacing != next.style.letter_spacing
        || current.paragraph != next.paragraph
        || current.text_box != next.text_box
}

#[cfg(test)]
mod path_tests {
    use super::*;

    #[test]
    fn path_ids_are_content_addressed_so_rebuilt_geometry_stays_cached() {
        let build = |x: f32| {
            let mut builder = PathBuilder::new();
            builder
                .move_to(Point::new(0.0, 0.0))
                .line_to(Point::new(x, 10.0));
            builder.build()
        };

        assert_eq!(
            build(4.0),
            build(4.0),
            "two independently built paths with the same segments must be one path"
        );
        assert_ne!(build(4.0), build(5.0));
        assert_ne!(build(4.0).id(), build(5.0).id());
    }

    #[test]
    fn arc_helpers_close_their_subpath_and_stay_inside_the_radius_bounds() {
        let mut builder = PathBuilder::new();
        builder.circle(Point::new(50.0, 40.0), 10.0);
        let circle = builder.build();

        assert_eq!(
            circle.segments().first(),
            Some(&PathSegment::MoveTo(Point::new(60.0, 40.0)))
        );
        assert_eq!(circle.segments().last(), Some(&PathSegment::Close));
        assert_eq!(
            circle
                .segments()
                .iter()
                .filter(|segment| matches!(segment, PathSegment::CubicTo { .. }))
                .count(),
            4,
            "a full turn splits into four quarter-turn cubics"
        );

        // Control-hull bounds overshoot the true circle by the kappa handles,
        // which is why `PathData::bounds` documents itself as conservative.
        let bounds = circle.bounds();
        assert!(bounds.min.x <= 40.0 && bounds.min.y <= 30.0);
        assert!(bounds.max.x >= 60.0 && bounds.max.y >= 50.0);
        assert!(bounds.min.x > 38.0 && bounds.max.x < 62.0);
    }

    #[test]
    fn rounded_rect_walks_the_corners_without_zero_length_segments() {
        let bounds = Bounds::from_origin_size((0.0, 0.0), (40.0, 20.0));
        let mut builder = PathBuilder::new();
        builder.rounded_rect(bounds, 4.0);
        let path = builder.build();

        let mut cursor = None;
        for segment in path.segments() {
            let to = match *segment {
                PathSegment::MoveTo(point) | PathSegment::LineTo(point) => point,
                PathSegment::QuadraticTo { to, .. } | PathSegment::CubicTo { to, .. } => to,
                PathSegment::Close => continue,
            };
            if let Some(previous) = cursor {
                assert_ne!(previous, to, "a repeated point would flare a round cap");
            }
            cursor = Some(to);
        }

        // A radius past half the shorter side is clamped, not honored.
        let mut clamped = PathBuilder::new();
        clamped.rounded_rect(bounds, 999.0);
        assert!(!clamped.build().is_empty());
    }

    #[test]
    fn a_dash_belongs_to_the_stroke_and_degrades_to_solid_when_it_would_not_draw() {
        let stroke = PathStroke::new(Color::BLACK, 1.0).dashed(4.0, 4.0);
        assert_eq!(
            stroke.effective_dash().map(Dash::intervals),
            Some(&[4.0, 4.0][..])
        );

        let empty = PathStroke::new(Color::BLACK, 1.0).dash(Dash::new(&[]));
        assert!(empty.effective_dash().is_none());
        let zeroes = PathStroke::new(Color::BLACK, 1.0).dash(Dash::new(&[0.0, 0.0]));
        assert!(
            zeroes.effective_dash().is_none(),
            "an all-zero pattern would walk forever in the backend"
        );
        let negative = PathStroke::new(Color::BLACK, 1.0).dash(Dash::new(&[4.0, -1.0]));
        assert!(negative.effective_dash().is_none());

        // Only the phase moved, so the path is untouched and its compiled
        // geometry stays valid -- but the frame still has to notice.
        let solid = PathStroke::new(Color::BLACK, 1.0).dashed(4.0, 4.0);
        let shifted = PathStroke::new(Color::BLACK, 1.0).dash(Dash::even(4.0, 4.0).offset(2.0));
        assert_ne!(solid, shifted);
    }

    #[test]
    fn a_dashed_stroke_change_reads_as_geometry_not_paint() {
        let mut builder = PathBuilder::new();
        builder
            .move_to(Point::new(0.0, 0.0))
            .line_to(Point::new(10.0, 0.0));
        let path = builder.build();

        let scene_of = |stroke: PathStroke| {
            let mut scene = VectorSceneBuilder::new();
            scene.stroke_path(path.clone(), Affine::IDENTITY, stroke);
            scene.build()
        };

        let solid = scene_of(PathStroke::new(Color::BLACK, 1.0));
        let dashed = scene_of(PathStroke::new(Color::BLACK, 1.0).dashed(4.0, 4.0));
        assert_eq!(
            solid.diff(&dashed),
            VectorSceneChange {
                geometry: true,
                paint: false
            }
        );
    }

    #[test]
    fn shape_commands_carry_their_stroke_into_the_scene_bounds() {
        let mut scene = VectorSceneBuilder::new();
        scene.shape(
            Bounds::from_origin_size((10.0, 10.0), (20.0, 20.0)),
            Shape::Circle,
            Some(ComputedColorStyle::Solid(Color::BLACK)),
            Some(ComputedStrokeStyle {
                color: ComputedColorStyle::Solid(Color::WHITE),
                width: 4.0,
                line_style: crate::StrokeLineStyle::Solid,
            }),
        );
        assert_eq!(
            scene.build().bounds(),
            Bounds::from_origin_size((8.0, 8.0), (24.0, 24.0))
        );
    }

    #[test]
    fn path_builder_records_all_segments_and_clone_preserves_identity() {
        let mut builder = PathBuilder::new();
        builder
            .move_to(Point::new(1.0, 2.0))
            .line_to(Point::new(3.0, 4.0))
            .quadratic_to(Point::new(5.0, 6.0), Point::new(7.0, 8.0))
            .cubic_to(
                Point::new(9.0, 10.0),
                Point::new(11.0, 12.0),
                Point::new(13.0, 14.0),
            )
            .close();
        let path = builder.build();
        assert_eq!(path.segments().len(), 5);
        assert_eq!(path, path.clone());
        assert_ne!(path, PathBuilder::new().build());
    }

    #[test]
    fn affine_composition_applies_in_call_order() {
        let transform = Affine::translate(-1.0, -2.0)
            .then(Affine::scale(2.0, 3.0))
            .then(Affine::translate(10.0, 20.0));
        assert_eq!(
            transform.transform_point(Point::new(1.0, 2.0)),
            Point::new(10.0, 20.0)
        );
    }

    #[test]
    fn rotation_turns_clockwise_on_screen_about_its_center() {
        let turn = Affine::rotate_about(std::f32::consts::FRAC_PI_2, Point::new(10.0, 10.0));
        let p = turn.transform_point(Point::new(20.0, 10.0));
        assert!(
            (p.x - 10.0).abs() < 1e-4 && (p.y - 20.0).abs() < 1e-4,
            "{p:?}"
        );
    }

    #[test]
    fn path_bounds_are_conservative_and_affine_transforms_rectangles() {
        let mut builder = PathBuilder::new();
        builder.move_to(Point::new(1.0, 2.0)).cubic_to(
            Point::new(-4.0, 8.0),
            Point::new(12.0, -3.0),
            Point::new(6.0, 5.0),
        );
        assert_eq!(
            builder.build().bounds(),
            Bounds::from_origin_size((-4.0, -3.0), (16., 11.))
        );
        assert_eq!(
            Affine::scale(2.0, 3.0)
                .then(Affine::translate(10.0, 20.0))
                .transform_rect(Rect::new(1.0, 2.0, 4.0, 5.0)),
            Rect::new(12.0, 26.0, 8.0, 15.0)
        );
    }

    #[test]
    fn vector_scene_preserves_order_and_includes_transformed_stroke_bounds() {
        let mut path = PathBuilder::new();
        path.move_to(Point::new(0.0, 0.0))
            .line_to(Point::new(10.0, 10.0));
        let path = path.build();
        let mut scene = VectorSceneBuilder::new();
        scene
            .fill_path(
                path.clone(),
                Affine::translate(5.0, 7.0),
                PathFill::new(Color::BLACK),
            )
            .stroke_path(
                path,
                Affine::scale(2.0, 3.0).then(Affine::translate(5.0, 7.0)),
                PathStroke::new(Color::WHITE, 4.0),
            );
        let scene = scene.build();
        assert_eq!(scene.id(), scene.clone().id());
        assert!(matches!(
            scene.commands(),
            [
                VectorCommand::FillPath { .. },
                VectorCommand::StrokePath { .. }
            ]
        ));
        assert_eq!(
            scene.bounds(),
            Bounds::from_origin_size((1.0, 1.0), (28.0, 42.0))
        );
    }

    #[test]
    fn vector_scene_diff_separates_geometry_and_paint() {
        let mut path = PathBuilder::new();
        path.move_to(Point::new(0.0, 0.0))
            .line_to(Point::new(10.0, 10.0));
        let path = path.build();
        let make = |color, transform| {
            let mut scene = VectorSceneBuilder::new();
            scene.fill_path(path.clone(), transform, PathFill::new(color));
            scene.build()
        };
        let original = make(Color::BLACK, Affine::IDENTITY);
        assert_eq!(
            original.diff(&make(Color::WHITE, Affine::IDENTITY)),
            VectorSceneChange {
                geometry: false,
                paint: true,
            }
        );
        assert_eq!(
            original.diff(&make(Color::BLACK, Affine::translate(1.0, 0.0))),
            VectorSceneChange {
                geometry: true,
                paint: false,
            }
        );
    }

    #[test]
    fn vector_scene_text_boxes_preserve_order_bounds_and_diff_kind() {
        let mut path = PathBuilder::new();
        path.move_to(Point::new(0.0, 0.0))
            .line_to(Point::new(10.0, 10.0));
        let path = path.build();
        let mut props = TextProps::new("canvas");
        props.style.color = Color::BLACK;

        let build = |props: TextProps| {
            let mut scene = VectorSceneBuilder::new();
            scene
                .fill_path(path.clone(), Affine::IDENTITY, PathFill::new(Color::BLACK))
                .text_box(Bounds::from_origin_size((20.0, 5.0), (80.0, 30.0)), props)
                .stroke_path(
                    path.clone(),
                    Affine::IDENTITY,
                    PathStroke::new(Color::WHITE, 2.0),
                );
            scene.build()
        };

        let original = build(props.clone());
        assert!(matches!(
            original.commands(),
            [
                VectorCommand::FillPath { .. },
                VectorCommand::TextBox { .. },
                VectorCommand::StrokePath { .. }
            ]
        ));
        assert_eq!(
            original.bounds(),
            Bounds::from_origin_size((-1.0, -1.0), (101.0, 36.0))
        );

        let mut recolored = props.clone();
        recolored.style.color = Color::WHITE;
        assert_eq!(
            original.diff(&build(recolored)),
            VectorSceneChange {
                geometry: false,
                paint: true,
            }
        );

        let mut resized = props;
        resized.style.font_size += 1.0;
        assert_eq!(
            original.diff(&build(resized)),
            VectorSceneChange {
                geometry: true,
                paint: false,
            }
        );
    }

    #[test]
    fn vector_scene_allows_multiple_text_boxes_without_manual_ids() {
        let mut scene = VectorSceneBuilder::new();
        scene
            .text_box(
                Bounds::from_origin_size((0.0, 0.0), (10.0, 10.0)),
                TextProps::new("first"),
            )
            .text_box(
                Bounds::from_origin_size((0.0, 12.0), (10.0, 10.0)),
                TextProps::new("second"),
            );
        assert_eq!(scene.build().commands().len(), 2);
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextPaintProps {
    /// The paint of text no run covers.
    pub style: TextPaintStyle,
    /// Color and decoration over parts of the text; see [`PaintRuns`].
    pub runs: PaintRuns,
    /// Carets drawn with the glyphs, in the same pass: a caret drawn as a
    /// shape of its own over the text would change how the renderer composes
    /// everything after it, every time it blinks.
    pub carets: Vec<TextCaret>,
    pub selection: Option<TextSelectionPaint>,
    pub ime: Option<TextImePaint>,
}

impl TextPaintProps {
    pub fn new(style: TextPaintStyle) -> Self {
        Self {
            style,
            runs: PaintRuns::empty(),
            carets: Vec::new(),
            selection: None,
            ime: None,
        }
    }

    pub fn with_runs(mut self, runs: PaintRuns) -> Self {
        self.runs = runs;
        self
    }

    /// The color and decoration of the text at byte `offset`.
    pub fn paint_at(&self, offset: usize) -> (Color, TextDecoration) {
        self.runs
            .at(offset)
            .map_or((self.style.color, self.style.decoration), |run| {
                (run.color, run.decoration)
            })
    }

    /// The glyphs of `layout`, cut wherever their color changes: one span per
    /// glyph run when there are no paint runs. A glyph takes the paint of the
    /// first byte of its cluster.
    ///
    /// A glyph run that lies wholly inside one paint run, or wholly between
    /// them, is decided once from its text range and comes out as one span;
    /// only a run a color boundary crosses is walked, a cluster at a time,
    /// with a cursor over the paint runs instead of a search per cluster.
    pub fn glyph_spans<F>(&self, layout: &ParagraphLayout<F>) -> Vec<GlyphPaintSpan> {
        let mut spans = Vec::with_capacity(layout.runs.len());
        for (run_index, run) in layout.runs.iter().enumerate() {
            if run.glyph_range.is_empty() {
                continue;
            }
            let mut cursor = match self.classify(run) {
                RunPaint::Uniform(color, _) => {
                    spans.push(GlyphPaintSpan {
                        run: run_index,
                        glyphs: run.glyph_range.clone(),
                        color,
                    });
                    continue;
                }
                RunPaint::Mixed(cursor) => cursor,
            };
            for_each_cluster(layout, run, |cluster, glyphs| {
                let color = cursor
                    .at(cluster_offset(cluster))
                    .map_or(self.style.color, |paint| paint.color);
                match spans.last_mut() {
                    Some(span)
                        if span.run == run_index
                            && span.glyphs.end == glyphs.start
                            && span.color == color =>
                    {
                        span.glyphs.end = glyphs.end;
                    }
                    _ => spans.push(GlyphPaintSpan {
                        run: run_index,
                        glyphs,
                        color,
                    }),
                }
            });
        }
        spans
    }

    /// Where `layout`'s underlines and line-throughs go, line by line. With no
    /// paint runs a decorated paragraph is decorated across each line's whole
    /// width; with them, across the clusters each run's decoration covers.
    /// Glyph runs are decided whole where they can be, as in
    /// [`glyph_spans`](Self::glyph_spans).
    pub fn decoration_spans<F>(&self, layout: &ParagraphLayout<F>) -> Vec<DecorationSpan> {
        let mut spans = Vec::new();
        if self.runs.is_empty() {
            let decoration = self.style.decoration;
            if decoration.underline || decoration.line_through {
                spans.extend(
                    layout
                        .lines
                        .iter()
                        .enumerate()
                        .map(|(index, line)| DecorationSpan {
                            line: index,
                            x: line.x..line.x + line.width,
                            color: self.style.color,
                            decoration,
                        }),
                );
            }
            return spans;
        }
        let mut push = |line: usize, x: Range<f32>, color: Color, decoration: TextDecoration| {
            if !decoration.underline && !decoration.line_through {
                return;
            }
            match spans.last_mut() {
                Some(span)
                    if span.line == line
                        && span.color == color
                        && span.decoration == decoration
                        && (span.x.end - x.start).abs() < 0.5 =>
                {
                    span.x.end = x.end;
                }
                _ => spans.push(DecorationSpan {
                    line,
                    x,
                    color,
                    decoration,
                }),
            }
        };
        for (line_index, line) in layout.lines.iter().enumerate() {
            let Some(runs) = layout.runs.get(line.run_range.clone()) else {
                continue;
            };
            for run in runs {
                if run.glyph_range.is_empty() {
                    continue;
                }
                match self.classify(run) {
                    RunPaint::Uniform(color, decoration) => {
                        if let Some(x) = run_extent(layout, run) {
                            push(line_index, x, color, decoration);
                        }
                    }
                    RunPaint::Mixed(mut cursor) => {
                        for_each_cluster(layout, run, |cluster, _| {
                            let (color, decoration) = cursor
                                .at(cluster_offset(cluster))
                                .map_or((self.style.color, self.style.decoration), |paint| {
                                    (paint.color, paint.decoration)
                                });
                            let x = cluster.hitbox.x..cluster.hitbox.x + cluster.hitbox.width;
                            push(line_index, x, color, decoration);
                        });
                    }
                }
            }
        }
        spans
    }

    /// The backgrounds of `layout`'s paint runs, as rectangles a line high
    /// in paragraph-local coordinates, to fill behind the selection and the
    /// glyphs. A cluster takes the background of its first byte, as it takes
    /// its color; neighbours of one background on a line merge, so lines on
    /// a grid tile without seams.
    pub fn background_spans<F>(&self, layout: &ParagraphLayout<F>) -> Vec<BackgroundSpan> {
        let mut spans: Vec<BackgroundSpan> = Vec::new();
        if !self.runs.has_background() {
            return spans;
        }
        let runs = self.runs.as_slice();
        for (line_index, line) in layout.lines.iter().enumerate() {
            let Some(glyph_runs) = layout.runs.get(line.run_range.clone()) else {
                continue;
            };
            for run in glyph_runs {
                let mut cursor = PaintCursor { runs, index: 0 };
                for_each_cluster(layout, run, |cluster, _| {
                    let Some(color) = cursor
                        .at(cluster_offset(cluster))
                        .and_then(|paint| paint.background)
                    else {
                        return;
                    };
                    let (left, right) = (cluster.hitbox.x, cluster.hitbox.x + cluster.hitbox.width);
                    match spans.last_mut() {
                        Some(span)
                            if span.line == line_index
                                && span.color == color
                                && (span.rect.x + span.rect.width - left).abs() < 0.5 =>
                        {
                            span.rect.width = right - span.rect.x;
                        }
                        _ => spans.push(BackgroundSpan {
                            line: line_index,
                            rect: Rect::new(left, line.y, right - left, line.height),
                            color,
                        }),
                    }
                });
            }
        }
        spans
    }

    /// Whether `run` takes one paint throughout, decided from its text range
    /// alone, or a cursor to walk it with when a boundary crosses it.
    ///
    /// A run's text range covers every cluster in it (each backend builds it
    /// as their hull), so a range inside one paint run, or inside a gap
    /// between them, settles every glyph in the run. A cluster with no text
    /// at the run's end takes the run's paint.
    fn classify(&self, run: &crate::GlyphRun<impl Sized>) -> RunPaint<'_> {
        let runs = self.runs.as_slice();
        let start = run.text_range.start.offset();
        // The last byte a cluster in it can start at.
        let last = run.text_range.end.offset().saturating_sub(1).max(start);
        let index = runs.partition_point(|paint| paint.range.end <= start);
        match runs.get(index) {
            Some(paint) if paint.range.start <= start && last < paint.range.end => {
                RunPaint::Uniform(paint.color, paint.decoration)
            }
            Some(paint) if paint.range.start <= last => {
                RunPaint::Mixed(PaintCursor { runs, index })
            }
            _ => RunPaint::Uniform(self.style.color, self.style.decoration),
        }
    }
}

/// How the paint of one glyph run is decided; see [`TextPaintProps::classify`].
enum RunPaint<'a> {
    Uniform(Color, TextDecoration),
    Mixed(PaintCursor<'a>),
}

/// A position among paint runs that moves to the run holding each offset it
/// is asked about. Offsets that only rise (a left-to-right run's clusters) or
/// only fall (a right-to-left run's) cost it a step per paint run passed.
struct PaintCursor<'a> {
    runs: &'a [crate::PaintRun],
    /// The first paint run that ends after the last offset asked about.
    index: usize,
}

impl<'a> PaintCursor<'a> {
    fn at(&mut self, offset: usize) -> Option<&'a crate::PaintRun> {
        while self.index > 0 && self.runs[self.index - 1].range.end > offset {
            self.index -= 1;
        }
        while self
            .runs
            .get(self.index)
            .is_some_and(|paint| paint.range.end <= offset)
        {
            self.index += 1;
        }
        self.runs
            .get(self.index)
            .filter(|paint| paint.range.start <= offset)
    }
}

/// Calls `visit` with each cluster of `run`, in glyph order, and the glyphs of
/// it the run holds. A cluster is visited once however many glyphs it has; one
/// a backend let straddle two runs is cut to this run's part.
fn for_each_cluster<F>(
    layout: &ParagraphLayout<F>,
    run: &crate::GlyphRun<F>,
    mut visit: impl FnMut(&crate::TextCluster, Range<usize>),
) {
    let end = run.glyph_range.end.min(layout.glyphs.len());
    let mut index = run.glyph_range.start;
    while index < end {
        let glyph = &layout.glyphs[index];
        let Some(cluster) = layout.clusters.get(glyph.cluster) else {
            index += 1;
            continue;
        };
        // A cluster whose glyph range does not hold this glyph is malformed;
        // take the glyph alone rather than skip or loop.
        let next = if cluster.glyph_range.contains(&index) {
            cluster.glyph_range.end.min(end)
        } else {
            index + 1
        };
        visit(cluster, index..next);
        index = next;
    }
}

/// The first byte of `cluster`'s text: the byte its paint is looked up by.
fn cluster_offset(cluster: &crate::TextCluster) -> usize {
    cluster.text_range.start.offset()
}

/// The horizontal extent of `run`'s clusters, in paragraph-local x. Glyphs in
/// a run are in visual order, so its first and last clusters bound it.
fn run_extent<F>(layout: &ParagraphLayout<F>, run: &crate::GlyphRun<F>) -> Option<Range<f32>> {
    let cluster_of = |index: usize| {
        let glyph = layout.glyphs.get(index)?;
        layout.clusters.get(glyph.cluster)
    };
    let first = cluster_of(run.glyph_range.start)?;
    let last = cluster_of(run.glyph_range.end.checked_sub(1)?)?;
    let left = first.hitbox.x.min(last.hitbox.x);
    let right = (first.hitbox.x + first.hitbox.width).max(last.hitbox.x + last.hitbox.width);
    Some(left..right)
}

/// Consecutive glyphs of one glyph run drawn in one color; see
/// [`TextPaintProps::glyph_spans`].
#[derive(Debug, Clone, PartialEq)]
pub struct GlyphPaintSpan {
    /// Index into `ParagraphLayout::runs`.
    pub run: usize,
    /// Indices into `ParagraphLayout::glyphs`, within that run's.
    pub glyphs: std::ops::Range<usize>,
    pub color: Color,
}

/// A stretch of one line filled with a paint run's background, in
/// paragraph-local coordinates; see [`TextPaintProps::background_spans`].
#[derive(Debug, Clone, PartialEq)]
pub struct BackgroundSpan {
    /// Index into `ParagraphLayout::lines`.
    pub line: usize,
    pub rect: Rect,
    pub color: Color,
}

/// A stretch of one line to underline or strike through, in paragraph-local
/// x; see [`TextPaintProps::decoration_spans`].
#[derive(Debug, Clone, PartialEq)]
pub struct DecorationSpan {
    /// Index into `ParagraphLayout::lines`.
    pub line: usize,
    pub x: std::ops::Range<f32>,
    pub color: Color,
    pub decoration: TextDecoration,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextPaintStyle {
    pub color: Color,
    pub font_size: f32,
    pub line_height: LineHeight,
    pub decoration: TextDecoration,
    /// One stroke for all of the text, whatever color its runs fill with;
    /// `None` strokes in `color`.
    pub stroke: TextStroke,
}

impl TextPaintStyle {
    pub fn from_computed(style: &ComputedTextStyle) -> Self {
        Self {
            color: style.color,
            font_size: style.font_size,
            line_height: style.line_height,
            decoration: style.decoration,
            stroke: style.stroke,
        }
    }

    /// The color the glyphs' outlines are stroked in, or `None` when they
    /// are not.
    pub fn stroke_ink(&self) -> Option<Color> {
        self.stroke.ink(self.color)
    }
}

/// How a caret is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CaretShape {
    /// A vertical line at the caret's position.
    #[default]
    Bar,
    /// A line under the character after the caret.
    Underline,
    /// A box filling the character after the caret, behind its glyphs.
    Block,
    /// The outline of that box.
    HollowBlock,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextCaret {
    pub char_index: usize,
    pub color: Color,
    /// The bar's width, or the line thickness of an underline or a hollow
    /// block.
    pub width: f32,
    pub shape: CaretShape,
    /// For the shapes other than [`CaretShape::Bar`]: how far the character
    /// box reaches along the line from the caret's x, negative where it
    /// reaches left (right-to-left text). Zero means half the caret's height.
    pub advance: f32,
}

impl TextCaret {
    /// A bar caret, the shape a text input draws.
    pub fn bar(char_index: usize, color: Color, width: f32) -> Self {
        Self {
            char_index,
            color,
            width,
            shape: CaretShape::Bar,
            advance: 0.0,
        }
    }

    /// The box this caret fills behind the glyphs, given `at`, the caret
    /// rect the layout reports for its position: only a block has one.
    pub fn backdrop(&self, at: Rect) -> Option<Rect> {
        (self.shape == CaretShape::Block).then(|| self.cell(at))
    }

    /// The boxes this caret fills in front of the glyphs, given `at`, the
    /// caret rect the layout reports for its position.
    pub fn strokes(&self, at: Rect) -> impl Iterator<Item = Rect> {
        let thickness = self.width.max(1.0);
        let cell = self.cell(at);
        let rects: [Option<Rect>; 4] = match self.shape {
            CaretShape::Bar => [
                Some(Rect::new(
                    at.x - thickness * 0.5,
                    at.y,
                    thickness,
                    at.height,
                )),
                None,
                None,
                None,
            ],
            CaretShape::Underline => [
                Some(Rect::new(
                    cell.x,
                    cell.y + cell.height - thickness,
                    cell.width,
                    thickness,
                )),
                None,
                None,
                None,
            ],
            CaretShape::Block => [None; 4],
            CaretShape::HollowBlock => {
                let thickness = thickness.min(cell.width * 0.5).min(cell.height * 0.5);
                let inner = (cell.height - thickness * 2.0).max(0.0);
                [
                    Some(Rect::new(cell.x, cell.y, cell.width, thickness)),
                    Some(Rect::new(
                        cell.x,
                        cell.y + cell.height - thickness,
                        cell.width,
                        thickness,
                    )),
                    Some(Rect::new(cell.x, cell.y + thickness, thickness, inner)),
                    Some(Rect::new(
                        cell.x + cell.width - thickness,
                        cell.y + thickness,
                        thickness,
                        inner,
                    )),
                ]
            }
        };
        rects.into_iter().flatten()
    }

    /// The character box after the caret, from its rect.
    fn cell(&self, at: Rect) -> Rect {
        let advance = if self.advance == 0.0 {
            at.height * 0.5
        } else {
            self.advance
        };
        let x = if advance < 0.0 { at.x + advance } else { at.x };
        Rect::new(x, at.y, advance.abs(), at.height)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextSelectionPaint {
    pub range: TextRange,
    pub color: Color,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextImePaint {
    pub range: TextRange,
    pub underline_color: Color,
    pub underline_width: f32,
}

/// Stable identifier for an image source.
///
/// `ImageKey` is intentionally a pure identity: it answers the question
/// "which image is this?" but says nothing about how to display it.
/// Display-time options (sampling, rotation, target size, ...) live on
/// [`ImageVariant`] on the retained image primitive.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub enum ImageKey {
    AssetId([u8; 16]),
    AssetPath(PathBuf),
    Url(String),
    BytesHash(u64),
    UserProvided(u64),
}

impl Default for ImageKey {
    fn default() -> Self {
        ImageKey::UserProvided(0)
    }
}

impl From<&str> for ImageKey {
    fn from(value: &str) -> Self {
        if value.is_empty() {
            return Self::default();
        }
        ImageKey::AssetPath(PathBuf::from(value))
    }
}

impl From<String> for ImageKey {
    fn from(value: String) -> Self {
        Self::from(value.as_str())
    }
}

impl From<PathBuf> for ImageKey {
    fn from(value: PathBuf) -> Self {
        ImageKey::AssetPath(value)
    }
}

/// Low-level display-time options for an image draw.
///
/// These describe how a specific draw should transform / target-size the
/// underlying image without affecting the cached GPU texture identity.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ImageVariant {
    /// Desired rendered size in physical pixels, if the backend should
    /// resample to a specific size. `None` means "use natural size scaled to
    /// the destination rect".
    pub target_size_px: Option<(u32, u32)>,
    /// Scale factor (e.g. device pixel ratio) encoded as `f32::to_bits` so the
    /// struct can derive `Eq`/`Hash`.
    pub scale_factor_bits: u32,
    pub color_space: ColorSpace,
    pub sampling: Sampling,
    pub transform: ImageTransform,
}

impl ImageVariant {
    pub fn scale_factor(&self) -> f32 {
        f32::from_bits(self.scale_factor_bits)
    }

    pub fn with_scale_factor(mut self, scale: f32) -> Self {
        self.scale_factor_bits = scale.to_bits();
        self
    }
}

impl Default for ImageVariant {
    fn default() -> Self {
        Self {
            target_size_px: None,
            scale_factor_bits: 1.0f32.to_bits(),
            color_space: ColorSpace::Srgb,
            sampling: Sampling::Linear,
            transform: ImageTransform::default(),
        }
    }
}

/// High-level presentation options for an image widget.
///
/// Defaults preserve the historical image behavior: stretch the image to fill
/// the widget bounds using linear sampling and no tiling.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImageStyle {
    pub fit: ImageFit,
    pub alignment: Alignment,
    pub repeat: ImageRepeat,
    pub sampling: Sampling,
}

impl Default for ImageStyle {
    fn default() -> Self {
        Self {
            fit: ImageFit::Fill,
            alignment: Alignment::CENTER,
            repeat: ImageRepeat::NoRepeat,
            sampling: Sampling::Linear,
        }
    }
}

impl Hash for ImageStyle {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.fit.hash(state);
        self.alignment.hash(state);
        self.repeat.hash(state);
        self.sampling.hash(state);
    }
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum ImageFit {
    /// Stretch to fill the widget bounds without preserving aspect ratio.
    Fill,
    /// Preserve aspect ratio and show the whole image, possibly leaving empty space.
    Contain,
    /// Preserve aspect ratio and cover the widget bounds, possibly cropping.
    Cover,
    /// Draw at the image's natural logical size.
    None,
    /// Draw at natural size unless the image must shrink to fit.
    ScaleDown,
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum ImageRepeat {
    NoRepeat,
    Repeat,
    RepeatX,
    RepeatY,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Alignment {
    /// Horizontal placement factor: `0.0` is start, `0.5` is center, `1.0` is end.
    pub x: f32,
    /// Vertical placement factor: `0.0` is start, `0.5` is center, `1.0` is end.
    pub y: f32,
}

impl Alignment {
    pub const START: Self = Self::new(0.0, 0.0);
    pub const CENTER: Self = Self::new(0.5, 0.5);
    pub const END: Self = Self::new(1.0, 1.0);
    pub const TOP_LEADING: Self = Self::new(0.0, 0.0);
    pub const TOP: Self = Self::new(0.5, 0.0);
    pub const TOP_TRAILING: Self = Self::new(1.0, 0.0);
    pub const LEADING: Self = Self::new(0.0, 0.5);
    pub const TRAILING: Self = Self::new(1.0, 0.5);
    pub const BOTTOM_LEADING: Self = Self::new(0.0, 1.0);
    pub const BOTTOM: Self = Self::new(0.5, 1.0);
    pub const BOTTOM_TRAILING: Self = Self::new(1.0, 1.0);

    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

impl Default for Alignment {
    fn default() -> Self {
        Self::CENTER
    }
}

impl Hash for Alignment {
    fn hash<H: Hasher>(&self, state: &mut H) {
        hash_f32_canonical(self.x, state);
        hash_f32_canonical(self.y, state);
    }
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum ColorSpace {
    Srgb,
    LinearSrgb,
    DisplayP3,
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum Sampling {
    Nearest,
    Linear,
    Cubic,
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub struct ImageTransform {
    pub flip_x: bool,
    pub flip_y: bool,
    pub rotate: ImageRotation,
}

impl Default for ImageTransform {
    fn default() -> Self {
        Self {
            flip_x: false,
            flip_y: false,
            rotate: ImageRotation::Deg0,
        }
    }
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum ImageRotation {
    Deg0,
    Deg90,
    Deg180,
    Deg270,
}

/// Decoded pixel data for an image.
///
/// This is the runtime payload carried inside an `Arc` so that widgets, the
/// `UiRuntime` shared image pool, and retained image primitives can all reference
/// the same pixels without copying.
///
/// Every `ImageData` carries a process-unique [`ImageDataId`] assigned at
/// construction time. Cloning the `Arc<ImageData>` preserves the same id,
/// so the backend can quickly detect "is this the same data I uploaded last
/// frame?" without having to hash pixel contents.
#[derive(Debug, Clone)]
pub struct ImageData {
    id: ImageDataId,
    pub size: Size<u32>,
    pub pixels: Arc<[u8]>,
    pub format: ImageFormat,
}

impl ImageData {
    pub fn new(size: Size<u32>, pixels: impl Into<Arc<[u8]>>, format: ImageFormat) -> Self {
        Self {
            id: ImageDataId::next(),
            size,
            pixels: pixels.into(),
            format,
        }
    }

    pub fn rgba8(size: Size<u32>, pixels: impl Into<Arc<[u8]>>) -> Self {
        Self::new(size, pixels, ImageFormat::Rgba8UnormSrgb)
    }

    pub fn id(&self) -> ImageDataId {
        self.id
    }
}

impl PartialEq for ImageData {
    fn eq(&self, other: &Self) -> bool {
        // Identity comparison: two `ImageData`s are considered equal iff they
        // share the same id. This is consistent with the way the backend uses
        // the id as a cache version key.
        self.id == other.id
    }
}

/// Process-unique identifier for an [`ImageData`].
///
/// Cloning an `Arc<ImageData>` preserves the same id, so the renderer can use
/// `(ImageKey, ImageDataId)` as a stable composite cache key for uploaded
/// textures: same id ⇒ same pixels ⇒ no re-upload needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ImageDataId(u64);

impl ImageDataId {
    fn next() -> Self {
        static NEXT_IMAGE_DATA_ID: AtomicU64 = AtomicU64::new(1);
        let id = NEXT_IMAGE_DATA_ID.fetch_add(1, Ordering::Relaxed);
        ImageDataId(id)
    }

    pub fn raw(self) -> u64 {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImageFormat {
    Rgba8UnormSrgb,
}

fn hash_f32_canonical<H: Hasher>(value: f32, state: &mut H) {
    let bits = if value == 0.0 {
        0.0f32.to_bits()
    } else {
        value.to_bits()
    };
    bits.hash(state);
}

pub trait FontRenderBackend {
    type Error;
}

#[cfg(test)]
mod affine_tests {
    use super::*;

    fn approx(left: Affine, right: Affine) {
        for (a, b) in [
            (left.xx, right.xx),
            (left.yx, right.yx),
            (left.xy, right.xy),
            (left.yy, right.yy),
            (left.dx, right.dx),
            (left.dy, right.dy),
        ] {
            let tolerance = 1.0e-5 * a.abs().max(b.abs()).max(1.0);
            assert!((a - b).abs() <= tolerance, "{a} != {b}");
        }
    }

    #[test]
    fn inverts_identity_to_itself() {
        approx(Affine::IDENTITY.invert().unwrap(), Affine::IDENTITY);
    }

    #[test]
    fn round_trips_a_point_through_transform_and_inverse() {
        let transform = Affine::scale(2.0, 4.0).then(Affine::translate(30.0, -7.0));
        let inverse = transform.invert().unwrap();
        let point = Point::new(11.0, 5.0);
        let round_tripped = inverse.transform_point(transform.transform_point(point));
        assert!((round_tripped.x - point.x).abs() <= 1.0e-4);
        assert!((round_tripped.y - point.y).abs() <= 1.0e-4);
    }

    #[test]
    fn composing_with_its_inverse_yields_identity() {
        let transform = Affine::new(0.6, 0.8, -0.8, 0.6, 12.0, -3.0);
        approx(
            transform.then(transform.invert().unwrap()),
            Affine::IDENTITY,
        );
    }

    #[test]
    fn rejects_a_singular_transform() {
        assert!(Affine::scale(0.0, 1.0).invert().is_none());
        assert!(Affine::new(1.0, 2.0, 2.0, 4.0, 0.0, 0.0).invert().is_none());
    }

    #[test]
    fn rejects_non_finite_input() {
        assert!(Affine::scale(f32::NAN, 1.0).invert().is_none());
        assert!(Affine::scale(f32::INFINITY, 1.0).invert().is_none());
        assert!(
            Affine::new(1.0, 0.0, 0.0, 1.0, f32::NAN, 0.0)
                .invert()
                .is_none()
        );
    }

    #[test]
    fn accepts_small_scales_an_epsilon_cutoff_would_reject() {
        // determinant is 1e-8, below f32::EPSILON, but the inverse is exact.
        let inverse = Affine::scale(1.0e-4, 1.0e-4).invert().unwrap();
        approx(inverse, Affine::scale(1.0e4, 1.0e4));
    }

    #[test]
    fn rejects_a_scale_whose_inverse_overflows() {
        // The smallest subnormal: non-zero and finite, but its reciprocal is not.
        assert!(Affine::scale(f32::from_bits(1), 1.0).invert().is_none());
    }
}

#[cfg(test)]
mod text_paint_tests {
    use super::*;
    use crate::{
        FontWeight, GlyphFlags, GlyphInstance, GlyphRun, LineLayout, PaintRun, TextCluster,
        TextOffset,
    };

    /// "abcd" on one line: one glyph run, a glyph and a cluster per byte,
    /// each 10 wide.
    fn layout() -> ParagraphLayout<u32> {
        let bytes = |start: usize, end: usize| {
            TextRange::new(TextOffset::byte_offset(start), TextOffset::byte_offset(end))
        };
        let clusters = (0..4)
            .map(|offset| TextCluster {
                source_line: 0,
                local_text_range: offset..offset + 1,
                text_range: bytes(offset, offset + 1),
                glyph_range: offset..offset + 1,
                hitbox: Rect::new(offset as f32 * 10.0, 0.0, 10.0, 20.0),
            })
            .collect();
        let glyphs = (0..4)
            .map(|offset| GlyphInstance {
                glyph_id: offset as u32 + 1,
                draw_pos: Point::new(offset as f32 * 10.0, 15.0),
                hitbox: Rect::new(offset as f32 * 10.0, 0.0, 10.0, 20.0),
                cluster: offset,
                flags: GlyphFlags::empty(),
            })
            .collect();
        ParagraphLayout {
            lines: vec![LineLayout {
                source_line: 0,
                text_range: bytes(0, 4),
                run_range: 0..1,
                glyph_range: 0..4,
                cluster_range: 0..4,
                x: 0.0,
                y: 0.0,
                width: 40.0,
                height: 20.0,
                baseline: 15.0,
                hard_break: false,
                ellipsized: false,
            }],
            runs: vec![GlyphRun {
                text_range: bytes(0, 4),
                glyph_range: 0..4,
                font_id: 0,
                font_size: 16.0,
                font_weight: FontWeight::Normal,
                style_id: 0,
                bidi_level: 0,
            }],
            glyphs,
            clusters,
        }
    }

    fn paint() -> TextPaintProps {
        TextPaintProps::new(TextPaintStyle {
            color: Color::BLACK,
            font_size: 16.0,
            line_height: LineHeight::Normal,
            decoration: TextDecoration::default(),
            stroke: TextStroke::NONE,
        })
    }

    fn red_underlined(range: std::ops::Range<usize>) -> PaintRun {
        PaintRun {
            range,
            color: Color::rgba(1.0, 0.0, 0.0, 1.0),
            decoration: TextDecoration {
                underline: true,
                line_through: false,
            },
            background: None,
        }
    }

    #[test]
    fn backgrounds_fill_their_clusters_a_line_high_and_merge() {
        let gray = Color::rgba(0.5, 0.5, 0.5, 1.0);
        let blue = Color::rgba(0.0, 0.0, 1.0, 1.0);
        let bg = |range, color| PaintRun {
            background: Some(color),
            ..PaintRun::new(range, Color::BLACK)
        };
        assert!(paint().background_spans(&layout()).is_empty());
        // "a" plain, "bc" gray, "d" blue: the gray clusters merge.
        let paint = paint().with_runs(PaintRuns::new(vec![bg(1..3, gray), bg(3..4, blue)]));
        let spans: Vec<_> = paint
            .background_spans(&layout())
            .into_iter()
            .map(|span| (span.rect, span.color))
            .collect();
        assert_eq!(
            spans,
            [
                (Rect::new(10.0, 0.0, 20.0, 20.0), gray),
                (Rect::new(30.0, 0.0, 10.0, 20.0), blue),
            ]
        );
    }

    #[test]
    fn glyphs_without_paint_runs_are_one_span_per_run() {
        assert_eq!(
            paint().glyph_spans(&layout()),
            [GlyphPaintSpan {
                run: 0,
                glyphs: 0..4,
                color: Color::BLACK,
            }]
        );
    }

    #[test]
    fn paint_runs_cut_glyph_runs_where_the_color_changes() {
        let paint = paint().with_runs(PaintRuns::new(vec![red_underlined(1..3)]));
        let red = Color::rgba(1.0, 0.0, 0.0, 1.0);
        let spans: Vec<_> = paint
            .glyph_spans(&layout())
            .into_iter()
            .map(|span| (span.glyphs, span.color))
            .collect();
        assert_eq!(
            spans,
            [(0..1, Color::BLACK), (1..3, red), (3..4, Color::BLACK)]
        );
    }

    #[test]
    fn decorations_follow_the_clusters_their_run_covers() {
        let layout = layout();
        assert!(paint().decoration_spans(&layout).is_empty());

        let paint = paint().with_runs(PaintRuns::new(vec![red_underlined(1..3)]));
        let spans = paint.decoration_spans(&layout);
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].x, 10.0..30.0);
        assert!(spans[0].decoration.underline);

        // A decorated paragraph without runs is decorated line-wide.
        let mut whole = TextPaintProps::new(TextPaintStyle {
            decoration: TextDecoration {
                underline: false,
                line_through: true,
            },
            ..paint.style
        });
        whole.runs = PaintRuns::empty();
        assert_eq!(whole.decoration_spans(&layout)[0].x, 0.0..40.0);
    }

    type Bytes = std::ops::Range<usize>;

    /// A one-line layout from `clusters` (bytes, glyphs) and `runs` (bytes,
    /// glyphs, bidi level). Glyph `i` is 10 wide at x = 10 i.
    fn custom(clusters: &[(Bytes, Bytes)], runs: &[(Bytes, Bytes, u8)]) -> ParagraphLayout<u32> {
        let bytes = |range: &Bytes| {
            TextRange::new(
                TextOffset::byte_offset(range.start),
                TextOffset::byte_offset(range.end),
            )
        };
        let glyph_count = clusters
            .iter()
            .map(|(_, glyphs)| glyphs.end)
            .max()
            .unwrap_or(0);
        let mut glyphs: Vec<GlyphInstance> = (0..glyph_count)
            .map(|index| GlyphInstance {
                glyph_id: index as u32 + 1,
                draw_pos: Point::new(index as f32 * 10.0, 15.0),
                hitbox: Rect::new(index as f32 * 10.0, 0.0, 10.0, 20.0),
                cluster: 0,
                flags: GlyphFlags::empty(),
            })
            .collect();
        let clusters = clusters
            .iter()
            .enumerate()
            .map(|(index, (text, glyph_range))| {
                for glyph in glyph_range.clone() {
                    glyphs[glyph].cluster = index;
                }
                let x = glyph_range.start as f32 * 10.0;
                TextCluster {
                    source_line: 0,
                    local_text_range: text.clone(),
                    text_range: bytes(text),
                    glyph_range: glyph_range.clone(),
                    hitbox: Rect::new(x, 0.0, glyph_range.len() as f32 * 10.0, 20.0),
                }
            })
            .collect::<Vec<_>>();
        ParagraphLayout {
            lines: vec![LineLayout {
                source_line: 0,
                text_range: bytes(&(0..4)),
                run_range: 0..runs.len(),
                glyph_range: 0..glyph_count,
                cluster_range: 0..clusters.len(),
                x: 0.0,
                y: 0.0,
                width: glyph_count as f32 * 10.0,
                height: 20.0,
                baseline: 15.0,
                hard_break: false,
                ellipsized: false,
            }],
            runs: runs
                .iter()
                .map(|(text, glyph_range, bidi_level)| GlyphRun {
                    text_range: bytes(text),
                    glyph_range: glyph_range.clone(),
                    font_id: 0,
                    font_size: 16.0,
                    font_weight: FontWeight::Normal,
                    style_id: 0,
                    bidi_level: *bidi_level,
                })
                .collect(),
            glyphs,
            clusters,
        }
    }

    fn red(range: Bytes) -> PaintRun {
        PaintRun {
            decoration: TextDecoration::default(),
            ..red_underlined(range)
        }
    }

    fn colors(paint: &TextPaintProps, layout: &ParagraphLayout<u32>) -> Vec<(usize, Bytes, Color)> {
        paint
            .glyph_spans(layout)
            .into_iter()
            .map(|span| (span.run, span.glyphs, span.color))
            .collect()
    }

    const RED: Color = Color {
        r: 1.0,
        g: 0.0,
        b: 0.0,
        a: 1.0,
    };

    #[test]
    fn a_right_to_left_run_walks_its_clusters_backwards() {
        // Visual order: glyph 0 is byte 3, glyph 3 is byte 0.
        let layout = custom(
            &[(3..4, 0..1), (2..3, 1..2), (1..2, 2..3), (0..1, 3..4)],
            &[(0..4, 0..4, 1)],
        );
        let paint = paint().with_runs(PaintRuns::new(vec![red(1..3)]));
        assert_eq!(
            colors(&paint, &layout),
            [
                (0, 0..1, Color::BLACK),
                (0, 1..3, RED),
                (0, 3..4, Color::BLACK)
            ]
        );
    }

    #[test]
    fn a_ligature_takes_the_paint_of_its_first_byte() {
        // One glyph for bytes 1..3.
        let layout = custom(
            &[(0..1, 0..1), (1..3, 1..2), (3..4, 2..3)],
            &[(0..4, 0..3, 0)],
        );
        let starts_inside = paint().with_runs(PaintRuns::new(vec![red(2..4)]));
        assert_eq!(
            colors(&starts_inside, &layout),
            [(0, 0..2, Color::BLACK), (0, 2..3, RED)]
        );
        let covers_first = paint().with_runs(PaintRuns::new(vec![red(1..2)]));
        assert_eq!(
            colors(&covers_first, &layout),
            [
                (0, 0..1, Color::BLACK),
                (0, 1..2, RED),
                (0, 2..3, Color::BLACK)
            ]
        );
    }

    #[test]
    fn a_run_inside_one_paint_comes_out_whole() {
        let layout = custom(
            &[(0..1, 0..1), (1..2, 1..2), (2..3, 2..3), (3..4, 3..4)],
            &[(0..2, 0..2, 0), (2..4, 2..4, 0)],
        );
        let paint = paint().with_runs(PaintRuns::new(vec![red_underlined(2..4)]));
        assert_eq!(
            colors(&paint, &layout),
            [(0, 0..2, Color::BLACK), (1, 2..4, RED)]
        );
        let decorations = paint.decoration_spans(&layout);
        assert_eq!(decorations.len(), 1);
        assert_eq!(decorations[0].x, 20.0..40.0);
    }

    #[test]
    fn a_cluster_across_two_runs_is_cut_to_each() {
        // Cluster 1 (bytes 1..3) has glyphs 1 and 2, which two runs split.
        let layout = custom(
            &[(0..1, 0..1), (1..3, 1..3), (3..4, 3..4)],
            &[(0..3, 0..2, 0), (1..4, 2..4, 0)],
        );
        let paint = paint().with_runs(PaintRuns::new(vec![red(1..3)]));
        assert_eq!(
            colors(&paint, &layout),
            [
                (0, 0..1, Color::BLACK),
                (0, 1..2, RED),
                (1, 2..3, RED),
                (1, 3..4, Color::BLACK),
            ]
        );
    }
}

#[cfg(test)]
mod caret_tests {
    use super::*;

    fn caret(shape: CaretShape, advance: f32) -> TextCaret {
        TextCaret {
            shape,
            advance,
            ..TextCaret::bar(0, Color::BLACK, 2.0)
        }
    }

    const AT: Rect = Rect {
        x: 10.0,
        y: 0.0,
        width: 1.0,
        height: 20.0,
    };

    #[test]
    fn a_bar_is_centered_on_the_caret_and_has_no_backdrop() {
        let bar = caret(CaretShape::Bar, 0.0);
        assert_eq!(bar.backdrop(AT), None);
        let strokes: Vec<Rect> = bar.strokes(AT).collect();
        assert_eq!(strokes, [Rect::new(9.0, 0.0, 2.0, 20.0)]);
    }

    #[test]
    fn a_block_fills_its_character_behind_the_glyphs() {
        let block = caret(CaretShape::Block, 8.0);
        assert_eq!(block.backdrop(AT), Some(Rect::new(10.0, 0.0, 8.0, 20.0)));
        assert_eq!(block.strokes(AT).count(), 0);
        // Right-to-left: the character lies left of the caret.
        let rtl = caret(CaretShape::Block, -8.0);
        assert_eq!(rtl.backdrop(AT), Some(Rect::new(2.0, 0.0, 8.0, 20.0)));
        // No advance: half the caret's height.
        let unknown = caret(CaretShape::Block, 0.0);
        assert_eq!(unknown.backdrop(AT).unwrap().width, 10.0);
    }

    #[test]
    fn underline_and_hollow_block_stroke_the_character_box() {
        let underline: Vec<Rect> = caret(CaretShape::Underline, 8.0).strokes(AT).collect();
        assert_eq!(underline, [Rect::new(10.0, 18.0, 8.0, 2.0)]);
        let hollow: Vec<Rect> = caret(CaretShape::HollowBlock, 8.0).strokes(AT).collect();
        assert_eq!(
            hollow,
            [
                Rect::new(10.0, 0.0, 8.0, 2.0),
                Rect::new(10.0, 18.0, 8.0, 2.0),
                Rect::new(10.0, 2.0, 2.0, 16.0),
                Rect::new(16.0, 2.0, 2.0, 16.0),
            ]
        );
    }
}
