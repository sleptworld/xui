use crate::event_system::callbacks::EventHandlers;
use crate::event_system::{EventContext, Flow};
use crate::text::{TextHost, TextLayoutQuery, TextLayoutSlot};
use crate::ui_runtime::EventPath;
use crate::ui_runtime::UiRuntime;
use xui_interface::events::semantic::SemanticEvent;
use xui_interface::events::{EventPhase, PropagationMode, RawEvent};
use xui_interface::{
    EventRef, EventRequest, EventRequests, EventResult, NodeId, TextBackend, WidgetUpdateFlags,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchReport {
    pub steps: Vec<DispatchStep>,
    pub result: EventResult,
}

impl Default for DispatchReport {
    fn default() -> Self {
        Self {
            steps: Vec::new(),
            result: EventResult::Ignored,
        }
    }
}

impl DispatchReport {
    fn push(&mut self, node: NodeId, phase: EventPhase) {
        self.steps.push(DispatchStep { node, phase });
    }

    pub(super) fn mark_consumed(&mut self) {
        self.result = EventResult::Consumed;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DispatchStep {
    pub node: NodeId,
    pub phase: EventPhase,
}

#[derive(Debug, Default)]
pub struct EventDispatcher;

impl EventDispatcher {
    pub fn dispatch_raw<B: TextBackend>(
        arena: &mut UiRuntime,
        host_text_cache: &TextHost<B>,
        event: RawEvent,
    ) -> DispatchReport {
        // Raw events are widget-private: no user handler can be registered for
        // them, so a path with no raw-reading widget on it has nothing to run.
        // Pointer moves arrive every frame and almost never meet a listener, so
        // this check is worth making before resolving a target or allocating a
        // path.
        if !arena.has_raw_event_listeners() {
            return DispatchReport::default();
        }

        // Scrollbar presses belong to the translator. In particular, a text
        // surface must not capture this pointer for a selection first.
        if let RawEvent::PointerDown(pointer) = &event
            && pointer.button == xui_interface::events::PointerButton::Primary
            && arena.pointer_capture_node().is_none()
            && arena.scrollbar_hit(pointer.position).is_some()
        {
            return DispatchReport::default();
        }

        let Some(target) = resolve_raw_target(arena, &event) else {
            return DispatchReport::default();
        };

        let path = arena.event_path(target);
        dispatch_path(
            path,
            PropagationMode::CaptureTargetBubble,
            move |node, phase| {
                if !arena.node_reads_raw_events(node) {
                    return Flow::empty();
                }
                dispatch_raw_to_node(arena, host_text_cache, node, &event, phase)
            },
        )
    }

    pub fn dispatch_semantic<B: TextBackend>(
        arena: &mut UiRuntime,
        host_text_cache: &TextHost<B>,
        mut event: SemanticEvent,
    ) -> DispatchReport {
        let target = event.meta().target;
        if !arena.contains(target) {
            return DispatchReport::default();
        }

        let path = arena.event_path(target);
        let mode = event.propagation_mode();

        dispatch_path(path, mode, move |node, phase| {
            dispatch_semantic_to_node(arena, host_text_cache, node, &mut event, phase)
        })
    }
}

#[inline]
pub fn dispatch_raw<B: TextBackend>(
    arena: &mut UiRuntime,
    host_text_cache: &TextHost<B>,
    event: RawEvent,
) -> DispatchReport {
    EventDispatcher::dispatch_raw(arena, host_text_cache, event)
}

#[inline]
pub fn dispatch_semantic<B: TextBackend>(
    arena: &mut UiRuntime,
    host_text_cache: &TextHost<B>,
    event: SemanticEvent,
) -> DispatchReport {
    EventDispatcher::dispatch_semantic(arena, host_text_cache, event)
}

/// Dispatches `event` along `path` to every node there but its target, which
/// is gone: what a removed node's ancestors hear about it.
///
/// `path` may hold other nodes removed since; they are skipped.
pub(super) fn dispatch_to_ancestors<B: TextBackend>(
    arena: &mut UiRuntime,
    host_text_cache: &TextHost<B>,
    mut event: SemanticEvent,
    mut path: EventPath,
) {
    let target = event.meta().target;
    path.retain(|node| *node != target && arena.contains(*node));
    let phases = path
        .iter()
        .map(|node| (*node, EventPhase::Capture))
        .chain(path.iter().rev().map(|node| (*node, EventPhase::Bubble)));
    for (node, phase) in phases {
        if dispatch_semantic_to_node(arena, host_text_cache, node, &mut event, phase)
            .stops_propagation()
        {
            return;
        }
    }
}

fn dispatch_path(
    path: EventPath,
    mode: PropagationMode,
    mut dispatch_to_node: impl FnMut(NodeId, EventPhase) -> Flow,
) -> DispatchReport {
    let mut report = DispatchReport::default();
    let Some(target) = path.last().copied() else {
        return report;
    };

    if matches!(
        mode,
        PropagationMode::CaptureTarget | PropagationMode::CaptureTargetBubble
    ) {
        for node in path.iter().copied().take(path.len().saturating_sub(1)) {
            report.push(node, EventPhase::Capture);
            if dispatch_to_node(node, EventPhase::Capture).stops_propagation() {
                report.mark_consumed();
                return report;
            }
        }
    }

    report.push(target, EventPhase::Target);
    if dispatch_to_node(target, EventPhase::Target).stops_propagation() {
        report.mark_consumed();
        return report;
    }

    if matches!(mode, PropagationMode::CaptureTargetBubble) {
        for node in path.into_iter().rev().skip(1) {
            report.push(node, EventPhase::Bubble);
            if dispatch_to_node(node, EventPhase::Bubble).stops_propagation() {
                report.mark_consumed();
                return report;
            }
        }
    }

    report
}

fn resolve_raw_target(arena: &UiRuntime, event: &RawEvent) -> Option<NodeId> {
    if let Some(position) = event.pointer_position() {
        if let Some(captured) = arena.event_state().pointer_capture() {
            return Some(captured);
        }

        if let Some(hit) = arena.hit_test(position) {
            return Some(hit);
        }
    }

    if let Some(focused) = arena.focused_node() {
        return Some(focused);
    }

    Some(arena.root())
}

fn dispatch_raw_to_node<B: TextBackend>(
    arena: &mut UiRuntime,
    host_text_cache: &TextHost<B>,
    node: NodeId,
    event: &RawEvent,
    phase: EventPhase,
) -> Flow {
    // Raw events reach widgets only; user handlers are semantic.
    Flow::from(dispatch_builtin_event(
        arena,
        host_text_cache,
        node,
        EventRef::Raw(event),
        phase,
    ))
}

fn dispatch_semantic_to_node<B: TextBackend>(
    arena: &mut UiRuntime,
    host_text_cache: &TextHost<B>,
    node: NodeId,
    event: &mut SemanticEvent,
    phase: EventPhase,
) -> Flow {
    let meta = event.meta_mut();
    meta.current_target = node;
    meta.phase = phase;

    // `target_local` remains relative to the original target while
    // `current_local` follows the node currently handling the event.
    if let SemanticEvent::PointerMove(pointer_move) = event {
        pointer_move.pointer.coords.current_local =
            arena.to_local(node, pointer_move.pointer.coords.viewport);
    }

    apply_semantic_state(arena, node, event, phase);

    // User handlers run *before* the widget's own handling of the event, which
    // is what makes `Flow::PREVENT_DEFAULT` mean anything: the default action a
    // handler wants to prevent is still ahead of it. The previous order ran the
    // widget first and then dropped its result on the floor, so a widget could
    // neither stop propagation nor be stopped.
    let mut flow = dispatch_user_handlers(arena, host_text_cache, node, event, phase);

    if !flow.prevents_default() && EventHandlers::widget_stage_runs(event, phase) {
        flow |= Flow::from(dispatch_builtin_event(
            arena,
            host_text_cache,
            node,
            EventRef::Semantic(event),
            phase,
        ));
    }

    flow
}

fn dispatch_user_handlers<B: TextBackend>(
    arena: &mut UiRuntime,
    host_text_cache: &TextHost<B>,
    node: NodeId,
    event: &SemanticEvent,
    phase: EventPhase,
) -> Flow {
    let mut request_update = WidgetUpdateFlags::empty();
    let mut requests = EventRequests::default();

    let flow = {
        // Most nodes on a path listen for nothing: skip them before paying for
        // a view, whose on-screen origin walks every ancestor.
        let handlers = arena.handlers(node);
        if handlers.is_empty() {
            return Flow::empty();
        }
        let view = arena.node_view(node);
        let text_layout = primary_text_query(host_text_cache, node);
        let mut cx =
            EventContext::new(view, text_layout, phase, &mut request_update, &mut requests)
                .with_platform(arena.platform());
        handlers.dispatch(event, &mut cx)
    };

    apply_event_context(arena, node, request_update, &requests);
    flow
}

fn apply_semantic_state(
    arena: &mut UiRuntime,
    node: NodeId,
    event: &SemanticEvent,
    phase: EventPhase,
) {
    if phase != EventPhase::Target {
        return;
    }

    let Some((flag, enabled)) = semantic_state_change(event) else {
        return;
    };
    arena.set_widget_state_flag(node, flag, enabled);
    if flag == xui_interface::WidgetState::FOCUSED {
        let visible = match event {
            SemanticEvent::Focus(event) | SemanticEvent::FocusIn(event) => event.focus_visible,
            _ => false,
        };
        arena.set_widget_state_flag(node, xui_interface::WidgetState::FOCUS_VISIBLE, visible);
    }
}

#[allow(deprecated)]
fn semantic_state_change(event: &SemanticEvent) -> Option<(xui_interface::WidgetState, bool)> {
    match event {
        SemanticEvent::PointerEnter(_) => Some((xui_interface::WidgetState::HOVERED, true)),
        SemanticEvent::PointerLeave(_) => Some((xui_interface::WidgetState::HOVERED, false)),
        SemanticEvent::Hovered(event) => Some((xui_interface::WidgetState::HOVERED, event.hovered)),
        SemanticEvent::PressStart(_) => Some((xui_interface::WidgetState::PRESSED, true)),
        SemanticEvent::PressEnd(_) | SemanticEvent::PressCancel(_) => {
            Some((xui_interface::WidgetState::PRESSED, false))
        }
        SemanticEvent::Focus(_) | SemanticEvent::FocusIn(_) => {
            Some((xui_interface::WidgetState::FOCUSED, true))
        }
        SemanticEvent::Blur(_) | SemanticEvent::FocusOut(_) => {
            Some((xui_interface::WidgetState::FOCUSED, false))
        }
        SemanticEvent::DragStart(_) | SemanticEvent::DragMove(_) => {
            Some((xui_interface::WidgetState::DRAGGING, true))
        }
        SemanticEvent::DragEnd(_) | SemanticEvent::DragCancel(_) => {
            Some((xui_interface::WidgetState::DRAGGING, false))
        }
        SemanticEvent::DropEnter(_) => Some((xui_interface::WidgetState::DROP_OVER, true)),
        SemanticEvent::DropLeave(_) | SemanticEvent::Drop(_) => {
            Some((xui_interface::WidgetState::DROP_OVER, false))
        }
        _ => None,
    }
}

fn dispatch_builtin_event<B: TextBackend>(
    arena: &mut UiRuntime,
    host_text_cache: &TextHost<B>,
    node_id: NodeId,
    event: EventRef<'_>,
    phase: EventPhase,
) -> EventResult {
    let mut update = WidgetUpdateFlags::empty();
    let mut requests = EventRequests::default();
    let result = {
        arena
            .node(node_id)
            .map(|node| {
                let text_layout = primary_text_query(host_text_cache, node_id);
                let mut cx =
                    EventContext::new(node, text_layout, phase, &mut update, &mut requests)
                        .with_platform(arena.platform())
                        .with_text_units(host_text_cache);
                node.widget.handle_event(event, &mut cx)
            })
            .unwrap_or(EventResult::Ignored)
    };

    apply_event_context(arena, node_id, update, &requests);
    result
}

fn primary_text_query<B: TextBackend>(
    host: &TextHost<B>,
    owner: NodeId,
) -> Option<&dyn TextLayoutQuery> {
    let handle = host.active_slot(owner, TextLayoutSlot::PRIMARY)?;
    host.query(handle)
}

fn apply_event_context(
    arena: &mut UiRuntime,
    node: NodeId,
    request_update: WidgetUpdateFlags,
    requests: &EventRequests,
) {
    // `node` is on the path being dispatched, which nothing removes mid-way.
    if !request_update.is_empty() {
        arena.request_update(node, request_update);
    }

    for request in requests.iter() {
        match request {
            EventRequest::Focus(node) if arena.contains(node) => {
                arena
                    .focus_manager_mut()
                    .request_focus(Some(node), xui_interface::FocusReason::Programmatic);
            }
            EventRequest::ClearFocus => arena
                .focus_manager_mut()
                .request_focus(None, xui_interface::FocusReason::Programmatic),
            EventRequest::CapturePointer(node) if arena.contains(node) => {
                arena.event_state_mut().capture_pointer(node);
            }
            EventRequest::ReleasePointerCapture => {
                arena.event_state_mut().release_pointer_capture()
            }
            EventRequest::WakeAt(node, at) if arena.contains(node) => {
                arena.schedule_wake(node, at);
            }
            EventRequest::CancelWake(node) => arena.cancel_wake(node),
            _ => {}
        }
    }
}
