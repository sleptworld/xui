//! Input dispatch, in two layers.
//!
//! # Raw and semantic
//!
//! A platform event is dispatched twice, but not as the same event twice — the
//! two layers describe different things and resolve their targets differently.
//!
//! | | raw | semantic |
//! |---|---|---|
//! | what it is | a device fact: the pointer moved, a key went down | a normalized UI interaction: pointer move, click, press, drag, hover, focus |
//! | who produces it | the platform | [`translator::EventTranslator`], from the raw stream plus its own gesture state |
//! | how many | one in | zero or more out, each with its own target |
//! | target | pointer capture, else hit test, else the focused node, else the root | carried on the event, computed by the translator |
//! | propagation | always capture → target → bubble | whatever the event declares; hover is `Direct`, click bubbles |
//! | who receives it | **widgets only** | user handlers *and* widgets |
//!
//! One `PointerUp` can become `PressEnd` and `Click` and `DoubleClick`, aimed at
//! different nodes; one raw `PointerMove` can become a semantic `PointerMove`
//! on the hit target, a `Hovered { hovered: false }` on each node being left, a
//! `Hovered { hovered: true }` on each node being entered, and a `DragMove` on
//! the node the gesture started from. No single traversal could deliver that,
//! which is why the translator sits between the layers.
//!
//! # Raw events are widget-private
//!
//! There is no way to register a user handler for a raw event, and that is
//! deliberate: raw events carry device detail (which physical key, exact device
//! coordinates, platform IME phases) that should not leak into application code.
//! Widgets consume them to implement behaviour — text selection, IME, key
//! editing — and publish the *result* as semantic events, which are the stable
//! contract. The `events` capability's handler properties therefore cover the
//! semantic vocabulary only.
//!
//! The practical consequence is that raw dispatch has no listeners at all on
//! most trees, so it starts by asking the runtime whether any live widget reads
//! raw events and does nothing when none does.
//!
//! # Order within one platform event
//!
//! ```text
//! dispatch_event_pipeline(raw)
//!   0. drain_focus_requests()         what the tree changed since the last event
//!   1. dispatch_raw(raw)              widget built-ins, whole path
//!   2. drain_focus_requests()         step 1 may have asked for focus
//!   3. translate(raw) -> [semantic]
//!        for each: dispatch_semantic(event)
//!   4. drain_focus_requests()         step 3's user handlers may have too
//!   5. Escape: dismiss_overlay_if()   when nothing above used it
//!   6. key_default(key)               when nothing above used it
//!        a shortcut on the focus path, else the key's default action:
//!        Tab moves focus, Enter and Space click, Menu opens a context menu
//! ```
//!
//! After that come the app's own shortcuts and then scrolling, which
//! `GuiRuntime` asks for when the report says nobody used the key.
//!
//! A focused node that is removed, disabled or hidden loses focus at once, and
//! a [`FocusLoss`](crate::focus::FocusLoss) is left for the next drain to send
//! its `Blur` and `FocusOut` from. `App` drains after a frame too, so they do
//! not wait for input.
//!
//! Every other way a semantic event is raised -- a command, a wake, a reply, a
//! drag -- goes through [`dispatch_and_settle`], which drains once after it.
//!
//! Focus is drained after each step because a focus change has to become real — and emit
//! its own `Focus`/`Blur`/`FocusIn`/`FocusOut` events — within the same platform
//! event that caused it, and the request can come from either layer.
//!
//! At each node a semantic event visits, the order is:
//!
//! 1. `apply_semantic_state` — at the target only, updates `WidgetState`
//! 2. user handlers — the catch-all `on_event`, then the kind-specific one
//! 3. the widget's own handling — unless a handler returned
//!    [`Flow::PREVENT_DEFAULT`], and by default only at the target
//!
//! Handlers run *before* the widget so that preventing the default action has
//! something left to prevent.
//!
//! # One pointer capture
//!
//! [`EventState::pointer_capture`] is the single source of truth for where a
//! captured pointer aims, read by both layers. Capture and the translator's
//! gesture bookkeeping (`active_presses`, `active_drags`) answer different
//! questions and both are needed: capture redirects events that would otherwise
//! hit-test elsewhere, while the gesture state remembers which node a press or
//! drag belongs to.

pub mod callbacks;
pub mod dispatcher;
pub mod flow;
pub mod handler;
pub mod translator;

pub use flow::Flow;
pub use handler::{Handler, HandlerValue};

use crate::event_system::dispatcher::DispatchReport;
use crate::event_system::translator::EventTranslator;
use crate::text::{TextHost, TextLayoutQuery};
use crate::ui_runtime::NodeView;
use crate::ui_runtime::UiRuntime;
use crate::widgets::DismissReason;
use xui_interface::events::{
    EventResult, KeyState, NamedKey, RawEvent, RawKeyboard, SemanticEvent,
};
use xui_interface::{
    EventPhase, EventRequest, EventRequests, NodeId, TextBackend, WidgetUpdateFlags,
};

/// Input state the runtime owns, as opposed to the gesture state the
/// translator owns.
///
/// The hovered node here is only the deepest one — the leaf of the hover path.
/// Per-node hover state lives on the nodes as `WidgetState::HOVERED`, and the
/// enter/leave bookkeeping lives in `EventTranslator::hover_paths`. This is the
/// single node the platform cursor is resolved from, so it is written by the
/// translator, which is the only place that knows the path.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct EventState {
    hovered: Option<NodeId>,
    pointer_capture: Option<NodeId>,
}

impl EventState {
    /// The deepest node the mouse is over, or `None` when it is outside the
    /// window or the last pointer was not a mouse.
    pub fn hovered(&self) -> Option<NodeId> {
        self.hovered
    }

    pub(crate) fn set_hovered(&mut self, node: Option<NodeId>) {
        self.hovered = node;
    }

    /// The node that currently receives pointer events regardless of hit
    /// testing. Both dispatch layers resolve their target through this, so a
    /// captured pointer cannot send raw events to one node and semantic events
    /// to another.
    pub fn pointer_capture(&self) -> Option<NodeId> {
        self.pointer_capture
    }

    pub(crate) fn clear_node(&mut self, id: NodeId) {
        if self.hovered == Some(id) {
            self.hovered = None;
        }
        if self.pointer_capture == Some(id) {
            self.pointer_capture = None;
        }
    }

    pub(crate) fn capture_pointer(&mut self, id: NodeId) {
        self.pointer_capture = Some(id);
    }

    pub(crate) fn release_pointer_capture(&mut self) {
        self.pointer_capture = None;
    }
}

pub struct EventContext<'a> {
    pub phase: EventPhase,
    pub node_ref: NodeView<'a>,
    text_layout: Option<&'a dyn TextLayoutQuery>,
    text_units: Option<&'a dyn crate::text::TextUnitLookup>,
    request_update: &'a mut WidgetUpdateFlags,
    requests: &'a mut EventRequests,
    platform: Option<&'a crate::platform::PlatformHandle>,
    /// The node's widget, read-only, where nothing is borrowing it mutably:
    /// set for application handlers, not for the widget's own.
    widget: Option<&'a crate::widgets::WidgetI>,
}

impl<'a> EventContext<'a> {
    pub fn new(
        node_ref: NodeView<'a>,
        text_layout: Option<&'a dyn TextLayoutQuery>,
        phase: EventPhase,
        request_update: &'a mut WidgetUpdateFlags,
        requests: &'a mut EventRequests,
    ) -> Self {
        Self {
            node_ref,
            text_layout,
            text_units: None,
            phase,
            request_update,
            requests,
            platform: None,
            widget: None,
        }
    }

    /// Lets the handler read the node's widget, as [`Self::canvas_pick`] does.
    /// The dispatcher sets it for application handlers; a widget handling its
    /// own event has itself already.
    pub fn with_widget(mut self, widget: &'a crate::widgets::WidgetI) -> Self {
        self.widget = Some(widget);
        self
    }

    /// Lets the handler query every text unit and document laid out, not
    /// only the node's primary slot. The dispatcher always sets it.
    pub fn with_text_units(mut self, text_units: &'a dyn crate::text::TextUnitLookup) -> Self {
        self.text_units = Some(text_units);
        self
    }

    /// Every resident text layout and virtual document; see
    /// [`Self::with_text_units`].
    pub fn text_units(&self) -> Option<&'a dyn crate::text::TextUnitLookup> {
        self.text_units
    }

    /// Lets the handler reach the host: see [`Self::send_platform`] and
    /// [`Self::request_platform`]. The dispatcher always sets it; a context built
    /// by hand, as a test might, has none, and those calls report that.
    pub fn with_platform(mut self, platform: &'a crate::platform::PlatformHandle) -> Self {
        self.platform = Some(platform);
        self
    }

    /// Leaves a one-shot command for the host -- a clipboard write, an open-URL.
    /// `false` if this context has no way to reach the host.
    pub fn send_platform(&self, command: xui_interface::PlatformCommand) -> bool {
        match self.platform {
            Some(platform) => {
                platform.send(command);
                true
            }
            None => false,
        }
    }

    /// Asks the host something on behalf of this node. The answer arrives later,
    /// to this node, as a [`xui_interface::SemanticEvent::PlatformReply`] carrying
    /// the id returned here. `None` if this context has no way to reach the host.
    pub fn request_platform(
        &self,
        request: xui_interface::PlatformRequest,
    ) -> Option<xui_interface::RequestId> {
        self.platform
            .map(|platform| platform.request_for_node(self.node_id(), request))
    }

    /// What the host can do, or [`xui_interface::HostCapabilities::NONE`] if
    /// this context has no way to reach it.
    pub fn host_capabilities(&self) -> xui_interface::HostCapabilities {
        self.platform
            .map(|platform| platform.capabilities())
            .unwrap_or(xui_interface::HostCapabilities::NONE)
    }

    /// Asks for a [`xui_interface::SemanticEvent::Wake`] at `at`, delivered to
    /// this node at the top of the first frame at or after it. Replaces any
    /// wake this node already asked for; one is delivered once.
    ///
    /// Only a host with [`xui_interface::HostCapabilities::TIMED_REDRAW`]
    /// produces a frame for the deadline itself. Elsewhere the wake waits for
    /// whatever frame comes next, so something that would look broken arriving
    /// late should check [`Self::host_capabilities`] first.
    pub fn request_wake_at(&mut self, at: std::time::Instant) {
        self.requests.push(EventRequest::WakeAt(self.node_id(), at));
    }

    /// Drops the wake this node asked for, if any.
    pub fn cancel_wake(&mut self) {
        self.requests.push(EventRequest::CancelWake(self.node_id()));
    }

    pub fn node_id(&self) -> NodeId {
        self.node_ref.id
    }

    /// Hit-tests the regions this node's canvas last drew, at a point in its
    /// local coordinates -- the `current_local` a pointer event carries.
    /// `None` off every region, on a node that is not a canvas, and in a
    /// context that has no widget (see [`Self::with_widget`]).
    ///
    /// The canvas's own regions, where
    /// [`crate::widgets::CanvasController::pick`] answers for whichever canvas
    /// drawing the controller compiled last.
    pub fn canvas_pick(
        &self,
        point: xui_interface::Point,
    ) -> Option<crate::widgets::CanvasPickTag> {
        self.widget?.with_widgets(|widget| match widget {
            crate::widgets::Widgets::Canvas(canvas) => canvas.state.pick(point),
            _ => None,
        })
    }

    pub fn text_layout(&self) -> Option<&'a dyn TextLayoutQuery> {
        self.text_layout
    }

    pub fn mark_needs_style(&mut self) {
        *self.request_update |= WidgetUpdateFlags::STYLE_TARGET;
    }

    pub fn mark_needs_layout(&mut self) {
        *self.request_update |= WidgetUpdateFlags::LAYOUT_INPUT;
    }

    pub fn mark_needs_paint(&mut self) {
        *self.request_update |= WidgetUpdateFlags::PAINT_OUTPUT;
    }

    pub fn mark_needs_text_shape(&mut self) {
        *self.request_update |= WidgetUpdateFlags::TEXT_SHAPE;
    }

    pub fn invalidate(&mut self, flags: WidgetUpdateFlags) {
        *self.request_update |= flags;
    }

    pub fn request_focus(&mut self) {
        self.request_focus_node(self.node_id());
    }

    pub(crate) fn request_focus_node(&mut self, node: NodeId) {
        self.requests.push(EventRequest::Focus(node));
    }

    pub fn clear_focus(&mut self) {
        self.requests.push(EventRequest::ClearFocus);
    }

    pub fn capture_pointer(&mut self) {
        self.requests
            .push(EventRequest::CapturePointer(self.node_id()));
    }

    pub fn release_pointer_capture(&mut self) {
        self.requests.push(EventRequest::ReleasePointerCapture);
    }
}

#[inline(always)]
pub fn dispatch_event<B: TextBackend>(
    arena: &mut UiRuntime,
    host_text_cache: &TextHost<B>,
    event_translator: &mut EventTranslator,
    event: RawEvent,
) -> EventResult {
    dispatch_event_pipeline(arena, host_text_cache, event_translator, event).result()
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EventDispatchReport {
    pub raw: DispatchReport,
    pub semantic: Vec<DispatchReport>,
    /// Set when the event asked a Portal to close.
    pub dismissed: Option<crate::widgets::DismissReason>,
}

impl EventDispatchReport {
    pub fn result(&self) -> EventResult {
        if self.dismissed.is_some()
            || self.raw.result.is_consumed()
            || self
                .semantic
                .iter()
                .any(|report| report.result.is_consumed())
        {
            EventResult::Consumed
        } else {
            EventResult::Ignored
        }
    }
}

pub fn dispatch_event_pipeline<B: TextBackend>(
    arena: &mut UiRuntime,
    host_text_cache: &TextHost<B>,
    translator: &mut EventTranslator,
    event: RawEvent,
) -> EventDispatchReport {
    let (timestamp, modifiers) = raw_event_context(&event);
    // First of all: the event goes to what has focus now. Whether a blur
    // handler consumed its event says nothing about this one.
    drain_focus_requests(
        arena,
        host_text_cache,
        translator,
        timestamp,
        modifiers,
        &mut Vec::new(),
    );
    // Before the press reaches anything: the handler sees the tree the user
    // pressed on. The press itself still goes on to whatever it hit.
    let mut dismissed = match &event {
        RawEvent::PointerDown(raw) => {
            dismiss_overlay_if(arena, DismissReason::PointerOutside, |arena, root| {
                !arena.overlay_contains_pointer(root, raw.position)
            })
        }
        _ => None,
    };
    let raw = dispatcher::dispatch_raw(arena, host_text_cache, event.clone());
    let mut semantic = Vec::new();

    drain_focus_requests(
        arena,
        host_text_cache,
        translator,
        timestamp,
        modifiers,
        &mut semantic,
    );

    // A widget that consumed a wheel scrolled itself (a text surface does):
    // the containers around it do not scroll as well.
    let scrolled_itself = matches!(event, RawEvent::Wheel(_)) && raw.result.is_consumed();
    if scrolled_itself {
        if let RawEvent::Wheel(wheel) = &event
            && let Some(step) = raw.steps.last()
            && let Some(scroll) = arena.take_surface_scroll(step.node)
        {
            use xui_interface::events::{ScrollPhase, ScrollSource};
            let phase = if wheel.is_inertial {
                ScrollPhase::Momentum
            } else {
                ScrollPhase::Move
            };
            let mut event = translator.scroll_offset_event(
                scroll,
                ScrollSource::Wheel,
                phase,
                timestamp,
                modifiers,
                None,
            );
            if let xui_interface::events::SemanticEvent::Scroll(event) = &mut event {
                event.delta = wheel.delta;
                event.is_inertial = wheel.is_inertial;
            }
            semantic.push(dispatcher::dispatch_semantic(arena, host_text_cache, event));
        }
    } else {
        for event in translator.translate_raw_event(&event, arena) {
            semantic.push(dispatcher::dispatch_semantic(arena, host_text_cache, event));
        }
    }

    drain_focus_requests(
        arena,
        host_text_cache,
        translator,
        timestamp,
        modifiers,
        &mut semantic,
    );

    // After: Escape goes to the focused widget first, and closes a Portal only
    // when nothing there used it.
    if let RawEvent::Keyboard(key) = &event
        && key.state == KeyState::Down
        && key.named_key == Some(NamedKey::Escape)
        && !key.is_repeat
        && !raw.result.is_consumed()
        && !semantic.iter().any(|report| report.result.is_consumed())
    {
        dismissed = dismiss_overlay_if(arena, DismissReason::Escape, |_, _| true);
    }

    if let RawEvent::Keyboard(key) = &event {
        let claimed = dismissed.is_some()
            || raw.result.is_consumed()
            || semantic.iter().any(|report| report.result.is_consumed());
        let default = key_default(arena, host_text_cache, translator, key, claimed);
        semantic.push(default);
    }

    EventDispatchReport {
        raw,
        semantic,
        dismissed,
    }
}

/// What a key does when nothing it was dispatched to used it (`claimed`): the
/// command of a shortcut on the focus path, else its default action.
fn key_default<B: TextBackend>(
    arena: &mut UiRuntime,
    text: &TextHost<B>,
    translator: &mut EventTranslator,
    key: &RawKeyboard,
    mut claimed: bool,
) -> DispatchReport {
    let mut report = DispatchReport::default();
    if !claimed && let Some((target, binding)) = arena.resolve_local_shortcut(key) {
        let event = translator.command_event(target, binding.command, binding.shortcut, key);
        dispatch_and_settle(arena, text, translator, event);
        // A shortcut that matched has the key, whatever its command came to.
        report.mark_consumed();
        claimed = true;
    }
    if !claimed {
        let default = translator.translate_key_default(key, arena);
        if default.claims_key {
            report.mark_consumed();
        }
        for event in default.events {
            if dispatch_and_settle(arena, text, translator, event)
                .result
                .is_consumed()
            {
                report.mark_consumed();
            }
        }
    }
    translator.note_key(key, claimed || report.result.is_consumed());
    report
}

/// Dispatches `event` and applies the focus requests it made, so a focus
/// change never waits for another event to come.
pub(crate) fn dispatch_and_settle<B: TextBackend>(
    arena: &mut UiRuntime,
    text: &TextHost<B>,
    translator: &mut EventTranslator,
    event: SemanticEvent,
) -> DispatchReport {
    let (timestamp, modifiers) = (event.meta().timestamp, event.meta().modifiers);
    let report = dispatcher::dispatch_semantic(arena, text, event);
    drain_focus_requests(
        arena,
        text,
        translator,
        timestamp,
        modifiers,
        &mut Vec::new(),
    );
    report
}

/// How many focus changes may follow from one another within a dispatch.
const MAX_FOCUS_CHANGES: usize = 16;

/// Asks the topmost dismissable Portal to close when `should` agrees.
fn dismiss_overlay_if(
    arena: &UiRuntime,
    reason: DismissReason,
    should: impl FnOnce(&UiRuntime, NodeId) -> bool,
) -> Option<DismissReason> {
    let (root, handler) = arena.dismissable_overlay()?;
    if !should(arena, root) {
        return None;
    }
    handler.call(reason);
    Some(reason)
}

/// Makes hover what the overlays a frame showed leave under the mouse.
pub(crate) fn settle_hover<B: TextBackend>(
    arena: &mut UiRuntime,
    text: &TextHost<B>,
    translator: &mut EventTranslator,
) {
    if !arena.take_hover_stale() {
        return;
    }
    for event in translator.refresh_hover(arena, std::time::Instant::now()) {
        dispatch_and_settle(arena, text, translator, event);
    }
}

/// Makes focus what the tree and the requests left pending say it is. For
/// when the tree changed and no event is being dispatched.
pub(crate) fn settle_focus<B: TextBackend>(
    arena: &mut UiRuntime,
    text: &TextHost<B>,
    translator: &mut EventTranslator,
) {
    drain_focus_requests(
        arena,
        text,
        translator,
        std::time::Instant::now(),
        xui_interface::Modifiers::default(),
        &mut Vec::new(),
    );
}

/// Says that focus was lost to a removed, disabled or hidden node: to the
/// node, if it is still there, and to the ancestors it had.
fn deliver_focus_losses<B: TextBackend>(
    arena: &mut UiRuntime,
    text: &TextHost<B>,
    translator: &mut EventTranslator,
    timestamp: std::time::Instant,
    modifiers: xui_interface::Modifiers,
) {
    for loss in arena.focus_manager_mut().take_losses() {
        for event in translator.focus_loss_events(&loss, timestamp, modifiers) {
            if arena.contains(loss.node) {
                dispatcher::dispatch_semantic(arena, text, event);
            } else if matches!(event, SemanticEvent::FocusOut(_)) {
                // Blur does not bubble, so only this concerns anyone left.
                dispatcher::dispatch_to_ancestors(arena, text, event, loss.path.clone());
            }
        }
    }
}

fn drain_focus_requests<B: TextBackend>(
    arena: &mut UiRuntime,
    host_text_cache: &TextHost<B>,
    translator: &mut EventTranslator,
    timestamp: std::time::Instant,
    modifiers: xui_interface::Modifiers,
    reports: &mut Vec<DispatchReport>,
) {
    deliver_focus_losses(arena, host_text_cache, translator, timestamp, modifiers);
    let mut changes = 0;
    while let Some(request) = arena.focus_manager_mut().take_request() {
        if changes == MAX_FOCUS_CHANGES {
            log::warn!(
                "focus handlers keep moving focus: dropped {request:?} after \
                 {MAX_FOCUS_CHANGES} changes in one dispatch"
            );
            return;
        }
        changes += 1;
        let events = translator.apply_focus_request(arena, request, timestamp, modifiers);
        for event in events {
            reports.push(dispatcher::dispatch_semantic(arena, host_text_cache, event));
        }
    }
}

fn raw_event_context(event: &RawEvent) -> (std::time::Instant, xui_interface::Modifiers) {
    match event {
        RawEvent::PointerMove(event) => (event.timestamp, event.modifiers),
        RawEvent::PointerDown(event) | RawEvent::PointerUp(event) => {
            (event.timestamp, event.modifiers)
        }
        RawEvent::PointerCancel(event) => (event.timestamp, event.modifiers),
        RawEvent::PointerLeave(event) => (event.timestamp, event.modifiers),
        RawEvent::Gesture(event) => (event.timestamp, event.modifiers),
        RawEvent::Wheel(event) => (event.timestamp, event.modifiers),
        RawEvent::Keyboard(event) => (event.timestamp, event.modifiers),
        RawEvent::WindowBlur(event) | RawEvent::WindowFocus(event) => {
            (event.timestamp, event.modifiers)
        }
        RawEvent::ContextMenu(event) => (event.timestamp, event.modifiers),
        RawEvent::Ime(event) => match event {
            xui_interface::RawIme::Enabled { timestamp }
            | xui_interface::RawIme::Preedit { timestamp, .. }
            | xui_interface::RawIme::Commit { timestamp, .. }
            | xui_interface::RawIme::Disabled { timestamp } => {
                (*timestamp, xui_interface::Modifiers::default())
            }
        },
    }
}
