//! Keyboard focus through real components and the whole runtime.

use std::cell::{Cell, RefCell};
use std::time::Instant;
use xui_components::*;
use xui_core::prelude::*;
use xui_core::widgets::WidgetType;
use xui_cosmic::CosmicEngine;
use xui_editor::{BufferHandle, EditorHandle, EditorView};
use xui_interface::events::*;
use xui_interface::{NodeId, WidgetState};
use xui_macros::component;

#[derive(Clone, Copy, PartialEq)]
enum Case {
    Radio,
    Editor,
    Dialog,
    Button,
    Removed,
    Input,
}

thread_local! {
    static CASE: Cell<Case> = const { Cell::new(Case::Radio) };
    static CHANGES: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
    static BUFFER: BufferHandle = BufferHandle::new("");
}

fn record(what: &'static str) {
    CHANGES.with(|changes| changes.borrow_mut().push(what));
}

fn changes() -> Vec<&'static str> {
    CHANGES.with(|changes| changes.borrow().clone())
}

#[component]
fn focus_cases() {
    let case: Case = CASE.get();
    let gone: bool = state!(false);
    // With its default keymap, which binds Tab: a `textarea` unbinds it.
    let editor: EditorHandle = EditorHandle::from_view(EditorView::new(&BUFFER.with(Clone::clone)));
    view! {
        column(width: Sizing::Fill, height: Sizing::Fill) {
            match *case {
                Case::Radio => radio_group(
                    orientation: SelectionOrientation::Horizontal,
                    items: vec![RadioItem::new("a", "A", "A"), RadioItem::new("b", "B", "B")],
                ),
                Case::Editor => column() {
                    text_surface(model: editor.surface(), width: 200.0, height: 80.0)
                    checkbox(label: view! { text("after") })
                },
                Case::Dialog => column() {
                    checkbox(
                        label: view! { text("background") },
                        on_change: |_cx, _value| record("background"),
                    )
                    dialog(open: Some(true)) { text("content") }
                },
                Case::Removed => column(
                    focusable: false,
                    on_focus_out: |_cx| {
                        record("out");
                        EventResult::Ignored
                    },
                ) {
                    if !*gone {
                        container(
                            tab_index: 0,
                            on_click: |cx| {
                                gone.set(cx, true);
                                EventResult::Consumed
                            },
                        ) { text("remove me") }
                    }
                },
                Case::Input => xui_components::input(),
                Case::Button => xui_components::button(text: "Go", on_click: |_cx, _| record("click")),
            }
        }
    }
}

fn root(app: &mut App) {
    app.mount::<FocusCases>(FocusCasesProps {});
}

struct Harness {
    runtime: GuiRuntime<MockRenderBackend, CosmicEngine>,
}

impl Harness {
    fn new(case: Case) -> Self {
        CASE.set(case);
        CHANGES.with(|changes| changes.borrow_mut().clear());
        let mut runtime = GuiRuntime::new(
            App::new(root),
            MockRenderBackend::default(),
            CosmicEngine::new(1.0),
        );
        runtime.handle_event(RuntimeEvent::Resize(Size::new(400.0, 200.0)));
        runtime.frame().unwrap();
        Self { runtime }
    }

    fn event(&mut self, key: NamedKey, is_repeat: bool) {
        self.runtime
            .handle_event(RuntimeEvent::Input(RawEvent::Keyboard(RawKeyboard {
                physical_key: PhysicalKey::Unidentified,
                named_key: Some(key),
                state: KeyState::Down,
                text: None,
                modifiers: Modifiers::default(),
                timestamp: Instant::now(),
                is_repeat,
            })));
        self.runtime.frame().unwrap();
    }

    /// One key down, and no key up that could deliver what it left behind.
    fn key(&mut self, key: NamedKey) {
        self.event(key, false);
    }

    fn focused(&self) -> Option<(NodeId, WidgetType)> {
        let tree = self.runtime.app().ui_runtime();
        let mut stack = vec![tree.root()];
        while let Some(id) = stack.pop() {
            let node = tree.node(id).unwrap();
            if node.state.contains(WidgetState::FOCUSED) {
                return Some((id, node.node_type));
            }
            stack.extend(tree.children(id));
        }
        None
    }
}

#[test]
fn an_arrow_key_moves_focus_within_the_event() {
    let mut h = Harness::new(Case::Radio);
    h.key(NamedKey::Tab);
    let first = h.focused();
    assert!(first.is_some());
    h.key(NamedKey::ArrowRight);
    assert!(h.focused().is_some());
    assert_ne!(first, h.focused());
}

#[test]
fn a_tab_the_editor_takes_does_not_move_focus() {
    BUFFER.with(|buffer| buffer.set_text(""));
    let mut h = Harness::new(Case::Editor);
    h.key(NamedKey::Tab);
    let editor = h.focused();
    assert_eq!(editor.map(|(_, kind)| kind), Some(WidgetType::TextSurface));
    h.key(NamedKey::Tab);
    assert!(!BUFFER.with(BufferHandle::text).is_empty());
    assert_eq!(h.focused(), editor);
}

#[test]
fn holding_enter_on_a_button_clicks_it_once() {
    let mut h = Harness::new(Case::Button);
    h.key(NamedKey::Tab);
    h.key(NamedKey::Enter);
    h.event(NamedKey::Enter, true);
    h.event(NamedKey::Enter, true);
    assert_eq!(changes(), ["click"]);
}

/// Without another event: the frame that removes the node says so.
#[test]
fn a_node_that_removes_itself_tells_its_ancestors_with_the_frame() {
    let mut h = Harness::new(Case::Removed);
    h.key(NamedKey::Tab);
    assert!(h.focused().is_some());
    h.key(NamedKey::Enter);
    assert_eq!(h.focused(), None);
    assert_eq!(changes(), ["out"]);
}

/// Switching away and back leaves the user typing where they were.
#[test]
fn a_text_field_has_its_input_session_again_when_the_window_is_back() {
    let mut h = Harness::new(Case::Input);
    h.key(NamedKey::Tab);
    let session = |h: &Harness| h.runtime.platform_output().text_input.is_some();
    assert!(session(&h));
    for active in [false, true] {
        let raw = RawWindowEvent {
            timestamp: Instant::now(),
            modifiers: Modifiers::default(),
        };
        h.runtime.handle_event(RuntimeEvent::Input(if active {
            RawEvent::WindowFocus(raw)
        } else {
            RawEvent::WindowBlur(raw)
        }));
        h.runtime.frame().unwrap();
        assert_eq!(session(&h), active);
        assert_eq!(h.focused().is_some(), active);
    }
}

#[test]
#[ignore = "focus step 3: no focus scopes"]
fn the_keyboard_does_not_reach_behind_a_modal_dialog() {
    let mut h = Harness::new(Case::Dialog);
    for _ in 0..4 {
        h.key(NamedKey::Tab);
        h.key(NamedKey::Space);
    }
    assert!(changes().is_empty(), "{:?}", changes());
}
