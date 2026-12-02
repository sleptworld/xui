//! Nodes placed against another node's on-screen bounds.
//!
//! Anchoring is its own subsystem: it knows nothing about overlays. A Portal is
//! today the only thing that anchors, and it registers its layer here
//! when it commits, but the placement math, the per-frame offsets, and the
//! dependency order between anchors all live here.

use slotmap::SparseSecondaryMap;
use xui_interface::{NodeId, Point};

use crate::anchor::{AnchorPlaced, AnchorPlacement, PlaceHandler};
use crate::ui_runtime::tree::{HostData, HostTree};

/// What an anchored node follows, and where that has put it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Anchor {
    /// The host it is placed against. `None` leaves it where layout put it.
    pub(crate) target: Option<NodeId>,
    pub(crate) placement: AnchorPlacement,
    /// A translation applied at paint and hit-test time; layout never sees
    /// it. The total off the laid-out position, not a per-frame delta.
    pub(crate) offset: Point,
    /// The target's width, when `placement.match_width` asks for it. With
    /// `max_height`, the part of anchoring that reaches layout.
    pub(crate) width: Option<f32>,
    /// The room the window has for it, when `placement.fit_height` asks.
    pub(crate) room: Option<f32>,
    /// The height cap layout has: `room` as it was when it last bound.
    pub(crate) max_height: Option<f32>,
    /// Its target cannot be seen, so neither is it.
    pub(crate) hidden: bool,
    /// Where it was last placed, as `on_place` was told.
    pub(crate) placed: Option<AnchorPlaced>,
    /// Left where it last was: no longer placed, sized or hidden, whatever
    /// becomes of its target. A closing overlay's, whose trigger may be gone.
    pub(crate) frozen: bool,
}

impl Anchor {
    pub(crate) fn new(target: Option<NodeId>, placement: AnchorPlacement) -> Self {
        Self {
            target,
            placement,
            offset: Point::zero(),
            width: None,
            room: None,
            max_height: None,
            hidden: false,
            placed: None,
            frozen: false,
        }
    }
}

/// One anchored node, ready to be placed.
#[derive(Clone, Copy, Debug)]
pub(crate) struct AnchorStep {
    pub(crate) node: NodeId,
    pub(crate) target: Option<NodeId>,
    pub(crate) placement: AnchorPlacement,
}

#[derive(Default)]
pub(crate) struct AnchorSystem {
    anchors: SparseSecondaryMap<NodeId, Anchor>,
    /// Told where a node went: kept apart from `anchors`, since a node keeps
    /// its handler while it is released and anchored again.
    on_place: SparseSecondaryMap<NodeId, PlaceHandler>,
}

impl AnchorSystem {
    pub(crate) fn is_empty(&self) -> bool {
        self.anchors.is_empty()
    }

    pub(crate) fn get(&self, id: NodeId) -> Option<&Anchor> {
        self.anchors.get(id)
    }

    /// Anchors `id` to `target`, or releases it with `None`. Returns whether
    /// that is any different from before.
    ///
    /// Re-anchoring keeps the last offset and width, so a changed placement
    /// moves the node from where it is rather than from its laid-out spot.
    pub(crate) fn set(
        &mut self,
        id: NodeId,
        anchor: Option<(Option<NodeId>, AnchorPlacement)>,
    ) -> bool {
        match anchor {
            Some((target, placement)) => match self.anchors.get_mut(id) {
                Some(existing) => {
                    let before = (existing.target, existing.placement, existing.frozen);
                    (existing.target, existing.placement) = (target, placement);
                    existing.frozen = false;
                    before != (target, placement, false)
                }
                None => {
                    self.anchors.insert(id, Anchor::new(target, placement));
                    true
                }
            },
            None => self.anchors.remove(id).is_some(),
        }
    }

    /// Leaves `id` where it is from now on; see [`Anchor::frozen`]. Anchoring
    /// it again thaws it.
    pub(crate) fn freeze(&mut self, id: NodeId) {
        if let Some(anchor) = self.anchors.get_mut(id) {
            anchor.frozen = true;
            anchor.target = None;
        }
    }

    pub(crate) fn remove(&mut self, id: NodeId) {
        self.anchors.remove(id);
        self.on_place.remove(id);
    }

    /// Records what is told where `id` goes.
    pub(crate) fn set_on_place(&mut self, id: NodeId, handler: Option<PlaceHandler>) {
        match handler {
            Some(handler) => self.on_place.insert(id, handler),
            None => self.on_place.remove(id),
        };
    }

    /// Records where `id` went, and returns its handler if that changed.
    pub(crate) fn set_placed(&mut self, id: NodeId, placed: AnchorPlaced) -> Option<PlaceHandler> {
        let anchor = &mut self.anchors[id];
        if anchor.placed.replace(placed) == Some(placed) {
            return None;
        }
        self.on_place.get(id).cloned()
    }

    /// How far `id` is translated off its laid-out position.
    ///
    /// Asked for every ancestor of every node placed on screen, so the common
    /// case -- nothing anchored at all -- skips the lookup.
    #[inline]
    pub(crate) fn offset(&self, id: NodeId) -> Point {
        if self.anchors.is_empty() {
            return Point::zero();
        }
        self.anchors
            .get(id)
            .map_or(Point::zero(), |anchor| anchor.offset)
    }

    /// Records a new offset. Returns whether it moved by more than float
    /// noise, i.e. whether the paint transform has to follow.
    pub(crate) fn set_offset(&mut self, id: NodeId, offset: Point) -> bool {
        let anchor = &mut self.anchors[id];
        let current = anchor.offset;
        if (offset.x - current.x).abs() < 0.01 && (offset.y - current.y).abs() < 0.01 {
            return false;
        }
        anchor.offset = offset;
        true
    }

    /// Whether `id` is hidden because what it is anchored to is.
    #[inline]
    pub(crate) fn is_hidden(&self, id: NodeId) -> bool {
        !self.anchors.is_empty() && self.anchors.get(id).is_some_and(|anchor| anchor.hidden)
    }

    /// Records whether `id` is hidden. Returns whether it changed.
    pub(crate) fn set_hidden(&mut self, id: NodeId, hidden: bool) -> bool {
        std::mem::replace(&mut self.anchors[id].hidden, hidden) != hidden
    }

    /// Records the matched width and the room there is for the content,
    /// `height` high as laid out. Returns whether what layout has to know
    /// changed.
    ///
    /// The room moves with every scroll of what the target is in, but it
    /// reaches layout only while it binds: while the content is as high as
    /// the cap it has, or as the new one. Content clear of both lays out the
    /// same under either, so a scroll does not lay out again.
    pub(crate) fn set_size_limits(
        &mut self,
        id: NodeId,
        width: Option<f32>,
        room: Option<f32>,
        height: f32,
    ) -> bool {
        let anchor = &mut self.anchors[id];
        anchor.room = room;
        let binds = |cap: Option<f32>| cap.is_some_and(|cap| height >= cap - 0.5);
        let max_height = if binds(anchor.max_height) || binds(room) || room.is_none() {
            room
        } else {
            anchor.max_height
        };
        if (anchor.width, anchor.max_height) == (width, max_height) {
            return false;
        }
        (anchor.width, anchor.max_height) = (width, max_height);
        true
    }

    /// Every anchored node, each after every anchored node its position
    /// depends on, so one pass in this order settles every chain.
    ///
    /// A node's on-screen bounds include every anchored ancestor's offset, and
    /// so do its target's. Both must be placed first:
    ///
    /// - the nearest anchored node strictly above it, and
    /// - the nearest anchored node at or above its target.
    ///
    /// Portal layers sit directly under the overlayer, so for them only the
    /// second can exist today; the first keeps the order right for any node.
    pub(crate) fn placement_order(&self, hosts: &HostTree<HostData>) -> Vec<AnchorStep> {
        let mut visited = SparseSecondaryMap::<NodeId, ()>::new();
        let mut order = Vec::with_capacity(self.anchors.len());
        for id in self.anchors.keys() {
            self.visit(id, hosts, &mut visited, &mut order);
        }
        order
    }

    fn visit(
        &self,
        id: NodeId,
        hosts: &HostTree<HostData>,
        visited: &mut SparseSecondaryMap<NodeId, ()>,
        order: &mut Vec<AnchorStep>,
    ) {
        // Marked on entry. A target is never inside what follows it, so
        // dependencies cannot loop; the mark only stops repeat visits.
        if visited.insert(id, ()).is_some() {
            return;
        }
        let Some(anchor) = self.anchors.get(id) else {
            return;
        };
        // Nothing to place; what follows it reads where it was left.
        if anchor.frozen {
            return;
        }
        // A removed target leaves the node where layout put it.
        let target = anchor.target.filter(|target| hosts.contains_key(*target));
        let dependencies = [
            hosts
                .parent(id)
                .and_then(|parent| self.nearest_anchored(hosts, parent)),
            target.and_then(|target| self.nearest_anchored(hosts, target)),
        ];
        for dependency in dependencies.into_iter().flatten() {
            self.visit(dependency, hosts, visited, order);
        }
        order.push(AnchorStep {
            node: id,
            target,
            placement: anchor.placement,
        });
    }

    fn nearest_anchored(&self, hosts: &HostTree<HostData>, mut id: NodeId) -> Option<NodeId> {
        loop {
            if self.anchors.contains_key(id) {
                return Some(id);
            }
            id = hosts.parent(id)?;
        }
    }
}
