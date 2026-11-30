//! Widget roles: behaviour a widget's own code implements, as opposed to the
//! data it holds (its capabilities).
//!
//! Each role is a trait a widget implements by hand, and only if it has that
//! behaviour: a widget with nothing of its own to paint does not implement
//! [`PaintContent`] rather than implementing it as a no-op. Nothing here is
//! generated; the logic cannot be — it is what makes a text a text.
//!
//! What is generated is the dispatch. Without specialization nothing can ask
//! a type whether it implements a trait, so a widget declares its roles in
//! one word each (`define_widgets!`'s `[paint, text]`), and [`WidgetRoles`]
//! hands the runtime each declared role as a trait object and `None` for the
//! rest. A declared role the widget does not implement fails to compile.

use std::rc::Rc;

use taffy::prelude as tf;
use xui_interface::{
    Bounds, EventRef, EventResult, NodeId, Point, Size, TextBackend, TextContent, TextProps, Theme,
};

use crate::capability::CommitCx;
use crate::clock::FrameTime;
use crate::event_system::EventContext;
use crate::layout::ParentLayout;
use crate::render::PaintSink;
use crate::style::ComputedStyle;
use crate::text::{TextHost, TextLayoutQuery};
use crate::widgets::CanvasGpuContext;

bitflags::bitflags! {
    /// Window-wide environment inputs a widget's post-layout preparation reads.
    ///
    /// Recorded once on mount so environment changes (`set_theme`,
    /// `set_scale_factor`, `set_gpu_context`, font epoch moves, visibility
    /// wakeups) mark only the widgets that actually depend on them.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub(crate) struct EnvDeps: u8 {
        const FONT_EPOCH  = 1 << 0;
        const THEME       = 1 << 1;
        const SCALE       = 1 << 2;
        const GPU         = 1 << 3;
        const SUSPENDABLE = 1 << 4;
    }
}

/// Settled post-layout inputs handed to [`PreparePaint::prepare_paint`].
pub(crate) struct PreparePaintCx<'a, T: TextBackend> {
    pub node_id: NodeId,
    pub bounds: Bounds,
    pub style: &'a ComputedStyle,
    pub theme: &'a Rc<Theme>,
    pub scale_factor: f32,
    pub frame_time: FrameTime,
    pub gpu: Option<&'a CanvasGpuContext>,
    pub measurer: &'a mut TextHost<T>,
}

/// Side effects requested by [`PreparePaint::prepare_paint`].
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct PrepareOutcome {
    /// Whether the node's primitives must be re-emitted in the paint pass.
    pub repaint: bool,
    /// Whether this node wants another frame scheduled while visible.
    pub wants_next_frame: bool,
    /// Scroll offset clamped or anchored during preparation (`(before, after)`).
    pub clamped_scroll: Option<(Point, Point)>,
}

/// Post-layout, pre-paint settlement for widgets whose painted content depends
/// on their final laid-out size, `TextHost` shaping, or window environment
/// (`Text`, `TextInput`, `Canvas`, `TextSurface`).
pub(crate) trait PreparePaint {
    const ENV_DEPS: EnvDeps = EnvDeps::empty();

    fn prepare_paint<T: TextBackend>(&mut self, cx: PreparePaintCx<'_, T>) -> PrepareOutcome;

    fn suspend(&mut self) {}

    fn is_suspended(&self) -> bool {
        false
    }
}

/// Ties a handle the widget's state owns — a canvas controller, a text
/// surface's model — to the mounted node, for as long as it is mounted.
///
/// For a handle of one widget, living with its state. A handle any node can
/// select is a [`CommitCapability`](crate::capability::CommitCapability);
/// both reach the window through the same [`CommitCx`].
pub(crate) trait HostBinding {
    /// Called once, when the node is created.
    fn bind_host(&mut self, node: NodeId, cx: &mut CommitCx<'_>);

    /// Called once, when the node is dropped.
    fn unbind_host(&mut self, node: NodeId, cx: &mut CommitCx<'_>);
}

/// Paints what is the widget's own — glyphs, an image, a canvas — over the
/// decoration the runtime has already painted.
pub(crate) trait PaintContent {
    fn paint(&self, node_id: NodeId, rect: Bounds, style: &ComputedStyle, sink: &mut PaintSink);
}

/// Text the runtime shapes and lays out for the widget.
pub(crate) trait TextSource {
    fn text(&self) -> TextContent;

    /// The layout input for [`text`](Self::text) under `style`.
    fn text_layout(&self, style: &ComputedStyle) -> TextProps;
}

/// The widget's own reaction to events: not its user handlers (those are
/// the `events` capability), but what the widget does itself.
pub(crate) trait HandleEvent {
    fn handle_event(&mut self, event: EventRef<'_>, cx: &mut EventContext<'_>) -> EventResult;

    /// Whether it reads `EventRef::Raw`. Raw events are widget-private, so
    /// the widgets answering `true` are every node raw dispatch has to visit.
    fn raw_events(&self) -> bool {
        false
    }
}

/// A text input session the platform edits through its IME.
pub(crate) trait PlatformTextInput {
    /// `text_layout` is the node's primary slot, when it has one laid out.
    /// `None` when there is no session to open.
    fn text_input_session(
        &self,
        content_rect: Bounds,
        text_layout: Option<&dyn TextLayoutQuery>,
    ) -> Option<xui_interface::TextInputSession>;
}

/// A size the widget has of itself, before layout: an image's pixel size.
/// Layout also keeps its aspect ratio.
pub(crate) trait IntrinsicSize {
    fn intrinsic_size(&self) -> Option<Size<f32>>;
}

/// How the widget lays out its children. A widget without it lays them out
/// as a block.
pub(crate) trait ArrangeChildren {
    fn arrangement(&self) -> ParentLayout;

    /// The taffy style that arrangement takes, before the computed style's
    /// box properties (margin, padding, size, ..) go on top.
    fn container_style(&self, computed: &ComputedStyle) -> tf::Style;
}

/// Whether the widget takes focus when its `focus` capability leaves it to
/// the widget (`Focusability::Auto`): a text field does, unless disabled.
pub(crate) trait DefaultFocus {
    fn focusable(&self) -> bool;
}

/// A widget's declared roles, as trait objects. Implemented by
/// `define_widgets!` from each widget's role list; every role it does not
/// declare answers `None`.
pub(crate) trait WidgetRoles {
    fn as_paint(&self) -> Option<&dyn PaintContent> {
        None
    }

    fn as_text(&self) -> Option<&dyn TextSource> {
        None
    }

    fn as_handle_event(&self) -> Option<&dyn HandleEvent> {
        None
    }

    fn as_handle_event_mut(&mut self) -> Option<&mut dyn HandleEvent> {
        None
    }

    fn as_text_input(&self) -> Option<&dyn PlatformTextInput> {
        None
    }

    fn as_intrinsic_size(&self) -> Option<&dyn IntrinsicSize> {
        None
    }

    fn as_arrange(&self) -> Option<&dyn ArrangeChildren> {
        None
    }

    fn as_default_focus(&self) -> Option<&dyn DefaultFocus> {
        None
    }

    fn as_host_binding_mut(&mut self) -> Option<&mut dyn HostBinding> {
        None
    }
}
