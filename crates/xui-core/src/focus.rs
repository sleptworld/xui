use std::cell::{Cell, RefCell};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use crate::ui_runtime::EventPath;
use xui_interface::{FocusReason, NodeId};

/// What a node does to keyboard focus within its subtree; set with the
/// `focus_scope` attribute. A portal is a scope of its own already
/// ([`crate::overlay::OverlayFocus`]); this makes any node one.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FocusScope {
    /// No scope: its subtree is part of the one around it.
    #[default]
    None,
    /// Tab and Shift+Tab wrap around inside it while focus is in it. Focus
    /// may still leave by pointer or by request.
    Contain,
    /// One tab stop for the whole subtree: Tab enters at the node that last
    /// had focus in it, else at its first stop, and the next Tab leaves it.
    /// Moving within it (arrow keys) is the component's.
    Once,
    /// A trap, as a modal portal is one: while it is rendered and the
    /// innermost, latest one, Tab, requests and keys stay inside it; it takes
    /// focus when it starts trapping and gives it back when it stops (it is
    /// removed or hidden). A modal portal opening over it takes precedence.
    Trap,
}

/// A stable handle that follows a host node across component rebuilds.
///
/// Attach it with `widget.focus_handle(handle.clone())`, then call
/// [`FocusHandle::request_focus`] from an event handler, or
/// [`FocusHandle::focus`] from anywhere else, to focus that widget.
#[derive(Clone, Default)]
pub struct FocusHandle {
    inner: Rc<FocusHandleState>,
}

#[derive(Default)]
struct FocusHandleState {
    node: Cell<Option<NodeId>>,
    /// The bound node's window's, through which [`FocusHandle::focus`] asks.
    mailbox: RefCell<Option<crate::mailbox::ControllerMailbox>>,
}

impl FocusHandle {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn node_id(&self) -> Option<NodeId> {
        self.inner.node.get()
    }

    pub fn is_bound(&self) -> bool {
        self.node_id().is_some()
    }

    /// Queues focus for the node currently bound to this handle.
    ///
    /// Returns `false` when the widget has not mounted or has been removed.
    pub fn request_focus(&self, cx: &mut crate::event_system::EventContext<'_>) -> bool {
        let Some(node) = self.node_id() else {
            return false;
        };
        cx.request_focus_node(node);
        true
    }

    /// Focuses the bound node once layout is up to date: from an effect, a
    /// timer, the answer to a request -- anywhere without an event context.
    /// Wakes the window; the last call before its next frame wins, and a
    /// request made in an event handler after it wins over it. Returns
    /// `false` when nothing is bound.
    pub fn focus(&self) -> bool {
        let Some(node) = self.node_id() else {
            return false;
        };
        // Release the borrow before pushing: the wake callback is foreign code.
        let Some(mailbox) = self.inner.mailbox.borrow().clone() else {
            return false;
        };
        mailbox.push_focus(node);
        true
    }

    pub(crate) fn bind(&self, node: NodeId, mailbox: Option<crate::mailbox::ControllerMailbox>) {
        self.inner.node.set(Some(node));
        *self.inner.mailbox.borrow_mut() = mailbox;
    }

    pub(crate) fn unbind(&self, node: NodeId) {
        if self.inner.node.get() == Some(node) {
            self.inner.node.set(None);
            *self.inner.mailbox.borrow_mut() = None;
        }
    }
}

impl fmt::Debug for FocusHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FocusHandle")
            .field("node", &self.node_id())
            .finish()
    }
}

impl PartialEq for FocusHandle {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.inner, &other.inner)
    }
}

impl Eq for FocusHandle {}

impl Hash for FocusHandle {
    fn hash<H: Hasher>(&self, state: &mut H) {
        Rc::as_ptr(&self.inner).hash(state);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FocusRequest {
    pub target: Option<NodeId>,
    pub reason: FocusReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FocusTransition {
    pub old: Option<NodeId>,
    pub new: Option<NodeId>,
    pub reason: FocusReason,
}

/// Focus taken from a node by the tree rather than by a request: it was
/// removed, disabled or hidden. The node has lost it already; what is left is
/// to say so, once events can be dispatched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FocusLoss {
    pub node: NodeId,
    /// From the root to `node`, as it was then.
    pub path: EventPath,
    pub reason: FocusReason,
}

/// The place in the tree Tab goes on from while nothing has focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FocusStart {
    /// Past a node and everything under it.
    After(NodeId),
    /// At a node, before its children.
    At(NodeId),
}

impl FocusStart {
    pub fn node(self) -> NodeId {
        match self {
            Self::After(node) | Self::At(node) => node,
        }
    }
}

/// The focus a window that is not active gets when it is again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FocusResume {
    pub node: NodeId,
    pub focus_visible: bool,
}

/// A window's focus: the node that has it while the window is active, and the
/// one that will have it again (`resume`) while it is not.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FocusManager {
    focused: Option<NodeId>,
    pending: Option<FocusRequest>,
    losses: Vec<FocusLoss>,
    start: Option<FocusStart>,
    /// A window is taken to be active until told it is not.
    inactive: bool,
    resume: Option<FocusResume>,
    /// Where focus taken by overlays that closed may go back to, best first;
    /// see `UiRuntime::give_focus_back`. Nodes in it may be gone since.
    restore: Vec<NodeId>,
    /// The node that last had focus in each `FocusScope::Once` scope, which
    /// Tab enters it at.
    remembered: rustc_hash::FxHashMap<NodeId, NodeId>,
}

impl FocusManager {
    pub fn focused(&self) -> Option<NodeId> {
        self.focused
    }

    pub(crate) fn request_focus(&mut self, target: Option<NodeId>, reason: FocusReason) {
        self.pending = Some(FocusRequest { target, reason });
    }

    pub(crate) fn take_request(&mut self) -> Option<FocusRequest> {
        self.pending.take()
    }

    pub(crate) fn has_pending(&self) -> bool {
        self.pending.is_some() || !self.losses.is_empty() || !self.restore.is_empty()
    }

    /// The node the request waiting to be applied would focus.
    pub(crate) fn requested(&self) -> Option<NodeId> {
        self.pending.and_then(|request| request.target)
    }

    pub(crate) fn add_restore(&mut self, nodes: impl IntoIterator<Item = NodeId>) {
        self.restore.extend(nodes);
    }

    pub(crate) fn restore(&self) -> &[NodeId] {
        &self.restore
    }

    pub(crate) fn remember(&mut self, scope: NodeId, node: NodeId) {
        self.remembered.insert(scope, node);
    }

    pub(crate) fn remembered(&self, scope: NodeId) -> Option<NodeId> {
        self.remembered.get(&scope).copied()
    }

    pub(crate) fn take_restore(&mut self) -> Vec<NodeId> {
        std::mem::take(&mut self.restore)
    }

    pub(crate) fn commit(
        &mut self,
        target: Option<NodeId>,
        reason: FocusReason,
    ) -> Option<FocusTransition> {
        if self.focused == target {
            return None;
        }
        let transition = FocusTransition {
            old: self.focused,
            new: target,
            reason,
        };
        self.focused = target;
        Some(transition)
    }

    pub(crate) fn lose(&mut self, loss: FocusLoss, start: Option<FocusStart>) {
        debug_assert_eq!(self.focused, Some(loss.node));
        self.focused = None;
        self.start = start;
        self.losses.push(loss);
    }

    pub(crate) fn take_losses(&mut self) -> Vec<FocusLoss> {
        std::mem::take(&mut self.losses)
    }

    pub(crate) fn start(&self) -> Option<FocusStart> {
        self.start
    }

    pub(crate) fn set_start(&mut self, start: Option<FocusStart>) {
        self.start = start;
    }

    pub(crate) fn is_active(&self) -> bool {
        !self.inactive
    }

    /// The window is not active any more; `resume` is what had focus.
    pub(crate) fn deactivate(&mut self, resume: Option<FocusResume>) {
        self.inactive = true;
        self.resume = resume;
    }

    /// The window is active: the focus to give back, if there is one.
    pub(crate) fn activate(&mut self) -> Option<FocusResume> {
        self.inactive = false;
        self.resume.take()
    }

    pub(crate) fn set_resume(&mut self, resume: Option<FocusResume>) {
        self.resume = resume;
    }

    pub(crate) fn resume_node(&self) -> Option<NodeId> {
        self.resume.map(|resume| resume.node)
    }

    pub(crate) fn clear_node(&mut self, node: NodeId) {
        if !self.remembered.is_empty() {
            self.remembered
                .retain(|scope, remembered| *scope != node && *remembered != node);
        }
        if self.resume_node() == Some(node) {
            self.resume = None;
        }
        // `evict_focus` moved it off everything being removed, unless what is
        // removed was not attached to begin with.
        if self.start.is_some_and(|start| start.node() == node) {
            self.start = None;
        }
        if self.focused == Some(node) {
            self.focused = None;
        }
        if self
            .pending
            .is_some_and(|request| request.target == Some(node))
        {
            self.pending = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use slotmap::KeyData;

    fn node(value: u64) -> NodeId {
        NodeId::from(KeyData::from_ffi(value))
    }

    #[test]
    fn commit_is_atomic_and_idempotent() {
        let mut manager = FocusManager::default();
        let first = node(1);
        let transition = manager
            .commit(Some(first), FocusReason::Programmatic)
            .unwrap();
        assert_eq!((transition.old, transition.new), (None, Some(first)));
        assert_eq!(manager.focused(), Some(first));
        assert!(manager.commit(Some(first), FocusReason::Keyboard).is_none());
    }

    #[test]
    fn latest_request_wins_and_removal_clears_state() {
        let mut manager = FocusManager::default();
        let first = node(1);
        let second = node(2);
        manager.request_focus(Some(first), FocusReason::Programmatic);
        manager.request_focus(Some(second), FocusReason::Programmatic);
        assert_eq!(manager.take_request().unwrap().target, Some(second));
        manager.commit(Some(second), FocusReason::Programmatic);
        manager.clear_node(second);
        assert_eq!(manager.focused(), None);
    }

    #[test]
    fn focus_handle_only_unbinds_its_current_node() {
        let handle = FocusHandle::new();
        let first = node(1);
        let second = node(2);
        handle.bind(first, None);
        handle.bind(second, None);
        handle.unbind(first);
        assert_eq!(handle.node_id(), Some(second));
        handle.unbind(second);
        assert!(!handle.is_bound());
    }
}
