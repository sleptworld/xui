//! The per-frame driver `App` calls, and what it asks before scheduling a frame.

use crate::caps::Registered;
use crate::caps::behavior::SizeObservation;
use crate::core::Size;
use crate::render::FrameView;
use crate::render::damage::DamagePolicy;
use crate::text::TextHost;
use crate::ui_runtime::state::HostWorkFlags;
use crate::ui_runtime::style::style_change_requires_layout;
use crate::ui_runtime::{RenderFrameError, UiRuntime};
use std::time::Duration;
use xui_interface::{NodeId, TextBackend};

impl UiRuntime {
    /// # Preconditions
    /// - `id` is live.
    pub(crate) fn mark_subtree_layout_dirty(&mut self, id: NodeId) {
        let subtree: Vec<_> = self.hosts.subtree(id).collect();
        for node in subtree {
            self.mark_work(node, HostWorkFlags::RELAYOUT);
        }
    }

    /// Publishes the time of the frame about to run. See
    /// [`crate::app::App::begin_frame`].
    pub(crate) fn begin_frame(&mut self, frame: crate::clock::FrameTime) {
        self.frame_time = frame;
    }

    /// The time of the frame in progress.
    pub(crate) fn frame_time(&self) -> crate::clock::FrameTime {
        self.frame_time
    }

    pub(crate) fn tick_style_animations(&mut self, delta: Duration) -> bool {
        if !self.style_system.is_animating() {
            return false;
        }
        self.stats.inheritance_visits = 0;
        // What each node *shows*, before and after: a transition moving under
        // a keyframe animation is only a change where the animation lets it
        // through.
        let before: Vec<_> = self
            .style_system
            .animating_nodes()
            .into_iter()
            .map(|id| (id, self.style_system.effective(id).clone()))
            .collect();
        self.style_system.tick(delta);
        let mut changed = Vec::with_capacity(before.len());
        for (id, before) in before {
            // A transition just moved the base under it.
            self.rebase_keyframes(id, false);
            let after = self.style_system.effective(id);
            let diff = before.diff(after);
            if !diff.is_empty() {
                changed.push((id, diff, style_change_requires_layout(&before, after)));
            }
        }
        for (id, diff, requires_layout) in changed.iter().copied() {
            if diff.intersects(xui_interface::StyleDiffFlags::INHERITED) {
                self.ui_state.mark_inheritance_sync(id, true);
            }
            // Only the sample moved, never a target, so descendants follow
            // through the sampled inheritance sync below rather than a
            // target-style subtree recompute.
            let mut work = HostWorkFlags::from_style_diff(diff);
            if requires_layout {
                self.sync_effective_taffy_style(id);
                self.refresh_taffy_context(id);
                work |= HostWorkFlags::RELAYOUT;
            } else {
                work.remove(HostWorkFlags::RECALC_LAYOUT);
            }
            self.mark_style_moved(id, diff, work);
        }
        self.sync_pending_inheritance();
        !changed.is_empty()
    }

    pub(crate) fn has_running_style_animations(&self) -> bool {
        self.style_system.is_animating()
    }

    /// Settles styles, layout, anchor placement and post-layout widget
    /// preparation (`PreparePaint`) without touching focus or building the
    /// render scene.
    pub(crate) fn update_layout<T: TextBackend>(
        &mut self,
        size: Size<f32>,
        measurer: &mut TextHost<T>,
    ) {
        self.stats.update_visits = 0;
        self.stats.inheritance_visits = 0;
        self.apply_mailbox_dirty();
        // Every queue below may name nodes removed after they were queued;
        // `live` drops those, and nothing past it checks again.
        let state_dirty = self.ui_state.drain_state_change_dirty_list();
        for node_id in self.live(state_dirty) {
            self.recompute_node_state(node_id);
        }

        let style_dirty = self.style_system.drain_dirty();
        for node_id in self.live(style_dirty) {
            self.recompute_node_style(node_id);
        }

        let subtree_dirty = self.style_system.drain_subtree_dirty();
        for node_id in self.live(subtree_dirty) {
            self.recompute_subtree_styles(node_id);
        }

        // Only after every target is settled: a sample is resolved against its
        // parent's effective style, which a later recompute could still move.
        self.sync_pending_inheritance();

        // Recompute layout if needed.
        if self.has_layout_dirty() {
            self.compute_layout(size, measurer);
        }
        self.resolve_anchored_sizes(size, measurer);

        self.ui_state.layout_dirty_list.clear();

        // Publish only completed layout, including anchored width adjustments.
        // Also handles a newly attached observer when geometry stayed cached.
        // These notifications schedule subsequent renders, never run them here.
        self.interaction_system.notify_detached_size_observers();
        for (id, row) in SizeObservation::iter(&self.columns) {
            if let Some(observer) = row.size_observer.as_ref() {
                observer.offer(id, self.layout_tree.node(id).layout.size());
            }
        }
        // Every frame, not only after layout: a scroll moves an anchor without
        // laying anything out.
        self.place_anchored_nodes(size);
        self.rebuild_subtree_dirty(self.root);
        // After style and layout are settled: text slots, canvases, and text
        // surfaces all prepare against final sizes here.
        self.prepare_dirty_paint(measurer);
        self.clear_work_subtree(self.root, !HostWorkFlags::RENDER);
        // Layout can move an offset without anything scrolling -- content
        // shrinking under a scrolled container clamps it -- so controllers are
        // refreshed from the settled tree rather than only on scroll.
        self.publish_all_scroll_metrics();

        // What the pointer is over may be behind an overlay now, or not any more.
        let overlays = self.shown_overlays();
        if overlays != self.shown_overlays {
            self.shown_overlays = overlays;
            self.hover_stale = true;
        }
    }

    /// Repaints dirty hosts and syncs the retained render scene.
    pub(crate) fn update_paint(&mut self) {
        self.rebuild_subtree_dirty(self.root);
        self.repaint_dirty_subtree(self.root);
        self.sync_render_scene();
        self.clear_work_subtree(self.root, HostWorkFlags::RENDER);
    }

    #[cfg(test)]
    pub(crate) fn update_tree<T: TextBackend>(
        &mut self,
        size: Size<f32>,
        measurer: &mut TextHost<T>,
    ) {
        self.update_layout(size, measurer);
        self.reconcile_focus();
        self.update_paint();
    }

    /// Whether the overlays moved what the pointer is over since last asked.
    pub(crate) fn take_hover_stale(&mut self) -> bool {
        std::mem::take(&mut self.hover_stale)
    }

    /// `ids` without those removed since they were queued. The one place a
    /// queued id is checked.
    fn live(&self, mut ids: Vec<NodeId>) -> Vec<NodeId> {
        ids.retain(|id| self.hosts.contains_key(*id));
        ids
    }

    pub(crate) fn prepare_render_frame(
        &mut self,
        policy: DamagePolicy,
    ) -> Result<Option<FrameView<'_>>, RenderFrameError> {
        let viewport = self.layout_tree.node(self.root).layout;
        self.render_system
            .world
            .prepare_frame(&self.hosts, viewport, policy)
    }

    pub(crate) fn damage_viewport(&mut self) {
        self.render_system.world.damage_viewport();
    }

    pub(crate) fn finish_render_frame(&mut self) {
        self.render_system.world.acknowledge_frame();
    }

    pub(crate) fn is_dirty(&self) -> bool {
        !self.mailbox.is_empty()
            // Layout outside a frame -- before an event -- can find the
            // overlays changed, and only a frame settles what that does to
            // hover.
            || self.hover_stale
            || self.interaction_system.focus.has_pending()
            || self.render_system.world.is_dirty()
            || self.is_animating()
            || self.style_system.has_dirty()
            || !self.ui_state.layout_dirty_list.is_empty()
            || !self.hosts[self.root].work.is_empty()
            || !self.hosts[self.root].subtree_work.is_empty()
    }

    /// Whether any node's last `PreparePaint` asked for another frame.
    pub(crate) fn has_nodes_wanting_frame(&self) -> bool {
        !self.nodes_wanting_frame.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn request_next_frame(&mut self, id: NodeId, work: HostWorkFlags) {
        self.nodes_wanting_frame.insert(id, work);
    }

    /// Whether anything wants the next frame for its own sake.
    pub(crate) fn is_animating(&self) -> bool {
        self.window_visible
            && (self.has_running_style_animations()
                || self.has_nodes_wanting_frame()
                || self.tickers.is_running())
    }

    /// The handle `use_ticker` installs into.
    pub(crate) fn tickers_mut(&mut self) -> &mut crate::ticker::TickerRegistry {
        &mut self.tickers
    }

    /// Runs every live ticker once, for this frame.
    pub(crate) fn tick_tickers(&mut self, frame: crate::clock::FrameTime) {
        if !self.window_visible {
            return;
        }
        self.tickers.tick(frame);
    }

    /// Schedules the requested work for every node that asked for another frame.
    pub(crate) fn tick_nodes_wanting_frame(&mut self) {
        if !self.window_visible {
            return;
        }
        let pending: Vec<_> = self
            .nodes_wanting_frame
            .iter()
            .map(|(id, flags)| (id, *flags))
            .collect();
        for (id, flags) in pending {
            self.mark_work(id, flags);
        }
    }

    /// Whether a controller or a handle queued a dirty mark this window has not
    /// taken yet.
    #[cfg(test)]
    pub(crate) fn has_queued_repaints(&self) -> bool {
        self.mailbox.has_dirty()
    }

    pub(crate) fn mailbox(&self) -> crate::mailbox::ControllerMailbox {
        self.mailbox.clone()
    }

    /// Turns dirty marks queued on the window mailbox into host work.
    fn apply_mailbox_dirty(&mut self) {
        if !self.mailbox.has_dirty() {
            return;
        }
        for (id, flags) in self.mailbox.drain_dirty() {
            // Queued by a handle, which can outlive the node it names.
            if self.hosts.contains_key(id) {
                self.request_update(id, flags);
            }
        }
    }
}
