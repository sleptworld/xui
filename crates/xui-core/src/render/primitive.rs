use std::sync::Arc;

use xui_interface::{
    Affine, Bounds, ComputedColorStyle, ComputedShadowStyle, ComputedStrokeStyle, ImageData,
    ImageKey, ImageStyle, ImageVariant, Point, TextPaintProps, TextVerticalAlign, VectorScene,
};

use super::ClipShape;
use crate::text::TextLayoutHandle;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PrimitiveChange {
    pub geometry: bool,
    pub paint: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Primitive {
    Shape(ShapePrimitive),
    Vector(VectorPrimitive),
    Image(ImagePrimitive),
    Text(TextPrimitive),
    Batch(BatchPrimitive),
}

impl Primitive {
    pub fn local_bounds(&self) -> Bounds {
        match self {
            Self::Shape(value) => value.bounds,
            Self::Vector(value) => value.transform.transform_bounds(value.scene.bounds()),
            Self::Image(value) => value.bounds,
            Self::Text(value) => value.bounds,
            Self::Batch(value) => value.paint_bounds(),
        }
    }

    pub fn paint_bounds(&self) -> Bounds {
        match self {
            Self::Shape(value) => shape_paint_bounds(value),
            Self::Vector(value) => value.transform.transform_bounds(value.scene.bounds()),
            Self::Image(value) => value.bounds,
            Self::Text(value) => value.paint_bounds(),
            Self::Batch(value) => value.paint_bounds(),
        }
    }

    pub fn diff(&self, next: &Self) -> PrimitiveChange {
        if self == next {
            return PrimitiveChange::default();
        }
        match (self, next) {
            (Self::Shape(a), Self::Shape(b)) => PrimitiveChange {
                geometry: a.bounds != b.bounds || a.shape != b.shape,
                paint: a.fill != b.fill || a.stroke != b.stroke || a.shadow != b.shadow,
            },
            (Self::Vector(a), Self::Vector(b)) => {
                let scene = a.scene.diff(&b.scene);
                PrimitiveChange {
                    geometry: a.transform != b.transform || scene.geometry,
                    paint: scene.paint,
                }
            }
            (Self::Image(a), Self::Image(b)) => PrimitiveChange {
                geometry: a.bounds != b.bounds,
                paint: a.image != b.image
                    || a.data != b.data
                    || a.variant != b.variant
                    || a.style != b.style
                    || a.opacity != b.opacity,
            },
            (Self::Text(a), Self::Text(b)) => PrimitiveChange {
                geometry: a.bounds != b.bounds
                    || a.handle != b.handle
                    || a.vertical_align != b.vertical_align,
                paint: a.handle != b.handle || a.paint != b.paint,
            },
            (Self::Batch(a), Self::Batch(b)) => a.diff(b),
            _ => PrimitiveChange {
                geometry: true,
                paint: true,
            },
        }
    }
}

fn shape_paint_bounds(shape: &ShapePrimitive) -> Bounds {
    let stroke_bounds = shape.bounds.expand(
        shape
            .stroke
            .as_ref()
            .map(|stroke| stroke.width * 0.5)
            .unwrap_or(0.0),
    );
    let Some(shadow) = shape.shadow else {
        return stroke_bounds;
    };
    let shadow_bounds = shape
        .bounds
        .expand(shadow.spread.max(0.0) + shadow.blur.max(0.0) * 3.0)
        .translate(shadow.offset);
    stroke_bounds.union(shadow_bounds)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShapePrimitive {
    pub bounds: Bounds,
    pub shape: Shape,
    pub fill: Option<ComputedColorStyle>,
    pub stroke: Option<ComputedStrokeStyle>,
    pub shadow: Option<ComputedShadowStyle>,
}

// `Shape` itself now lives in `xui-interface`, next to `VectorCommand`, so a
// canvas scene can name the same analytic shapes this primitive draws.
pub use xui_interface::Shape;

#[derive(Debug, Clone, PartialEq)]
pub struct VectorPrimitive {
    pub scene: VectorScene,
    pub transform: Affine,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ImagePrimitive {
    pub bounds: Bounds,
    pub image: ImageKey,
    pub data: ImageData,
    pub variant: ImageVariant,
    pub style: ImageStyle,
    pub opacity: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextPrimitive {
    pub bounds: Bounds,
    pub handle: TextLayoutHandle,
    pub vertical_align: TextVerticalAlign,
    pub paint: TextPaintProps,
}

impl TextPrimitive {
    /// What it may draw into: its bounds, and the reach of a stroke past
    /// them.
    pub fn paint_bounds(&self) -> Bounds {
        self.bounds.expand(self.paint.style.stroke.overhang())
    }
}

/// An ordered run of primitives painted from one host (e.g. `Canvas`).
///
/// Items are in batch-local coordinates and placed at `origin` in the node's
/// space, so moving the node leaves the shared item list untouched. Push-based
/// damage diffs `old_batch.content.items()` vs `new_batch.content.items()`
/// directly so moving one marker repaints only that marker.
#[derive(Debug, Clone)]
pub struct BatchPrimitive {
    pub content: Arc<BatchContent>,
    pub origin: Point,
}

impl PartialEq for BatchPrimitive {
    fn eq(&self, other: &Self) -> bool {
        self.origin == other.origin
            && (Arc::ptr_eq(&self.content, &other.content) || self.content == other.content)
    }
}

impl BatchPrimitive {
    pub fn new(content: Arc<BatchContent>, origin: Point) -> Self {
        Self { content, origin }
    }

    /// The transform from batch-local coordinates to the node's space.
    pub fn transform(&self) -> Affine {
        Affine::translate(self.origin.x, self.origin.y)
    }

    pub fn paint_bounds(&self) -> Bounds {
        self.content.paint_bounds.translate(self.origin)
    }

    fn diff(&self, next: &Self) -> PrimitiveChange {
        let moved = self.origin != next.origin;
        if Arc::ptr_eq(&self.content, &next.content) {
            return PrimitiveChange {
                geometry: moved,
                paint: false,
            };
        }
        let (a, b) = (&self.content.items, &next.content.items);
        if a.len() != b.len() || self.content.clips != next.content.clips {
            return PrimitiveChange {
                geometry: true,
                paint: true,
            };
        }
        a.iter().zip(b.iter()).fold(
            PrimitiveChange {
                geometry: moved,
                paint: false,
            },
            |mut change, (a, b)| {
                let item = a.primitive.diff(&b.primitive);
                change.geometry |= item.geometry || a.clip != b.clip || a.transform != b.transform;
                change.paint |= item.paint;
                change
            },
        )
    }
}

/// The items of a [`BatchPrimitive`] and the clips they draw under, with their
/// bounds summarized once.
#[derive(Debug, Clone, PartialEq)]
pub struct BatchContent {
    items: Vec<BatchItem>,
    clips: Vec<BatchClip>,
    paint_bounds: Bounds,
}

impl BatchContent {
    pub fn new(items: Vec<BatchItem>) -> Self {
        Self::with_clips(items, Vec::new())
    }

    /// Items drawn under `clips`, which an item names by its index.
    ///
    /// Every clip's parent comes before it, and every item's clip is in range.
    pub fn with_clips(items: Vec<BatchItem>, clips: Vec<BatchClip>) -> Self {
        debug_assert!(
            items
                .iter()
                .all(|item| !matches!(item.primitive, Primitive::Batch(_))),
            "batches do not nest"
        );
        debug_assert!(
            clips
                .iter()
                .enumerate()
                .all(|(index, clip)| clip.parent.is_none_or(|parent| parent.index() < index)),
            "a batch clip comes after its parent"
        );
        debug_assert!(
            items
                .iter()
                .all(|item| item.clip.is_none_or(|clip| clip.index() < clips.len())),
            "a batch item names a clip of its batch"
        );
        let mut content = Self {
            items,
            clips,
            paint_bounds: Bounds::ZERO,
        };
        content.paint_bounds = content
            .items
            .iter()
            .map(|item| content.item_paint_bounds(item))
            .reduce(Bounds::union)
            .unwrap_or(Bounds::ZERO);
        content
    }

    pub fn items(&self) -> &[BatchItem] {
        &self.items
    }

    pub fn clips(&self) -> &[BatchClip] {
        &self.clips
    }

    pub fn clip(&self, id: BatchClipId) -> &BatchClip {
        &self.clips[id.index()]
    }

    /// The area `id` and every clip around it leave visible, in batch-local
    /// space. Conservative: a clip counts as its transformed bounds.
    pub fn clip_bounds(&self, id: BatchClipId) -> Bounds {
        let mut bounds = None::<Bounds>;
        let mut next = Some(id);
        while let Some(id) = next {
            let clip = self.clip(id);
            let own = clip.transform.transform_bounds(clip.shape.local_bounds());
            bounds = Some(match bounds {
                Some(bounds) => (bounds & own).unwrap_or(Bounds::ZERO),
                None => own,
            });
            next = clip.parent;
        }
        bounds.unwrap_or(Bounds::ZERO)
    }

    /// Where `item` paints in batch-local space, after its clip.
    pub fn item_paint_bounds(&self, item: &BatchItem) -> Bounds {
        let bounds = item.unclipped_bounds();
        match item.clip {
            Some(clip) => (bounds & self.clip_bounds(clip)).unwrap_or(Bounds::ZERO),
            None => bounds,
        }
    }

    pub fn paint_bounds(&self) -> Bounds {
        self.paint_bounds
    }
}

/// A clip of a [`BatchContent`], by its index there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BatchClipId(pub u32);

impl BatchClipId {
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

/// A clip inside a batch: `shape` placed by `transform` in batch-local space,
/// inside `parent` when it has one.
///
/// Items that share a clip share its node, so a renderer that keeps a clip
/// open across consecutive draws (Vello does) opens it once for all of them.
#[derive(Debug, Clone, PartialEq)]
pub struct BatchClip {
    pub shape: ClipShape,
    pub transform: Affine,
    pub parent: Option<BatchClipId>,
}

/// One primitive of a batch, optionally transformed and clipped.
///
/// `transform` places the primitive in batch-local space (a rotated label, for
/// one). `clip` names a clip of the batch, which carries a transform of its
/// own: the item's transform does not move it.
#[derive(Debug, Clone, PartialEq)]
pub struct BatchItem {
    pub primitive: Primitive,
    pub transform: Affine,
    pub clip: Option<BatchClipId>,
}

impl BatchItem {
    pub fn new(primitive: Primitive) -> Self {
        Self {
            primitive,
            transform: Affine::IDENTITY,
            clip: None,
        }
    }

    pub fn with_transform(mut self, transform: Affine) -> Self {
        self.transform = transform;
        self
    }

    pub fn with_clip(mut self, clip: Option<BatchClipId>) -> Self {
        self.clip = clip;
        self
    }

    /// Where the primitive paints in batch-local space, before its clip.
    pub fn unclipped_bounds(&self) -> Bounds {
        self.transform
            .transform_bounds(self.primitive.paint_bounds())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xui_interface::{Color, ComputedShadowStyle, Point, Size};

    #[test]
    fn paint_bounds_include_asymmetric_shadow_and_stroke() {
        let primitive = Primitive::Shape(ShapePrimitive {
            bounds: Bounds::from_origin_size(Point::new(10.0, 10.0), Size::new(20.0, 20.0)),
            shape: Shape::Rect,
            fill: None,
            stroke: Some(ComputedStrokeStyle {
                color: ComputedColorStyle::Solid(Color::BLACK),
                width: 4.0,
                line_style: xui_interface::StrokeLineStyle::Solid,
            }),
            shadow: Some(ComputedShadowStyle {
                color: Color::BLACK,
                offset: Point::new(8.0, -3.0),
                blur: 2.0,
                spread: 1.0,
            }),
        });
        assert_eq!(
            primitive.paint_bounds(),
            Bounds::from_origin_size((8.0, 0.0), (37.0, 34.0))
        );
    }
}
