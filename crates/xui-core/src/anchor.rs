//! Positioning a node against another node's on-screen bounds.
//!
//! A Portal given an `anchor` has its content taken out of flow and translated
//! next to the host the Portal is written under, every frame. Content of
//! several roots is placed as one, all of them from the same corner. It is how a Portal-mounted menu
//! or popover stays attached to its trigger when the window resizes, the
//! trigger moves, or it scrolls. [`AnchorPlacement::at`] anchors to a point in
//! the window instead, as a context menu opens where it was asked for.
//!
//! Content taller than the window has room for is capped at the room there
//! is ([`AnchorPlacement::fit_height`]); content that scrolls then scrolls. A
//! portal's `on_place: |cx, placed| ..` is told where its content went
//! ([`AnchorPlaced`]): on which side, after flipping, and how high it may be.
//!
//! This module holds the placement vocabulary and the placement math; the
//! runtime side -- which nodes are anchored, their offsets, and the order they
//! are placed in -- is `ui_runtime::anchor::AnchorSystem`.

use std::fmt;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use xui_interface::{Bounds, Point, Size};

/// Which side of the anchor the node is placed on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AnchorSide {
    Top,
    #[default]
    Bottom,
    Left,
    Right,
}

/// How the node lines up with the anchor along that side.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AnchorAlign {
    #[default]
    Start,
    Center,
    End,
}

/// Where an anchored node goes relative to its anchor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AnchorPlacement {
    pub side: AnchorSide,
    pub align: AnchorAlign,
    /// Gap between the anchor and the node, in logical pixels.
    pub offset: f32,
    /// Give the node the anchor's width, as a select menu matches its trigger.
    pub match_width: bool,
    /// Flip to the opposite side when the preferred one would overflow the
    /// window and the other fits, then keep the node inside the window.
    pub avoid_collisions: bool,
    /// Cap the content's height at the room the window has for it: above or
    /// below the anchor, whichever has more (only the preferred side without
    /// `avoid_collisions`), or the window's height beside it.
    pub fit_height: bool,
    /// Anchor to this point in the window rather than to the host the portal
    /// is written under; that host still hides the content while it cannot
    /// be seen.
    pub point: Option<Point>,
}

impl Default for AnchorPlacement {
    fn default() -> Self {
        Self {
            side: AnchorSide::Bottom,
            align: AnchorAlign::Start,
            offset: 4.0,
            match_width: false,
            avoid_collisions: true,
            fit_height: true,
            point: None,
        }
    }
}

impl Hash for AnchorPlacement {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.side.hash(state);
        self.align.hash(state);
        self.offset.to_bits().hash(state);
        self.match_width.hash(state);
        self.avoid_collisions.hash(state);
        self.fit_height.hash(state);
        self.point
            .map(|point| (point.x.to_bits(), point.y.to_bits()))
            .hash(state);
    }
}

impl AnchorPlacement {
    pub fn new(side: AnchorSide) -> Self {
        Self {
            side,
            ..Self::default()
        }
    }

    pub fn align(mut self, align: AnchorAlign) -> Self {
        self.align = align;
        self
    }

    pub fn offset(mut self, offset: f32) -> Self {
        self.offset = offset;
        self
    }

    pub fn match_width(mut self, match_width: bool) -> Self {
        self.match_width = match_width;
        self
    }

    pub fn avoid_collisions(mut self, avoid_collisions: bool) -> Self {
        self.avoid_collisions = avoid_collisions;
        self
    }

    pub fn fit_height(mut self, fit_height: bool) -> Self {
        self.fit_height = fit_height;
        self
    }

    /// Anchors to `point`, in window coordinates, as though it were a target
    /// of no size: `AnchorPlacement::default().offset(0.0).at(position)`
    /// opens a menu where a context menu was asked for.
    pub fn at(mut self, point: Point) -> Self {
        self.point = Some(point);
        self
    }
}

/// Where anchored content went, given to a portal's `on_place` handler
/// whenever it changes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AnchorPlaced {
    /// The side it is on: the one asked for, or the opposite one it flipped to.
    pub side: AnchorSide,
    /// Its bounds in the window.
    pub bounds: Bounds,
    /// The most height it may take, when [`AnchorPlacement::fit_height`] asks.
    pub max_height: Option<f32>,
}

/// What a portal's `on_place` runs.
#[derive(Clone)]
pub struct PlaceHandler(Rc<dyn Fn(AnchorPlaced)>);

impl PlaceHandler {
    pub fn new(handler: impl Fn(AnchorPlaced) + 'static) -> Self {
        Self(Rc::new(handler))
    }

    pub fn call(&self, placed: AnchorPlaced) {
        (self.0)(placed)
    }
}

impl fmt::Debug for PlaceHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlaceHandler").finish_non_exhaustive()
    }
}

/// The height anchored content may take: the room the window has on the side
/// it goes, or on either side when it may flip.
pub(crate) fn max_height(
    anchor: Bounds,
    viewport: Size<f32>,
    placement: AnchorPlacement,
) -> Option<f32> {
    if !placement.fit_height {
        return None;
    }
    let below = viewport.height - anchor.max.y - placement.offset;
    let above = anchor.min.y - placement.offset;
    let room = match placement.side {
        AnchorSide::Left | AnchorSide::Right => viewport.height,
        _ if placement.avoid_collisions => below.max(above),
        AnchorSide::Bottom => below,
        AnchorSide::Top => above,
    };
    Some(room.max(0.0))
}

/// The window-space origin for a node of `size` placed against `anchor`, and
/// the side it went on.
pub(crate) fn place(
    anchor: Bounds,
    size: Size<f32>,
    viewport: Size<f32>,
    placement: AnchorPlacement,
) -> (Point, AnchorSide) {
    let AnchorPlacement {
        mut side,
        align,
        offset,
        avoid_collisions,
        ..
    } = placement;

    if avoid_collisions {
        let fits = |side: AnchorSide| match side {
            AnchorSide::Bottom => anchor.max.y + offset + size.height <= viewport.height,
            AnchorSide::Top => anchor.min.y - offset - size.height >= 0.0,
            AnchorSide::Right => anchor.max.x + offset + size.width <= viewport.width,
            AnchorSide::Left => anchor.min.x - offset - size.width >= 0.0,
        };
        let opposite = match side {
            AnchorSide::Bottom => AnchorSide::Top,
            AnchorSide::Top => AnchorSide::Bottom,
            AnchorSide::Right => AnchorSide::Left,
            AnchorSide::Left => AnchorSide::Right,
        };
        if !fits(side) && fits(opposite) {
            side = opposite;
        }
    }

    let aligned = |start: f32, anchor_len: f32, len: f32| match align {
        AnchorAlign::Start => start,
        AnchorAlign::Center => start + (anchor_len - len) * 0.5,
        AnchorAlign::End => start + anchor_len - len,
    };
    let mut origin = match side {
        AnchorSide::Bottom => Point::new(
            aligned(anchor.min.x, anchor.width(), size.width),
            anchor.max.y + offset,
        ),
        AnchorSide::Top => Point::new(
            aligned(anchor.min.x, anchor.width(), size.width),
            anchor.min.y - offset - size.height,
        ),
        AnchorSide::Right => Point::new(
            anchor.max.x + offset,
            aligned(anchor.min.y, anchor.height(), size.height),
        ),
        AnchorSide::Left => Point::new(
            anchor.min.x - offset - size.width,
            aligned(anchor.min.y, anchor.height(), size.height),
        ),
    };

    if avoid_collisions {
        let clamp = |value: f32, len: f32, limit: f32| value.min(limit - len).max(0.0);
        origin.x = clamp(origin.x, size.width, viewport.width);
        origin.y = clamp(origin.y, size.height, viewport.height);
    }
    (origin, side)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds(x: f32, y: f32, width: f32, height: f32) -> Bounds {
        Bounds::from_origin_size(Point::new(x, y), (width, height))
    }

    const VIEWPORT: Size<f32> = Size {
        width: 400.0,
        height: 300.0,
    };

    #[test]
    fn places_below_the_anchor_start_aligned() {
        let (origin, side) = place(
            bounds(20.0, 40.0, 100.0, 30.0),
            Size::new(160.0, 80.0),
            VIEWPORT,
            AnchorPlacement::default(),
        );
        assert_eq!(origin, Point::new(20.0, 74.0));
        assert_eq!(side, AnchorSide::Bottom);
    }

    #[test]
    fn flips_above_when_below_overflows_and_above_fits() {
        let (origin, side) = place(
            bounds(20.0, 240.0, 100.0, 30.0),
            Size::new(100.0, 120.0),
            VIEWPORT,
            AnchorPlacement::default(),
        );
        assert_eq!(origin, Point::new(20.0, 116.0));
        assert_eq!(side, AnchorSide::Top);
    }

    #[test]
    fn stays_inside_the_window_horizontally() {
        let (origin, _) = place(
            bounds(350.0, 40.0, 40.0, 30.0),
            Size::new(160.0, 80.0),
            VIEWPORT,
            AnchorPlacement::default(),
        );
        assert_eq!(origin.x, 240.0);
    }

    #[test]
    fn centers_and_ends_along_the_side() {
        let anchor = bounds(100.0, 40.0, 100.0, 30.0);
        let size = Size::new(40.0, 20.0);
        let center = AnchorPlacement::default().align(AnchorAlign::Center);
        let end = AnchorPlacement::default().align(AnchorAlign::End);
        assert_eq!(place(anchor, size, VIEWPORT, center).0.x, 130.0);
        assert_eq!(place(anchor, size, VIEWPORT, end).0.x, 160.0);
    }

    #[test]
    fn caps_the_height_at_the_room_there_is() {
        // 40 above, 226 below, with the 4px gap.
        let anchor = bounds(20.0, 44.0, 100.0, 30.0);
        let placement = AnchorPlacement::default();
        assert_eq!(max_height(anchor, VIEWPORT, placement), Some(222.0));
        let top = AnchorPlacement::new(AnchorSide::Top);
        assert_eq!(
            max_height(anchor, VIEWPORT, top),
            Some(222.0),
            "it may flip"
        );
        let pinned = top.avoid_collisions(false);
        assert_eq!(max_height(anchor, VIEWPORT, pinned), Some(40.0));
        let beside = AnchorPlacement::new(AnchorSide::Right);
        assert_eq!(max_height(anchor, VIEWPORT, beside), Some(300.0));
        assert_eq!(
            max_height(anchor, VIEWPORT, placement.fit_height(false)),
            None
        );
    }
}
