//! Focus: what a key does to it by default, and how it follows the tree.
//!
//! An ignored test describes behaviour the focus system does not have yet.

use super::*;
use crate::overlay::{OverlayFocus, OverlayTier};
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

/// What a frame does before it draws: lays out, then settles focus.
fn settle(arena: &mut UiRuntime) -> TextHost<ZeroTextBackend> {
    let mut text = TextHost::new(ZeroTextBackend);
    arena.update_tree(Size::new(200.0, 400.0), &mut text);
    crate::event_system::settle_focus(arena, &text, &mut translator());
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

fn focus(arena: &mut UiRuntime, text: &TextHost<ZeroTextBackend>, node: Option<NodeId>) {
    arena
        .focus_manager_mut()
        .request_focus(node, xui_interface::FocusReason::Programmatic);
    crate::event_system::settle_focus(arena, text, &mut translator());
}

fn overlay(arena: &mut UiRuntime, owner: NodeId, options: OverlayEntryOptions) -> (NodeId, NodeId) {
    let layer = arena.mount_overlay(None, owner, options);
    let field = child_of(arena, layer, item());
    (layer, field)
}

fn modal() -> OverlayEntryOptions {
    OverlayEntryOptions {
        modal: true,
        ..Default::default()
    }
}

fn tab(arena: &mut UiRuntime, text: &TextHost<ZeroTextBackend>, reverse: bool) {
    arena.dispatch_event(
        text,
        &mut translator(),
        RawEvent::Keyboard(RawKeyboard {
            modifiers: Modifiers {
                shift: reverse,
                ..Default::default()
            },
            ..raw_key(NamedKey::Tab)
        }),
    );
}

#[test]
fn opening_a_trap_evicts_background_focus_and_blocks_requests_outside_it() {
    let (blurs, seen) = counter();
    let mut arena = UiRuntime::new();
    let background = create_host(
        &mut arena,
        item().with_on::<container::on_blur, _>(move |_, _| seen.set(seen.get() + 1)),
    );
    let mut text = settle(&mut arena);
    focus(&mut arena, &text, Some(background));
    let (layer, field) = overlay(&mut arena, background, modal());
    arena.update_tree(Size::new(200.0, 400.0), &mut text);
    assert_eq!(arena.focused_node(), None);
    assert_eq!(arena.keyboard_target(), Some(layer));
    focus(&mut arena, &text, Some(field));
    assert_eq!(blurs.get(), 1);
    focus(&mut arena, &text, Some(background));
    assert_eq!(arena.focused_node(), Some(field));
    focus(&mut arena, &text, None);
    for reverse in [false, true] {
        tab(&mut arena, &text, reverse);
        assert_eq!(arena.focused_node(), Some(field));
    }
}

#[test]
fn the_topmost_trap_excludes_lower_traps_but_reaches_flow_overlays() {
    let mut arena = UiRuntime::new();
    let background = create_host(&mut arena, item());
    let (_, outer) = overlay(&mut arena, background, modal());
    let (flow_layer, flow) = overlay(&mut arena, outer, Default::default());
    let text = settle(&mut arena);
    assert_eq!(arena.focused_node(), Some(outer), "a trap takes focus");
    for expected in [flow, outer, flow] {
        tab(&mut arena, &text, false);
        assert_eq!(arena.focused_node(), Some(expected));
    }
    let (inner_layer, inner) = overlay(&mut arena, flow, modal());
    let text = settle(&mut arena);
    assert_eq!(arena.focused_node(), Some(inner));
    for reverse in [false, true] {
        tab(&mut arena, &text, reverse);
        assert_eq!(arena.focused_node(), Some(inner));
        focus(&mut arena, &text, Some(outer));
        assert_eq!(arena.focused_node(), Some(inner));
    }
    arena.unmount_overlay(inner_layer);
    let text = settle(&mut arena);
    assert_eq!(
        arena.focused_node(),
        Some(outer),
        "what the trap kept out has focus once it closes"
    );
    arena.unmount_overlay(flow_layer);
    tab(&mut arena, &text, false);
    assert_eq!(arena.focused_node(), Some(outer));
}

#[test]
fn flow_portals_follow_their_owners_not_the_overlayer_or_tier_order() {
    let mut arena = UiRuntime::new();
    let owner = create_host(&mut arena, item());
    let child = child_of(&mut arena, owner, item());
    let after = create_host(&mut arena, item());
    let (_, later) = overlay(
        &mut arena,
        owner,
        OverlayEntryOptions {
            z_index: 2,
            ..Default::default()
        },
    );
    let (_, earlier) = overlay(&mut arena, owner, Default::default());
    const TIER: OverlayTier = OverlayTier::new("focus.test", -100);
    let tier_layer = arena.mount_overlay(Some(TIER), after, Default::default());
    let tier_field = child_of(&mut arena, tier_layer, item());
    let text = settle(&mut arena);
    let expected = [owner, child, earlier, later, after, tier_field];
    for node in expected.into_iter().chain([owner]) {
        tab(&mut arena, &text, false);
        assert_eq!(arena.focused_node(), Some(node));
    }
    for node in expected.into_iter().rev() {
        tab(&mut arena, &text, true);
        assert_eq!(arena.focused_node(), Some(node));
    }
}

#[test]
fn positive_tab_indices_are_sorted_inside_each_portal_not_across_them() {
    let mut arena = UiRuntime::new();
    let owner = create_host(&mut arena, item());
    let page_priority = create_host(&mut arena, item().with::<container::tab_index>(1));
    let (layer, ordinary) = overlay(&mut arena, owner, Default::default());
    let second = child_of(&mut arena, layer, item().with::<container::tab_index>(2));
    let first = child_of(&mut arena, layer, item().with::<container::tab_index>(1));
    let text = settle(&mut arena);
    for expected in [page_priority, owner, first, second, ordinary, page_priority] {
        tab(&mut arena, &text, false);
        assert_eq!(arena.focused_node(), Some(expected));
    }
}

#[test]
fn root_owned_and_orphaned_portals_follow_the_document_once_each() {
    let mut arena = UiRuntime::new();
    let owner = create_host(&mut arena, item());
    let after = create_host(&mut arena, item());
    let root = arena.root();
    let (_, root_field) = overlay(&mut arena, root, Default::default());
    let (_, orphan) = overlay(&mut arena, owner, Default::default());
    arena.remove_subtree(owner);
    let text = settle(&mut arena);
    for expected in [after, root_field, orphan, after] {
        tab(&mut arena, &text, false);
        assert_eq!(arena.focused_node(), Some(expected));
    }
}

#[test]
fn a_tab_start_after_an_owner_includes_its_portals() {
    let mut arena = UiRuntime::new();
    let owner = create_host(&mut arena, item());
    let removed = create_host(&mut arena, item());
    let after = create_host(&mut arena, item());
    let (_, field) = overlay(&mut arena, owner, Default::default());
    let mut text = settle(&mut arena);
    focus(&mut arena, &text, Some(removed));
    arena.remove_subtree(removed);
    arena.update_tree(Size::new(200.0, 400.0), &mut text);
    tab(&mut arena, &text, true);
    assert_eq!(arena.focused_node(), Some(field));
    focus(&mut arena, &text, None);
    arena
        .focus_manager_mut()
        .set_start(Some(crate::focus::FocusStart::After(owner)));
    tab(&mut arena, &text, false);
    assert_eq!(arena.focused_node(), Some(after));
}

#[test]
fn focus_policy_and_modal_options_are_live_and_closing_or_empty_traps_do_not_block() {
    let mut arena = UiRuntime::new();
    let background = create_host(&mut arena, item());
    let (layer, field) = overlay(&mut arena, background, Default::default());
    let mut text = settle(&mut arena);
    focus(&mut arena, &text, Some(background));
    arena.update_overlay(layer, modal());
    arena.update_tree(Size::new(200.0, 400.0), &mut text);
    assert_eq!(arena.focus_trap(), Some(layer));
    assert_eq!(arena.focused_node(), None);

    // Explicit Flow overrides modal without changing pointer blocking.
    arena.update_overlay(
        layer,
        OverlayEntryOptions {
            focus: OverlayFocus::Flow,
            ..modal()
        },
    );
    assert_eq!(arena.focus_trap(), None);
    focus(&mut arena, &text, Some(background));
    assert_eq!(arena.focused_node(), Some(background));

    arena.update_overlay(layer, modal());
    update_host(
        &mut arena,
        field,
        item().with::<container::display>(xui_interface::DisplayStyle::None),
    );
    arena.update_tree(Size::new(200.0, 400.0), &mut text);
    assert_eq!(
        arena.focus_trap(),
        None,
        "hidden content is not an open trap"
    );
    arena.remove_subtree(field);
    assert_eq!(arena.focus_trap(), None, "empty layers do not trap");
    child_of(&mut arena, layer, item());
    settle(&mut arena);
    assert_eq!(arena.focus_trap(), Some(layer));
    // What a component fading its overlay out does: it stays, inert.
    arena.update_overlay(
        layer,
        OverlayEntryOptions {
            hit_test: false,
            ..Default::default()
        },
    );
    assert_eq!(arena.focus_trap(), None, "an inert entry does not trap");
    focus(&mut arena, &text, Some(background));
    assert_eq!(arena.focused_node(), Some(background));
}

#[test]
fn ignored_overlays_are_not_keyboard_focus_destinations() {
    for options in [
        OverlayEntryOptions {
            hit_test: false,
            ..Default::default()
        },
        OverlayEntryOptions {
            focus: OverlayFocus::Ignore,
            ..modal()
        },
    ] {
        let mut arena = UiRuntime::new();
        let background = create_host(&mut arena, item());
        let (_, ignored) = overlay(&mut arena, background, options);
        let text = settle(&mut arena);
        assert_eq!(arena.focus_trap(), None);
        focus(&mut arena, &text, Some(ignored));
        assert_eq!(arena.focused_node(), None);
        tab(&mut arena, &text, false);
        assert_eq!(arena.focused_node(), Some(background));
        focus(&mut arena, &text, Some(ignored));
        assert_eq!(arena.focused_node(), Some(background));
    }
}

#[test]
fn a_flow_in_a_tier_below_its_owning_trap_is_still_reachable() {
    const LOW: OverlayTier = OverlayTier::new("focus.below", -100);
    let mut arena = UiRuntime::new();
    let background = create_host(&mut arena, item());
    let (_, field) = overlay(&mut arena, background, modal());
    let nested = arena.mount_overlay(Some(LOW), field, Default::default());
    let nested_field = child_of(&mut arena, nested, item());
    let text = settle(&mut arena);
    assert_eq!(arena.focused_node(), Some(field));
    for expected in [nested_field, field, nested_field] {
        tab(&mut arena, &text, false);
        assert_eq!(arena.focused_node(), Some(expected));
    }
    focus(&mut arena, &text, Some(nested_field));
    assert_eq!(arena.focused_node(), Some(nested_field));
}

#[test]
fn an_unfocused_trap_is_the_raw_key_target_and_not_the_background_shortcut_root() {
    let (commands, seen) = counter();
    let mut arena = UiRuntime::new();
    let background = create_host(
        &mut arena,
        item()
            .with::<container::shortcuts>([ShortcutBinding {
                shortcut: Shortcut::named(NamedKey::Enter),
                command: CommandId("background"),
            }])
            .with_on::<container::on_command, _>(move |_, _| {
                seen.set(seen.get() + 1);
                EventResult::Consumed
            }),
    );
    // Register a raw-reading widget so dispatch takes the raw event path.
    child_of(&mut arena, background, text_input());
    // Nothing in it takes focus, so nothing has it.
    let layer = arena.mount_overlay(None, background, modal());
    child_of(
        &mut arena,
        layer,
        container().with::<container::size>(Size::fix(20.0, 20.0)),
    );
    let text = settle(&mut arena);
    let report = crate::event_system::dispatch_event_pipeline(
        &mut arena,
        &text,
        &mut translator(),
        RawEvent::Keyboard(raw_key(NamedKey::Enter)),
    );
    assert!(
        report
            .raw
            .steps
            .iter()
            .any(|step| step.node == layer && step.phase == EventPhase::Target)
    );
    assert_eq!(commands.get(), 0);
}

#[test]
fn a_trap_opened_while_the_window_is_inactive_has_focus_once_it_is_active() {
    let mut arena = UiRuntime::new();
    let background = create_host(&mut arena, item());
    let text = settle(&mut arena);
    focus(&mut arena, &text, Some(background));
    window(&mut arena, &text, false);
    let (layer, field) = overlay(&mut arena, background, modal());
    let text = settle(&mut arena);
    assert_eq!(arena.focused_node(), None, "the window has none to give");
    window(&mut arena, &text, true);
    assert_eq!(arena.focused_node(), Some(field), "not the background");

    window(&mut arena, &text, false);
    arena.unmount_overlay(layer);
    let text = settle(&mut arena);
    assert_eq!(arena.focused_node(), None);
    window(&mut arena, &text, true);
    assert_eq!(
        arena.focused_node(),
        Some(background),
        "given back on return"
    );
}

#[test]
fn unrelated_flow_layers_below_a_trap_cannot_receive_focus() {
    let mut arena = UiRuntime::new();
    let owner = create_host(&mut arena, item());
    let (_, below) = overlay(&mut arena, owner, Default::default());
    let (_, trap) = overlay(&mut arena, owner, modal());
    let (_, above) = overlay(&mut arena, owner, Default::default());
    let text = settle(&mut arena);
    assert_eq!(arena.focused_node(), Some(trap));
    for expected in [above, trap, above] {
        tab(&mut arena, &text, false);
        assert_eq!(arena.focused_node(), Some(expected));
    }
    focus(&mut arena, &text, Some(below));
    assert_eq!(arena.focused_node(), Some(above));
}

#[test]
fn a_trap_without_focusable_content_claims_tab_and_blocks_background_keyboard_scroll() {
    let mut arena = UiRuntime::new();
    let scroller = create_host(
        &mut arena,
        container()
            .with::<container::size>(Size::fix(100.0, 60.0))
            .with::<container::scroll_direction>(xui_interface::ScrollDirectionStyle::Vertical),
    );
    child_of(
        &mut arena,
        scroller,
        container().with::<container::min_height>(400.0),
    );
    let text = settle(&mut arena);
    let mut translator = translator();
    arena.dispatch_event(&text, &mut translator, pointer_move(Point::new(10.0, 10.0)));
    let layer = arena.mount_overlay(None, scroller, modal());
    child_of(
        &mut arena,
        layer,
        container().with::<container::size>(Size::fix(20.0, 20.0)),
    );
    let text = settle(&mut arena);
    assert_eq!(
        press(&mut arena, &text, &mut translator, NamedKey::Tab),
        EventResult::Consumed,
    );
    assert_eq!(arena.focused_node(), None);
    assert!(
        translator
            .translate_keyboard_scroll(&raw_key(NamedKey::ArrowDown), &mut arena)
            .is_empty()
    );
    assert_eq!(arena.node(scroller).unwrap().scroll_offset.y, 0.0);
    arena.unmount_overlay(layer);
    assert!(
        !translator
            .translate_keyboard_scroll(&raw_key(NamedKey::ArrowDown), &mut arena)
            .is_empty(),
        "without the trap the same hovered scroller handles the key"
    );
}

#[test]
fn tab_from_a_node_that_is_no_tab_stop_goes_on_from_its_place() {
    for (reverse, expected) in [(false, 2), (true, 0)] {
        let mut arena = UiRuntime::new();
        let nodes = [
            create_host(&mut arena, item()),
            create_host(&mut arena, item().with::<container::tab_index>(-1)),
            create_host(&mut arena, item()),
        ];
        let text = settle(&mut arena);
        focus(&mut arena, &text, Some(nodes[1]));
        assert_eq!(arena.focused_node(), Some(nodes[1]));
        tab(&mut arena, &text, reverse);
        assert_eq!(arena.focused_node(), Some(nodes[expected]));
    }
}

#[test]
fn tab_with_no_stop_to_go_to_keeps_focus() {
    let mut arena = UiRuntime::new();
    let only = create_host(&mut arena, item().with::<container::tab_index>(-1));
    let text = settle(&mut arena);
    focus(&mut arena, &text, Some(only));
    tab(&mut arena, &text, false);
    assert_eq!(arena.focused_node(), Some(only));
}

#[test]
fn tab_goes_on_past_where_an_overlay_focus_left_was_opened() {
    for unmount in [false, true] {
        for reverse in [false, true] {
            let mut arena = UiRuntime::new();
            let _before = create_host(&mut arena, item());
            let opener = create_host(&mut arena, item());
            let after = create_host(&mut arena, item());
            let (layer, field) = overlay(&mut arena, opener, modal());
            let mut text = settle(&mut arena);
            focus(&mut arena, &text, Some(field));
            assert_eq!(arena.focused_node(), Some(field));
            if unmount {
                arena.unmount_overlay(layer);
            } else {
                // What a component fading its overlay out does.
                arena.update_overlay(
                    layer,
                    OverlayEntryOptions {
                        hit_test: false,
                        ..Default::default()
                    },
                );
            }
            arena.update_tree(Size::new(200.0, 400.0), &mut text);
            assert_eq!(arena.focused_node(), None);
            tab(&mut arena, &text, reverse);
            let expected = if reverse { opener } else { after };
            assert_eq!(
                arena.focused_node(),
                Some(expected),
                "unmount: {unmount}, reverse: {reverse}"
            );
        }
    }
}

// ───────────────────── step 3c: initial focus and return ─────────────────────

fn handle(node: NodeId) -> crate::focus::FocusHandle {
    let handle = crate::focus::FocusHandle::new();
    handle.bind(node, None);
    handle
}

fn inert() -> OverlayEntryOptions {
    OverlayEntryOptions {
        hit_test: false,
        ..Default::default()
    }
}

#[test]
fn a_trap_starts_at_its_initial_focus_else_its_first_stop_else_any_focusable_node() {
    // `initial_focus` wins over the first stop.
    let mut arena = UiRuntime::new();
    let opener = create_host(&mut arena, item());
    let (layer, first) = overlay(&mut arena, opener, modal());
    let second = child_of(&mut arena, layer, item());
    arena.set_overlay_focus_targets(layer, Some(handle(second)), None);
    settle(&mut arena);
    assert_eq!(arena.focused_node(), Some(second));
    assert_ne!(first, second);

    // A positive index comes first in the trap.
    let mut arena = UiRuntime::new();
    let opener = create_host(&mut arena, item());
    let (layer, _) = overlay(&mut arena, opener, modal());
    let priority = child_of(&mut arena, layer, item().with::<container::tab_index>(1));
    settle(&mut arena);
    assert_eq!(arena.focused_node(), Some(priority));

    // A panel that takes focus only programmatically, with no stop in it.
    let mut arena = UiRuntime::new();
    let opener = create_host(&mut arena, item());
    let layer = arena.mount_overlay(None, opener, modal());
    let panel = child_of(&mut arena, layer, item().with::<container::tab_index>(-1));
    settle(&mut arena);
    assert_eq!(arena.focused_node(), Some(panel));

    // Nothing that takes focus: none has it, keys go to the trap.
    let mut arena = UiRuntime::new();
    let opener = create_host(&mut arena, item());
    let text = settle(&mut arena);
    focus(&mut arena, &text, Some(opener));
    let layer = arena.mount_overlay(None, opener, modal());
    child_of(
        &mut arena,
        layer,
        container().with::<container::size>(Size::fix(20.0, 20.0)),
    );
    settle(&mut arena);
    assert_eq!(arena.focused_node(), None);
    assert_eq!(arena.keyboard_target(), Some(layer));
}

#[test]
fn an_initial_focus_that_cannot_take_it_falls_back_to_the_first_stop() {
    let mut arena = UiRuntime::new();
    let opener = create_host(&mut arena, item());
    let (layer, first) = overlay(&mut arena, opener, modal());
    let disabled = child_of(
        &mut arena,
        layer,
        item().with::<container::focusable>(false),
    );
    arena.set_overlay_focus_targets(layer, Some(handle(disabled)), None);
    // Not in the trap at all: the opener behind it.
    settle(&mut arena);
    assert_eq!(arena.focused_node(), Some(first));

    let mut arena = UiRuntime::new();
    let opener = create_host(&mut arena, item());
    let (layer, first) = overlay(&mut arena, opener, modal());
    arena.set_overlay_focus_targets(layer, Some(handle(opener)), None);
    settle(&mut arena);
    assert_eq!(arena.focused_node(), Some(first));
}

#[test]
fn closing_a_trap_gives_focus_back_to_what_opened_it_or_to_restore_focus() {
    for (restore, unmount) in [(false, true), (true, true), (false, false), (true, false)] {
        let mut arena = UiRuntime::new();
        let opener = create_host(&mut arena, item());
        let other = create_host(&mut arena, item());
        let text = settle(&mut arena);
        focus(&mut arena, &text, Some(opener));
        let (layer, field) = overlay(&mut arena, opener, modal());
        if restore {
            arena.set_overlay_focus_targets(layer, None, Some(handle(other)));
        }
        settle(&mut arena);
        assert_eq!(arena.focused_node(), Some(field));
        if unmount {
            arena.unmount_overlay(layer);
        } else {
            // What a component fading its overlay out does.
            arena.update_overlay(layer, inert());
        }
        settle(&mut arena);
        let expected = if restore { other } else { opener };
        assert_eq!(
            arena.focused_node(),
            Some(expected),
            "restore: {restore}, unmount: {unmount}"
        );
    }
}

#[test]
fn a_flow_overlay_gives_focus_back_only_if_it_had_it() {
    for moved_away in [false, true] {
        let mut arena = UiRuntime::new();
        let trigger = create_host(&mut arena, item());
        let elsewhere = create_host(&mut arena, item());
        let text = settle(&mut arena);
        focus(&mut arena, &text, Some(trigger));
        let (layer, field) = overlay(&mut arena, trigger, Default::default());
        let text = settle(&mut arena);
        assert_eq!(arena.focused_node(), Some(trigger), "a flow takes none");
        focus(&mut arena, &text, Some(field));
        if moved_away {
            focus(&mut arena, &text, Some(elsewhere));
        }
        arena.unmount_overlay(layer);
        settle(&mut arena);
        let expected = if moved_away { elsewhere } else { trigger };
        assert_eq!(arena.focused_node(), Some(expected));
    }
}

#[test]
fn nested_traps_give_focus_back_one_at_a_time_or_both_at_once() {
    for together in [false, true] {
        let mut arena = UiRuntime::new();
        let opener = create_host(&mut arena, item());
        let text = settle(&mut arena);
        focus(&mut arena, &text, Some(opener));
        let (outer_layer, _) = overlay(&mut arena, opener, modal());
        let outer_opener = child_of(&mut arena, outer_layer, item());
        settle(&mut arena);
        let text = settle(&mut arena);
        focus(&mut arena, &text, Some(outer_opener));
        let (inner_layer, inner) = overlay(&mut arena, outer_opener, modal());
        settle(&mut arena);
        assert_eq!(arena.focused_node(), Some(inner));
        // Inner first, as `Runtime::unmount` does.
        arena.unmount_overlay(inner_layer);
        if together {
            arena.unmount_overlay(outer_layer);
            settle(&mut arena);
            assert_eq!(arena.focused_node(), Some(opener));
        } else {
            settle(&mut arena);
            assert_eq!(arena.focused_node(), Some(outer_opener));
            arena.unmount_overlay(outer_layer);
            settle(&mut arena);
            assert_eq!(arena.focused_node(), Some(opener));
        }
    }
}

#[test]
fn an_opener_removed_while_its_trap_is_open_leaves_tab_past_the_owner() {
    let mut arena = UiRuntime::new();
    let owner = create_host(&mut arena, item());
    let opener = child_of(&mut arena, owner, item());
    let after = create_host(&mut arena, item());
    let text = settle(&mut arena);
    focus(&mut arena, &text, Some(opener));
    let (layer, field) = overlay(&mut arena, owner, modal());
    settle(&mut arena);
    assert_eq!(arena.focused_node(), Some(field));
    arena.remove_subtree(opener);
    arena.unmount_overlay(layer);
    let text = settle(&mut arena);
    assert_eq!(arena.focused_node(), None);
    tab(&mut arena, &text, false);
    assert_eq!(arena.focused_node(), Some(after));
}

#[test]
fn a_trap_that_stops_trapping_and_starts_again_takes_focus_again() {
    let mut arena = UiRuntime::new();
    let opener = create_host(&mut arena, item());
    let text = settle(&mut arena);
    focus(&mut arena, &text, Some(opener));
    let (layer, field) = overlay(&mut arena, opener, modal());
    settle(&mut arena);
    assert_eq!(arena.focused_node(), Some(field));
    // Fading out, and opened again before it is gone.
    arena.update_overlay(layer, inert());
    settle(&mut arena);
    assert_eq!(arena.focused_node(), Some(opener));
    arena.update_overlay(layer, modal());
    settle(&mut arena);
    assert_eq!(arena.focused_node(), Some(field));
    arena.unmount_overlay(layer);
    settle(&mut arena);
    assert_eq!(arena.focused_node(), Some(opener));
}

#[test]
fn a_trap_that_opens_around_focus_leaves_it_where_it_is() {
    let mut arena = UiRuntime::new();
    let opener = create_host(&mut arena, item());
    let (layer, _) = overlay(&mut arena, opener, Default::default());
    let second = child_of(&mut arena, layer, item());
    let text = settle(&mut arena);
    focus(&mut arena, &text, Some(second));
    arena.update_overlay(layer, modal());
    settle(&mut arena);
    assert_eq!(arena.focused_node(), Some(second), "not its first stop");
}

#[test]
fn a_request_made_while_closing_wins_over_giving_focus_back() {
    let mut arena = UiRuntime::new();
    let opener = create_host(&mut arena, item());
    let other = create_host(&mut arena, item());
    let text = settle(&mut arena);
    focus(&mut arena, &text, Some(opener));
    let (layer, _) = overlay(&mut arena, opener, modal());
    settle(&mut arena);
    arena.unmount_overlay(layer);
    arena
        .focus_manager_mut()
        .request_focus(Some(other), xui_interface::FocusReason::Programmatic);
    settle(&mut arena);
    assert_eq!(arena.focused_node(), Some(other));
}

// ───────────────────────────── node focus scopes ─────────────────────────────

fn scope(kind: crate::focus::FocusScope) -> Draft<Container> {
    container()
        .with::<container::size>(Size::fix(100.0, 100.0))
        .with::<container::focus_scope>(kind)
}

#[test]
fn tab_goes_round_a_contain_scope_once_in_it_but_pointer_and_requests_leave_it() {
    use crate::focus::FocusScope;
    let mut arena = UiRuntime::new();
    let before = create_host(&mut arena, item());
    let contain = create_host(&mut arena, scope(FocusScope::Contain));
    let a = child_of(&mut arena, contain, item());
    let b = child_of(&mut arena, contain, item());
    let after = create_host(&mut arena, item());
    let text = settle(&mut arena);
    focus(&mut arena, &text, Some(before));
    for expected in [a, b, a, b] {
        tab(&mut arena, &text, false);
        assert_eq!(arena.focused_node(), Some(expected));
    }
    tab(&mut arena, &text, true);
    assert_eq!(arena.focused_node(), Some(a));
    tab(&mut arena, &text, true);
    assert_eq!(arena.focused_node(), Some(b), "round, backwards too");
    focus(&mut arena, &text, Some(after));
    assert_eq!(arena.focused_node(), Some(after), "it does not trap");
}

#[test]
fn a_once_scope_is_one_stop_entered_where_it_last_had_focus() {
    use crate::focus::FocusScope;
    let mut arena = UiRuntime::new();
    let before = create_host(&mut arena, item());
    let once = create_host(&mut arena, scope(FocusScope::Once));
    let a = child_of(&mut arena, once, item());
    let _b = child_of(&mut arena, once, item());
    let c = child_of(&mut arena, once, item());
    let after = create_host(&mut arena, item());
    let text = settle(&mut arena);
    focus(&mut arena, &text, Some(before));
    for expected in [a, after, before, a] {
        tab(&mut arena, &text, false);
        assert_eq!(arena.focused_node(), Some(expected));
    }
    tab(&mut arena, &text, true);
    assert_eq!(arena.focused_node(), Some(before));
    // Moved within it, as a component's arrow keys do.
    focus(&mut arena, &text, Some(c));
    tab(&mut arena, &text, false);
    assert_eq!(arena.focused_node(), Some(after));
    tab(&mut arena, &text, true);
    assert_eq!(
        arena.focused_node(),
        Some(c),
        "entered where it last had focus"
    );
    tab(&mut arena, &text, true);
    assert_eq!(arena.focused_node(), Some(before));
}

#[test]
fn tab_leaves_a_once_scope_from_a_node_in_it_that_is_no_stop() {
    use crate::focus::FocusScope;
    let mut arena = UiRuntime::new();
    let before = create_host(&mut arena, item());
    let once = create_host(&mut arena, scope(FocusScope::Once));
    child_of(&mut arena, once, item());
    let roving = child_of(&mut arena, once, item().with::<container::tab_index>(-1));
    let after = create_host(&mut arena, item());
    let text = settle(&mut arena);
    for (reverse, expected) in [(false, after), (true, before)] {
        focus(&mut arena, &text, Some(roving));
        tab(&mut arena, &text, reverse);
        assert_eq!(arena.focused_node(), Some(expected));
    }
}

#[test]
fn a_node_trap_takes_focus_keeps_it_and_gives_it_back_when_hidden() {
    use crate::focus::FocusScope;
    let mut arena = UiRuntime::new();
    let opener = create_host(&mut arena, item());
    let other = create_host(&mut arena, item());
    let region = create_host(&mut arena, scope(FocusScope::None));
    let x = child_of(&mut arena, region, item());
    let y = child_of(&mut arena, region, item());
    let text = settle(&mut arena);
    focus(&mut arena, &text, Some(opener));
    update_host(&mut arena, region, scope(FocusScope::Trap));
    let text = settle(&mut arena);
    assert_eq!(arena.focus_trap(), Some(region));
    assert_eq!(arena.focused_node(), Some(x), "it took focus");
    for expected in [y, x] {
        tab(&mut arena, &text, false);
        assert_eq!(arena.focused_node(), Some(expected));
    }
    focus(&mut arena, &text, Some(other));
    assert_eq!(arena.focused_node(), Some(x), "kept out");
    update_host(
        &mut arena,
        region,
        scope(FocusScope::Trap).with::<container::display>(xui_interface::DisplayStyle::None),
    );
    settle(&mut arena);
    assert_eq!(arena.focus_trap(), None);
    assert_eq!(
        arena.focused_node(),
        Some(other),
        "the request it kept out comes first"
    );
}

#[test]
fn a_node_trap_removed_gives_focus_back_and_one_turned_off_leaves_it() {
    use crate::focus::FocusScope;
    for remove in [true, false] {
        let mut arena = UiRuntime::new();
        let opener = create_host(&mut arena, item());
        let text = settle(&mut arena);
        focus(&mut arena, &text, Some(opener));
        let region = create_host(&mut arena, scope(FocusScope::Trap));
        let x = child_of(&mut arena, region, item());
        settle(&mut arena);
        assert_eq!(arena.focused_node(), Some(x));
        if remove {
            arena.remove_subtree(region);
        } else {
            update_host(&mut arena, region, scope(FocusScope::None));
        }
        let text = settle(&mut arena);
        let expected = if remove { opener } else { x };
        assert_eq!(arena.focused_node(), Some(expected), "remove: {remove}");
        focus(&mut arena, &text, Some(opener));
        assert_eq!(arena.focused_node(), Some(opener), "nothing traps now");
    }
}

#[test]
fn the_innermost_or_latest_node_trap_is_the_one_in_force() {
    use crate::focus::FocusScope;
    let mut arena = UiRuntime::new();
    let outer = create_host(&mut arena, scope(FocusScope::Trap));
    let outer_field = child_of(&mut arena, outer, item());
    let inner = child_of(&mut arena, outer, scope(FocusScope::Trap));
    let inner_field = child_of(&mut arena, inner, item());
    let sibling = create_host(&mut arena, scope(FocusScope::Trap));
    let sibling_field = child_of(&mut arena, sibling, item());
    settle(&mut arena);
    assert_eq!(
        arena.focus_trap(),
        Some(sibling),
        "the last of unrelated ones"
    );
    assert_eq!(arena.focused_node(), Some(sibling_field));
    arena.remove_subtree(sibling);
    let text = settle(&mut arena);
    assert_eq!(arena.focus_trap(), Some(inner), "the innermost");
    assert_eq!(arena.focused_node(), Some(inner_field));
    focus(&mut arena, &text, Some(outer_field));
    assert_eq!(arena.focused_node(), Some(inner_field));
}

#[test]
fn a_modal_portal_over_a_node_trap_wins_and_gives_focus_back_into_it() {
    use crate::focus::FocusScope;
    let mut arena = UiRuntime::new();
    let region = create_host(&mut arena, scope(FocusScope::Trap));
    let x = child_of(&mut arena, region, item());
    let y = child_of(&mut arena, region, item());
    let text = settle(&mut arena);
    focus(&mut arena, &text, Some(y));
    let (layer, field) = overlay(&mut arena, y, modal());
    settle(&mut arena);
    assert_eq!(arena.focus_trap(), Some(layer));
    assert_eq!(arena.focused_node(), Some(field));
    arena.unmount_overlay(layer);
    settle(&mut arena);
    assert_eq!(arena.focus_trap(), Some(region));
    assert_eq!(arena.focused_node(), Some(y), "back to y, not to x");
    assert_ne!(x, y);
}

#[test]
fn a_node_trap_without_focusable_content_takes_the_keys() {
    use crate::focus::FocusScope;
    let mut arena = UiRuntime::new();
    let opener = create_host(&mut arena, item());
    let text = settle(&mut arena);
    focus(&mut arena, &text, Some(opener));
    let region = create_host(&mut arena, scope(FocusScope::Trap));
    settle(&mut arena);
    assert_eq!(arena.focused_node(), None);
    assert_eq!(arena.keyboard_target(), Some(region));
}

#[test]
fn a_flow_portal_written_in_a_node_trap_is_in_it() {
    use crate::focus::FocusScope;
    let mut arena = UiRuntime::new();
    let outside = create_host(&mut arena, item());
    let (_, unrelated) = overlay(&mut arena, outside, Default::default());
    let region = create_host(&mut arena, scope(FocusScope::Trap));
    let x = child_of(&mut arena, region, item());
    let (_, popup) = overlay(&mut arena, x, Default::default());
    let text = settle(&mut arena);
    assert_eq!(arena.focused_node(), Some(x));
    for expected in [popup, x] {
        tab(&mut arena, &text, false);
        assert_eq!(arena.focused_node(), Some(expected));
    }
    focus(&mut arena, &text, Some(unrelated));
    assert_eq!(arena.focused_node(), Some(x));
}

// ─────────────────── step 3d: focus from anywhere, and seen ───────────────────

fn scroller(height: f32) -> Draft<Container> {
    container()
        .with::<container::size>(Size::fix(100.0, height))
        .with::<container::scroll_direction>(xui_interface::ScrollDirectionStyle::Vertical)
}

fn tall() -> Draft<Container> {
    item().with::<container::min_height>(40.0)
}

#[test]
fn a_focus_handle_focuses_from_outside_any_event_with_the_next_frame() {
    let mut arena = UiRuntime::new();
    let handle = crate::focus::FocusHandle::new();
    assert!(!handle.focus(), "nothing bound");
    let target = create_host(
        &mut arena,
        item().with::<container::focus_handle>(handle.clone()),
    );
    settle(&mut arena);
    let (wakes, woken) = counter();
    arena
        .mailbox
        .set_wake(Rc::new(move || woken.set(woken.get() + 1)));
    assert!(handle.focus());
    assert_eq!(wakes.get(), 1, "an idle window is woken for a frame");
    assert!(!arena.mailbox.is_empty(), "and owes it");
    settle(&mut arena);
    assert_eq!(arena.focused_node(), Some(target));
    assert!(arena.mailbox.is_empty());
}

#[test]
fn a_focus_handle_cannot_reach_past_a_trap_but_is_where_focus_goes_after() {
    let mut arena = UiRuntime::new();
    let handle = crate::focus::FocusHandle::new();
    let target = create_host(
        &mut arena,
        item().with::<container::focus_handle>(handle.clone()),
    );
    let (layer, field) = overlay(&mut arena, target, modal());
    settle(&mut arena);
    assert_eq!(arena.focused_node(), Some(field));
    handle.focus();
    settle(&mut arena);
    assert_eq!(arena.focused_node(), Some(field));
    arena.unmount_overlay(layer);
    settle(&mut arena);
    assert_eq!(arena.focused_node(), Some(target));
}

#[test]
fn programmatic_focus_scrolls_nested_containers_innermost_first_and_reports_it() {
    let (scrolls, seen) = counter();
    let mut arena = UiRuntime::new();
    let outer = create_host(
        &mut arena,
        scroller(100.0).with_on::<container::on_scroll, _>(move |_, _| {
            seen.set(seen.get() + 1);
            EventResult::Ignored
        }),
    );
    child_of(&mut arena, outer, tall());
    child_of(&mut arena, outer, tall());
    child_of(&mut arena, outer, tall());
    let inner = child_of(&mut arena, outer, scroller(60.0));
    let mut last = None;
    for _ in 0..5 {
        last = Some(child_of(&mut arena, inner, tall()));
    }
    let text = settle(&mut arena);
    let target = last.unwrap();
    focus(&mut arena, &text, Some(target));
    let shown = arena.visual_layout(target);
    for viewport in [arena.visual_layout(inner), arena.visual_layout(outer)] {
        assert!(
            shown.y() >= viewport.y() - 0.5
                && shown.y() + shown.height() <= viewport.y() + viewport.height() + 0.5,
            "{shown:?} in {viewport:?}"
        );
    }
    assert!(arena.node(inner).unwrap().scroll_offset.y > 0.0);
    assert!(arena.node(outer).unwrap().scroll_offset.y > 0.0);
    assert!(scrolls.get() >= 1, "the outer scroll was reported");
}

#[test]
fn pointer_focus_scrolls_nothing() {
    let mut arena = UiRuntime::new();
    let list = create_host(&mut arena, scroller(60.0));
    let mut last = None;
    for _ in 0..5 {
        last = Some(child_of(&mut arena, list, tall()));
    }
    let text = settle(&mut arena);
    arena
        .focus_manager_mut()
        .request_focus(last, xui_interface::FocusReason::Pointer);
    crate::event_system::settle_focus(&mut arena, &text, &mut translator());
    assert_eq!(arena.focused_node(), last);
    assert_eq!(arena.node(list).unwrap().scroll_offset.y, 0.0);
}

// ─────────────────── step 3e: press focus, and what is a stop ───────────────────

#[test]
fn a_press_on_what_says_focus_on_press_false_leaves_focus_and_still_clicks() {
    let (clicks, seen) = counter();
    let mut arena = UiRuntime::new();
    let editor = create_host(&mut arena, item());
    let tool = create_host(
        &mut arena,
        item()
            .with::<container::focus_on_press>(false)
            .with_on::<container::on_click, _>(move |_, _| {
                seen.set(seen.get() + 1);
                EventResult::Consumed
            }),
    );
    // Not focusable itself, under the tool: the tool's word holds for it.
    let icon = child_of(
        &mut arena,
        tool,
        container().with::<container::size>(Size::fix(10.0, 10.0)),
    );
    let text = settle(&mut arena);
    focus(&mut arena, &text, Some(editor));
    for node in [tool, icon] {
        // At its centre in the window, not in its parent.
        let at = arena.visual_layout(node);
        let point = Point::new(at.x() + at.width() * 0.5, at.y() + at.height() * 0.5);
        let mut translator = translator();
        arena.dispatch_event(
            &text,
            &mut translator,
            RawEvent::PointerDown(pointer_at(point)),
        );
        arena.dispatch_event(
            &text,
            &mut translator,
            RawEvent::PointerUp(pointer_at(point)),
        );
    }
    assert_eq!(arena.focused_node(), Some(editor));
    assert_eq!(clicks.get(), 2);
    tab(&mut arena, &text, false);
    assert_eq!(arena.focused_node(), Some(tool), "Tab still stops at it");
}

#[test]
fn hearing_a_descendant_take_focus_does_not_make_a_node_a_stop() {
    let mut arena = UiRuntime::new();
    let wrapper = create_host(
        &mut arena,
        container()
            .with::<container::size>(Size::fix(100.0, 100.0))
            .with_on::<container::on_focus_in, _>(|_, _| EventResult::Ignored),
    );
    let inner = child_of(&mut arena, wrapper, item());
    let own = create_host(
        &mut arena,
        container()
            .with::<container::size>(Size::fix(40.0, 40.0))
            .with_on::<container::on_focus, _>(|_, _| EventResult::Ignored),
    );
    let text = settle(&mut arena);
    assert!(!arena.is_focusable(wrapper));
    assert!(arena.is_focusable(own), "its own focus makes it one");
    for expected in [inner, own, inner] {
        tab(&mut arena, &text, false);
        assert_eq!(arena.focused_node(), Some(expected));
    }
}

#[test]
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

#[test]
fn hiding_an_anchor_when_a_trap_opens_still_restores_previous_focus() {
    let mut arena = UiRuntime::new();
    let background = create_host(&mut arena, item());
    let trigger = create_host(&mut arena, item());
    let (popup_layer, _) = overlay(&mut arena, trigger, Default::default());
    arena.set_anchor(
        popup_layer,
        Some((Some(trigger), crate::anchor::AnchorPlacement::default())),
    );
    let mut text = settle(&mut arena);
    focus(&mut arena, &text, Some(background));
    assert_eq!(arena.focused_node(), Some(background));

    // In the same frame an anchor target hides (causing `place_anchored_nodes`
    // to hide `popup_layer`) and `update_node` mutates the tree, a modal trap
    // opens. Neither layout nor commit may clear `focused` before
    // `reconcile_focus` records `came_from` on the newly opened trap.
    update_host(
        &mut arena,
        trigger,
        item().with::<container::display>(xui_interface::DisplayStyle::None),
    );
    let (dialog_layer, dialog_field) = overlay(&mut arena, background, modal());
    arena.update_tree(Size::new(200.0, 400.0), &mut text);
    crate::event_system::settle_focus(&mut arena, &text, &mut translator());
    assert_eq!(arena.focused_node(), Some(dialog_field));

    arena.unmount_overlay(dialog_layer);
    arena.update_tree(Size::new(200.0, 400.0), &mut text);
    crate::event_system::settle_focus(&mut arena, &text, &mut translator());
    assert_eq!(arena.focused_node(), Some(background));
}
