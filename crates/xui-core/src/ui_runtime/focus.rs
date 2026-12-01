//! How focus follows the tree: what a commit or a style takes it from, and
//! where Tab goes on from then.

use super::UiRuntime;
use crate::focus::{FocusLoss, FocusStart};
use xui_interface::{FocusReason, NodeId};

impl UiRuntime {
    /// Takes focus out of the subtree at `id`, which is about to be removed,
    /// and moves the place Tab starts from out of it.
    ///
    /// Called while the subtree is still attached: the ancestors that will
    /// hear of it, and the place it had, are read off the tree here.
    pub(super) fn evict_focus(&mut self, id: NodeId) {
        let inside = |node: NodeId| self.hosts.ancestors(node).any(|it| it == id);
        let focus = &self.interaction_system.focus;
        let focused = focus.focused().filter(|node| inside(*node));
        let place = focused
            .or_else(|| focus.resume_node().filter(|node| inside(*node)))
            .or_else(|| focus.start().map(FocusStart::node).filter(|it| inside(*it)));
        if place.is_none() {
            return;
        }
        let link = self.hosts.link(id);
        let start = match (link.prev_sibling, link.parent) {
            (Some(sibling), _) => Some(FocusStart::After(sibling)),
            (None, Some(parent)) => Some(FocusStart::At(parent)),
            (None, None) => None,
        };
        if let Some(node) = focused {
            self.lose_focus(node, FocusReason::NodeRemoved, start);
        } else {
            self.interaction_system.focus.set_start(start);
        }
    }

    /// Takes focus from the node that has it, if it cannot have it any more.
    pub(super) fn release_lost_focus(&mut self) {
        if let Some(focused) = self.focused_node()
            && !self.is_focusable(focused)
        {
            self.lose_focus(
                focused,
                FocusReason::Disabled,
                Some(FocusStart::At(focused)),
            );
        }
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
