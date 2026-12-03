//! How focus follows the tree: what a commit or a style takes it from, and
//! where Tab goes on from then.

use super::UiRuntime;
use super::overlay::EntryFocus;
use crate::caps::Registered;
use crate::caps::behavior::FocusScoping;
use crate::focus::{FocusLoss, FocusScope, FocusStart};
use crate::overlay::OverlayFocus;
use rustc_hash::{FxHashMap, FxHashSet};
use std::cmp::Ordering;
use xui_interface::{FocusReason, NodeId};

impl UiRuntime {
    /// The trap in force: the topmost visible trap portal, or a node trap
    /// ([`FocusScope::Trap`]) inside it -- or in the document, without one.
    /// Paint order picks the portal, as it does for pointer input and
    /// dismissal; stacking scopes are not focus scopes.
    pub(crate) fn focus_trap(&self) -> Option<NodeId> {
        let layer = self.layer_trap();
        self.node_trap_under(layer).or(layer)
    }

    fn layer_trap(&self) -> Option<NodeId> {
        self.hosts
            .children(self.root_overlayer)
            .rev()
            .find(|layer| self.overlay_focus(*layer) == Some(OverlayFocus::Trap))
    }

    pub(super) fn focus_scope_of(&self, id: NodeId) -> FocusScope {
        FocusScoping::get(&self.columns, id)
            .and_then(|row| row.focus_scope)
            .unwrap_or_default()
    }

    /// Whether node trap `id` can trap: it is attached and rendered.
    fn is_node_trap(&self, id: NodeId) -> bool {
        self.contains(id)
            && self.focus_scope_of(id) == FocusScope::Trap
            && self.hosts.ancestors(id).any(|node| node == self.root)
            && self.is_rendered(id)
    }

    /// The node trap in force within `region` (a trap layer, or the whole
    /// window): the innermost of those in reach, and of unrelated ones the
    /// last in document order.
    fn node_trap_under(&self, region: Option<NodeId>) -> Option<NodeId> {
        let candidates: Vec<NodeId> = FocusScoping::iter(&self.columns)
            .filter(|(_, row)| row.focus_scope == Some(FocusScope::Trap))
            .map(|(id, _)| id)
            .filter(|id| self.is_node_trap(*id) && self.reachable_in(*id, region))
            .collect();
        candidates
            .iter()
            .copied()
            .filter(|id| {
                !candidates
                    .iter()
                    .any(|other| other != id && self.is_within(*other, *id))
            })
            .max_by(|a, b| self.document_order(*a, *b))
    }

    /// The order of two attached hosts in a walk of the host tree.
    fn document_order(&self, a: NodeId, b: NodeId) -> Ordering {
        let path = |node: NodeId| {
            let mut path: Vec<NodeId> = self.hosts.ancestors(node).collect();
            path.reverse();
            path
        };
        let (a, b) = (path(a), path(b));
        let common = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
        match (a.get(common), b.get(common)) {
            (Some(x), Some(y)) if common > 0 => {
                for child in self.children(a[common - 1]) {
                    if child == *x {
                        return Ordering::Less;
                    }
                    if child == *y {
                        return Ordering::Greater;
                    }
                }
                Ordering::Equal
            }
            (None, Some(_)) => Ordering::Less,
            (Some(_), None) => Ordering::Greater,
            _ => Ordering::Equal,
        }
    }

    fn overlay_focus(&self, layer: NodeId) -> Option<OverlayFocus> {
        self.overlay_layer_shown(layer)
            .then(|| self.overlay_system.entry(layer).focus())
    }

    fn is_layer(&self, id: NodeId) -> bool {
        self.hosts.parent(id) == Some(self.root_overlayer)
    }

    /// Ownership is independent of anchoring and stacking. An owner can go
    /// away before its portal, so filter it at this boundary.
    fn focus_owner(&self, layer: NodeId) -> Option<NodeId> {
        let owner = self.overlay_system.entry(layer).owner();
        self.contains(owner).then_some(owner)
    }

    /// `node` and what it is in, root last: its host ancestors, and from a
    /// portal's layer on, those of the host the portal is written under.
    fn logical_ancestors(&self, node: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut cursor = Some(node);
        while let Some(node) = cursor {
            cursor = None;
            for ancestor in self.hosts.ancestors(node) {
                out.push(ancestor);
                if self.is_layer(ancestor) {
                    cursor = self.focus_owner(ancestor);
                    break;
                }
            }
        }
        out
    }

    /// Whether `node` is in `scope`, or in a portal written in it.
    fn logically_within(&self, node: NodeId, scope: NodeId) -> bool {
        self.logical_ancestors(node).contains(&scope)
    }

    /// The innermost scope of kind `kind` that `node` is in, short of `stop`.
    fn scope_around(&self, node: NodeId, kind: FocusScope, stop: Option<NodeId>) -> Option<NodeId> {
        self.logical_ancestors(node)
            .into_iter()
            .take_while(|ancestor| Some(*ancestor) != stop)
            .find(|ancestor| self.focus_scope_of(*ancestor) == kind)
    }

    /// Whether keyboard focus can reach `node`, independently of whether the
    /// widget itself accepts focus. Used by every focus entry point.
    pub(crate) fn is_focus_reachable(&self, node: NodeId) -> bool {
        self.reachable_in(node, self.focus_trap())
    }

    /// Whether `node` is in reach while `trap` -- a trap layer, a node trap,
    /// or none -- is in force.
    fn reachable_in(&self, node: NodeId, trap: Option<NodeId>) -> bool {
        if let Some(trap) = trap
            && self.is_within(node, trap)
        {
            return true;
        }
        match self.overlay_layer_of(node) {
            Some(layer) => self.focus_layer_reachable(layer, trap),
            None => trap.is_none(),
        }
    }

    fn focus_layer_reachable(&self, layer: NodeId, trap: Option<NodeId>) -> bool {
        if Some(layer) == trap {
            return true;
        }
        if self.overlay_focus(layer) != Some(OverlayFocus::Flow) {
            return false;
        }
        let Some(trap) = trap else {
            return true;
        };
        // Flow overlays above a trap portal are reachable, including
        // application tiers. A portal written in what is reachable stays in
        // reach even when an explicit tier stacks it elsewhere.
        if self.is_layer(trap)
            && self
                .hosts
                .children(self.root_overlayer)
                .rev()
                .take_while(|id| *id != trap)
                .any(|id| id == layer)
        {
            return true;
        }
        self.focus_owner(layer)
            .is_some_and(|owner| self.reachable_in(owner, Some(trap)))
    }

    /// The fallback for keys and host commands when nothing has focus.
    /// Application-level shortcut commands still use the command root.
    pub(crate) fn keyboard_target(&self) -> Option<NodeId> {
        self.focused_node().or_else(|| self.focus_trap())
    }

    pub(crate) fn next_focusable(&self, reverse: bool) -> Option<NodeId> {
        let focused = self.focused_node();
        // A focused node that is no tab stop itself (a negative tab index, or
        // focusable only by click) still marks the place Tab goes on from.
        let start = match focused {
            Some(node) => Some(FocusStart::At(node)),
            None => self.focus_manager().start(),
        };
        let anchor = start
            .map(FocusStart::node)
            .filter(|node| self.contains(*node));
        let trap = self.focus_trap();
        // In a `Contain` scope, Tab goes round it.
        let scope = anchor
            .and_then(|node| self.scope_around(node, FocusScope::Contain, trap))
            .or(trap);
        let mut navigation = FocusNavigation::new(self, scope, focused, anchor);
        let mut nodes = Vec::new();
        let mut place = None;
        navigation.append_scope(scope.unwrap_or(self.root), start, &mut nodes, &mut place);
        // Root-owned portals, or portals whose owners went away (or are
        // outside the active trap), follow the reachable document in paint
        // order. A layer is emitted at most once.
        for layer in navigation.layers.clone() {
            navigation.append_scope(layer, start, &mut nodes, &mut place);
        }
        if nodes.is_empty() {
            return None;
        }
        let split = focused
            .and_then(|focused| nodes.iter().position(|id| *id == focused))
            .map(|index| if reverse { index } else { index + 1 })
            .or(place);
        if reverse {
            nodes[..split.unwrap_or(nodes.len())]
                .last()
                .or(nodes.last())
                .copied()
        } else {
            nodes.get(split.unwrap_or(0)).or(nodes.first()).copied()
        }
    }

    /// `node` has focus: every `Once` scope it is in enters at it next time.
    pub(crate) fn remember_scope_focus(&mut self, node: NodeId) {
        let scopes: Vec<NodeId> = self
            .logical_ancestors(node)
            .into_iter()
            .skip(1)
            .filter(|scope| self.focus_scope_of(*scope) == FocusScope::Once)
            .collect();
        for scope in scopes {
            self.interaction_system.focus.remember(scope, node);
        }
    }

    /// Takes focus out of the subtree at `id`, which is about to be removed,
    /// and moves the place Tab starts from out of it.
    ///
    /// Called while the subtree is still attached: the ancestors that will
    /// hear of it, and the place it had, are read off the tree here.
    pub(super) fn evict_focus(&mut self, id: NodeId) {
        let link = self.hosts.link(id);
        let start = match (link.prev_sibling, link.parent) {
            (Some(sibling), _) => Some(FocusStart::After(sibling)),
            (None, Some(parent)) => Some(FocusStart::At(parent)),
            (None, None) => None,
        };
        self.evict_node_traps(id);
        self.evict_focus_to(id, start);
    }

    /// Node traps in the subtree at `id`, which is about to be removed, give
    /// back the focus in them, innermost first, as overlays do.
    fn evict_node_traps(&mut self, id: NodeId) {
        if self.node_traps.is_empty() {
            return;
        }
        let mut within: Vec<NodeId> = self
            .node_traps
            .keys()
            .copied()
            .filter(|scope| self.contains(*scope) && self.is_within(*scope, id))
            .collect();
        within.sort_by_key(|scope| std::cmp::Reverse(self.hosts.ancestors(*scope).count()));
        for scope in within {
            if self.carries_focus(scope) {
                let returns = self.focus_returns(scope);
                self.interaction_system.focus.add_restore(returns);
            }
            self.node_traps.remove(&scope);
        }
    }

    /// Whether focus is in `scope`: the node that has it, the one that will
    /// when the window is active, or one still to be given back from a scope
    /// in it that closed just before.
    fn carries_focus(&self, scope: NodeId) -> bool {
        let focus = &self.interaction_system.focus;
        focus
            .focused()
            .into_iter()
            .chain(focus.resume_node())
            .chain(focus.restore().iter().copied())
            .any(|node| self.contains(node) && self.logically_within(node, scope))
    }

    /// Takes focus out of overlay `layer`, which is about to be unmounted,
    /// and moves the place Tab starts from to where the overlay was opened.
    /// Called while its entry is still there to say where that is.
    ///
    /// Focus in it -- or focus still to be given back from an overlay in it
    /// that closed just before -- goes back where [`Self::focus_returns`]
    /// says, once layout says what can take it ([`Self::give_focus_back`]).
    /// Inner overlays are unmounted first, so their places come first.
    pub(super) fn evict_overlay_focus(&mut self, layer: NodeId) {
        if self.carries_focus(layer) {
            let returns = self.focus_returns(layer);
            self.interaction_system.focus.add_restore(returns);
        }
        let start = self.overlay_return_start(layer);
        self.evict_focus_to(layer, start);
    }

    fn is_within(&self, node: NodeId, ancestor: NodeId) -> bool {
        self.hosts.ancestors(node).any(|it| it == ancestor)
    }

    /// What focus does in scope `scope`: an overlay layer's entry keeps it,
    /// a node trap's is kept here.
    fn scope_state(&self, scope: NodeId) -> Option<&EntryFocus> {
        if self.is_layer(scope) {
            Some(&self.overlay_system.entry(scope).focus_state)
        } else {
            self.node_traps.get(&scope)
        }
    }

    fn scope_state_mut(&mut self, scope: NodeId) -> &mut EntryFocus {
        if self.is_layer(scope) {
            &mut self.overlay_system.entry_mut(scope).focus_state
        } else {
            self.node_traps.entry(scope).or_default()
        }
    }

    /// Where focus leaving scope `scope` (an overlay layer, or a node trap)
    /// as it closes goes, best first: a request its trap kept out,
    /// `restore_focus`, what had focus when it opened. Nothing in the scope.
    fn focus_returns(&self, scope: NodeId) -> Vec<NodeId> {
        let Some(state) = self.scope_state(scope) else {
            return Vec::new();
        };
        [
            state.requested,
            state.restore.as_ref().and_then(|handle| handle.node_id()),
            state.came_from,
        ]
        .into_iter()
        .flatten()
        .filter(|node| self.contains(*node) && !self.logically_within(*node, scope))
        .collect()
    }

    /// Whether overlay `layer` is open for focus: shown, and taking it.
    fn overlay_takes_focus(&self, layer: NodeId) -> bool {
        matches!(
            self.overlay_focus(layer),
            Some(OverlayFocus::Flow | OverlayFocus::Trap)
        )
    }

    /// Reconciles focus against the settled styles, layout and anchor
    /// placement: drains any out-of-band [`FocusHandle::focus`] request, notes
    /// what had focus as scopes open, releases focus from nodes that can no
    /// longer hold it, restores focus from scopes that closed, and gives focus
    /// to a trap that just opened. Queues requests only; [`settle_focus`]
    /// applies them with their events.
    ///
    /// [`FocusHandle::focus`]: crate::focus::FocusHandle::focus
    /// [`settle_focus`]: crate::event_system::settle_focus
    pub(crate) fn reconcile_focus(&mut self) {
        if let Some(node) = self.mailbox.take_focus()
            && self.contains(node)
        {
            self.interaction_system
                .focus
                .request_focus(Some(node), FocusReason::Programmatic);
        }
        let opened = self.open_focus_scopes();
        self.release_lost_focus();
        self.give_focus_back();
        if let Some(trap) = opened {
            self.focus_opened_trap(trap);
        }
    }

    /// Notes what had focus as overlays open, and as one -- or a node trap --
    /// becomes the trap; returns the trap that just did. A node trap that
    /// stopped being one gives back the focus it can no longer hold.
    fn open_focus_scopes(&mut self) -> Option<NodeId> {
        let focus = &self.interaction_system.focus;
        let current = focus.focused().or_else(|| focus.resume_node());
        let trap = self.focus_trap();
        let layers: Vec<NodeId> = self.hosts.children(self.root_overlayer).collect();
        let mut opened = None;
        for layer in layers {
            let policy = self.overlay_focus(layer);
            let takes = matches!(policy, Some(OverlayFocus::Flow | OverlayFocus::Trap));
            let outside = current.filter(|node| !self.logically_within(*node, layer));
            let state = &mut self.overlay_system.entry_mut(layer).focus_state;
            if !takes {
                // Shown again, it opens again.
                state.opened = false;
                state.trapping = false;
                continue;
            }
            if !state.opened {
                state.opened = true;
                state.came_from = outside;
            }
            if policy != Some(OverlayFocus::Trap) {
                state.trapping = false;
            } else if Some(layer) == trap && !state.trapping {
                state.trapping = true;
                // A trap below one that just closed keeps what it noted
                // when it opened: nothing has focus now.
                if outside.is_some() {
                    state.came_from = outside;
                }
                opened = Some(layer);
            }
        }

        // Node traps: removed ones were evicted with their subtree.
        let closed: Vec<NodeId> = self
            .node_traps
            .keys()
            .copied()
            .filter(|scope| !self.is_node_trap(*scope))
            .collect();
        for scope in closed {
            // Hidden with focus in it, it gives focus back; one merely no
            // longer trapping leaves focus where it is.
            let lost = current.is_some_and(|node| {
                self.contains(node)
                    && self.contains(scope)
                    && self.logically_within(node, scope)
                    && !self.is_focusable(node)
            });
            if lost {
                let returns = self.focus_returns(scope);
                self.interaction_system.focus.add_restore(returns);
            }
            self.node_traps.remove(&scope);
        }
        if let Some(scope) = trap.filter(|trap| !self.is_layer(*trap)) {
            let outside = current.filter(|node| !self.logically_within(*node, scope));
            let state = self.node_traps.entry(scope).or_default();
            if !state.trapping {
                state.trapping = true;
                state.opened = true;
                if outside.is_some() {
                    state.came_from = outside;
                }
                opened = Some(scope);
            }
        }
        opened
    }

    /// Gives focus that closing overlays took to the first of their places
    /// that can take it. One that only the active trap keeps out is where
    /// focus goes when that trap closes.
    fn give_focus_back(&mut self) {
        let returns = self.interaction_system.focus.take_restore();
        if returns.is_empty() || self.focused_node().is_some() {
            return;
        }
        // A request made since wins, if it can be honoured.
        if self
            .interaction_system
            .focus
            .requested()
            .is_some_and(|node| self.can_take_focus(node))
        {
            return;
        }
        let trap = self.focus_trap();
        for node in returns {
            if !self.contains(node) || !self.is_focusable(node) {
                continue;
            }
            if self.is_focus_reachable(node) {
                self.interaction_system
                    .focus
                    .request_focus(Some(node), FocusReason::Programmatic);
                return;
            }
            if let Some(trap) = trap {
                let state = self.scope_state_mut(trap);
                if state.requested.is_none() {
                    state.requested = Some(node);
                }
            }
        }
    }

    /// Focuses what trap `scope` starts with, unless focus is in reach of it
    /// already: `initial_focus` (a portal's), its first tab stop, or the
    /// first node in it that takes focus at all. With none, focus is left to
    /// be cleared.
    fn focus_opened_trap(&mut self, scope: NodeId) {
        let focus = &self.interaction_system.focus;
        let current = focus
            .requested()
            .or(focus.focused())
            .or_else(|| (!focus.is_active()).then(|| focus.resume_node()).flatten());
        if current.is_some_and(|node| self.can_take_focus(node)) {
            return;
        }
        let initial = self
            .scope_state(scope)
            .and_then(|state| state.initial.as_ref())
            .and_then(|handle| handle.node_id())
            .filter(|node| self.can_take_focus(*node));
        let target = initial
            .or_else(|| {
                let mut stops = Vec::new();
                FocusNavigation::new(self, Some(scope), None, None)
                    .append_scope(scope, None, &mut stops, &mut None);
                stops.first().copied()
            })
            .or_else(|| {
                self.hosts
                    .subtree(scope)
                    .find(|node| !self.is_layer(*node) && self.is_focusable(*node))
            });
        if let Some(target) = target {
            self.interaction_system
                .focus
                .request_focus(Some(target), FocusReason::Programmatic);
        }
    }

    fn can_take_focus(&self, node: NodeId) -> bool {
        self.contains(node) && self.is_focusable(node) && self.is_focus_reachable(node)
    }

    /// A focus request for `node`, which the active trap keeps out: focus
    /// goes there when the trap closes, instead of where it came from.
    pub(crate) fn defer_focus_past_trap(&mut self, node: NodeId) {
        if let Some(trap) = self.focus_trap() {
            self.scope_state_mut(trap).requested = Some(node);
        }
    }

    /// [`Self::evict_focus`], with the place Tab goes on from given.
    fn evict_focus_to(&mut self, id: NodeId, start: Option<FocusStart>) {
        let inside = |node: NodeId| self.hosts.ancestors(node).any(|it| it == id);
        let focus = &self.interaction_system.focus;
        let focused = focus.focused().filter(|node| inside(*node));
        let place = focused
            .or_else(|| focus.resume_node().filter(|node| inside(*node)))
            .or_else(|| focus.start().map(FocusStart::node).filter(|it| inside(*it)));
        if place.is_none() {
            return;
        }
        if let Some(node) = focused {
            self.lose_focus(node, FocusReason::NodeRemoved, start);
        } else {
            self.interaction_system.focus.set_start(start);
        }
    }

    /// Takes focus from the node that has it, if it cannot have it any more.
    /// Focus in an overlay that stopped taking it (one fading out, or hidden)
    /// goes back where that overlay says.
    fn release_lost_focus(&mut self) {
        let Some(focused) = self.focused_node() else {
            return;
        };
        let closed = self
            .overlay_layer_of(focused)
            .filter(|layer| !self.overlay_takes_focus(*layer));
        if self.is_focusable(focused) && self.is_focus_reachable(focused) {
            return;
        }
        if let Some(layer) = closed {
            let returns = self.focus_returns(layer);
            self.interaction_system.focus.add_restore(returns);
        }
        if !self.is_focusable(focused) && closed.is_none() {
            self.lose_focus(
                focused,
                FocusReason::Disabled,
                Some(FocusStart::At(focused)),
            );
            return;
        }
        // Tab goes on from where the overlay was opened, if that can be
        // reached; otherwise from the trap that keeps focus out.
        let start = self
            .overlay_layer_of(focused)
            .and_then(|layer| self.overlay_return_start(layer))
            .filter(|start| self.is_focus_reachable(start.node()))
            .or_else(|| self.focus_trap().map(FocusStart::At));
        self.lose_focus(focused, FocusReason::Programmatic, start);
    }

    /// Where Tab goes on from once focus leaves overlay `layer`: past the
    /// host that opened it, or else past the one it is written under.
    fn overlay_return_start(&self, layer: NodeId) -> Option<FocusStart> {
        self.overlay_system
            .entry(layer)
            .trigger()
            .filter(|node| self.contains(*node))
            .or_else(|| self.focus_owner(layer))
            .filter(|node| *node != self.root)
            .map(FocusStart::After)
    }

    fn lose_focus(&mut self, node: NodeId, reason: FocusReason, start: Option<FocusStart>) {
        let loss = FocusLoss {
            node,
            path: self.event_path(node),
            reason,
        };
        self.interaction_system.focus.lose(loss, start);
    }
}

/// A scope sorts its own positive tab indices before its ordinary stops.
/// Portals are slots in that order, expanded only *after* sorting: a
/// positive index inside a portal can never jump ahead of its owner.
/// A `Once` scope is one slot too, expanded to a single stop.
enum FocusSlot {
    Node(NodeId),
    Portal(NodeId),
    Once(NodeId),
    Start,
}

struct FocusNavigation<'a> {
    ui: &'a UiRuntime,
    layers: Vec<NodeId>,
    owned: FxHashMap<NodeId, Vec<NodeId>>,
    visited: FxHashSet<NodeId>,
    /// The node that has focus, and the place Tab goes on from.
    focused: Option<NodeId>,
    anchor: Option<NodeId>,
}

impl<'a> FocusNavigation<'a> {
    /// Navigation within `scope` (a trap or a `Contain` scope; the window if
    /// none): the layers in reach of it, by who owns them.
    fn new(
        ui: &'a UiRuntime,
        scope: Option<NodeId>,
        focused: Option<NodeId>,
        anchor: Option<NodeId>,
    ) -> Self {
        let layers: Vec<_> = ui
            .hosts
            .children(ui.root_overlayer)
            .filter(|layer| ui.focus_layer_reachable(*layer, scope))
            .collect();
        let mut owned: FxHashMap<NodeId, Vec<NodeId>> = FxHashMap::default();
        for &layer in &layers {
            if let Some(owner) = ui.focus_owner(layer)
                && owner != ui.root
            {
                owned.entry(owner).or_default().push(layer);
            }
        }
        Self {
            ui,
            layers,
            owned,
            visited: FxHashSet::default(),
            focused,
            anchor,
        }
    }

    fn append_scope(
        &mut self,
        root: NodeId,
        start: Option<FocusStart>,
        out: &mut Vec<NodeId>,
        place: &mut Option<usize>,
    ) {
        if !self.visited.insert(root) {
            return;
        }
        enum Visit {
            Host(NodeId),
            Portal(NodeId),
            End,
        }
        let mut stack = vec![Visit::Host(root)];
        let mut slots = Vec::new();
        let mut document_order = 0;
        while let Some(visit) = stack.pop() {
            let normal = (1, 0, document_order);
            document_order += 1;
            let node = match visit {
                Visit::End => {
                    slots.push((normal, FocusSlot::Start));
                    continue;
                }
                Visit::Portal(layer) => {
                    slots.push((normal, FocusSlot::Portal(layer)));
                    continue;
                }
                Visit::Host(node) => node,
            };
            if node == self.ui.root_overlayer {
                continue;
            }
            if node != root && self.ui.focus_scope_of(node) == FocusScope::Once {
                // The whole subtree, its portals with it, is one slot.
                let at = matches!(start, Some(FocusStart::At(id)) if id == node);
                let after = matches!(start, Some(FocusStart::After(id)) if id == node);
                if at {
                    slots.push((normal, FocusSlot::Start));
                }
                slots.push((normal, FocusSlot::Once(node)));
                if after {
                    slots.push((normal, FocusSlot::Start));
                }
                continue;
            }
            if self.ui.is_sequentially_focusable(node) {
                let index = self.ui.tab_index(node).unwrap_or(0);
                let order = if index > 0 {
                    (0, index, document_order - 1)
                } else {
                    normal
                };
                slots.push((order, FocusSlot::Node(node)));
            }
            match start {
                Some(FocusStart::At(id)) if id == node => {
                    slots.push((normal, FocusSlot::Start));
                }
                Some(FocusStart::After(id)) if id == node => stack.push(Visit::End),
                _ => {}
            }
            if let Some(layers) = self.owned.get(&node) {
                stack.extend(layers.iter().rev().copied().map(Visit::Portal));
            }
            stack.extend(self.ui.children(node).rev().map(Visit::Host));
        }
        slots.sort_by_key(|(order, _)| *order);
        for (_, slot) in slots {
            match slot {
                FocusSlot::Node(node) => out.push(node),
                FocusSlot::Portal(layer) => self.append_scope(layer, start, out, place),
                FocusSlot::Once(scope) => self.append_once(scope, start, out, place),
                FocusSlot::Start => *place = Some(out.len()),
            }
        }
    }

    /// The one stop of `Once` scope `scope`: the focused node if it is one
    /// of its stops; else, with focus elsewhere in it, none -- Tab leaves
    /// it -- and else the node it last had focus at, or its first stop.
    fn append_once(
        &mut self,
        scope: NodeId,
        start: Option<FocusStart>,
        out: &mut Vec<NodeId>,
        place: &mut Option<usize>,
    ) {
        let mut stops = Vec::new();
        self.append_scope(scope, start, &mut stops, &mut None);
        if let Some(focused) = self.focused.filter(|node| stops.contains(node)) {
            out.push(focused);
        } else if self
            .anchor
            .is_some_and(|node| self.ui.logically_within(node, scope))
        {
            *place = Some(out.len());
        } else if let Some(stop) = self
            .ui
            .focus_manager()
            .remembered(scope)
            .filter(|node| stops.contains(node))
            .or_else(|| stops.first().copied())
        {
            out.push(stop);
        }
    }
}
