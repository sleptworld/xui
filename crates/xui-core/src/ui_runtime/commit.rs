//! Fiber commit: the one door through which the host tree changes shape.

use crate::anchor::AnchorPlacement;
use crate::caps::Columns;
use crate::layout::{ParentLayout, taffy_style_for_widget};
use crate::overlay::{
    OverlayEntryId, OverlayEntryOptions, OverlayModelError, OverlayScopeId, OverlayTier,
};
use crate::ui_runtime::interaction::InteractionSystem;
use crate::ui_runtime::layout::{LayoutTree, WidgetContext};
use crate::ui_runtime::render::RenderSystem;
use crate::ui_runtime::state::{HostWorkFlags, UiState};
use crate::ui_runtime::style::StyleSystem;
use crate::ui_runtime::tree::{HostData, HostTree, NodeAlloc};
use crate::ui_runtime::{FrameStats, UiRuntime};
use crate::widgets::{ErasedDraft, WidgetI, WidgetType};
use taffy::prelude as tf;
use xui_interface::{ComputedStyle, NodeId, NodeLifecycleEvent, Theme, WidgetState};

impl UiRuntime {
    /// A runtime whose node ids are tagged 0: one window, or no window at all.
    pub(crate) fn new() -> Self {
        Self::with_node_ids(NodeAlloc::new(0, 0))
    }

    /// Where the tree's node ids come from: its window's tag, and how far
    /// its generations have gone.
    pub(crate) fn node_ids(&self) -> &NodeAlloc {
        self.hosts.ids()
    }

    /// A runtime taking node ids from `ids`, which tag them with its window.
    /// See [`NodeAlloc`].
    pub(crate) fn with_node_ids(ids: NodeAlloc) -> Self {
        let mut layout_tree = LayoutTree::new();

        // Default Theme
        let theme = Theme::default();
        let default_style = ComputedStyle::initial(&theme);
        let mut columns = Columns::default();
        let mut interaction_system = InteractionSystem::new();
        let mailbox = crate::mailbox::ControllerMailbox::default();
        let mut hosts = HostTree::with_ids(ids);
        let root = hosts.insert_with_key(|id| {
            let draft = Box::new(crate::widgets::root_widget());
            let (widget, _) = draft.mount(
                id,
                &mut columns,
                &mut interaction_system.commit_cx(&mailbox),
            );
            HostData::new(None, WidgetI::new(widget))
        });
        let root_computed_style = columns.compute_style(
            root,
            hosts[root].caps,
            WidgetState::empty(),
            &default_style,
            &default_style,
            &theme,
        );
        // The root has no parent; block flow is the neutral choice and the
        // root sizes itself to the viewport regardless.
        let root_taffy_style = taffy_style_for_widget(
            &hosts[root].widget,
            ParentLayout::Block,
            &root_computed_style,
        );
        layout_tree.create(root, root_taffy_style, None);

        let mut style_system = StyleSystem::new(default_style);
        style_system.create(root, root_computed_style, true);

        // Create Self
        let mut arena = Self {
            hosts,
            layout_tree,
            root,
            root_overlayer: root,
            node_lifecycle_events: Vec::new(),
            interaction_system,
            columns,
            env_nodes: slotmap::SparseSecondaryMap::new(),
            text_font_context: None,
            nodes_wanting_frame: slotmap::SparseSecondaryMap::new(),
            drawn_set_moved: false,
            shown_overlays: Vec::new(),
            hover_stale: false,
            window_visible: true,
            frame_time: crate::clock::FrameTime::ZERO,
            mailbox,
            tickers: crate::ticker::TickerRegistry::default(),
            wakes: slotmap::SparseSecondaryMap::new(),
            scale_factor: 1.0,
            gpu_context: None,
            platform: crate::platform::PlatformHandle::default(),
            raw_event_listeners: 0,
            theme: std::rc::Rc::new(theme),
            stats: FrameStats::default(),
            style_system,
            anchor_system: Default::default(),
            overlay_system: crate::overlay::OverlaySystem::new(),
            ui_state: UiState::default(),
            render_system: RenderSystem::new(root),
        };

        // The runtime owns exactly one overlayer. Application hosts are always
        // inserted before it so this remains the final paint branch.
        let root_overlayer = arena.create_node(Box::new(crate::widgets::root_overlayer_widget()));
        arena.root_overlayer = root_overlayer;
        arena.attach(root, root_overlayer, None);
        arena.node_lifecycle_events.clear();

        arena.mark_work(root, HostWorkFlags::MOUNT);
        arena
    }

    pub fn root(&self) -> NodeId {
        self.root
    }

    /// The runtime-owned visual parent for Portal-mounted overlay entries.
    pub(crate) fn root_overlayer(&self) -> NodeId {
        self.root_overlayer
    }

    /// Mounts an overlay written under `owner`: an entry, and the layer its
    /// content goes under. In `tier`, if it has one; else stacked with the
    /// overlay `owner` is in, if it is in one.
    pub(crate) fn mount_overlay(
        &mut self,
        tier: Option<OverlayTier>,
        owner: NodeId,
        options: OverlayEntryOptions,
    ) -> Result<(OverlayEntryId, NodeId), OverlayModelError> {
        let scope = match tier {
            Some(tier) => Some(self.tier_scope(tier)),
            None => self
                .overlay_layer_of(owner)
                .and_then(|layer| self.scope_within(layer)),
        };
        let layer = self.create_node(Box::new(crate::widgets::overlay_layer_widget()));
        match self.mount_overlay_entry(layer, scope, options) {
            Ok(entry) => Ok((entry, layer)),
            Err(error) => {
                self.remove_subtree(layer);
                Err(error)
            }
        }
    }

    fn tier_scope(&mut self, tier: OverlayTier) -> OverlayScopeId {
        self.overlay_system.tier_scope(tier)
    }

    /// The scope of what is written in overlay layer `layer`.
    fn scope_within(&mut self, layer: NodeId) -> Option<OverlayScopeId> {
        let entry = self.overlay_system.entry_for_layer(layer)?;
        self.overlay_system.nested_scope(entry).ok()
    }

    fn mount_overlay_entry(
        &mut self,
        layer: NodeId,
        scope: Option<OverlayScopeId>,
        options: OverlayEntryOptions,
    ) -> Result<OverlayEntryId, OverlayModelError> {
        let overlays = &mut self.overlay_system;
        let scope = scope.unwrap_or_else(|| overlays.root_scope());
        let entry = overlays.insert_entry(scope, layer, options)?;
        self.sync_overlayer_children();
        Ok(entry)
    }

    pub(crate) fn update_overlay_entry(
        &mut self,
        entry: OverlayEntryId,
        options: OverlayEntryOptions,
    ) -> Result<(), OverlayModelError> {
        self.overlay_system.update_entry_options(entry, options)?;
        // What it does to input may be all that changed: the next layout
        // finds that out and owes the frame that settles hover.
        self.sync_overlayer_children();
        Ok(())
    }

    /// Unmounts what [`Self::mount_overlay`] mounted: the entry, and its layer
    /// with the content in it. Overlays stacked in it go along, layers and
    /// all; their owners are expected to have unmounted them first.
    pub(crate) fn unmount_overlay(
        &mut self,
        entry: OverlayEntryId,
    ) -> Result<(), OverlayModelError> {
        let layers = self.overlay_system.remove_entry(entry)?;
        if layers.len() > 1 {
            crate::diagnostics::report(
                file!(),
                line!(),
                format_args!(
                    "unmount_overlay: {} overlays were still stacked in {entry:?}",
                    layers.len() - 1
                ),
            );
        }
        self.sync_overlayer_children();
        for layer in layers {
            self.remove_subtree(layer);
        }
        Ok(())
    }

    /// Starts closing `entry`: it stays painted, where it is, while its
    /// content plays its way out, but input passes it by and focus leaves it.
    /// [`Self::unmount_overlay`] ends it.
    pub(crate) fn close_overlay(&mut self, entry: OverlayEntryId) -> Result<(), OverlayModelError> {
        self.overlay_system.close_entry(entry)?;
        let layer = self
            .overlay_system
            .entry(entry)
            .expect("entry was closed")
            .layer();
        // Its trigger may go before it does.
        self.anchor_system.freeze(layer);
        self.release_lost_focus();
        Ok(())
    }

    /// Records the host that opened `entry`; see [`OverlayEntry::trigger`].
    ///
    /// [`OverlayEntry::trigger`]: crate::overlay::OverlayEntry::trigger
    pub(crate) fn set_overlay_entry_trigger(
        &mut self,
        entry: OverlayEntryId,
        trigger: Option<NodeId>,
    ) -> Result<(), OverlayModelError> {
        self.overlay_system.set_entry_trigger(entry, trigger)
    }

    /// Records the handler that closes an entry; see [`DismissReason`].
    ///
    /// [`DismissReason`]: crate::overlay::DismissReason
    pub(crate) fn set_overlay_entry_dismiss(
        &mut self,
        entry: OverlayEntryId,
        on_dismiss: Option<crate::overlay::DismissHandler>,
    ) -> Result<(), OverlayModelError> {
        self.overlay_system.set_entry_dismiss(entry, on_dismiss)
    }

    /// Places what is in `node` against `target` every frame, or releases it
    /// with `None`. A `None` target keeps the content anchored -- out of flow
    /// -- but where layout put it.
    pub(crate) fn set_anchor(
        &mut self,
        node: NodeId,
        anchor: Option<(Option<NodeId>, AnchorPlacement)>,
    ) {
        if !self.anchor_system.set(node, anchor) {
            return;
        }
        // Anchored content is always out of flow, and drawn at the offset of
        // what it is in; joining, leaving or going elsewhere changes both.
        if self.style_system.initialized(node) {
            self.mark_work(
                node,
                HostWorkFlags::SYNC_TRANSFORM
                    | HostWorkFlags::SYNC_RENDER
                    | HostWorkFlags::RECALC_LAYOUT,
            );
        }
        self.sync_anchored_content(node);
    }

    /// Records what is told where anchored `node` goes; see
    /// [`crate::anchor::AnchorPlaced`].
    pub(crate) fn set_anchor_on_place(
        &mut self,
        node: NodeId,
        handler: Option<crate::anchor::PlaceHandler>,
    ) {
        self.anchor_system.set_on_place(node, handler);
    }

    /// Mounts `draft` as a new, unattached host: its rows go into the
    /// columns, its own data into the host tree.
    pub(crate) fn create_node(&mut self, draft: Box<dyn ErasedDraft>) -> NodeId {
        let key = draft.key().cloned();
        let columns = &mut self.columns;
        let mut cx = self.interaction_system.commit_cx(&self.mailbox);
        let id = self.hosts.insert_with_key(|id| {
            let (widget, _) = draft.mount(id, columns, &mut cx);
            HostData::new(key, WidgetI::new(widget))
        });
        let (reads_raw_events, prepares_paint, env_deps, context) = {
            let host = &self.hosts[id];
            host.widget.bind_host(id, &mut cx);
            (
                host.reads_raw_events,
                host.prepares_paint,
                host.widget.env_deps(),
                taffy_context(id, host),
            )
        };
        if reads_raw_events {
            self.raw_event_listeners += 1;
        }
        if !env_deps.is_empty() {
            self.env_nodes.insert(id, env_deps);
        }
        self.style_system
            .create(id, self.style_system.default_style().clone(), false);
        self.layout_tree.create(id, tf::Style::default(), context);
        self.render_system.world.create_node(id);
        self.node_lifecycle_events
            .push(NodeLifecycleEvent::Created(id));

        let mut work = HostWorkFlags::MOUNT;
        if prepares_paint {
            work |= HostWorkFlags::PREPARE_PAINT;
        }
        self.mark_work(id, work);
        id
    }

    /// Places `child` under `parent`, before `before` or last, moving it from
    /// wherever it was. The one way the fiber commit attaches or moves a host.
    ///
    /// A `before` that is not a child of `parent` places `child` last: the
    /// reconciler's next-sibling search can land on a host a Portal moved
    /// under the overlayer.
    ///
    /// # Preconditions
    /// - `parent`, `child` and `before` are live, and `child` is neither the
    ///   root, the root overlayer, nor `before`.
    pub(crate) fn place(&mut self, parent: NodeId, child: NodeId, before: Option<NodeId>) {
        debug_assert!(
            child != self.root && child != self.root_overlayer && Some(child) != before,
            "place: cannot place {child:?} there"
        );
        let before = before
            .filter(|before| self.hosts.parent(*before) == Some(parent))
            // Application content always paints below the overlayer.
            .or((parent == self.root).then_some(self.root_overlayer));
        self.attach(parent, child, before);
    }

    fn attach(&mut self, parent: NodeId, child: NodeId, before: Option<NodeId>) {
        let old_parent = self.hosts.parent(child);
        if old_parent == Some(parent) && self.hosts.link(child).next_sibling == before {
            return;
        }
        if let Some(old_parent) = old_parent {
            self.hosts.detach(child);
            self.layout_tree.children_changed(&self.hosts, old_parent);
            self.render_system.world.notify_children_changed();
            self.mark_work(old_parent, HostWorkFlags::CHILDREN_CHANGED);
        }
        self.hosts.insert(parent, child, before);
        self.layout_tree.children_changed(&self.hosts, parent);
        self.render_system.world.mark_topology_changed(child);
        self.render_system.world.notify_children_changed();
        if old_parent != Some(parent) {
            // Under a new parent it can be drawn where it was not.
            self.drawn_set_moved |= old_parent.is_some();
            self.mark_work(child, HostWorkFlags::REPARENTED);
        }
        self.mark_work(parent, HostWorkFlags::CHILDREN_CHANGED);
    }

    /// Removes `id` and everything under it from every subsystem.
    ///
    /// # Preconditions
    /// - `id` is live, and is neither the root nor the root overlayer.
    pub(crate) fn remove_subtree(&mut self, id: NodeId) {
        debug_assert!(
            id != self.root && id != self.root_overlayer,
            "remove_subtree: {id:?} is runtime-owned"
        );
        self.evict_focus(id);
        if let Some(parent) = self.hosts.parent(id) {
            self.hosts.detach(id);
            self.layout_tree.children_changed(&self.hosts, parent);
            self.render_system.world.notify_children_changed();
            self.mark_work(parent, HostWorkFlags::CHILDREN_CHANGED);
        }
        let removal: Vec<_> = self.hosts.subtree(id).collect();
        // Children first: a host is removed only once it has none.
        for removed in removal.into_iter().rev() {
            self.drop_node(removed);
        }
    }

    /// Everything `create_node` set up for `id`, torn down again.
    fn drop_node(&mut self, id: NodeId) {
        if self.hosts[id].reads_raw_events {
            self.raw_event_listeners -= 1;
        }
        self.hosts[id]
            .widget
            .unbind_host(id, &mut self.interaction_system.commit_cx(&self.mailbox));
        self.env_nodes.remove(id);
        self.nodes_wanting_frame.remove(id);
        self.wakes.remove(id);
        self.interaction_system.remove(id);
        let caps = self.hosts[id].caps;
        self.columns.remove(
            id,
            caps,
            &mut self.interaction_system.commit_cx(&self.mailbox),
        );
        self.style_system.remove(id);
        self.anchor_system.remove(id);
        // Its parent is gone too, or it was detached above.
        self.layout_tree.forget(id);
        self.render_system.world.remove_node(id);
        self.hosts.remove(id);
        self.node_lifecycle_events
            .push(NodeLifecycleEvent::Removed(id));
    }

    pub(crate) fn drain_node_lifecycle_events(&mut self) -> Vec<NodeLifecycleEvent> {
        std::mem::take(&mut self.node_lifecycle_events)
    }

    /// Spreads `draft` over `id`'s rows and props, and queues what changed.
    pub(crate) fn update_node(&mut self, id: NodeId, draft: Box<dyn ErasedDraft>) {
        self.stats.host_updates += 1;
        let node = &mut self.hosts[id];
        node.key = draft.key().cloned();
        let columns = &mut self.columns;
        let mut cx = self.interaction_system.commit_cx(&self.mailbox);
        let flags = node
            .widget
            .with_widgets_mut(|widget| draft.update(widget, id, columns, &mut cx));
        if self.focused_node() == Some(id) {
            self.release_lost_focus();
        }

        self.refresh_taffy_context(id);
        self.request_update(id, flags);
    }

    /// [`update_node`](Self::update_node) for a template host whose dynamic
    /// values alone are written into it; its key and every other row stay
    /// as they are. `patch` returns what it dirtied.
    pub(crate) fn patch_node(
        &mut self,
        id: NodeId,
        patch: impl FnOnce(
            &mut crate::widgets::Widgets,
            NodeId,
            &mut crate::caps::Columns,
            &mut crate::capability::CommitCx<'_>,
        ) -> xui_interface::WidgetUpdateFlags,
    ) {
        self.stats.host_updates += 1;
        let node = &mut self.hosts[id];
        let columns = &mut self.columns;
        let mut cx = self.interaction_system.commit_cx(&self.mailbox);
        let flags = node
            .widget
            .with_widgets_mut(|widgets| patch(widgets, id, columns, &mut cx));
        if self.focused_node() == Some(id) {
            self.release_lost_focus();
        }

        self.refresh_taffy_context(id);
        self.request_update(id, flags);
    }

    /// Makes the overlayer's children exactly the overlay model's layers, in
    /// its paint order. Layers leaving are detached, not removed:
    /// [`Self::unmount_overlay`] removes them right after. They are all live:
    /// only `mount_overlay` and `unmount_overlay` add and remove them.
    fn sync_overlayer_children(&mut self) {
        let order = self.overlay_system.layers_in_paint_order();
        debug_assert!(order.iter().all(|id| self.hosts.contains_key(*id)));
        let overlayer = self.root_overlayer;
        if self.hosts.children(overlayer).eq(order.iter().copied()) {
            return;
        }
        let leaving: Vec<_> = self
            .hosts
            .children(overlayer)
            .filter(|child| !order.contains(child))
            .collect();
        for child in leaving {
            self.hosts.detach(child);
            self.layout_tree.children_changed(&self.hosts, overlayer);
            self.render_system.world.mark_topology_changed(child);
            self.render_system.world.notify_children_changed();
            self.mark_work(child, HostWorkFlags::REPARENTED);
            self.mark_work(overlayer, HostWorkFlags::CHILDREN_CHANGED);
        }
        // Appending each in turn leaves them in `order`; one already last
        // stays put.
        for child in order {
            self.attach(overlayer, child, None);
        }
    }
}

impl Default for UiRuntime {
    fn default() -> Self {
        Self::new()
    }
}

/// What Taffy's measure callback needs to size `id` as a leaf.
pub(super) fn taffy_context(id: NodeId, host: &HostData) -> Option<WidgetContext> {
    match host.node_type {
        WidgetType::Text | WidgetType::TextInput => Some(WidgetContext::Text(id)),
        WidgetType::Image => host.widget.intrinsic_size().map(WidgetContext::Image),
        _ => None,
    }
}
