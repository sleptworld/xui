//! Modular host UI runtime.

use crate::render::RenderError;
use crate::widgets::{WidgetI, WidgetType};
use anchor::AnchorSystem;
use interaction::InteractionSystem;
use layout::{LayoutNode, LayoutTree, WidgetContext};
use render::RenderSystem;
use slotmap::SparseSecondaryMap;
use state::UiState;
use style::StyleSystem;
use tree::{HostData, HostTree};
use xui_interface::Key;
use xui_interface::core::Bounds;
use xui_interface::{ComputedStyle, NodeId, NodeLifecycleEvent, Point, Size, Theme, WidgetState};

pub(crate) mod anchor;
pub(crate) mod interaction;
pub(crate) mod layout;
pub(crate) mod overlay;
pub(crate) mod render;
pub(crate) mod state;
pub(crate) mod style;
#[path = "host_tree.rs"]
pub(crate) mod tree;

// The runtime's API, one file per caller.
mod commit;
mod config;
mod drop;
mod focus;
mod frame;
mod input;
mod query;
mod scroll;
mod wake;

pub(crate) use drop::ExternalDrag;

// The pipeline's private stages.
mod layout_pass;
mod paint_pass;
mod style_pass;
mod work;

#[cfg(test)]
pub(crate) mod tests;

/// Cross-subsystem owner. Node identity lives only in `HostTree`; every other
/// subsystem stores its own `NodeId`-keyed data.
///
/// Outside this crate it is read-only: [`Self::root`], [`Self::children`],
/// [`Self::parent`], [`Self::node`], [`Self::contains`] and
/// [`Self::hit_test`]. Inside, its API is split by caller -- `commit` for the
/// fiber commit, `query` and `input` for the event system, `frame` and
/// `config` for `App` -- and the pipeline stages behind them are private to
/// this module.
///
/// # Preconditions
///
/// Unless a method says otherwise, every `NodeId` it takes must be live.
/// Ids that can go stale -- queued work, controller requests, overlay
/// entries -- are filtered once where they are drained, and nowhere else.
pub struct UiRuntime {
    pub(super) hosts: HostTree<HostData>,
    pub(super) layout_tree: LayoutTree<WidgetContext>,
    pub(super) root: NodeId,
    pub(super) root_overlayer: NodeId,
    pub(super) node_lifecycle_events: Vec<NodeLifecycleEvent>,
    pub(super) interaction_system: InteractionSystem,
    /// Every node's capability rows, one column per capability.
    pub(super) columns: crate::caps::Columns,
    /// Sparse index of live hosts whose `PreparePaint` role depends on window
    /// environment (`FONT_EPOCH`, `THEME`, `SCALE`, `GPU`, `SUSPENDABLE`).
    pub(super) env_nodes: SparseSecondaryMap<NodeId, crate::widgets::roles::EnvDeps>,
    /// The font context every active text layout was last settled against.
    /// While it holds, only nodes with work this frame prepare again; once it
    /// moves, every `EnvDeps::FONT_EPOCH` node does.
    pub(super) text_font_context: Option<u64>,
    /// Nodes whose last `PreparePaint` asked to run again on the next frame,
    /// kept as a sparse map so `is_dirty` stays O(1).
    pub(super) nodes_wanting_frame: SparseSecondaryMap<NodeId, state::HostWorkFlags>,
    /// Whether some node was shown, hidden, or moved this frame, which can
    /// bring back a `SUSPENDABLE` node set aside while it was not drawn.
    pub(super) drawn_set_moved: bool,
    /// The overlays the last frame showed; see `UiRuntime::shown_overlays`.
    shown_overlays: Vec<(NodeId, bool, bool)>,
    hover_stale: bool,
    /// Whether the window is on screen. Only the animation loop consults it:
    /// a node that asked for another frame gets none while nothing can be
    /// seen. Defaults to true, so a platform that never reports occlusion
    /// behaves exactly as before.
    pub(super) window_visible: bool,
    /// The time of the frame in progress, published once at the top of it by
    /// [`UiRuntime::begin_frame`]. Read, never sampled: it is the reason two
    /// animations stepped in the same frame step by the same amount.
    pub(super) frame_time: crate::clock::FrameTime,
    /// Out-of-band dirty marks and scroll requests queued by external widget
    /// handles (`CanvasController`, `TextSurfaceHandle`, `ScrollController`).
    pub(super) mailbox: crate::mailbox::ControllerMailbox,
    /// Callbacks installed by `use_ticker`, run once per frame. Held here
    /// rather than in the component runtime so that the one place deciding
    /// whether animation asks for frames -- `is_animating` -- can see them.
    pub(super) tickers: crate::ticker::TickerRegistry,
    /// The deadline each node asked to be woken at, at most one per node. See
    /// [`UiRuntime::next_wake`].
    pub(super) wakes: SparseSecondaryMap<NodeId, std::time::Instant>,
    /// Physical pixels per logical pixel, forwarded to canvas painters so they
    /// can size hairlines and snap to the device grid.
    pub(super) scale_factor: f32,
    /// The renderer's GPU device, when it has one to share. Set once at
    /// startup; a canvas GPU painter draws with it and draws nothing without
    /// it. See [`crate::widgets::CanvasGpuContext`].
    pub(super) gpu_context: Option<crate::widgets::CanvasGpuContext>,
    /// Where a widget leaves a command or a request for the host while it handles
    /// an event. The application's own handle; see [`crate::platform`].
    pub(super) platform: crate::platform::PlatformHandle,
    /// How many live hosts read raw device events. Almost always zero, which is
    /// what lets raw dispatch skip its whole ancestor walk.
    pub(super) raw_event_listeners: usize,
    pub(super) theme: std::rc::Rc<Theme>,
    pub(crate) stats: FrameStats,
    pub(super) style_system: StyleSystem,
    pub(super) anchor_system: AnchorSystem,
    /// What is stacked over the content, in what order, and what it does to
    /// input. The layers are under `root_overlayer`, in this paint order.
    pub(super) overlay_system: overlay::OverlaySystem,
    /// What node traps (`FocusScope::Trap`) noted as they started trapping;
    /// see `focus.rs`. Overlay layers keep theirs on their entry.
    pub(super) node_traps: rustc_hash::FxHashMap<NodeId, overlay::EntryFocus>,
    pub(super) ui_state: UiState,
    pub(super) render_system: RenderSystem,
}

/// A node and its ancestors, root first, as dispatch walks them. Inline up to
/// a depth real trees rarely exceed, so building one per event allocates
/// nothing.
pub(crate) type EventPath = smallvec::SmallVec<[NodeId; 16]>;

/// Work counters, for tests and benchmarks to assert on.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FrameStats {
    /// Nodes whose state or style was recomputed in the last `update_tree`.
    pub update_visits: usize,
    /// Nodes whose sampled inheritance was re-resolved in the last
    /// `update_tree` or `tick_style_animations`, whichever ran later.
    pub inheritance_visits: usize,
    pub layout_passes: usize,
    pub repaint_passes: usize,
    /// Paint transforms re-derived, over the runtime's lifetime.
    pub transform_syncs: usize,
    /// Hosts handed a new draft by a commit, over the runtime's lifetime.
    pub host_updates: usize,
}

/// A read-only projection assembled from host and layout subsystem storage.
///
/// It leaves the widget out: event dispatch borrows the widget mutably beside
/// it. [`UiRuntime::widget`] reads one.
#[derive(Clone, Copy)]
pub struct NodeView<'a> {
    pub id: NodeId,
    pub node_type: WidgetType,
    pub key: Option<&'a Key>,
    pub layout: Bounds,
    pub previous_layout: Bounds,
    pub world_origin: Point,
    pub content_size: Size<f32>,
    pub scroll_offset: Point,
    pub target_style: &'a ComputedStyle,
    pub effective_style: &'a ComputedStyle,
    pub state: WidgetState,
}

impl<'a> NodeView<'a> {
    pub(crate) fn new(
        id: NodeId,
        host: &'a HostData,
        layout: &LayoutNode,
        target_style: &'a ComputedStyle,
        effective_style: &'a ComputedStyle,
    ) -> Self {
        Self::of_parts(
            id,
            host.node_type,
            host.key.as_ref(),
            host.state,
            layout,
            target_style,
            effective_style,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn of_parts(
        id: NodeId,
        node_type: WidgetType,
        key: Option<&'a Key>,
        state: WidgetState,
        layout: &LayoutNode,
        target_style: &'a ComputedStyle,
        effective_style: &'a ComputedStyle,
    ) -> Self {
        Self {
            id,
            node_type,
            key,
            layout: layout.layout,
            previous_layout: layout.previous_layout,
            world_origin: layout.world_origin,
            content_size: layout.content_size,
            scroll_offset: layout.scroll_offset,
            target_style,
            effective_style,
            state,
        }
    }
}

/// A node's widget borrowed mutably, with what its event handler reads beside
/// it. See [`UiRuntime::widget_dispatch`].
pub(crate) struct WidgetDispatch<'a> {
    pub widget: &'a mut WidgetI,
    pub view: NodeView<'a>,
    pub platform: &'a crate::platform::PlatformHandle,
}

pub type RenderFrameError = RenderError;

impl Drop for UiRuntime {
    /// An observer outlives the runtime it observed through: it must not keep
    /// reporting nodes that are gone.
    fn drop(&mut self) {
        use crate::caps::Registered;
        for (id, row) in crate::caps::behavior::SizeObservation::iter(&self.columns) {
            if let Some(observer) = row.size_observer.as_ref() {
                observer.unbind(id);
            }
        }
    }
}
