//! Per-window controller mailbox: the direct out-of-band channel widget
//! handles (`CanvasController`, `TextSurfaceHandle`, `ScrollController`) use
//! to reach their mounted host nodes without rebuilding any component.

use std::cell::RefCell;
use std::rc::Rc;

use xui_interface::{NodeId, WidgetUpdateFlags};

use crate::scroll::ScrollRequest;

#[derive(Default)]
struct MailboxInner {
    dirty: Vec<(NodeId, WidgetUpdateFlags)>,
    scrolls: Vec<(NodeId, ScrollRequest)>,
    /// The node a `FocusHandle::focus` asked for last.
    focus: Option<NodeId>,
    wake: Option<Rc<dyn Fn()>>,
}

/// One window's mailbox of dirty marks and programmatic scroll requests queued
/// by external widget handles and controllers.
#[derive(Clone, Default)]
pub(crate) struct ControllerMailbox {
    inner: Rc<RefCell<MailboxInner>>,
}

impl ControllerMailbox {
    /// Whether the two handles point at the same window's mailbox.
    pub(crate) fn same_mailbox(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.inner, &other.inner)
    }

    pub(crate) fn set_wake(&self, wake: Rc<dyn Fn()>) {
        self.inner.borrow_mut().wake = Some(wake);
    }

    pub(crate) fn is_empty(&self) -> bool {
        let inner = self.inner.borrow();
        inner.dirty.is_empty() && inner.scrolls.is_empty() && inner.focus.is_none()
    }

    pub(crate) fn has_dirty(&self) -> bool {
        !self.inner.borrow().dirty.is_empty()
    }

    pub(crate) fn has_scrolls(&self) -> bool {
        !self.inner.borrow().scrolls.is_empty()
    }

    pub(crate) fn drain_dirty(&self) -> Vec<(NodeId, WidgetUpdateFlags)> {
        std::mem::take(&mut self.inner.borrow_mut().dirty)
    }

    pub(crate) fn drain_scrolls(&self) -> Vec<(NodeId, ScrollRequest)> {
        std::mem::take(&mut self.inner.borrow_mut().scrolls)
    }

    pub(crate) fn push_dirty(&self, node: NodeId, flags: WidgetUpdateFlags) {
        let wake = {
            let mut inner = self.inner.borrow_mut();
            inner.dirty.push((node, flags));
            inner.wake.clone()
        };
        if let Some(wake) = wake {
            wake();
        }
    }

    pub(crate) fn take_focus(&self) -> Option<NodeId> {
        self.inner.borrow_mut().focus.take()
    }

    pub(crate) fn push_focus(&self, node: NodeId) {
        let wake = {
            let mut inner = self.inner.borrow_mut();
            inner.focus = Some(node);
            inner.wake.clone()
        };
        if let Some(wake) = wake {
            wake();
        }
    }

    pub(crate) fn push_scroll(&self, node: NodeId, request: ScrollRequest) {
        let wake = {
            let mut inner = self.inner.borrow_mut();
            inner.scrolls.push((node, request));
            inner.wake.clone()
        };
        if let Some(wake) = wake {
            wake();
        }
    }
}

/// The mounted nodes a shared handle marks dirty, each paired with the mailbox
/// of the window that owns it.
///
/// Every window drains its own mailbox and drops ids belonging to other
/// windows, so a handle presented in two windows sends each node to its own.
#[derive(Clone, Default)]
pub(crate) struct MailboxBindings(Vec<(NodeId, ControllerMailbox)>);

impl MailboxBindings {
    pub(crate) fn bind(&mut self, id: NodeId, mailbox: ControllerMailbox) {
        let bound = self
            .0
            .iter()
            .any(|(node, existing)| *node == id && existing.same_mailbox(&mailbox));
        if !bound {
            self.0.push((id, mailbox));
        }
    }

    pub(crate) fn unbind(&mut self, id: NodeId, mailbox: &ControllerMailbox) {
        self.0
            .retain(|(node, existing)| !(*node == id && existing.same_mailbox(mailbox)));
    }

    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    /// Marks `flags` on every bound node in its own window.
    ///
    /// Takes `self` by value: waking the host may re-enter the handle that
    /// holds the bindings.
    pub(crate) fn push_dirty_all(self, flags: WidgetUpdateFlags) {
        for (id, mailbox) in self.0 {
            mailbox.push_dirty(id, flags);
        }
    }
}
