#![allow(deprecated)]

use std::time::{Duration, Instant};

use rustc_hash::FxHashMap;
use xui_interface::{NodeId, Point, PointerButton, Translation, XuiPointerId};

use crate::focus::{FocusLoss, FocusResume, FocusStart};
use crate::scroll::{
    AppliedScroll, SCROLL_LINE_STEP, ScrollMetrics, ScrollbarAxis, ScrollbarHit, scroll_page_step,
};
use crate::ui_runtime::UiRuntime;
use xui_interface::events::*;

pub struct EventTranslator {
    next_event_id: EventId,
    next_press_id: u64,
    next_drag_id: u64,

    hover_paths: FxHashMap<XuiPointerId, crate::ui_runtime::EventPath>,
    active_presses: FxHashMap<(XuiPointerId, PointerButton), ActivePress>,
    active_drags: FxHashMap<XuiPointerId, ActiveDrag>,
    /// A scrollbar thumb being dragged. Held apart from `active_drags`: the
    /// gesture belongs to the runtime, so no press, drag or click event is
    /// ever raised for it.
    active_scrollbar_drag: Option<ScrollbarDrag>,
    last_click: Option<ClickRecord>,
    /// Whether the latest key-or-pointer input was a key press; decides if a
    /// programmatic focus change shows a focus indicator.
    keyboard_modality: bool,
    /// The key held down whose press something used. Its repeats are used up
    /// too where they mean nothing: holding Space on a button that it clicked
    /// must not scroll the page.
    claimed_key: Option<NamedKey>,
    /// The mouse's last move, while it is over the window.
    last_move: Option<RawPointerMove>,
    config: EventTranslatorConfig,
}

#[derive(Debug, Clone)]
pub struct EventTranslatorConfig {
    pub drag_threshold: f32,
    pub double_click_timeout: Duration,
    pub double_click_max_distance: f32,
}

impl Default for EventTranslatorConfig {
    fn default() -> Self {
        Self {
            drag_threshold: 4.0,
            double_click_timeout: Duration::from_millis(500),
            double_click_max_distance: 4.0,
        }
    }
}

pub struct ActivePress {
    pub press_id: PressId,
    pub pointer_id: XuiPointerId,
    pub kind: PointerKind,
    pub button: PointerButton,
    pub target: NodeId,
    pub path: Vec<NodeId>,
    pub start_position: Point,
    pub current_position: Point,
    pub started_at: Instant,
    pub modifiers: Modifiers,
    /// 是否已经因为移动距离过大进入 drag
    pub became_drag: bool,
}

pub struct ActiveDrag {
    pub drag_id: DragId,
    pub pointer_id: XuiPointerId,
    pub source: NodeId,
    pub start_position: Point,
    pub previous_position: Point,
    pub current_position: Point,
    pub started_at: Instant,
}

#[derive(Debug, Clone, Copy)]
struct ScrollbarDrag {
    pointer_id: XuiPointerId,
    node: NodeId,
    axis: ScrollbarAxis,
    /// Where the pointer and the offset were, along the bar's axis, when the
    /// thumb was grabbed. Each move is measured from these rather than from
    /// the previous move, so clamping at an end does not make the thumb drift
    /// away from the pointer.
    start_pointer: f32,
    start_offset: f32,
}

pub struct ClickRecord {
    pub target: NodeId,
    pub button: PointerButton,
    pub position: Point,
    pub timestamp: Instant,
    pub click_count: u8,
}

/// See [`EventTranslator::translate_key_default`].
#[derive(Default)]
pub(crate) struct KeyDefault {
    pub events: Vec<SemanticEvent>,
    /// The key is used, whatever the handlers of `events` say.
    pub claims_key: bool,
}

impl Default for EventTranslator {
    fn default() -> Self {
        Self::new(EventTranslatorConfig::default())
    }
}

impl EventTranslator {
    pub(crate) fn apply_focus_request(
        &mut self,
        arena: &mut UiRuntime,
        request: crate::focus::FocusRequest,
        timestamp: Instant,
        modifiers: Modifiers,
    ) -> Vec<SemanticEvent> {
        let source = match request.reason {
            FocusReason::Pointer => EventSource::Pointer,
            FocusReason::Keyboard => EventSource::Keyboard,
            FocusReason::Window => EventSource::Window,
            FocusReason::Programmatic | FocusReason::NodeRemoved | FocusReason::Disabled => {
                EventSource::Programmatic
            }
        };
        let mut out = Vec::new();
        self.change_focus(
            arena,
            request.target,
            request.reason,
            source,
            timestamp,
            modifiers,
            &mut out,
        );
        out
    }
    pub(crate) fn command_event(
        &mut self,
        target: NodeId,
        command: xui_interface::CommandId,
        shortcut: xui_interface::Shortcut,
        raw: &xui_interface::RawKeyboard,
    ) -> SemanticEvent {
        SemanticEvent::Command(xui_interface::CommandEvent {
            meta: self.make_meta(
                raw.timestamp,
                target,
                target,
                EventPhase::Target,
                EventSource::Keyboard,
                raw.modifiers,
            ),
            command,
            shortcut: Some(shortcut),
        })
    }

    /// The host's answer to a request `node` made.
    pub(crate) fn platform_reply_event(
        &mut self,
        node: NodeId,
        request: xui_interface::RequestId,
        reply: xui_interface::PlatformReply,
        timestamp: Instant,
    ) -> SemanticEvent {
        SemanticEvent::PlatformReply(xui_interface::PlatformReplyEvent {
            meta: self.make_meta(
                timestamp,
                node,
                node,
                EventPhase::Target,
                EventSource::Platform,
                Modifiers::default(),
            ),
            request,
            reply,
        })
    }

    /// A drag from outside the window, at `target`. `kind` is the variant:
    /// `SemanticEvent::Drop`, `SemanticEvent::DropEnter`, ..
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn drop_event(
        &mut self,
        kind: fn(xui_interface::DropEvent) -> SemanticEvent,
        target: NodeId,
        position: xui_interface::Point,
        local_position: xui_interface::Point,
        payload: std::sync::Arc<xui_interface::DragPayload>,
        effect: xui_interface::DropEffect,
        timestamp: Instant,
    ) -> SemanticEvent {
        kind(xui_interface::DropEvent {
            meta: self.make_meta(
                timestamp,
                target,
                target,
                EventPhase::Target,
                EventSource::Platform,
                Modifiers::default(),
            ),
            position,
            local_position,
            payload,
            effect,
        })
    }

    /// A deadline `node` asked for, delivered in the frame at `timestamp`.
    pub(crate) fn wake_event(
        &mut self,
        node: NodeId,
        deadline: Instant,
        timestamp: Instant,
    ) -> SemanticEvent {
        SemanticEvent::Wake(xui_interface::WakeEvent {
            meta: self.make_meta(
                timestamp,
                node,
                node,
                EventPhase::Target,
                EventSource::Programmatic,
                Modifiers::default(),
            ),
            deadline,
        })
    }

    /// A command the platform raised itself, with no key behind it.
    pub(crate) fn platform_command_event(
        &mut self,
        target: NodeId,
        command: xui_interface::CommandId,
        timestamp: Instant,
        modifiers: Modifiers,
    ) -> SemanticEvent {
        SemanticEvent::Command(xui_interface::CommandEvent {
            meta: self.make_meta(
                timestamp,
                target,
                target,
                EventPhase::Target,
                EventSource::Platform,
                modifiers,
            ),
            command,
            shortcut: None,
        })
    }
    pub fn new(config: EventTranslatorConfig) -> Self {
        Self {
            next_event_id: 1,
            next_press_id: 1,
            next_drag_id: 1,
            hover_paths: FxHashMap::default(),
            active_presses: FxHashMap::default(),
            active_drags: FxHashMap::default(),
            active_scrollbar_drag: None,
            last_click: None,
            keyboard_modality: false,
            claimed_key: None,
            last_move: None,
            config,
        }
    }

    pub fn translate_raw_event(
        &mut self,
        raw: &RawEvent,
        arena: &mut UiRuntime,
    ) -> Vec<SemanticEvent> {
        match raw {
            RawEvent::PointerMove(raw) => self.translate_pointer_move(raw, arena),
            RawEvent::PointerDown(raw) => self.translate_pointer_down(raw, arena),
            RawEvent::PointerUp(raw) => self.translate_pointer_up(raw, arena),
            RawEvent::PointerCancel(raw) => self.translate_pointer_cancel(raw, arena),
            RawEvent::Wheel(raw) => self.translate_wheel(raw, arena),
            RawEvent::Keyboard(raw) if raw.state == xui_interface::events::KeyState::Down => {
                self.translate_key_down(raw, arena)
            }
            RawEvent::Keyboard(_) => Vec::new(),
            RawEvent::WindowBlur(raw) => self.translate_window_blur(raw, arena),
            RawEvent::WindowFocus(raw) => self.translate_window_focus(raw, arena),
            RawEvent::ContextMenu(raw) => self.translate_context_menu(raw, arena),
            RawEvent::Ime(_) => Vec::new(),
            RawEvent::PointerLeave(raw) => self.translate_pointer_leave(raw, arena),
            // No widget consumes a gesture yet; it reaches the raw lane and
            // stops there.
            RawEvent::Gesture(_) => Vec::new(),
        }
    }

    fn alloc_event_id(&mut self) -> EventId {
        let id = self.next_event_id;
        self.next_event_id += 1;
        id
    }

    fn alloc_press_id(&mut self) -> PressId {
        let id = self.next_press_id;
        self.next_press_id += 1;
        PressId(id)
    }

    fn alloc_drag_id(&mut self) -> DragId {
        let id = self.next_drag_id;
        self.next_drag_id += 1;
        DragId(id)
    }

    fn translate_pointer_move(
        &mut self,
        raw: &RawPointerMove,
        arena: &mut UiRuntime,
    ) -> Vec<SemanticEvent> {
        if let Some(drag) = self
            .active_scrollbar_drag
            .filter(|drag| drag.pointer_id == raw.pointer_id)
        {
            return self.drag_scrollbar(drag, raw, arena);
        }

        let mut out = Vec::new();
        self.last_move = (raw.kind == PointerKind::Mouse).then(|| raw.clone());
        let hit_target = self.resolve_pointer_target(raw.pointer_id, raw.position, arena);
        let pointer = self.make_pointer_snapshot(
            raw.pointer_id,
            raw.button,
            raw.buttons,
            raw.position,
            hit_target,
            arena,
        );

        self.update_hover(
            raw.pointer_id,
            raw.kind,
            hit_target,
            pointer,
            raw.timestamp,
            raw.modifiers,
            arena,
            &mut out,
        );

        if let Some(target) = hit_target {
            let meta = self.make_meta(
                raw.timestamp,
                target,
                target,
                EventPhase::Target,
                EventSource::Pointer,
                raw.modifiers,
            );
            out.push(SemanticEvent::PointerMove(PointerMoveEvent {
                meta,
                pointer,
            }));
        }

        self.update_press_or_drag_on_move(
            raw.pointer_id,
            pointer,
            raw.timestamp,
            raw.modifiers,
            arena,
            &mut out,
        );

        out
    }

    fn translate_pointer_down(
        &mut self,
        raw: &RawPointerButton,
        arena: &mut UiRuntime,
    ) -> Vec<SemanticEvent> {
        if raw.button == PointerButton::Primary
            && arena.pointer_capture_node().is_none()
            && let Some(hit) = arena.scrollbar_hit(raw.position)
        {
            return self.press_scrollbar(raw, hit, arena);
        }

        self.keyboard_modality = false;
        let mut out = Vec::new();
        let Some(target) = self.resolve_pointer_target(raw.pointer_id, raw.position, arena) else {
            return out;
        };

        let pointer = self.make_pointer_snapshot(
            raw.pointer_id,
            Some(raw.button),
            raw.buttons,
            raw.position,
            Some(target),
            arena,
        );

        // Pressing anywhere that has no focusable ancestor clears focus, as a
        // browser moves focus to the body: otherwise a text input stays focused
        // (caret, IME session, focus ring) after clicking empty space.
        self.change_focus(
            arena,
            nearest_focusable_ancestor(arena, target),
            FocusReason::Pointer,
            EventSource::Pointer,
            raw.timestamp,
            raw.modifiers,
            &mut out,
        );

        let press_id = self.alloc_press_id();
        let path = arena.event_path(target);

        self.active_presses.insert(
            (raw.pointer_id, raw.button),
            ActivePress {
                press_id,
                pointer_id: raw.pointer_id,
                kind: raw.kind,
                button: raw.button,
                target,
                path: path.to_vec(),
                start_position: raw.position,
                current_position: raw.position,
                started_at: raw.timestamp,
                modifiers: raw.modifiers,
                became_drag: false,
            },
        );

        let meta = self.make_meta(
            raw.timestamp,
            target,
            target,
            EventPhase::Target,
            EventSource::Pointer,
            raw.modifiers,
        );

        out.push(SemanticEvent::PressStart(PressEvent {
            meta,
            press_id,
            pointer,
            press_target: target,
            start_position: raw.position,
            current_position: raw.position,
            delta: Translation::zero(),
            duration: None,
            cancel_reason: None,
        }));

        out
    }

    fn translate_pointer_up(
        &mut self,
        raw: &RawPointerButton,
        arena: &mut UiRuntime,
    ) -> Vec<SemanticEvent> {
        if raw.button == PointerButton::Primary
            && self
                .active_scrollbar_drag
                .is_some_and(|drag| drag.pointer_id == raw.pointer_id)
        {
            return self
                .end_scrollbar_drag(arena, raw.timestamp, raw.modifiers)
                .into_iter()
                .collect();
        }

        let mut out = Vec::new();
        let release_target = self.resolve_pointer_target(raw.pointer_id, raw.position, arena);
        let pointer = self.make_pointer_snapshot(
            raw.pointer_id,
            Some(raw.button),
            raw.buttons,
            raw.position,
            release_target,
            arena,
        );

        if let Some(drag) = self.active_drags.remove(&raw.pointer_id) {
            let meta = self.make_meta(
                raw.timestamp,
                drag.source,
                drag.source,
                EventPhase::Target,
                EventSource::Pointer,
                raw.modifiers,
            );

            out.push(SemanticEvent::DragEnd(DragEvent {
                meta,
                drag_id: drag.drag_id,
                pointer,
                source: drag.source,
                over: release_target,
                start_position: drag.start_position,
                previous_position: drag.previous_position,
                current_position: raw.position,
                delta: (raw.position - drag.previous_position).into(),
                total_delta: (raw.position - drag.start_position).into(),
                duration: Some(raw.timestamp.duration_since(drag.started_at)),
                cancel_reason: None,
            }));

            self.active_presses.remove(&(raw.pointer_id, raw.button));
            return out;
        }

        let Some(press) = self.active_presses.remove(&(raw.pointer_id, raw.button)) else {
            return out;
        };

        let meta = self.make_meta(
            raw.timestamp,
            press.target,
            press.target,
            EventPhase::Target,
            EventSource::Pointer,
            raw.modifiers,
        );

        out.push(SemanticEvent::PressEnd(PressEvent {
            meta,
            press_id: press.press_id,
            pointer,
            press_target: press.target,
            start_position: press.start_position,
            current_position: raw.position,
            delta: (raw.position - press.start_position).into(),
            duration: Some(raw.timestamp.duration_since(press.started_at)),
            cancel_reason: None,
        }));

        let is_valid_click = release_target == Some(press.target)
            && raw.button == PointerButton::Primary
            && distance(raw.position, press.start_position) <= self.config.drag_threshold;

        if is_valid_click {
            let click_count =
                self.compute_click_count(press.target, raw.button, raw.position, raw.timestamp);
            let click_meta = self.make_meta(
                raw.timestamp,
                press.target,
                press.target,
                EventPhase::Target,
                EventSource::Pointer,
                raw.modifiers,
            );

            let click_event = ClickEvent {
                meta: click_meta,
                activation: ActivationKind::Pointer,
                pointer: Some(pointer),
                button: Some(raw.button),
                click_count,
                press_target: Some(press.target),
                release_target,
                duration: Some(raw.timestamp.duration_since(press.started_at)),
            };

            if click_count == 2 {
                out.push(SemanticEvent::DoubleClick(click_event.clone()));
            }
            out.push(SemanticEvent::Click(click_event));
        }

        out
    }

    fn translate_pointer_cancel(
        &mut self,
        raw: &RawPointerCancel,
        arena: &mut UiRuntime,
    ) -> Vec<SemanticEvent> {
        let mut out = Vec::new();
        if self
            .active_scrollbar_drag
            .is_some_and(|drag| drag.pointer_id == raw.pointer_id)
        {
            out.extend(self.end_scrollbar_drag(arena, raw.timestamp, raw.modifiers));
        }

        let position = raw
            .position
            .or_else(|| {
                self.active_drags
                    .get(&raw.pointer_id)
                    .map(|drag| drag.current_position)
            })
            .or_else(|| {
                self.active_presses
                    .values()
                    .find(|press| press.pointer_id == raw.pointer_id)
                    .map(|press| press.current_position)
            })
            .unwrap_or_else(Point::zero);

        let pointer = self.make_pointer_snapshot(
            raw.pointer_id,
            None,
            PointerButtons::default(),
            position,
            None,
            arena,
        );

        if let Some(drag) = self.active_drags.remove(&raw.pointer_id) {
            let meta = self.make_meta(
                raw.timestamp,
                drag.source,
                drag.source,
                EventPhase::Target,
                EventSource::Pointer,
                raw.modifiers,
            );

            out.push(SemanticEvent::DragCancel(DragEvent {
                meta,
                drag_id: drag.drag_id,
                pointer,
                source: drag.source,
                over: None,
                start_position: drag.start_position,
                previous_position: drag.previous_position,
                current_position: position,
                delta: (position - drag.previous_position).into(),
                total_delta: (position - drag.start_position).into(),
                duration: Some(raw.timestamp.duration_since(drag.started_at)),
                cancel_reason: Some(DragCancelReason::PointerCaptureLost),
            }));
        }

        let keys: Vec<_> = self
            .active_presses
            .keys()
            .filter(|(pointer_id, _)| *pointer_id == raw.pointer_id)
            .copied()
            .collect();

        for key in keys {
            if let Some(press) = self.active_presses.remove(&key) {
                let meta = self.make_meta(
                    raw.timestamp,
                    press.target,
                    press.target,
                    EventPhase::Target,
                    EventSource::Pointer,
                    raw.modifiers,
                );

                out.push(SemanticEvent::PressCancel(PressEvent {
                    meta,
                    press_id: press.press_id,
                    pointer,
                    press_target: press.target,
                    start_position: press.start_position,
                    current_position: position,
                    delta: (position - press.start_position).into(),
                    duration: Some(raw.timestamp.duration_since(press.started_at)),
                    cancel_reason: Some(PressCancelReason::PointerCaptureLost),
                }));
            }
        }

        out
    }

    /// The pointer left the window: nothing is under it any more.
    ///
    /// A move event cannot say this, because nothing moves once the pointer is
    /// outside. A pointer that still holds a press or a drag keeps its capture,
    /// so it keeps its hover too; the host sends this with no button held, but
    /// a stray one must not strand a drag.
    fn translate_pointer_leave(
        &mut self,
        raw: &RawPointerLeave,
        arena: &mut UiRuntime,
    ) -> Vec<SemanticEvent> {
        self.last_move = None;

        let captured = self.active_drags.contains_key(&raw.pointer_id)
            || self
                .active_presses
                .keys()
                .any(|(pointer_id, _)| *pointer_id == raw.pointer_id);
        if captured {
            return Vec::new();
        }

        let position = raw.position.unwrap_or_else(Point::zero);
        let pointer = self.make_pointer_snapshot(
            raw.pointer_id,
            None,
            PointerButtons::default(),
            position,
            None,
            arena,
        );
        let mut out = Vec::new();
        self.update_hover(
            raw.pointer_id,
            raw.kind,
            None,
            pointer,
            raw.timestamp,
            raw.modifiers,
            arena,
            &mut out,
        );
        out
    }

    fn translate_wheel(&mut self, raw: &RawWheel, arena: &mut UiRuntime) -> Vec<SemanticEvent> {
        let mut out = Vec::new();
        let Some(hit) = arena.hit_test(raw.position) else {
            return out;
        };

        // Accelerate once, here, so every level of the chain spends the same
        // currency: `consumed` is subtracted from `remaining` below, and a
        // per-node acceleration would make that subtraction mix units.
        let mut remaining = ergonomic_scroll_delta(normalize_scroll_delta(raw.delta));
        let mut cursor = Some(hit);

        while let Some(node) = cursor {
            cursor = parent_of(arena, node);

            let (offset_before, offset_after, consumed) =
                if let Some((offset_before, offset_after, consumed)) =
                    consume_scroll_delta(arena, node, remaining)
                {
                    (Some(offset_before), Some(offset_after), Some(consumed))
                } else {
                    (None, None, None)
                };

            let remaining_after =
                consumed.map(|c| Translation::new(remaining.x - c.x, remaining.y - c.y));

            let meta = self.make_meta(
                raw.timestamp,
                node,
                node,
                EventPhase::Target,
                EventSource::Scroll,
                raw.modifiers,
            );

            out.push(SemanticEvent::Scroll(ScrollEvent {
                meta,
                source: ScrollSource::Wheel,
                phase: if raw.is_inertial {
                    ScrollPhase::Momentum
                } else {
                    ScrollPhase::Move
                },
                delta: raw.delta,
                pixel_delta: remaining,
                scroll_target: node,
                offset_before,
                offset_after,
                consumed_delta: consumed,
                remaining_delta: remaining_after,
                is_inertial: raw.is_inertial,
                pointer: raw.pointer_id.map(|pointer_id| {
                    self.make_pointer_snapshot(
                        pointer_id,
                        None,
                        PointerButtons::default(),
                        raw.position,
                        Some(hit),
                        arena,
                    )
                }),
            }));

            // A node that scrolled takes its share out of the delta; one that
            // did not — not scrollable, or already at its end — passes the
            // whole thing on, which is what makes a chained scroll continue in
            // the outer container.
            if let Some(remaining_after) = remaining_after {
                remaining = remaining_after;
            }
            if scroll_delta_is_spent(remaining) {
                break;
            }
        }

        out
    }

    fn translate_key_down(
        &mut self,
        raw: &RawKeyboard,
        arena: &mut UiRuntime,
    ) -> Vec<SemanticEvent> {
        self.keyboard_modality = true;
        let mut out = Vec::new();

        match raw.named_key {
            Some(NamedKey::Escape) => {
                self.cancel_active_drags(
                    DragCancelReason::EscapePressed,
                    raw.timestamp,
                    raw.modifiers,
                    arena,
                    &mut out,
                );
            }
            _ => {}
        }

        out
    }

    /// What a key does by default, once widgets and the shortcuts on the focus
    /// path have passed on it.
    ///
    /// With Ctrl, Alt or Meta held a key is a shortcut or nothing, never its
    /// default action.
    pub(crate) fn translate_key_default(
        &mut self,
        raw: &RawKeyboard,
        arena: &mut UiRuntime,
    ) -> KeyDefault {
        let mut default = KeyDefault::default();
        if raw.state != xui_interface::events::KeyState::Down
            || raw.modifiers.ctrl
            || raw.modifiers.alt
            || raw.modifiers.meta
        {
            return default;
        }
        match raw.named_key {
            Some(NamedKey::Tab) => {
                let next = next_focusable(arena, arena.focused_node(), raw.modifiers.shift);
                self.change_focus(
                    arena,
                    next,
                    FocusReason::Keyboard,
                    EventSource::Keyboard,
                    raw.timestamp,
                    raw.modifiers,
                    &mut default.events,
                );
                default.claims_key = !default.events.is_empty();
            }
            Some(NamedKey::Enter | NamedKey::Space) if raw.is_repeat => {
                default.claims_key = self.claimed_key == raw.named_key;
            }
            Some(NamedKey::Enter | NamedKey::Space) => {
                // Typing is what keys do in a text field, so one it has no use
                // for activates nothing, and nothing around it either.
                let target = arena
                    .focused_node()
                    .filter(|node| !arena.node_view(*node).widget.edits_text());
                self.push_keyboard_click(target, raw, &mut default.events);
            }
            Some(NamedKey::ContextMenu) => {
                if let Some(target) = arena.focused_node() {
                    let position = node_center(arena, target);
                    let meta = self.make_meta(
                        raw.timestamp,
                        target,
                        target,
                        EventPhase::Target,
                        EventSource::Keyboard,
                        raw.modifiers,
                    );

                    default
                        .events
                        .push(SemanticEvent::ContextMenu(ContextMenuEvent {
                            meta,
                            trigger: ContextMenuTrigger::Keyboard,
                            pointer: None,
                            position,
                        }));
                }
            }
            _ => {}
        }
        default
    }

    /// Remembers whether the press of `raw` was used, for its repeats.
    pub(crate) fn note_key(&mut self, raw: &RawKeyboard, claimed: bool) {
        use xui_interface::events::KeyState;
        match raw.state {
            KeyState::Down if !raw.is_repeat => {
                self.claimed_key = raw.named_key.filter(|_| claimed);
            }
            KeyState::Up if self.claimed_key == raw.named_key => self.claimed_key = None,
            _ => {}
        }
    }

    fn translate_context_menu(
        &mut self,
        raw: &RawContextMenu,
        arena: &mut UiRuntime,
    ) -> Vec<SemanticEvent> {
        let target = match raw.position {
            Some(position) => arena.hit_test(position),
            None => arena.focused_node(),
        };

        let Some(target) = target else {
            return Vec::new();
        };

        let meta = self.make_meta(
            raw.timestamp,
            target,
            target,
            EventPhase::Target,
            EventSource::Pointer,
            raw.modifiers,
        );

        vec![SemanticEvent::ContextMenu(ContextMenuEvent {
            meta,
            trigger: raw.trigger,
            pointer: raw.pointer,
            position: raw.position.or_else(|| node_center(arena, target)),
        })]
    }

    fn translate_window_blur(
        &mut self,
        raw: &RawWindowEvent,
        arena: &mut UiRuntime,
    ) -> Vec<SemanticEvent> {
        self.last_move = None;
        // Its key up goes to another window.
        self.claimed_key = None;
        let mut out: Vec<SemanticEvent> = self
            .end_scrollbar_drag(arena, raw.timestamp, raw.modifiers)
            .into_iter()
            .collect();
        self.cancel_active_drags(
            DragCancelReason::WindowBlur,
            raw.timestamp,
            raw.modifiers,
            arena,
            &mut out,
        );

        let presses: Vec<_> = self
            .active_presses
            .drain()
            .map(|(_, press)| press)
            .collect();
        for press in presses {
            let pointer = self.synthetic_pointer_snapshot(press.pointer_id, press.current_position);
            let meta = self.make_meta(
                raw.timestamp,
                press.target,
                press.target,
                EventPhase::Target,
                EventSource::Pointer,
                raw.modifiers,
            );

            out.push(SemanticEvent::PressCancel(PressEvent {
                meta,
                press_id: press.press_id,
                pointer,
                press_target: press.target,
                start_position: press.start_position,
                current_position: press.current_position,
                delta: (press.current_position - press.start_position).into(),
                duration: Some(raw.timestamp.duration_since(press.started_at)),
                cancel_reason: Some(PressCancelReason::WindowBlur),
            }));
        }

        // Kept for when the window is back. A second blur has none to keep.
        if arena.focus_manager().is_active() {
            let resume = arena.focused_node().map(|node| FocusResume {
                node,
                focus_visible: arena
                    .node_view(node)
                    .state
                    .contains(xui_interface::WidgetState::FOCUS_VISIBLE),
            });
            arena.focus_manager_mut().deactivate(resume);
        }
        self.move_focus(
            arena,
            None,
            FocusReason::Window,
            EventSource::Window,
            false,
            raw.timestamp,
            raw.modifiers,
            &mut out,
        );
        // Told, not just forgotten: what is hovered would stay so, with no path
        // left for a later leave to end it along.
        for pointer_id in self.hover_paths.keys().copied().collect::<Vec<_>>() {
            let pointer = self.synthetic_pointer_snapshot(pointer_id, Point::zero());
            self.update_hover(
                pointer_id,
                PointerKind::Mouse,
                None,
                pointer,
                raw.timestamp,
                raw.modifiers,
                arena,
                &mut out,
            );
        }
        self.hover_paths.clear();

        out
    }

    /// Gives back the focus the window had when it stopped being active.
    fn translate_window_focus(
        &mut self,
        raw: &RawWindowEvent,
        arena: &mut UiRuntime,
    ) -> Vec<SemanticEvent> {
        let mut out = Vec::new();
        let Some(resume) = arena.focus_manager_mut().activate() else {
            return out;
        };
        if !is_focusable(arena, resume.node) {
            arena
                .focus_manager_mut()
                .set_start(Some(FocusStart::At(resume.node)));
            return out;
        }
        self.move_focus(
            arena,
            Some(resume.node),
            FocusReason::Window,
            EventSource::Window,
            resume.focus_visible,
            raw.timestamp,
            raw.modifiers,
            &mut out,
        );
        out
    }

    /// Where a pointer event is aimed.
    ///
    /// A captured pointer keeps aiming at the capturing node even once it has
    /// left that node's bounds — which is what makes drag-selecting out of a
    /// text input work. The translator used to keep a second, parallel capture
    /// map of its own that nothing ever wrote to, so raw dispatch honoured
    /// capture while semantic dispatch silently hit-tested instead. There is now
    /// one capture, owned by the runtime, and both layers read it.
    #[inline(always)]
    fn resolve_pointer_target(
        &self,
        _pointer_id: XuiPointerId,
        position: Point,
        arena: &UiRuntime,
    ) -> Option<NodeId> {
        arena
            .pointer_capture_node()
            .or_else(|| arena.hit_test(position))
    }

    fn make_pointer_snapshot(
        &self,
        pointer_id: XuiPointerId,
        button: Option<PointerButton>,
        buttons: PointerButtons,
        position: Point,
        target: Option<NodeId>,
        arena: &UiRuntime,
    ) -> PointerSnapshot {
        let target_local = target.map_or(position, |node| arena.to_local(node, position));

        PointerSnapshot {
            pointer_id,
            button,
            buttons,
            coords: PointerCoords {
                window: position,
                viewport: position,
                target_local,
                current_local: target_local,
            },
            is_primary: pointer_id == XuiPointerId::new(0),
            tilt_x: None,
            tilt_y: None,
        }
    }

    fn synthetic_pointer_snapshot(
        &self,
        pointer_id: XuiPointerId,
        position: Point,
    ) -> PointerSnapshot {
        PointerSnapshot {
            pointer_id,
            button: None,
            buttons: PointerButtons::default(),
            coords: PointerCoords {
                window: position,
                viewport: position,
                target_local: position,
                current_local: position,
            },
            is_primary: pointer_id == XuiPointerId::new(0),
            tilt_x: None,
            tilt_y: None,
        }
    }

    /// Hovers what is under the mouse now, when that changed without its
    /// moving.
    pub(crate) fn refresh_hover(
        &mut self,
        arena: &mut UiRuntime,
        timestamp: Instant,
    ) -> Vec<SemanticEvent> {
        let mut out = Vec::new();
        let Some(raw) = self.last_move.clone() else {
            return out;
        };
        if self.active_scrollbar_drag.is_some() {
            return out;
        }
        let target = self.resolve_pointer_target(raw.pointer_id, raw.position, arena);
        let pointer = self.make_pointer_snapshot(
            raw.pointer_id,
            raw.button,
            raw.buttons,
            raw.position,
            target,
            arena,
        );
        self.update_hover(
            raw.pointer_id,
            raw.kind,
            target,
            pointer,
            timestamp,
            raw.modifiers,
            arena,
            &mut out,
        );
        out
    }

    fn update_hover(
        &mut self,
        pointer_id: XuiPointerId,
        kind: PointerKind,
        new_target: Option<NodeId>,
        pointer: PointerSnapshot,
        timestamp: Instant,
        modifiers: Modifiers,
        arena: &mut UiRuntime,
        out: &mut Vec<SemanticEvent>,
    ) {
        let old_path = self
            .hover_paths
            .get(&pointer_id)
            .cloned()
            .unwrap_or_default();
        let new_path = new_target
            .map(|target| arena.event_path(target))
            .unwrap_or_default();

        if old_path == new_path {
            return;
        }

        let common = common_prefix_len(&old_path, &new_path);
        let left: Vec<NodeId> = old_path[common..].iter().rev().copied().collect();
        let entered: Vec<NodeId> = new_path[common..].to_vec();
        let old_target = old_path.last().copied();
        let new_target = new_path.last().copied();

        let mut push_boundary =
            |node: NodeId, hovered: bool, related_target, out: &mut Vec<SemanticEvent>| {
                let boundary_meta = self.make_meta(
                    timestamp,
                    node,
                    node,
                    EventPhase::Target,
                    EventSource::Pointer,
                    modifiers,
                );
                let boundary = PointerBoundaryEvent {
                    meta: boundary_meta,
                    pointer,
                    related_target,
                };
                out.push(if hovered {
                    SemanticEvent::PointerEnter(boundary)
                } else {
                    SemanticEvent::PointerLeave(boundary)
                });

                // Compatibility event. New handlers should use the explicit
                // enter/leave variants above.
                let meta = self.make_meta(
                    timestamp,
                    node,
                    node,
                    EventPhase::Target,
                    EventSource::Pointer,
                    modifiers,
                );
                out.push(SemanticEvent::Hovered(HoverEvent {
                    meta,
                    pointer,
                    hovered,
                    related_target,
                }));
            };

        for node in &left {
            push_boundary(*node, false, new_target, out);
        }

        for node in &entered {
            push_boundary(*node, true, old_target, out);
        }

        if new_path.is_empty() {
            self.hover_paths.remove(&pointer_id);
        } else {
            self.hover_paths.insert(pointer_id, new_path);
        }

        // Recorded for the platform cursor, which is resolved from the deepest
        // hovered node. Written here because this is the only place that knows
        // the path, rather than inferred from the order of the events above.
        if kind == PointerKind::Mouse {
            arena.event_state_mut().set_hovered(new_target);
        }
    }

    fn update_press_or_drag_on_move(
        &mut self,
        pointer_id: XuiPointerId,
        pointer: PointerSnapshot,
        timestamp: Instant,
        modifiers: Modifiers,
        arena: &UiRuntime,
        out: &mut Vec<SemanticEvent>,
    ) {
        if self.active_drags.contains_key(&pointer_id) {
            let event_id = self.alloc_event_id();
            let drag = self
                .active_drags
                .get_mut(&pointer_id)
                .expect("drag existence checked before update");
            let previous = drag.current_position;
            let current = pointer.coords.viewport;

            drag.previous_position = previous;
            drag.current_position = current;

            let meta = make_meta_with(
                event_id,
                timestamp,
                drag.source,
                drag.source,
                EventPhase::Target,
                EventSource::Pointer,
                modifiers,
            );

            out.push(SemanticEvent::DragMove(DragEvent {
                meta,
                drag_id: drag.drag_id,
                pointer,
                source: drag.source,
                over: arena.hit_test(current),
                start_position: drag.start_position,
                previous_position: previous,
                current_position: current,
                delta: (current - previous).into(),
                total_delta: (current - drag.start_position).into(),
                duration: None,
                cancel_reason: None,
            }));

            return;
        }

        let key = self
            .active_presses
            .keys()
            .find(|(active_pointer_id, _)| *active_pointer_id == pointer_id)
            .copied();

        let Some(key) = key else {
            return;
        };

        let current = pointer.coords.viewport;
        let Some(press) = self.active_presses.get_mut(&key) else {
            return;
        };

        press.current_position = current;
        if press.became_drag
            || distance(current, press.start_position) < self.config.drag_threshold
            || !is_draggable(arena, press.target)
        {
            return;
        }

        press.became_drag = true;
        let source = press.target;
        let start_position = press.start_position;
        let drag_id = self.alloc_drag_id();

        self.active_drags.insert(
            pointer_id,
            ActiveDrag {
                drag_id,
                pointer_id,
                source,
                start_position,
                previous_position: start_position,
                current_position: current,
                started_at: timestamp,
            },
        );

        let meta = self.make_meta(
            timestamp,
            source,
            source,
            EventPhase::Target,
            EventSource::Pointer,
            modifiers,
        );

        out.push(SemanticEvent::DragStart(DragEvent {
            meta,
            drag_id,
            pointer,
            source,
            over: arena.hit_test(current),
            start_position,
            previous_position: start_position,
            current_position: current,
            delta: (current - start_position).into(),
            total_delta: (current - start_position).into(),
            duration: None,
            cancel_reason: None,
        }));
    }

    fn change_focus(
        &mut self,
        arena: &mut UiRuntime,
        new_focused: Option<NodeId>,
        reason: FocusReason,
        source: EventSource,
        timestamp: Instant,
        modifiers: Modifiers,
        out: &mut Vec<SemanticEvent>,
    ) {
        if new_focused.is_some_and(|target| !is_focusable(arena, target)) {
            return;
        }
        let focus_visible = match reason {
            FocusReason::Keyboard => true,
            FocusReason::Pointer | FocusReason::Window => false,
            // e.g. a tab list moving focus on an arrow key.
            FocusReason::Programmatic | FocusReason::NodeRemoved | FocusReason::Disabled => {
                self.keyboard_modality
            }
        };
        arena.focus_manager_mut().set_start(None);
        if !arena.focus_manager().is_active() {
            if reason == FocusReason::Programmatic {
                // Not now: the window has no focus to give. When it does.
                arena
                    .focus_manager_mut()
                    .set_resume(new_focused.map(|node| FocusResume {
                        node,
                        focus_visible,
                    }));
                return;
            }
            // Input came, so the window is in use whatever the host said.
            arena.focus_manager_mut().activate();
        }
        self.move_focus(
            arena,
            new_focused,
            reason,
            source,
            focus_visible,
            timestamp,
            modifiers,
            out,
        );
    }

    /// Moves focus, whether or not the window is active, and says so.
    #[allow(clippy::too_many_arguments)]
    fn move_focus(
        &mut self,
        arena: &mut UiRuntime,
        new_focused: Option<NodeId>,
        reason: FocusReason,
        source: EventSource,
        focus_visible: bool,
        timestamp: Instant,
        modifiers: Modifiers,
        out: &mut Vec<SemanticEvent>,
    ) {
        let Some(transition) = arena.focus_manager_mut().commit(new_focused, reason) else {
            return;
        };
        let old_focused = transition.old;
        let new_focused = transition.new;

        if let Some(old) = old_focused {
            out.extend(self.blur_events(old, new_focused, reason, source, timestamp, modifiers));
        }

        if let Some(new) = new_focused {
            let focus_in_meta =
                self.make_meta(timestamp, new, new, EventPhase::Target, source, modifiers);
            out.push(SemanticEvent::FocusIn(FocusEvent {
                meta: focus_in_meta,
                old_focused,
                new_focused,
                related_target: old_focused,
                reason,
                focus_visible,
            }));

            let focus_meta =
                self.make_meta(timestamp, new, new, EventPhase::Target, source, modifiers);
            out.push(SemanticEvent::Focus(FocusEvent {
                meta: focus_meta,
                old_focused,
                new_focused,
                related_target: old_focused,
                reason,
                focus_visible,
            }));
        }
    }

    /// What `old` losing focus to `new_focused` is told as.
    fn blur_events(
        &mut self,
        old: NodeId,
        new_focused: Option<NodeId>,
        reason: FocusReason,
        source: EventSource,
        timestamp: Instant,
        modifiers: Modifiers,
    ) -> [SemanticEvent; 2] {
        let mut event = || FocusEvent {
            meta: self.make_meta(timestamp, old, old, EventPhase::Target, source, modifiers),
            old_focused: Some(old),
            new_focused,
            related_target: new_focused,
            reason,
            focus_visible: false,
        };
        [
            SemanticEvent::Blur(event()),
            SemanticEvent::FocusOut(event()),
        ]
    }

    /// What a focus the tree took away is told as.
    pub(crate) fn focus_loss_events(
        &mut self,
        loss: &FocusLoss,
        timestamp: Instant,
        modifiers: Modifiers,
    ) -> [SemanticEvent; 2] {
        self.blur_events(
            loss.node,
            None,
            loss.reason,
            EventSource::Programmatic,
            timestamp,
            modifiers,
        )
    }

    fn push_keyboard_click(
        &mut self,
        focused: Option<NodeId>,
        raw: &RawKeyboard,
        out: &mut Vec<SemanticEvent>,
    ) {
        if let Some(target) = focused {
            let meta = self.make_meta(
                raw.timestamp,
                target,
                target,
                EventPhase::Target,
                EventSource::Keyboard,
                raw.modifiers,
            );
            out.push(SemanticEvent::Click(ClickEvent {
                meta,
                activation: ActivationKind::Keyboard,
                pointer: None,
                button: None,
                click_count: 1,
                press_target: None,
                release_target: None,
                duration: None,
            }));
        }
    }

    fn cancel_active_drags(
        &mut self,
        reason: DragCancelReason,
        timestamp: Instant,
        modifiers: Modifiers,
        arena: &UiRuntime,
        out: &mut Vec<SemanticEvent>,
    ) {
        let drags: Vec<_> = self.active_drags.drain().map(|(_, drag)| drag).collect();
        for drag in drags {
            let pointer = self.make_pointer_snapshot(
                drag.pointer_id,
                None,
                PointerButtons::default(),
                drag.current_position,
                arena.hit_test(drag.current_position),
                arena,
            );
            let meta = self.make_meta(
                timestamp,
                drag.source,
                drag.source,
                EventPhase::Target,
                EventSource::Pointer,
                modifiers,
            );
            out.push(SemanticEvent::DragCancel(DragEvent {
                meta,
                drag_id: drag.drag_id,
                pointer,
                source: drag.source,
                over: None,
                start_position: drag.start_position,
                previous_position: drag.previous_position,
                current_position: drag.current_position,
                delta: (drag.current_position - drag.previous_position).into(),
                total_delta: (drag.current_position - drag.start_position).into(),
                duration: Some(timestamp.duration_since(drag.started_at)),
                cancel_reason: Some(reason),
            }));
        }
    }

    fn compute_click_count(
        &mut self,
        target: NodeId,
        button: PointerButton,
        position: Point,
        timestamp: Instant,
    ) -> u8 {
        let click_count = self
            .last_click
            .as_ref()
            .filter(|record| record.target == target)
            .filter(|record| record.button == button)
            .filter(|record| {
                timestamp.duration_since(record.timestamp) <= self.config.double_click_timeout
            })
            .filter(|record| {
                distance(record.position, position) <= self.config.double_click_max_distance
            })
            .map(|record| record.click_count.saturating_add(1))
            .unwrap_or(1);

        self.last_click = Some(ClickRecord {
            target,
            button,
            position,
            timestamp,
            click_count,
        });

        click_count
    }

    /// Scrolls for a navigation key nothing else claimed -- the default action
    /// a browser takes for a key its page did not handle.
    ///
    /// Aimed at the focused node, or the hovered one when nothing has focus,
    /// and chained like the wheel: the nearest scroll container that can still
    /// move along the key's axis takes the step.
    pub(crate) fn translate_keyboard_scroll(
        &mut self,
        raw: &RawKeyboard,
        arena: &mut UiRuntime,
    ) -> Vec<SemanticEvent> {
        let mut out = Vec::new();
        if raw.state != xui_interface::events::KeyState::Down
            || keyboard_scroll_target(raw, &ScrollMetrics::default()).is_none()
        {
            return out;
        }

        let mut cursor = arena.focused_node().or_else(|| arena.hovered_node());
        while let Some(node) = cursor {
            cursor = parent_of(arena, node);
            let Some(target) = arena
                .scroll_metrics(node)
                .and_then(|metrics| keyboard_scroll_target(raw, &metrics))
            else {
                continue;
            };
            if let Some(scroll) = arena.scroll_node_to(node, target) {
                out.push(self.scroll_offset_event(
                    scroll,
                    ScrollSource::Keyboard,
                    ScrollPhase::Move,
                    raw.timestamp,
                    raw.modifiers,
                    None,
                ));
                break;
            }
        }
        out
    }

    /// The `Scroll` event reporting a scroll the runtime already applied.
    ///
    /// Deltas follow the wheel's convention -- `consumed_delta` is
    /// `before - after` -- so a handler reads a programmatic or scrollbar
    /// scroll exactly as it reads a wheel one.
    pub(crate) fn scroll_offset_event(
        &mut self,
        scroll: AppliedScroll,
        source: ScrollSource,
        phase: ScrollPhase,
        timestamp: Instant,
        modifiers: Modifiers,
        pointer: Option<PointerSnapshot>,
    ) -> SemanticEvent {
        let event_source = match source {
            ScrollSource::Programmatic | ScrollSource::Layout => EventSource::Programmatic,
            ScrollSource::Scrollbar => EventSource::Pointer,
            ScrollSource::Keyboard => EventSource::Keyboard,
            ScrollSource::Wheel | ScrollSource::TouchPan | ScrollSource::Trackpad => {
                EventSource::Scroll
            }
        };
        let consumed = Translation::new(
            scroll.before.x - scroll.after.x,
            scroll.before.y - scroll.after.y,
        );
        SemanticEvent::Scroll(ScrollEvent {
            meta: self.make_meta(
                timestamp,
                scroll.node,
                scroll.node,
                EventPhase::Target,
                event_source,
                modifiers,
            ),
            source,
            phase,
            delta: ScrollDelta::Pixels(consumed),
            pixel_delta: consumed,
            scroll_target: scroll.node,
            offset_before: Some(scroll.before.into()),
            offset_after: Some(scroll.after.into()),
            consumed_delta: Some(consumed),
            remaining_delta: Some(Translation::zero()),
            is_inertial: false,
            pointer,
        })
    }

    /// A primary press on a scrollbar. It belongs to the scrollbar alone:
    /// content underneath sees no press, click or focus change.
    ///
    /// On the thumb it starts a drag. On the track it pages one viewport
    /// toward the pointer.
    fn press_scrollbar(
        &mut self,
        raw: &RawPointerButton,
        hit: ScrollbarHit,
        arena: &mut UiRuntime,
    ) -> Vec<SemanticEvent> {
        let mut out = Vec::new();
        let (Some(part), Some(metrics)) = (
            arena.scrollbar_part(hit.node, hit.axis),
            arena.scroll_metrics(hit.node),
        ) else {
            return out;
        };

        if hit.on_thumb {
            self.active_scrollbar_drag = Some(ScrollbarDrag {
                pointer_id: raw.pointer_id,
                node: hit.node,
                axis: hit.axis,
                start_pointer: part.along(raw.position),
                start_offset: part.along(metrics.offset),
            });
            // Capture keeps the cursor and every later move aimed at the
            // container once the pointer leaves the bar.
            arena.event_state_mut().capture_pointer(hit.node);
            let pointer = self.make_pointer_snapshot(
                raw.pointer_id,
                Some(raw.button),
                raw.buttons,
                raw.position,
                Some(hit.node),
                arena,
            );
            out.push(self.scroll_offset_event(
                AppliedScroll {
                    node: hit.node,
                    before: metrics.offset,
                    after: metrics.offset,
                },
                ScrollSource::Scrollbar,
                ScrollPhase::Start,
                raw.timestamp,
                raw.modifiers,
                Some(pointer),
            ));
            return out;
        }

        let page = scroll_page_step(part.along(Point::new(
            metrics.viewport_size.width,
            metrics.viewport_size.height,
        )));
        let before_thumb = part
            .thumb
            .is_some_and(|thumb| part.along(raw.position) < part.along(thumb.min));
        let current = part.along(metrics.offset);
        let next = if before_thumb {
            current - page
        } else {
            current + page
        };
        if let Some(scroll) = arena.scroll_node_to(hit.node, part.with_along(metrics.offset, next))
        {
            let pointer = self.make_pointer_snapshot(
                raw.pointer_id,
                Some(raw.button),
                raw.buttons,
                raw.position,
                Some(hit.node),
                arena,
            );
            out.push(self.scroll_offset_event(
                scroll,
                ScrollSource::Scrollbar,
                ScrollPhase::Move,
                raw.timestamp,
                raw.modifiers,
                Some(pointer),
            ));
        }
        out
    }

    fn drag_scrollbar(
        &mut self,
        drag: ScrollbarDrag,
        raw: &RawPointerMove,
        arena: &mut UiRuntime,
    ) -> Vec<SemanticEvent> {
        let mut out = Vec::new();
        let (Some(part), Some(metrics)) = (
            arena.scrollbar_part(drag.node, drag.axis),
            arena.scroll_metrics(drag.node),
        ) else {
            // The container unmounted, or stopped scrolling, mid-drag.
            out.extend(self.end_scrollbar_drag(arena, raw.timestamp, raw.modifiers));
            return out;
        };

        let travel = part.travel();
        if travel <= 0.0 {
            return out;
        }
        let moved = part.along(raw.position) - drag.start_pointer;
        let next = drag.start_offset + moved * (part.max_offset / travel);
        if let Some(scroll) = arena.scroll_node_to(drag.node, part.with_along(metrics.offset, next))
        {
            let pointer = self.make_pointer_snapshot(
                raw.pointer_id,
                raw.button,
                raw.buttons,
                raw.position,
                Some(drag.node),
                arena,
            );
            out.push(self.scroll_offset_event(
                scroll,
                ScrollSource::Scrollbar,
                ScrollPhase::Move,
                raw.timestamp,
                raw.modifiers,
                Some(pointer),
            ));
        }
        out
    }

    /// Ends a thumb drag and reports its `End` phase, unless the container is
    /// gone or no longer scrolls -- there is then no offset left to report.
    fn end_scrollbar_drag(
        &mut self,
        arena: &mut UiRuntime,
        timestamp: Instant,
        modifiers: Modifiers,
    ) -> Option<SemanticEvent> {
        let drag = self.active_scrollbar_drag.take()?;
        if arena.pointer_capture_node() == Some(drag.node) {
            arena.event_state_mut().release_pointer_capture();
        }
        let offset = arena.scroll_metrics(drag.node)?.offset;
        Some(self.scroll_offset_event(
            AppliedScroll {
                node: drag.node,
                before: offset,
                after: offset,
            },
            ScrollSource::Scrollbar,
            ScrollPhase::End,
            timestamp,
            modifiers,
            None,
        ))
    }

    fn make_meta(
        &mut self,
        timestamp: Instant,
        target: NodeId,
        current_target: NodeId,
        phase: EventPhase,
        source: EventSource,
        modifiers: Modifiers,
    ) -> EventMeta {
        make_meta_with(
            self.alloc_event_id(),
            timestamp,
            target,
            current_target,
            phase,
            source,
            modifiers,
        )
    }
}

/// Where a scroll key moves a container with `metrics`, or `None` when `raw` is
/// not a scroll key.
///
/// Keys held with Ctrl, Alt or Meta are left alone: those combinations belong
/// to the platform and to application shortcuts. Shift only turns Space into
/// a page back.
fn keyboard_scroll_target(raw: &RawKeyboard, metrics: &ScrollMetrics) -> Option<Point> {
    let modifiers = raw.modifiers;
    if modifiers.ctrl || modifiers.alt || modifiers.meta {
        return None;
    }
    let offset = metrics.offset;
    let page = scroll_page_step(metrics.viewport_size.height);
    let vertical = |y: f32| Some(Point::new(offset.x, y));
    match raw.named_key? {
        NamedKey::Space if modifiers.shift => vertical(offset.y - page),
        NamedKey::Space => vertical(offset.y + page),
        _ if modifiers.shift => None,
        NamedKey::ArrowDown => vertical(offset.y + SCROLL_LINE_STEP),
        NamedKey::ArrowUp => vertical(offset.y - SCROLL_LINE_STEP),
        NamedKey::ArrowRight => Some(Point::new(offset.x + SCROLL_LINE_STEP, offset.y)),
        NamedKey::ArrowLeft => Some(Point::new(offset.x - SCROLL_LINE_STEP, offset.y)),
        NamedKey::PageDown => vertical(offset.y + page),
        NamedKey::PageUp => vertical(offset.y - page),
        NamedKey::Home => vertical(0.0),
        NamedKey::End => vertical(f32::INFINITY),
        _ => None,
    }
}

fn make_meta_with(
    id: EventId,
    timestamp: Instant,
    target: NodeId,
    current_target: NodeId,
    phase: EventPhase,
    source: EventSource,
    modifiers: Modifiers,
) -> EventMeta {
    EventMeta {
        id,
        timestamp,
        target,
        current_target,
        phase,
        source,
        modifiers,
    }
}

fn common_prefix_len(a: &[NodeId], b: &[NodeId]) -> usize {
    let mut i = 0;
    while i < a.len() && i < b.len() && a[i] == b[i] {
        i += 1;
    }
    i
}

fn distance(a: Point, b: Point) -> f32 {
    a.distance_to(b)
}

fn normalize_scroll_delta(delta: ScrollDelta) -> Translation {
    match delta {
        ScrollDelta::Pixels(delta) => delta,
        ScrollDelta::Lines(delta) => Translation::new(delta.x * 16.0, delta.y * 16.0),
        ScrollDelta::Pages(delta) => Translation::new(delta.x * 800.0, delta.y * 800.0),
    }
}

fn parent_of(arena: &UiRuntime, node: NodeId) -> Option<NodeId> {
    arena.parent(node)
}

fn nearest_focusable_ancestor(arena: &UiRuntime, target: NodeId) -> Option<NodeId> {
    let mut cursor = Some(target);
    while let Some(node_id) = cursor {
        if is_focusable(arena, node_id) {
            return Some(node_id);
        }
        cursor = parent_of(arena, node_id);
    }
    None
}

fn is_focusable(arena: &UiRuntime, node_id: NodeId) -> bool {
    arena.is_focusable(node_id)
}

fn is_draggable(arena: &UiRuntime, node_id: NodeId) -> bool {
    arena.has_drag_callbacks(node_id)
}

fn next_focusable(arena: &UiRuntime, focused: Option<NodeId>, reverse: bool) -> Option<NodeId> {
    let focusables = focusable_nodes(arena);
    if focusables.is_empty() {
        return None;
    }

    let Some(focused) = focused else {
        if let Some(start) = arena.focus_manager().start() {
            return next_from_start(arena, start, reverse);
        }
        return if reverse {
            focusables.last().copied()
        } else {
            focusables.first().copied()
        };
    };

    let Some(current) = focusables.iter().position(|node| *node == focused) else {
        return if reverse {
            focusables.last().copied()
        } else {
            focusables.first().copied()
        };
    };
    let next = if reverse {
        current
            .checked_sub(1)
            .unwrap_or_else(|| focusables.len().saturating_sub(1))
    } else {
        (current + 1) % focusables.len()
    };

    focusables.get(next).copied()
}

fn focusable_nodes(arena: &UiRuntime) -> Vec<NodeId> {
    ordered_focusables(arena, None)
        .0
        .into_iter()
        .map(|(_, node)| node)
        .collect()
}

/// A place in the tab order: positive tab indices first, by index, then the
/// rest, each in document order.
type TabOrder = (u8, i32, usize);

/// Every node Tab stops at, in order, and the place `start` is at among them.
fn ordered_focusables(
    arena: &UiRuntime,
    start: Option<FocusStart>,
) -> (Vec<(TabOrder, NodeId)>, Option<TabOrder>) {
    let mut out = Vec::new();
    let mut stack = vec![(arena.root(), 0usize)];
    let mut document_order = 0usize;
    // The depth of the node the place comes after the whole subtree of, while
    // that subtree is being walked.
    let mut within = None;
    let mut place = None;

    while let Some((node_id, depth)) = stack.pop() {
        match start {
            Some(FocusStart::At(node)) if node == node_id => place = Some(document_order),
            Some(FocusStart::After(node)) if node == node_id => {
                within = Some(depth);
                place = Some(document_order);
            }
            _ => match within {
                Some(top) if depth > top => place = Some(document_order),
                _ => within = None,
            },
        }
        if arena.is_sequentially_focusable(node_id) {
            let tab_index = arena.tab_index(node_id).unwrap_or(0);
            let order = if tab_index > 0 {
                (0, tab_index, document_order)
            } else {
                (1, 0, document_order)
            };
            out.push((order, node_id));
        }
        document_order += 1;
        stack.extend(
            arena
                .children(node_id)
                .rev()
                .map(|child| (child, depth + 1)),
        );
    }

    out.sort_unstable_by_key(|(order, _)| *order);
    (out, place.map(|order| (1, 0, order)))
}

/// The next stop from a place nothing focused is at, around the ends like any.
fn next_from_start(arena: &UiRuntime, start: FocusStart, reverse: bool) -> Option<NodeId> {
    let (nodes, place) = ordered_focusables(arena, Some(start));
    let split = place.map_or(0, |place| {
        nodes.partition_point(|(order, _)| *order <= place)
    });
    let next = if reverse {
        nodes[..split].last().or(nodes.last())
    } else {
        nodes.get(split).or(nodes.first())
    };
    next.map(|(_, node)| *node)
}

fn node_center(arena: &UiRuntime, node_id: NodeId) -> Option<Point> {
    let layout = arena.visual_layout(node_id);
    Some(Point::new(
        layout.x() + layout.width() * 0.5,
        layout.y() + layout.height() * 0.5,
    ))
}

fn consume_scroll_delta(
    arena: &mut UiRuntime,
    node_id: NodeId,
    delta: Translation,
) -> Option<(Translation, Translation, Translation)> {
    let node = arena.node(node_id)?;
    let direction = node.target_style.scroll.direction;
    if !direction.is_scrollable() {
        return None;
    }

    let max_x = if direction.allows_horizontal() {
        (node.content_size.width - node.layout.width()).max(0.0)
    } else {
        0.0
    };
    let max_y = if direction.allows_vertical() {
        (node.content_size.height - node.layout.height()).max(0.0)
    } else {
        0.0
    };
    if max_x <= 0.0 && max_y <= 0.0 {
        return None;
    }

    let offset_before = node.scroll_offset;
    // `delta` arrives already accelerated, from `translate_wheel`.
    let offset_after = Point::new(
        (offset_before.x - delta.x).clamp(0.0, max_x),
        (offset_before.y - delta.y).clamp(0.0, max_y),
    );
    if offset_after == offset_before {
        return None;
    }

    let consumed = Translation::new(
        offset_before.x - offset_after.x,
        offset_before.y - offset_after.y,
    );
    arena.set_scroll_offset(node_id, offset_after);

    Some((offset_before.into(), offset_after.into(), consumed))
}

/// Whether what is left of a wheel delta is too small to move anything, per
/// axis. Exact zero is the wrong test: `remaining - consumed` carries float
/// residue, and a leftover of 1e-6 would keep walking the chain and nudge every
/// scrollable ancestor by a sub-pixel.
fn scroll_delta_is_spent(delta: Translation) -> bool {
    const EPSILON: f32 = 0.01;
    delta.x.abs() < EPSILON && delta.y.abs() < EPSILON
}

fn ergonomic_scroll_delta(delta: Translation) -> Translation {
    let magnitude = (delta.x * delta.x + delta.y * delta.y).sqrt();
    let factor = scroll_acceleration_factor(magnitude);
    Translation::new(delta.x * factor, delta.y * factor)
}

fn scroll_acceleration_factor(magnitude: f32) -> f32 {
    const MIN_ACCELERATION_MAGNITUDE: f32 = 80.0;
    const FULL_ACCELERATION_MAGNITUDE: f32 = 160.0;
    const MAX_ACCELERATION: f32 = 2.75;

    if magnitude <= MIN_ACCELERATION_MAGNITUDE {
        return 1.0;
    }

    let progress = ((magnitude - MIN_ACCELERATION_MAGNITUDE)
        / (FULL_ACCELERATION_MAGNITUDE - MIN_ACCELERATION_MAGNITUDE))
        .clamp(0.0, 1.0);
    1.0 + (MAX_ACCELERATION - 1.0) * progress
}

#[cfg(test)]
mod tests {
    use super::*;
    #[allow(unused_imports)]
    use crate::test_prelude::*;

    fn append(arena: &mut UiRuntime, widget: impl ErasedDraft + 'static) -> NodeId {
        let widget = widget;
        let node = arena.create_node(Box::new(widget));
        arena.place(arena.root(), node, None);
        node
    }

    #[test]
    fn sequential_focus_uses_tab_index_and_skips_negative_values() {
        let mut arena = UiRuntime::new();
        let zero = append(&mut arena, container().with::<container::tab_index>(0));
        let second = append(&mut arena, container().with::<container::tab_index>(2));
        let first = append(&mut arena, container().with::<container::tab_index>(1));
        let negative = append(&mut arena, container().with::<container::tab_index>(-1));
        let disabled = append(
            &mut arena,
            container()
                .with::<container::focusable>(false)
                .with::<container::tab_index>(0),
        );

        assert_eq!(focusable_nodes(&arena), vec![first, second, zero]);
        assert!(is_focusable(&arena, negative));
        assert!(!is_focusable(&arena, disabled));
    }

    #[test]
    fn tab_from_programmatic_only_focus_enters_at_order_boundary() {
        let mut arena = UiRuntime::new();
        let first = append(&mut arena, container().with::<container::tab_index>(0));
        let second = append(&mut arena, container().with::<container::tab_index>(0));
        let programmatic = append(&mut arena, container().with::<container::tab_index>(-1));

        assert_eq!(
            next_focusable(&arena, Some(programmatic), false),
            Some(first)
        );
        assert_eq!(
            next_focusable(&arena, Some(programmatic), true),
            Some(second)
        );
    }

    // ---- nested scrolling -------------------------------------------------

    use crate::app::App;
    use crate::render::{FrameView, RenderBackend};
    use crate::test_prelude::{IntoTree, StaticTree};
    use crate::text::{TextHost, testing::ZeroTextBackend};
    use core::convert::Infallible;
    use xui_interface::{Color, Size};

    #[derive(Default)]
    struct NullBackend;

    impl<T> RenderBackend<T> for NullBackend {
        type Error = Infallible;
        fn begin_frame(
            &mut self,
            _window: xui_interface::WindowId,
            _size: Size<f32>,
        ) -> Result<(), Self::Error> {
            Ok(())
        }
        fn submit(&mut self, _frame: &FrameView<'_>, _text: &mut T) -> Result<(), Self::Error> {
            Ok(())
        }
        fn end_frame(&mut self) -> Result<(), Self::Error> {
            Ok(())
        }
    }

    /// A 200x200 vertical scroller holding a 200x100 vertical scroller (whose
    /// content is 400 tall) followed by a 200x400 filler, so both levels have
    /// somewhere to scroll.
    fn nested_scroll_root() -> StaticTree {
        container()
            .with::<container::width>(200.0)
            .with::<container::height>(200.0)
            .with::<container::scroll_direction>(xui_interface::ScrollDirectionStyle::Vertical)
            .into_tree(vec![
                container()
                    .with::<container::style>(
                        StyleOf::<Container>::new()
                            .with::<container::width>(200.0)
                            .with::<container::height>(100.0)
                            .with::<container::scroll_direction>(
                                xui_interface::ScrollDirectionStyle::Vertical,
                            ),
                    )
                    .into_tree(vec![
                        container()
                            .with::<container::style>(
                                StyleOf::<Container>::new()
                                    .with::<container::width>(200.0)
                                    .with::<container::height>(400.0)
                                    .with::<container::background>(Color::hex("#3b82f6")),
                            )
                            .into_tree(Vec::new()),
                    ]),
                container()
                    .with::<container::style>(
                        StyleOf::<Container>::new()
                            .with::<container::width>(200.0)
                            .with::<container::height>(400.0),
                    )
                    .into_tree(Vec::new()),
            ])
    }

    thread_local! {
        static SCROLL_CONTROLLER: crate::scroll::ScrollController =
            crate::scroll::ScrollController::new();
        static SCROLL_SOURCES: std::cell::RefCell<Vec<(ScrollSource, f32)>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    fn controlled_scroll_root() -> StaticTree {
        container()
            .with::<container::width>(200.0)
            .with::<container::height>(100.0)
            .with::<container::scroll_direction>(xui_interface::ScrollDirectionStyle::Vertical)
            .with::<container::scroll_controller>(SCROLL_CONTROLLER.with(Clone::clone))
            .with_on::<container::on_scroll, _>(|event, _| {
                if let Some(after) = event.offset_after {
                    SCROLL_SOURCES.with(|sources| {
                        sources.borrow_mut().push((event.source, after.y));
                    });
                }
            })
            .into_tree(vec![
                container()
                    .with::<container::style>(
                        StyleOf::<Container>::new()
                            .with::<container::width>(200.0)
                            .with::<container::height>(400.0),
                    )
                    .into_tree(Vec::new()),
            ])
    }

    #[test]
    fn a_controller_request_applies_on_the_next_render_as_a_programmatic_scroll() {
        let mut app = App::new(|app| {
            app.mount_static(controlled_scroll_root());
        });
        app.resize(app.main_window(), Size::new(200.0, 200.0));
        let mut text = TextHost::new(ZeroTextBackend);
        let mut backend = NullBackend;
        for _ in 0..3 {
            app.render(app.main_window(), &mut backend, &mut text)
                .expect("null backend");
        }

        let controller = SCROLL_CONTROLLER.with(Clone::clone);
        assert!(controller.is_bound());
        assert!(controller.scroll_to_y(120.0));
        assert!(app.is_dirty(), "a pending request must schedule a frame");

        app.render(app.main_window(), &mut backend, &mut text)
            .expect("null backend");

        let node = controller.node_id().expect("still bound");
        assert_eq!(app.ui_runtime().node(node).unwrap().scroll_offset.y, 120.0);
        assert_eq!(controller.offset().y, 120.0);
        SCROLL_SOURCES.with(|sources| {
            assert_eq!(*sources.borrow(), vec![(ScrollSource::Programmatic, 120.0)]);
        });
    }

    thread_local! {
        static CLAMP_CONTROLLER: crate::scroll::ScrollController =
            crate::scroll::ScrollController::new();
        static CLAMP_SCROLLS: std::cell::RefCell<Vec<(ScrollSource, f32)>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    /// A scroller as tall as the window over 400px of content.
    fn filling_scroll_root() -> StaticTree {
        container()
            .with::<container::style>(
                StyleOf::<Container>::new()
                    .with::<container::width>(200.0)
                    .with::<container::height>(xui_interface::core::Sizing::Fill)
                    .with::<container::scroll_direction>(
                        xui_interface::ScrollDirectionStyle::Vertical,
                    ),
            )
            .with::<container::scroll_controller>(CLAMP_CONTROLLER.with(Clone::clone))
            .with_on::<container::on_scroll, _>(|event, _| {
                if let Some(after) = event.offset_after {
                    CLAMP_SCROLLS.with(|scrolls| {
                        scrolls.borrow_mut().push((event.source, after.y));
                    });
                }
            })
            .into_tree(vec![
                container()
                    .with::<container::style>(
                        StyleOf::<Container>::new()
                            .with::<container::width>(200.0)
                            .with::<container::height>(400.0),
                    )
                    .into_tree(Vec::new()),
            ])
    }

    #[test]
    fn growing_the_viewport_under_a_scrolled_container_reports_a_layout_scroll() {
        let mut app = App::new(|app| {
            app.mount_static(filling_scroll_root());
        });
        app.resize(app.main_window(), Size::new(200.0, 200.0));
        let mut text = TextHost::new(ZeroTextBackend);
        let mut backend = NullBackend;
        for _ in 0..3 {
            app.render(app.main_window(), &mut backend, &mut text)
                .expect("null backend");
        }

        let controller = CLAMP_CONTROLLER.with(Clone::clone);
        assert_eq!(controller.metrics().max_offset.y, 200.0);
        assert!(controller.scroll_to_end());
        app.render(app.main_window(), &mut backend, &mut text)
            .expect("null backend");
        assert_eq!(controller.offset().y, 200.0);

        // 350px of viewport over 400px of content leaves only 50px of offset.
        app.resize(app.main_window(), Size::new(200.0, 350.0));
        app.render(app.main_window(), &mut backend, &mut text)
            .expect("null backend");

        assert_eq!(controller.offset().y, 50.0);
        CLAMP_SCROLLS.with(|scrolls| {
            assert_eq!(
                *scrolls.borrow(),
                vec![
                    (ScrollSource::Programmatic, 200.0),
                    (ScrollSource::Layout, 50.0)
                ]
            );
        });
    }

    struct ScrollHarness {
        app: App,
        text: TextHost<ZeroTextBackend>,
        backend: NullBackend,
        outer: NodeId,
        inner: NodeId,
    }

    impl ScrollHarness {
        fn new() -> Self {
            let mut app = App::new(|app| {
                app.mount_static(nested_scroll_root());
            });
            app.resize(app.main_window(), Size::new(200.0, 200.0));
            let mut text = TextHost::new(ZeroTextBackend);
            let mut backend = NullBackend;
            for _ in 0..3 {
                app.render(app.main_window(), &mut backend, &mut text)
                    .expect("null backend");
            }
            let (outer, inner) = {
                let rt = app.ui_runtime();
                let outer = rt.children(rt.root()).next().expect("outer mounted");
                let inner = rt.children(outer).next().expect("inner mounted");
                (outer, inner)
            };
            Self {
                app,
                text,
                backend,
                outer,
                inner,
            }
        }

        fn wheel(&mut self, y: f32) {
            let event = RawEvent::Wheel(RawWheel {
                position: Point::new(100.0, 50.0),
                delta: ScrollDelta::Pixels(Translation::new(0.0, y)),
                device_id: None,
                pointer_id: None,
                modifiers: Modifiers::default(),
                timestamp: Instant::now(),
                is_inertial: false,
            });
            self.app
                .dispatch_event(self.app.main_window(), event, &mut self.text);
            self.app
                .render(self.app.main_window(), &mut self.backend, &mut self.text)
                .expect("null backend");
        }

        fn offset_y(&self, node: NodeId) -> f32 {
            self.app
                .ui_runtime()
                .node(node)
                .expect("node")
                .scroll_offset
                .y
        }
    }

    #[test]
    fn a_wheel_over_an_inner_scroller_leaves_the_outer_one_alone() {
        let mut harness = ScrollHarness::new();
        harness.wheel(-50.0);

        assert_eq!(harness.offset_y(harness.inner), 50.0);
        assert_eq!(
            harness.offset_y(harness.outer),
            0.0,
            "the inner scroller consumed the whole wheel delta"
        );
    }

    #[test]
    fn the_delta_chains_to_the_outer_scroller_once_the_inner_one_is_at_its_end() {
        let mut harness = ScrollHarness::new();
        // Inner content is 400 tall in a 100 tall box: 300 of travel.
        for _ in 0..8 {
            harness.wheel(-50.0);
        }
        assert_eq!(
            harness.offset_y(harness.inner),
            300.0,
            "inner is at its end"
        );
        assert!(
            harness.offset_y(harness.outer) > 0.0,
            "the leftover delta should have moved the outer scroller"
        );
    }
}
