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
    PortalPolicy,
    ModalCommands,
    OpenDialog,
    OpenAtStart,
    Toolbar,
    EffectFocus,
    Tooltip,
    InitialFocus,
    Menu,
    DropDown,
    Tree,
    Grid,
    Palette,
}

const NAMES: [&str; 4] = ["zero", "one", "two", "three"];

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
    let trapping: bool = state!(false);
    let open: bool = state!(false);
    // Opens the dialog from inside the first frame, ahead of its build.
    let _opener: Ticker = ticker!(|cx, _frame| {
        if *case == Case::OpenAtStart {
            open.set(cx, true);
        }
        Tick::Stop
    });
    let seen: bool = state!(false);
    let field: FocusHandle = FocusHandle::new();
    let second: FocusHandle = FocusHandle::new();
    effect!(|_cx| if *case == Case::EffectFocus {
        field.focus();
    });
    // With its default keymap, which binds Tab: a `textarea` unbinds it.
    let editor: EditorHandle = EditorHandle::from_view(EditorView::new(&BUFFER.with(Clone::clone)));
    view! {
        column(
            width: Sizing::Fill,
            height: Sizing::Fill,
            on_command: |cx, event| {
                match event.command {
                    CommandId("focus.toggle") => trapping.set(cx, !trapping.get()),
                    _ => record("global"),
                }
                EventResult::Consumed
            },
        ) {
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
                Case::PortalPolicy => column() {
                    container(tab_index: 0, width: 40.0, height: 40.0) { text("background") }
                    portal(focus: if *trapping { OverlayFocus::Trap } else { OverlayFocus::Flow }) {
                        container(tab_index: 0, width: 40.0, height: 40.0) { text("popup") }
                    }
                },
                Case::OpenDialog => column() {
                    xui_components::button(text: "Open", on_click: |cx, _| open.set(cx, true))
                    dialog(
                        open: Some(*open),
                        on_open_change: |cx, value| open.set(cx, value),
                    ) {
                        xui_components::button(text: "Inside", on_click: |_cx, _| record("inside"))
                    }
                },
                Case::Tooltip => column() {
                    tooltip(
                        text: "hint",
                        trigger: view! {
                            xui_components::button(text: "A", on_click: |_cx, _| record("a"))
                        },
                    )
                    xui_components::button(text: "B", on_click: |_cx, _| record("b"))
                },
                Case::EffectFocus => column() {
                    xui_components::button(text: "First", on_click: |_cx, _| record("first"))
                    container(tab_index: 0, focus_handle: field.clone(), width: 40.0, height: 40.0) {
                        text("field")
                    }
                },
                Case::Toolbar => column() {
                    row(focus_scope: FocusScope::Once) {
                        xui_components::button(text: "Bold", on_click: |_cx, _| record("bold"))
                        xui_components::button(text: "Italic", on_click: |_cx, _| record("italic"))
                    }
                    xui_components::button(text: "After", on_click: |_cx, _| record("after"))
                },
                Case::InitialFocus => column() {
                    xui_components::button(text: "Open", on_click: |cx, _| open.set(cx, true))
                    dialog(
                        open: Some(*open),
                        on_open_change: |cx, value| open.set(cx, value),
                        initial_focus: Some(second.clone()),
                    ) {
                        xui_components::button(text: "First", on_click: |_cx, _| record("first"))
                        container(
                            tab_index: 0,
                            focus_handle: second.clone(),
                            on_click: |_cx| {
                                record("second");
                                EventResult::Consumed
                            },
                        ) { text("Second") }
                    }
                },
                Case::Menu => column() {
                    menu(
                        trigger: view! { text("Actions") },
                        items: vec![
                            MenuItem::new("a", "A"),
                            MenuItem::new("b", "B").disabled(true),
                            MenuItem::new("c", "C"),
                        ],
                        on_select: |_cx, index| record(NAMES[index]),
                    )
                    xui_components::button(text: "After", on_click: |_cx, _| record("after"))
                },
                Case::DropDown => column() {
                    drop_down(
                        items: vec![
                            DropDownItem::new("a", "A"),
                            DropDownItem::new("b", "B"),
                            DropDownItem::new("c", "C"),
                            DropDownItem::new("d", "D"),
                        ],
                        default_selected: 1,
                        on_change: |_cx, index| record(NAMES[index]),
                        on_open_change: |_cx, open| record(if open { "open" } else { "closed" }),
                    )
                },
                Case::Tree => column() {
                    xui_components::button(text: "Before", on_click: |_cx, _| record("before"))
                    tree_view(
                        nodes: vec![
                            TreeNode::branch("zero", "Zero", vec![TreeNode::leaf("one", "One")]),
                            TreeNode::leaf("two", "Two"),
                        ],
                        default_selected: Some("two".to_owned()),
                        on_select: |_cx, id: Option<String>| {
                            record(NAMES.into_iter().find(|name| Some(*name) == id.as_deref()).unwrap())
                        },
                    )
                    xui_components::button(text: "After", on_click: |_cx, _| record("after"))
                },
                Case::Grid => column() {
                    data_grid(
                        columns: vec![DataGridColumn::new("name", "Name")],
                        rows: vec![
                            DataGridRow::new("zero", ["Zero"]),
                            DataGridRow::new("one", ["One"]),
                            DataGridRow::new("two", ["Two"]),
                        ],
                        on_row_select: |_cx, id: String| {
                            record(NAMES.into_iter().find(|name| *name == id).unwrap())
                        },
                    )
                    xui_components::button(text: "After", on_click: |_cx, _| record("after"))
                },
                Case::Palette => column() {
                    command_palette(
                        open: true,
                        query: "o",
                        items: vec![
                            CommandItem::new("save", "Save"),
                            CommandItem::new("open", "Open"),
                            CommandItem::new("close", "Close"),
                        ],
                        on_select: |_cx, index| record(NAMES[index]),
                    )
                },
                Case::OpenAtStart => column() {
                    if *open {
                        portal(modal: true) {
                            container(
                                tab_index: 0,
                                on_focus: |cx| {
                                    seen.set(cx, true);
                                    EventResult::Ignored
                                },
                            ) {
                                text("inside")
                                if *seen { text("seen") }
                            }
                        }
                    }
                },
                Case::ModalCommands => column(
                    shortcuts: vec![ShortcutBinding {
                        shortcut: Shortcut::named(NamedKey::Enter),
                        command: CommandId("focus.background"),
                    }],
                    on_command: |_cx, _event| {
                        record("background");
                        EventResult::Consumed
                    },
                ) {
                    portal(modal: true) { text("no focusable content") }
                },
            }
        }
    }
}

fn root(app: &mut App) {
    app.mount::<FocusCases>(FocusCasesProps {});
    app.shortcuts_mut()
        .register(Shortcut::named(NamedKey::F(1)), CommandId("focus.toggle"));
    app.shortcuts_mut()
        .register(Shortcut::named(NamedKey::Enter), CommandId("focus.global"));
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
        self.event_with(key, is_repeat, Modifiers::default());
    }

    fn shift_tab(&mut self) {
        let shift = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        self.event_with(NamedKey::Tab, false, shift);
    }

    fn event_with(&mut self, key: NamedKey, is_repeat: bool, modifiers: Modifiers) {
        self.runtime
            .handle_event(RuntimeEvent::Input(RawEvent::Keyboard(RawKeyboard {
                physical_key: PhysicalKey::Unidentified,
                named_key: Some(key),
                state: KeyState::Down,
                text: None,
                modifiers,
                timestamp: Instant::now(),
                is_repeat,
            })));
        self.runtime.frame().unwrap();
    }

    /// One key down, and no key up that could deliver what it left behind.
    fn key(&mut self, key: NamedKey) {
        self.event(key, false);
    }

    fn nodes(&self) -> usize {
        let tree = self.runtime.app().ui_runtime();
        let mut stack = vec![tree.root()];
        let mut count = 0;
        while let Some(id) = stack.pop() {
            count += 1;
            stack.extend(tree.children(id));
        }
        count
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
fn the_keyboard_does_not_reach_behind_a_modal_dialog() {
    let mut h = Harness::new(Case::Dialog);
    for _ in 0..4 {
        h.key(NamedKey::Tab);
        h.key(NamedKey::Space);
    }
    assert!(changes().is_empty(), "{:?}", changes());
}

#[test]
fn a_reactive_portal_focus_policy_changes_the_keyboard_boundary() {
    let mut h = Harness::new(Case::PortalPolicy);
    h.key(NamedKey::Tab);
    let background = h.focused().unwrap();
    h.key(NamedKey::F(1));
    let popup = h.focused().unwrap();
    assert_ne!(popup, background, "the newly active trap took focus");
    h.key(NamedKey::Tab);
    assert_eq!(h.focused(), Some(popup));
    h.key(NamedKey::F(1));
    assert_eq!(h.focused(), Some(popup), "a flow keeps the focus it has");
    h.key(NamedKey::Tab);
    assert_eq!(h.focused(), Some(background), "Flow rejoins document order");
}

#[test]
fn an_unfocused_modal_blocks_background_commands_but_not_application_shortcuts() {
    let mut h = Harness::new(Case::ModalCommands);
    assert_eq!(h.focused(), None);
    let result = h.runtime.handle_event(RuntimeEvent::Command {
        command: CommandId("focus.platform"),
        timestamp: Instant::now(),
    });
    assert_eq!(result, [EventResult::Ignored]);
    assert!(changes().is_empty(), "the command must not go to the page");
    h.key(NamedKey::Enter);
    assert_eq!(changes(), ["global"], "not the page's local shortcut");
}

#[test]
fn a_host_command_observes_a_trap_opened_since_the_last_frame() {
    let mut h = Harness::new(Case::PortalPolicy);
    h.key(NamedKey::Tab);
    let background = h.focused().unwrap();
    h.runtime
        .handle_event(RuntimeEvent::Input(RawEvent::Keyboard(RawKeyboard {
            physical_key: PhysicalKey::Unidentified,
            named_key: Some(NamedKey::F(1)),
            state: KeyState::Down,
            text: None,
            modifiers: Modifiers::default(),
            timestamp: Instant::now(),
            is_repeat: false,
        })));
    // No frame: the host command has to flush the changed portal policy,
    // and let the trap take focus, before it picks its target.
    let result = h.runtime.handle_event(RuntimeEvent::Command {
        command: CommandId("focus.platform"),
        timestamp: Instant::now(),
    });
    assert_eq!(result, [EventResult::Ignored]);
    assert!(h.focused().is_some_and(|node| node != background));
    assert!(changes().is_empty(), "the command must not go to the page");
}

#[test]
fn a_dialog_takes_focus_when_it_opens_and_gives_it_back_when_it_closes() {
    let mut h = Harness::new(Case::OpenDialog);
    h.key(NamedKey::Tab);
    let opener = h.focused().unwrap();
    h.key(NamedKey::Enter);
    let inside = h.focused().unwrap();
    assert_ne!(
        inside, opener,
        "the dialog took focus in the frame that opened it"
    );
    h.key(NamedKey::Escape);
    // At once, not after the fade: the portal is inert while it plays.
    assert_eq!(h.focused(), Some(opener));
    // Opened again, it takes focus again.
    h.key(NamedKey::Enter);
    assert!(h.focused().is_some_and(|node| node != opener));
}

/// Opened within a frame rather than by an event: focus is settled before
/// that frame is drawn, and what the focus handler wrote is built into it,
/// not into the frame after.
#[test]
fn a_trap_opened_within_a_frame_has_focus_in_that_frame() {
    let mut h = Harness::new(Case::OpenAtStart);
    assert!(h.focused().is_some());
    let nodes = h.nodes();
    h.runtime.frame().unwrap();
    assert_eq!(
        h.nodes(),
        nodes,
        "the focus handler's write was in frame one"
    );
}

#[test]
fn a_toolbar_marked_once_is_a_single_tab_stop() {
    let mut h = Harness::new(Case::Toolbar);
    h.key(NamedKey::Tab);
    h.key(NamedKey::Enter);
    h.key(NamedKey::Tab);
    h.key(NamedKey::Enter);
    assert_eq!(changes(), ["bold", "after"]);
}

#[test]
fn an_effect_focuses_through_a_handle_without_an_event() {
    let h = Harness::new(Case::EffectFocus);
    let focused = h.focused().expect("focused by the effect");
    assert_eq!(focused.1, WidgetType::Container);
    assert!(changes().is_empty());
}

#[test]
fn a_button_with_a_tooltip_is_one_tab_stop() {
    let mut h = Harness::new(Case::Tooltip);
    h.key(NamedKey::Tab);
    h.key(NamedKey::Enter);
    h.key(NamedKey::Tab);
    h.key(NamedKey::Enter);
    assert_eq!(changes(), ["a", "b"]);
}

#[test]
fn a_dialog_focuses_its_first_control_rather_than_its_panel() {
    let mut h = Harness::new(Case::OpenDialog);
    h.key(NamedKey::Tab);
    h.key(NamedKey::Enter);
    h.key(NamedKey::Enter);
    assert_eq!(changes(), ["inside"]);
}

#[test]
fn a_dialog_focuses_its_initial_focus_when_it_opens() {
    let mut h = Harness::new(Case::InitialFocus);
    h.key(NamedKey::Tab);
    h.key(NamedKey::Enter);
    h.key(NamedKey::Enter);
    assert_eq!(changes(), ["second"]);
}

#[test]
fn a_menu_opens_on_its_first_item_and_tab_closes_it() {
    let mut h = Harness::new(Case::Menu);
    h.key(NamedKey::Tab);
    let trigger = h.focused().unwrap();
    h.key(NamedKey::Enter);
    assert_ne!(h.focused(), Some(trigger), "focus went into the menu");
    // Past the disabled item.
    h.key(NamedKey::ArrowDown);
    h.key(NamedKey::Enter);
    assert_eq!(changes(), ["two"]);
    assert_eq!(
        h.focused(),
        Some(trigger),
        "back on the trigger once chosen"
    );

    h.key(NamedKey::Enter);
    h.key(NamedKey::Tab);
    assert_eq!(h.focused(), Some(trigger), "Tab closed the menu");
    h.key(NamedKey::Tab);
    h.key(NamedKey::Enter);
    assert_eq!(changes(), ["two", "after"], "and the menu is gone");
}

#[test]
fn a_drop_down_opens_on_its_selected_option() {
    let mut h = Harness::new(Case::DropDown);
    h.key(NamedKey::Tab);
    let trigger = h.focused().unwrap();
    h.key(NamedKey::Enter);
    assert_eq!(changes(), ["open"]);
    // On "one", the selected option: Down is "two".
    h.key(NamedKey::ArrowDown);
    assert!(h.focused().is_some_and(|node| node != trigger));
    h.key(NamedKey::Enter);
    assert_eq!(changes(), ["open", "two", "closed"]);
    assert_eq!(h.focused(), Some(trigger));
    // Closed, the arrows change the value directly.
    h.key(NamedKey::ArrowDown);
    assert_eq!(changes(), ["open", "two", "closed", "three"]);
    h.key(NamedKey::Enter);
    h.key(NamedKey::Tab);
    assert_eq!(
        changes(),
        ["open", "two", "closed", "three", "open", "closed"]
    );
    assert_eq!(h.focused(), Some(trigger));
}

#[test]
fn a_tree_is_one_tab_stop_entered_at_its_selection() {
    let mut h = Harness::new(Case::Tree);
    h.key(NamedKey::Tab);
    h.key(NamedKey::Tab);
    h.key(NamedKey::Enter);
    assert_eq!(changes(), ["two"], "entered at the selected node");
    h.key(NamedKey::Tab);
    h.key(NamedKey::Enter);
    assert_eq!(changes(), ["two", "after"], "one stop: Tab left it");
}

#[test]
fn the_arrow_keys_walk_and_open_a_tree() {
    let mut h = Harness::new(Case::Tree);
    h.key(NamedKey::Tab);
    h.key(NamedKey::Tab);
    h.key(NamedKey::Home);
    h.key(NamedKey::ArrowRight); // opens "zero"
    h.key(NamedKey::ArrowRight); // into it
    h.key(NamedKey::Enter);
    assert_eq!(changes(), ["one"]);
    h.key(NamedKey::ArrowLeft); // out to its parent
    h.key(NamedKey::ArrowLeft); // closes it
    h.key(NamedKey::ArrowDown);
    h.key(NamedKey::Enter);
    assert_eq!(changes(), ["one", "two"], "the child is gone");
    // Back in from outside: where focus last was, not the selection.
    h.key(NamedKey::Home);
    h.key(NamedKey::Tab);
    h.shift_tab();
    h.key(NamedKey::Enter);
    assert_eq!(changes(), ["one", "two", "zero"]);
}

#[test]
fn a_grid_s_rows_are_one_tab_stop() {
    let mut h = Harness::new(Case::Grid);
    h.key(NamedKey::Tab);
    h.key(NamedKey::ArrowDown);
    h.key(NamedKey::End);
    h.key(NamedKey::Enter);
    assert_eq!(changes(), ["two"]);
    // From the first row, Tab leaves the rows rather than walk them.
    h.key(NamedKey::Home);
    h.key(NamedKey::Tab);
    h.key(NamedKey::Enter);
    assert_eq!(changes(), ["two", "after"]);
}

#[test]
fn a_command_palette_opens_on_its_first_match() {
    let mut h = Harness::new(Case::Palette);
    h.key(NamedKey::Enter);
    assert_eq!(changes(), ["one"]);
}
