//! Focus: what a key does to it by default, and how it follows the tree.
//!
//! An ignored test describes behaviour the focus system does not have yet.

use super::*;
use xui_interface::events::{KeyState, NamedKey, PhysicalKey, RawKeyboard, RawWindowEvent};
use xui_interface::{CommandId, Shortcut, ShortcutBinding};

fn translator() -> EventTranslator {
    EventTranslator::new(crate::event_system::translator::EventTranslatorConfig::default())
}

fn raw_key(key: NamedKey) -> RawKeyboard {
    RawKeyboard {
        physical_key: PhysicalKey::Unidentified,
        named_key: Some(key),
        state: KeyState::Down,
        text: None,
        modifiers: Modifiers::default(),
        timestamp: Instant::now(),
        is_repeat: false,
    }
}

fn press(
    arena: &mut UiRuntime,
    text: &TextHost<ZeroTextBackend>,
    translator: &mut EventTranslator,
    key: NamedKey,
) -> EventResult {
    arena.dispatch_event(text, translator, RawEvent::Keyboard(raw_key(key)))
}

fn item() -> Draft<Container> {
    container()
        .with::<container::tab_index>(0)
        .with::<container::size>(Size::fix(40.0, 40.0))
}

fn settle(arena: &mut UiRuntime) -> TextHost<ZeroTextBackend> {
    let mut text = TextHost::new(ZeroTextBackend);
    arena.update_tree(Size::new(200.0, 400.0), &mut text);
    text
}

fn counter() -> (Rc<Cell<u32>>, Rc<Cell<u32>>) {
    let count = Rc::new(Cell::new(0));
    (count.clone(), count)
}

fn with_modifiers() -> [Modifiers; 3] {
    let none = Modifiers::default();
    [
        Modifiers { ctrl: true, ..none },
        Modifiers { alt: true, ..none },
        Modifiers { meta: true, ..none },
    ]
}

#[test]
fn tab_moves_focus_and_enter_clicks_once() {
    let (clicks, seen) = counter();
    let mut arena = UiRuntime::new();
    let first = create_host(&mut arena, item());
    let second = create_host(
        &mut arena,
        item().with_on::<container::on_click, _>(move |_, _| seen.set(seen.get() + 1)),
    );
    let text = settle(&mut arena);
    let mut translator = translator();

    press(&mut arena, &text, &mut translator, NamedKey::Tab);
    assert_eq!(arena.focused_node(), Some(first));
    press(&mut arena, &text, &mut translator, NamedKey::Tab);
    assert_eq!(arena.focused_node(), Some(second));
    press(&mut arena, &text, &mut translator, NamedKey::Enter);
    assert_eq!(clicks.get(), 1);
}

#[test]
fn a_repeated_activation_key_does_not_click_again() {
    for key in [NamedKey::Enter, NamedKey::Space] {
        let (clicks, seen) = counter();
        let mut arena = UiRuntime::new();
        create_host(
            &mut arena,
            item().with_on::<container::on_click, _>(move |_, _| {
                seen.set(seen.get() + 1);
                EventResult::Consumed
            }),
        );
        let text = settle(&mut arena);
        let mut translator = translator();
        let repeat = RawEvent::Keyboard(RawKeyboard {
            is_repeat: true,
            ..raw_key(key)
        });

        press(&mut arena, &text, &mut translator, NamedKey::Tab);
        press(&mut arena, &text, &mut translator, key);
        // Still claimed: holding Space on a button does not scroll the page.
        assert_eq!(
            arena.dispatch_event(&text, &mut translator, repeat.clone()),
            EventResult::Consumed
        );
        assert_eq!(clicks.get(), 1, "{key:?}");

        let up = RawEvent::Keyboard(RawKeyboard {
            state: KeyState::Up,
            ..raw_key(key)
        });
        arena.dispatch_event(&text, &mut translator, up);
        assert_eq!(
            arena.dispatch_event(&text, &mut translator, repeat),
            EventResult::Ignored,
            "the press that was claimed is over"
        );
    }
}

#[test]
fn a_key_with_ctrl_alt_or_meta_has_no_default_action() {
    let (clicks, seen) = counter();
    let mut arena = UiRuntime::new();
    let first = create_host(
        &mut arena,
        item().with_on::<container::on_click, _>(move |_, _| seen.set(seen.get() + 1)),
    );
    create_host(&mut arena, item());
    let text = settle(&mut arena);
    let mut translator = translator();
    press(&mut arena, &text, &mut translator, NamedKey::Tab);

    for modifiers in with_modifiers() {
        for key in [NamedKey::Tab, NamedKey::Enter, NamedKey::Space] {
            let event = RawEvent::Keyboard(RawKeyboard {
                modifiers,
                ..raw_key(key)
            });
            arena.dispatch_event(&text, &mut translator, event);
            assert_eq!(arena.focused_node(), Some(first), "{key:?} {modifiers:?}");
        }
    }
    assert_eq!(clicks.get(), 0);
}

#[test]
fn a_key_in_a_text_field_does_not_click_what_is_around_it() {
    let (clicks, seen) = counter();
    let mut arena = UiRuntime::new();
    let card = create_host(
        &mut arena,
        container().with_on::<container::on_click, _>(move |_, _| seen.set(seen.get() + 1)),
    );
    let field = child_of(&mut arena, card, text_input());
    let text = settle(&mut arena);
    let mut translator = translator();

    press(&mut arena, &text, &mut translator, NamedKey::Tab);
    assert_eq!(arena.focused_node(), Some(field));
    press(&mut arena, &text, &mut translator, NamedKey::Space);
    press(&mut arena, &text, &mut translator, NamedKey::Enter);
    assert_eq!(clicks.get(), 0);
}

/// A shortcut on the focus path takes a key before its default action does.
#[test]
fn a_shortcut_on_the_focus_path_replaces_the_default_action() {
    for key in [NamedKey::Tab, NamedKey::Enter, NamedKey::Space] {
        let (clicks, clicked) = counter();
        let (commands, commanded) = counter();
        let mut arena = UiRuntime::new();
        let first = create_host(
            &mut arena,
            item()
                .with::<container::shortcuts>([ShortcutBinding {
                    shortcut: Shortcut::named(key),
                    command: CommandId("test.key"),
                }])
                .with_on::<container::on_command, _>(move |_, _| {
                    commanded.set(commanded.get() + 1);
                    EventResult::Consumed
                })
                .with_on::<container::on_click, _>(move |_, _| clicked.set(clicked.get() + 1)),
        );
        create_host(&mut arena, item());
        let text = settle(&mut arena);
        click(&mut arena, &text, first);
        clicks.set(0);

        press(&mut arena, &text, &mut translator(), key);
        assert_eq!(arena.focused_node(), Some(first), "{key:?}");
        assert_eq!((commands.get(), clicks.get()), (1, 0), "{key:?}");
    }
}

#[test]
fn nodes_that_keep_taking_focus_from_each_other_do_not_hang() {
    let blurs = Rc::new(Cell::new(0));
    let greedy = || {
        let handle = FocusHandle::new();
        let blurs = blurs.clone();
        item()
            .with::<container::focus_handle>(handle.clone())
            .with_on::<container::on_blur, _>(
                move |_, cx: &mut crate::event_system::EventContext<'_>| {
                    blurs.set(blurs.get() + 1);
                    // Ends by itself, so a regression fails instead of hanging.
                    if blurs.get() < 5000 {
                        handle.request_focus(cx);
                    }
                },
            )
    };
    let mut arena = UiRuntime::new();
    let first = create_host(&mut arena, greedy());
    let second = create_host(&mut arena, greedy());
    let text = settle(&mut arena);

    click(&mut arena, &text, first);
    click(&mut arena, &text, second);
    assert!(blurs.get() < 200, "blurred {} times", blurs.get());

    // Nothing is left over to start it again.
    let settled = blurs.get();
    arena.dispatch_event(
        &text,
        &mut translator(),
        pointer_move(Point::new(150.0, 350.0)),
    );
    assert_eq!(blurs.get(), settled);
}

// ───────────────────────── focus and the tree ─────────────────────────

#[test]
fn a_window_that_is_focused_again_focuses_the_same_node() {
    let mut arena = UiRuntime::new();
    let field = create_host(&mut arena, item());
    let text = settle(&mut arena);
    click(&mut arena, &text, field);
    let mut translator = translator();
    let raw = RawWindowEvent {
        timestamp: Instant::now(),
        modifiers: Modifiers::default(),
    };

    arena.dispatch_event(&text, &mut translator, RawEvent::WindowBlur(raw.clone()));
    arena.dispatch_event(&text, &mut translator, RawEvent::WindowFocus(raw));
    assert_eq!(arena.focused_node(), Some(field));
}

#[test]
fn removing_the_focused_node_tells_its_ancestors() {
    let (outs, seen) = counter();
    let mut arena = UiRuntime::new();
    let parent = create_host(
        &mut arena,
        container().with_on::<container::on_focus_out, _>(move |_, _| seen.set(seen.get() + 1)),
    );
    let field = child_of(&mut arena, parent, item());
    let mut text = settle(&mut arena);
    click(&mut arena, &text, field);
    assert_eq!(arena.focused_node(), Some(field));

    arena.remove_subtree(field);
    arena.update_tree(Size::new(200.0, 400.0), &mut text);
    arena.dispatch_event(
        &text,
        &mut translator(),
        pointer_move(Point::new(150.0, 350.0)),
    );
    assert_eq!(arena.focused_node(), None);
    assert_eq!(outs.get(), 1);
}

#[test]
fn a_node_that_stops_being_focusable_gives_up_focus_with_the_frame() {
    let mut arena = UiRuntime::new();
    let field = create_host(&mut arena, item());
    let mut text = settle(&mut arena);
    click(&mut arena, &text, field);

    update_host(
        &mut arena,
        field,
        container().with::<container::focusable>(false),
    );
    arena.update_tree(Size::new(200.0, 400.0), &mut text);
    assert_eq!(arena.focused_node(), None);
}

#[test]
fn tab_after_the_focused_node_is_removed_goes_on_from_its_place() {
    let mut arena = UiRuntime::new();
    let items: Vec<_> = (0..4).map(|_| create_host(&mut arena, item())).collect();
    let mut text = settle(&mut arena);
    click(&mut arena, &text, items[1]);

    arena.remove_subtree(items[1]);
    arena.update_tree(Size::new(200.0, 400.0), &mut text);
    press(&mut arena, &text, &mut translator(), NamedKey::Tab);
    assert_eq!(arena.focused_node(), Some(items[2]));
}

#[test]
fn a_node_under_an_accessibility_hidden_ancestor_cannot_take_focus() {
    let mut arena = UiRuntime::new();
    let parent = create_host(
        &mut arena,
        container().with::<container::accessibility_hidden>(true),
    );
    let field = child_of(&mut arena, parent, item());
    settle(&mut arena);
    assert!(!arena.is_focusable(field));
}

fn window(arena: &mut UiRuntime, text: &TextHost<ZeroTextBackend>, active: bool) {
    let raw = RawWindowEvent {
        timestamp: Instant::now(),
        modifiers: Modifiers::default(),
    };
    let event = if active {
        RawEvent::WindowFocus(raw)
    } else {
        RawEvent::WindowBlur(raw)
    };
    arena.dispatch_event(text, &mut translator(), event);
}

#[test]
fn a_window_gives_back_the_focus_ring_only_where_there_was_one() {
    for keyboard in [true, false] {
        let mut arena = UiRuntime::new();
        let field = create_host(&mut arena, item());
        let text = settle(&mut arena);
        if keyboard {
            press(&mut arena, &text, &mut translator(), NamedKey::Tab);
        } else {
            click(&mut arena, &text, field);
        }
        let state = |arena: &UiRuntime| arena.node(field).unwrap().state;

        window(&mut arena, &text, false);
        assert!(!state(&arena).contains(WidgetState::FOCUSED));
        // Some hosts say it twice.
        window(&mut arena, &text, false);
        window(&mut arena, &text, true);
        assert!(state(&arena).contains(WidgetState::FOCUSED));
        assert_eq!(state(&arena).contains(WidgetState::FOCUS_VISIBLE), keyboard);
    }
}

#[test]
fn focus_requested_while_the_window_is_inactive_waits_for_it() {
    let mut arena = UiRuntime::new();
    let first = create_host(&mut arena, item());
    let second = create_host(&mut arena, item());
    let text = settle(&mut arena);
    click(&mut arena, &text, first);

    window(&mut arena, &text, false);
    arena
        .focus_manager_mut()
        .request_focus(Some(second), xui_interface::FocusReason::Programmatic);
    crate::event_system::settle_focus(&mut arena, &text, &mut translator());
    assert_eq!(arena.focused_node(), None);

    window(&mut arena, &text, true);
    assert_eq!(arena.focused_node(), Some(second));
}

#[test]
fn a_press_in_an_inactive_window_outlives_its_activation() {
    let mut arena = UiRuntime::new();
    let first = create_host(&mut arena, item());
    let second = create_host(&mut arena, item());
    let text = settle(&mut arena);
    click(&mut arena, &text, first);
    window(&mut arena, &text, false);

    click(&mut arena, &text, second);
    assert_eq!(arena.focused_node(), Some(second));
    window(&mut arena, &text, true);
    assert_eq!(arena.focused_node(), Some(second));
}

#[test]
fn a_node_removed_or_disabled_while_the_window_is_inactive_is_not_focused_again() {
    for remove in [true, false] {
        let mut arena = UiRuntime::new();
        let items: Vec<_> = (0..3).map(|_| create_host(&mut arena, item())).collect();
        let mut text = settle(&mut arena);
        click(&mut arena, &text, items[1]);
        window(&mut arena, &text, false);

        if remove {
            arena.remove_subtree(items[1]);
        } else {
            update_host(
                &mut arena,
                items[1],
                item().with::<container::focusable>(false),
            );
        }
        arena.update_tree(Size::new(200.0, 400.0), &mut text);
        window(&mut arena, &text, true);
        assert_eq!(arena.focused_node(), None);
        press(&mut arena, &text, &mut translator(), NamedKey::Tab);
        assert_eq!(arena.focused_node(), Some(items[2]), "removed: {remove}");
    }
}

#[test]
fn a_focus_request_is_not_lost_to_the_old_node_being_disabled() {
    let mut arena = UiRuntime::new();
    let first = create_host(&mut arena, item());
    let second = create_host(&mut arena, item());
    let mut text = settle(&mut arena);
    click(&mut arena, &text, first);

    arena
        .focus_manager_mut()
        .request_focus(Some(second), xui_interface::FocusReason::Programmatic);
    update_host(
        &mut arena,
        first,
        item().with::<container::focusable>(false),
    );
    arena.update_tree(Size::new(200.0, 400.0), &mut text);
    crate::event_system::settle_focus(&mut arena, &text, &mut translator());
    assert_eq!(arena.focused_node(), Some(second));
    let state = arena.node(first).unwrap().state;
    assert!(!state.contains(WidgetState::FOCUSED), "its blur was sent");
}

/// The ancestors that are left hear it once each, innermost first; the ones
/// removed with the node do not.
#[test]
fn only_the_ancestors_left_hear_that_a_removed_node_lost_focus() {
    let heard = Rc::new(RefCell::new(Vec::new()));
    let listener = |name: &'static str| {
        let (captured, bubbled) = (heard.clone(), heard.clone());
        container()
            .with_on::<container::on_focus_out_capture, _>(
                move |event: &xui_interface::events::FocusEvent, _: &mut _| {
                    assert_eq!(event.reason, xui_interface::FocusReason::NodeRemoved);
                    captured.borrow_mut().push((name, "capture"));
                },
            )
            .with_on::<container::on_focus_out, _>(move |_, _| {
                bubbled.borrow_mut().push((name, "bubble"));
            })
    };
    let mut arena = UiRuntime::new();
    let outer = create_host(&mut arena, listener("outer"));
    let inner = child_of(&mut arena, outer, listener("inner"));
    let removed = child_of(&mut arena, inner, listener("removed"));
    let field = child_of(&mut arena, removed, item());
    let mut text = settle(&mut arena);
    click(&mut arena, &text, field);
    heard.borrow_mut().clear();

    arena.remove_subtree(removed);
    arena.update_tree(Size::new(200.0, 400.0), &mut text);
    for _ in 0..2 {
        crate::event_system::settle_focus(&mut arena, &text, &mut translator());
    }
    assert_eq!(
        *heard.borrow(),
        [
            ("outer", "capture"),
            ("inner", "capture"),
            ("inner", "bubble"),
            ("outer", "bubble"),
        ]
    );
}

/// The place Tab goes on from moves out of whatever is removed next.
#[test]
fn the_place_of_a_removed_node_outlives_its_neighbours() {
    for reverse in [false, true] {
        let mut arena = UiRuntime::new();
        let before = create_host(&mut arena, item());
        let list = create_host(&mut arena, container());
        let items: Vec<_> = (0..3).map(|_| child_of(&mut arena, list, item())).collect();
        let after = create_host(&mut arena, item());
        let expected = if reverse { before } else { after };
        let mut text = settle(&mut arena);
        click(&mut arena, &text, items[1]);
        for id in [items[1], items[0], items[2], list] {
            arena.remove_subtree(id);
        }
        arena.update_tree(Size::new(200.0, 400.0), &mut text);

        let tab = RawEvent::Keyboard(RawKeyboard {
            modifiers: Modifiers {
                shift: reverse,
                ..Default::default()
            },
            ..raw_key(NamedKey::Tab)
        });
        arena.dispatch_event(&text, &mut translator(), tab);
        assert_eq!(arena.focused_node(), Some(expected), "reverse: {reverse}");
    }
}

/// The place is past everything under the sibling before it.
#[test]
fn tab_goes_on_past_the_children_of_the_sibling_before() {
    for reverse in [false, true] {
        let mut arena = UiRuntime::new();
        let group = create_host(&mut arena, container());
        let nested = child_of(&mut arena, group, item());
        let removed = create_host(&mut arena, item());
        let after = create_host(&mut arena, item());
        let mut text = settle(&mut arena);
        click(&mut arena, &text, removed);
        arena.remove_subtree(removed);
        arena.update_tree(Size::new(200.0, 400.0), &mut text);

        let tab = RawEvent::Keyboard(RawKeyboard {
            modifiers: Modifiers {
                shift: reverse,
                ..Default::default()
            },
            ..raw_key(NamedKey::Tab)
        });
        arena.dispatch_event(&text, &mut translator(), tab);
        let expected = if reverse { nested } else { after };
        assert_eq!(arena.focused_node(), Some(expected), "reverse: {reverse}");
    }
}

#[test]
fn hiding_an_ancestor_from_accessibility_gives_up_focus() {
    let mut arena = UiRuntime::new();
    let parent = create_host(&mut arena, container());
    let field = child_of(&mut arena, parent, item());
    let mut text = settle(&mut arena);
    click(&mut arena, &text, field);
    update_host(
        &mut arena,
        parent,
        container().with::<container::accessibility_hidden>(true),
    );
    arena.update_tree(Size::new(200.0, 400.0), &mut text);
    assert_eq!(arena.focused_node(), None);
}

// ─────────────────────────── step 3: focus scopes ───────────────────────────

#[test]
#[ignore = "focus step 3: no focus scopes"]
fn tab_stays_inside_a_modal_portal() {
    let mut arena = UiRuntime::new();
    let background = create_host(&mut arena, item());
    let dialog = detached_host(&mut arena, item());
    let root = arena.root();
    mount_portal(
        &mut arena,
        root,
        dialog,
        OverlayEntryOptions {
            modal: true,
            ..Default::default()
        },
        Default::default(),
    );
    let text = settle(&mut arena);
    let mut translator = translator();

    for _ in 0..4 {
        press(&mut arena, &text, &mut translator, NamedKey::Tab);
        assert_ne!(arena.focused_node(), Some(background));
    }
}

#[test]
#[ignore = "focus step 3: focusing scrolls nothing into view"]
fn tab_scrolls_what_it_focuses_into_view() {
    let mut arena = UiRuntime::new();
    let scroller = create_host(
        &mut arena,
        container()
            .with::<container::size>(Size::fix(100.0, 60.0))
            .with::<container::style>(
                StyleOf::<Container>::new().with::<container::scroll_direction>(
                    xui_interface::ScrollDirectionStyle::Vertical,
                ),
            ),
    );
    for _ in 0..5 {
        child_of(
            &mut arena,
            scroller,
            item().with::<container::min_height>(40.0),
        );
    }
    let mut text = settle(&mut arena);
    let mut translator = translator();

    for _ in 0..5 {
        press(&mut arena, &text, &mut translator, NamedKey::Tab);
    }
    arena.update_tree(Size::new(200.0, 400.0), &mut text);
    let layout = arena.visual_layout(arena.focused_node().unwrap());
    assert!(
        layout.y() + layout.height() <= 60.5,
        "focused at y={} in a 60px viewport",
        layout.y()
    );
}
