//! Scheduling work on hosts and summarizing it up the tree.

use crate::ui_runtime::UiRuntime;
use crate::ui_runtime::state::HostWorkFlags;
use crate::widgets::roles::EnvDeps;
use xui_interface::{NodeId, StyleDiffFlags};

impl UiRuntime {
    /// Marks `work` on every live node whose `PreparePaint` role depends on any
    /// input in `deps`.
    pub(super) fn mark_env_dirty(&mut self, deps: EnvDeps, work: HostWorkFlags) {
        if self.env_nodes.is_empty() {
            return;
        }
        let targets: Vec<_> = self
            .env_nodes
            .iter()
            .filter_map(|(id, node_deps)| node_deps.intersects(deps).then_some(id))
            .collect();
        for id in targets {
            self.mark_work(id, work);
        }
    }

    /// Schedules `work` for a move in `id`'s effective style.
    ///
    /// Any `PreparePaint` node prepares again too: an inherited value from an
    /// ancestor or a transition's sample never marks the node's own
    /// `RECALC_STYLE`, while its text layout or painter reads the effective
    /// style.
    ///
    /// # Preconditions
    /// - `id` is live.
    pub(super) fn mark_style_moved(
        &mut self,
        id: NodeId,
        diff: StyleDiffFlags,
        mut work: HostWorkFlags,
    ) {
        self.drawn_set_moved |= diff.intersects(StyleDiffFlags::VISIBILITY);
        if self.hosts[id].prepares_paint {
            work |= HostWorkFlags::PREPARE_PAINT;
        }
        self.mark_work(id, work);
    }

    /// Schedules `flags` on `id` and summarizes them up its ancestors.
    ///
    /// Only work not already scheduled is queued, so marking the same node
    /// twice in a frame is a flag test.
    ///
    /// # Preconditions
    /// - `id` is live.
    pub(super) fn mark_work(&mut self, id: NodeId, mut flags: HostWorkFlags) {
        const PREPARE_TRIGGERS: HostWorkFlags = HostWorkFlags::RECALC_STYLE
            .union(HostWorkFlags::RECALC_LAYOUT)
            .union(HostWorkFlags::SYNC_TREE);

        let node = &mut self.hosts[id];
        if node.prepares_paint && flags.intersects(PREPARE_TRIGGERS) {
            flags |= HostWorkFlags::PREPARE_PAINT;
        }
        let newly_added = flags & !node.work;
        if newly_added.is_empty() {
            return;
        }
        node.work |= flags;

        if newly_added.intersects(HostWorkFlags::RECALC_LAYOUT | HostWorkFlags::SYNC_TREE) {
            // Host dirtiness alone is not enough: Taffy keeps intrinsic and
            // final layout entries per node. A resize must invalidate the
            // affected Taffy node too, otherwise a min-content text probe can
            // survive as the child's apparent final layout.
            self.layout_tree.invalidate(&self.hosts, id);
            self.ui_state.mark_layout_dirty(id);
        }

        if newly_added.intersects(HostWorkFlags::RECALC_STYLE_SUBTREE) {
            self.style_system.mark_subtree_dirty(id);
        }

        if newly_added.intersects(HostWorkFlags::RECALC_STYLE) {
            self.style_system.mark_dirty(id);
        }

        if newly_added.intersects(HostWorkFlags::SYNC_STATE_CHANGE) {
            self.ui_state.mark_state_change_dirty(id);
        }

        let mut current = id;
        let mut remaining = newly_added;

        while let Some(parent) = self.hosts.parent(current) {
            let new_for_parent = remaining & !self.hosts[parent].subtree_work;
            self.hosts[parent].subtree_work |= remaining;
            if new_for_parent.is_empty() {
                break;
            }
            remaining = new_for_parent;
            current = parent;
        }
    }

    pub(super) fn clear_work_subtree(&mut self, id: NodeId, flags: HostWorkFlags) -> HostWorkFlags {
        let current = self.hosts[id].work | self.hosts[id].subtree_work;
        if !current.intersects(flags) {
            return current;
        }
        let mut subtree_work = HostWorkFlags::empty();
        let mut cursor = self.hosts.link(id).first_child;
        while let Some(child) = cursor {
            cursor = self.hosts.link(child).next_sibling;
            // A child with nothing to clear still contributes its residual
            // work to this node's subtree summary, exactly as the recursive
            // early return used to.
            let child_work = self.hosts[child].work | self.hosts[child].subtree_work;
            if !child_work.intersects(flags) {
                subtree_work |= child_work;
                continue;
            }
            subtree_work |= self.clear_work_subtree(child, flags);
        }

        let node = &mut self.hosts[id];
        node.work.remove(flags);
        node.subtree_work = subtree_work;
        node.work | node.subtree_work
    }

    pub(super) fn rebuild_subtree_dirty(&mut self, id: NodeId) -> HostWorkFlags {
        if self.hosts[id].work.is_empty() && self.hosts[id].subtree_work.is_empty() {
            return HostWorkFlags::empty();
        }
        let mut subtree_work = HostWorkFlags::empty();
        let mut cursor = self.hosts.link(id).first_child;
        while let Some(child) = cursor {
            cursor = self.hosts.link(child).next_sibling;
            if self.hosts[child].work.is_empty() && self.hosts[child].subtree_work.is_empty() {
                continue;
            }
            subtree_work |= self.rebuild_subtree_dirty(child);
        }

        let node = &mut self.hosts[id];
        node.subtree_work = subtree_work;
        node.work | node.subtree_work
    }
}
