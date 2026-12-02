//! Portals through the whole runtime: what they do while their content changes.

use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};
use xui_components::*;
use xui_core::prelude::*;
use xui_cosmic::CosmicEngine;
use xui_interface::events::*;
use xui_interface::{Bounds, NodeId, WidgetState};
use xui_macros::component;

#[derive(Clone, Copy, PartialEq)]
enum Case {
    Branch,
    Rows,
    Empty,
    TwoRoots,
    TwoPortals,
    Hidden,
    AnchoredBranch,
    AnchoredTwoRoots,
    AnchoredPercent,
    Nested,
    AnchoredHiddenRoot,
    Options,
    Placement,
    MatchWidth,
    Hover,
    ModalHover,
    Popover,
    FitHeight,
    AtPoint,
    ContextMenu,
    DropDownInDialog,
    DialogInDrawer,
    Siblings,
    NestedRaised,
    OwnerHidden,
    OwnerClipped,
    OwnerEmpty,
    ChainHidden,
    DialogInHidden,
    Exit,
    ExitInRow,
    ExitAnchored,
    Toast,
    DialogExit,
}

const EXIT: Duration = Duration::from_millis(100);

/// 40 wide while its portal is open, 11 while it closes.
#[component]
fn closing_probe() {
    let closing: bool = context!(xui_core::system::portal::Closing);
    view! {
        container(style: sized(if *closing { 11.0 } else { 40.0 }), tab_index: 0)
    }
}

const A: CommandId = CommandId("toggle.a");
const B: CommandId = CommandId("toggle.b");

thread_local! {
    static CASE: Cell<Case> = const { Cell::new(Case::Branch) };
    static LOG: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
    static PLACED: RefCell<Vec<AnchorPlaced>> = const { RefCell::new(Vec::new()) };
}

fn placed() -> Vec<AnchorPlaced> {
    PLACED.with(|placed| placed.borrow().clone())
}

fn place(placed: AnchorPlaced) {
    PLACED.with(|log| log.borrow_mut().push(placed));
}

fn logged() -> Vec<&'static str> {
    LOG.with(|log| log.borrow().clone())
}

fn log(what: &'static str) {
    LOG.with(|log| log.borrow_mut().push(what));
}

fn sized(size: f32) -> StyleOf<Container> {
    StyleOf::new()
        .with::<container::width>(size)
        .with::<container::height>(size)
}

/// F1 toggles `a` and F2 toggles `b`, from anywhere.
#[component]
fn overlay_cases() {
    let case: Case = CASE.get();
    let a: bool = state!(false);
    let b: bool = state!(false);
    view! {
        container(
            width: Sizing::Fill,
            height: Sizing::Fill,
            on_command: |cx, event| {
                match event.command {
                    A => a.set(cx, !a.get()),
                    _ => b.set(cx, !b.get()),
                }
                EventResult::Consumed
            },
        ) {
            match *case {
                Case::Branch => container() {
                    portal(modal: true, on_dismiss: |_cx, _reason| log("dismiss")) {
                        if *a { container(style: sized(50.0)) } else { container(style: sized(40.0)) }
                    }
                    if *b { portal() { container(style: sized(10.0)) } }
                },
                Case::Rows => container() {
                    portal(modal: true, on_dismiss: |_cx, _reason| log("dismiss")) {
                        for size in if *a { vec![50u32] } else { vec![40u32] } {
                            container(style: sized(*size as f32)).key(*size)
                        }
                    }
                    if *b { portal() { container(style: sized(10.0)) } }
                },
                Case::Empty => container() {
                    if *b {
                        container() {
                            portal(modal: true, on_dismiss: |_cx, _reason| log("dismiss")) {
                                if *a { container(style: sized(40.0)) }
                            }
                        }
                    }
                },
                Case::TwoRoots => container() {
                    portal(modal: true) {
                        container(style: sized(30.0))
                        container(style: sized(31.0))
                    }
                    if *b { portal() { container(style: sized(10.0)) } }
                },
                Case::TwoPortals => container() {
                    portal() { container(style: sized(30.0)) }
                    portal() { container(style: sized(31.0)) }
                },
                Case::Hidden => container() {
                    portal(modal: true, on_dismiss: |_cx, _reason| log("dismiss")) {
                        container(
                            style: sized(30.0),
                            display: if *a { DisplayStyle::Visible } else { DisplayStyle::None },
                        )
                    }
                },
                Case::AnchoredBranch => container(width: 60.0, height: 20.0) {
                    portal(anchor: AnchorPlacement::default()) {
                        if *a { container(style: sized(50.0)) } else { container(style: sized(40.0)) }
                    }
                },
                Case::AnchoredTwoRoots => container(width: 60.0, height: 20.0) {
                    portal(anchor: AnchorPlacement::default()) {
                        container(style: sized(40.0))
                        container(style: sized(30.0))
                    }
                },
                Case::AnchoredPercent => container(width: 60.0, height: 20.0) {
                    portal(anchor: AnchorPlacement::default()) {
                        container(width: Sizing::percent(0.5), height: Sizing::percent(0.25))
                    }
                },
                Case::AnchoredHiddenRoot => container(width: 60.0, height: 20.0) {
                    portal(anchor: AnchorPlacement::default().align(AnchorAlign::End)) {
                        container(style: sized(100.0), visibility: VisibilityStyle::Hidden)
                        container(style: sized(40.0))
                    }
                },
                Case::Options => container() {
                    portal(
                        z_index: if *a { 5 } else { -5 },
                        modal: *a,
                        on_dismiss: |_cx, _reason| log("dismiss"),
                    ) { container(style: sized(30.0)) }
                    portal() { container(style: sized(10.0)) }
                },
                Case::Placement => container(width: 60.0, height: 20.0) {
                    portal(anchor: AnchorPlacement::new(if *a { AnchorSide::Right } else { AnchorSide::Bottom })) {
                        container(style: sized(30.0))
                    }
                },
                Case::MatchWidth => container(width: 60.0, height: 20.0) {
                    portal(anchor: AnchorPlacement::default().match_width(*a)) {
                        container() { container(style: sized(30.0)) }
                    }
                },
                Case::Hover => container(
                    style: sized(100.0),
                    on_pointer_enter: |_cx| { log("enter"); EventResult::Ignored },
                    on_pointer_leave: |_cx| { log("leave"); EventResult::Ignored },
                ) {
                    if *a { portal(modal: true) { container(style: sized(10.0)) } }
                },
                Case::ModalHover => container(
                    style: sized(100.0),
                    on_pointer_enter: |_cx| { log("enter"); EventResult::Ignored },
                    on_pointer_leave: |_cx| { log("leave"); EventResult::Ignored },
                ) {
                    portal(modal: *a) { container(style: sized(10.0)) }
                },
                Case::Popover => container(style: sized(40.0)) {
                    popover(
                        trigger: view! { container(style: sized(20.0)) },
                        on_open_change: |_cx, open| log(if open { "open" } else { "close" }),
                    ) { container(style: sized(30.0)) }
                },
                // F1 moves the owner down, where there is more room above it.
                Case::FitHeight => container() {
                    container(width: 10.0, height: if *a { 150.0 } else { 0.0 })
                    container(width: 60.0, height: 20.0) {
                        portal(anchor: AnchorPlacement::default(), on_place: |_cx, placed| place(placed)) {
                            container(style: sized(30.0).with::<container::height>(500.0))
                        }
                    }
                },
                Case::AtPoint => container(width: 60.0, height: 20.0) {
                    portal(
                        anchor: AnchorPlacement::default()
                            .offset(0.0)
                            .at(if *a { Point::new(390.0, 190.0) } else { Point::new(100.0, 50.0) }),
                        on_place: |_cx, placed| place(placed),
                    ) {
                        container(style: sized(30.0))
                    }
                },
                Case::ContextMenu => context_menu(
                    trigger: view! { container(width: 400.0, height: 200.0) },
                    items: vec![MenuItem::new("a", "A"), MenuItem::new("b", "B"), MenuItem::new("c", "C")],
                    on_select: |_cx, _index| log("picked"),
                ),
                Case::DropDownInDialog => dialog(open: Some(true)) {
                    drop_down(
                        items: vec![DropDownItem::new("a", "A"), DropDownItem::new("b", "B")],
                        default_open: true,
                        on_change: |_cx, _index| log("picked"),
                    )
                },
                Case::DialogInDrawer => drawer(open: Some(true)) {
                    dialog(open: Some(true), on_open_change: |_cx, _open| log("inner")) { text("x") }
                },
                // The inner portal's z is above the sibling's, but it is the outer's that counts.
                Case::Siblings => container() {
                    portal(z_index: 1) {
                        container(style: sized(30.0)) {
                            portal(z_index: 9) { container(style: sized(20.0)) }
                        }
                    }
                    portal(z_index: 2) { container(style: sized(25.0)) }
                },
                Case::NestedRaised => container() {
                    if !*b {
                        portal(z_index: if *a { 3 } else { 0 }) {
                            container(style: sized(30.0)) {
                                portal(z_index: -7) { container(style: sized(20.0)) }
                            }
                        }
                    }
                    portal(z_index: 2) { container(style: sized(25.0)) }
                },
                Case::OwnerHidden => container(
                    display: if *a { DisplayStyle::None } else { DisplayStyle::Visible },
                ) {
                    container(width: 60.0, height: 20.0) {
                        portal(
                            modal: true,
                            anchor: AnchorPlacement::default(),
                            on_dismiss: |_cx, _reason| log("dismiss"),
                        ) {
                            container(style: sized(30.0), tab_index: 0)
                        }
                    }
                },
                Case::OwnerClipped => container(
                    width: 100.0,
                    height: 50.0,
                    scroll_direction: ScrollDirectionStyle::Vertical,
                ) {
                    container(width: 50.0, height: 20.0) {
                        portal(anchor: AnchorPlacement::default()) {
                            container(style: sized(30.0), tab_index: 0)
                        }
                    }
                    container(width: 50.0, height: 300.0)
                },
                // In something that clips: of no height, it is still in it.
                Case::OwnerEmpty => container(width: 100.0, height: 50.0, clip: true) {
                    container(width: 60.0, height: 0.0) {
                        portal(anchor: AnchorPlacement::default()) { container(style: sized(30.0)) }
                    }
                },
                Case::ChainHidden => container(
                    display: if *a { DisplayStyle::None } else { DisplayStyle::Visible },
                ) {
                    container(width: 60.0, height: 20.0) {
                        portal(anchor: AnchorPlacement::default()) {
                            container(style: sized(30.0)) {
                                portal(anchor: AnchorPlacement::new(AnchorSide::Right)) {
                                    container(style: sized(20.0))
                                }
                            }
                        }
                    }
                },
                Case::Exit => container() {
                    if *a {
                        portal(modal: true, exit: EXIT, on_dismiss: |_cx, _reason| log("dismiss")) {
                            closing_probe()
                        }
                    }
                },
                Case::ExitInRow => container() {
                    if *b {
                        container() {
                            if *a { portal(exit: EXIT) { closing_probe() } }
                        }
                    }
                },
                Case::ExitAnchored => container() {
                    if *a {
                        container(width: 60.0, height: 20.0) {
                            portal(anchor: AnchorPlacement::default(), exit: EXIT) { closing_probe() }
                        }
                    }
                },
                Case::Toast => container(width: Sizing::Fill, height: Sizing::Fill) {
                    toast(
                        message: "Saved",
                        action: Some("Undo".to_string()),
                        on_action: |_cx| log("action"),
                    )
                    if *b {
                        dialog(open: Some(true)) { text("d") }
                    }
                },
                Case::DialogExit => container(width: Sizing::Fill, height: Sizing::Fill) {
                    dialog(open: Some(*a)) { text("d") }
                },
                Case::DialogInHidden => container(display: DisplayStyle::None) {
                    dialog(open: Some(true)) { text("x") }
                },
                Case::Nested => container() {
                    portal() {
                        portal(anchor: AnchorPlacement::default()) { container(style: sized(20.0)) }
                        container(style: sized(30.0))
                    }
                },
            }
        }
    }
}

fn root(app: &mut App) {
    app.mount::<OverlayCases>(OverlayCasesProps {});
    // The app's, so they work with focus in a portal too.
    for (key, command) in [(NamedKey::F(1), A), (NamedKey::F(2), B)] {
        app.shortcuts_mut().register(Shortcut::named(key), command);
    }
}

struct Harness {
    runtime: GuiRuntime<MockRenderBackend, CosmicEngine>,
}

impl Harness {
    fn new(case: Case) -> Self {
        CASE.set(case);
        LOG.with(|log| log.borrow_mut().clear());
        let mut runtime = GuiRuntime::new(
            App::new(root),
            MockRenderBackend::default(),
            CosmicEngine::new(1.0),
        );
        runtime.handle_event(RuntimeEvent::Resize(Size::new(400.0, 200.0)));
        runtime.frame().unwrap();
        Self { runtime }
    }

    fn key(&mut self, key: NamedKey) {
        self.runtime
            .handle_event(RuntimeEvent::Input(RawEvent::Keyboard(RawKeyboard {
                physical_key: PhysicalKey::Unidentified,
                named_key: Some(key),
                state: KeyState::Down,
                text: None,
                modifiers: Modifiers::default(),
                timestamp: Instant::now(),
                is_repeat: false,
            })));
        self.runtime.frame().unwrap();
    }

    /// Every node's on-screen size, of the content of the overlays, in paint
    /// order; and the node.
    fn content(&self) -> Vec<(f32, NodeId)> {
        let tree = self.runtime.app().ui_runtime();
        let overlayer = tree.children(tree.root()).last().unwrap();
        tree.children(overlayer)
            .flat_map(|layer| tree.children(layer))
            .map(|node| (tree.node(node).unwrap().layout.width(), node))
            .collect()
    }

    fn widths(&self) -> Vec<f32> {
        self.content().into_iter().map(|(width, _)| width).collect()
    }

    fn hit(&self, x: f32, y: f32) -> Option<NodeId> {
        self.runtime.app().ui_runtime().hit_test(Point::new(x, y))
    }

    /// Whether something in the background can be hit.
    fn background(&self) -> bool {
        self.hit(300.0, 150.0).is_some()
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

    fn input(&mut self, event: RawEvent) {
        self.runtime.handle_event(RuntimeEvent::Input(event));
        self.runtime.frame().unwrap();
    }

    fn pointer_move(&mut self, x: f32, y: f32) {
        self.input(RawEvent::PointerMove(RawPointerMove {
            position: Point::new(x, y),
            pointer_id: XuiPointerId::new(0),
            device_id: None,
            kind: PointerKind::Mouse,
            button: None,
            buttons: PointerButtons::default(),
            modifiers: Modifiers::default(),
            timestamp: Instant::now(),
        }));
    }

    fn click(&mut self, x: f32, y: f32) {
        let event = RawPointerButton {
            position: Point::new(x, y),
            pointer_id: XuiPointerId::new(0),
            device_id: None,
            kind: PointerKind::Mouse,
            button: PointerButton::Primary,
            buttons: PointerButtons::default(),
            modifiers: Modifiers::default(),
            timestamp: Instant::now(),
        };
        self.input(RawEvent::PointerDown(event.clone()));
        self.input(RawEvent::PointerUp(event));
    }

    fn wheel(&mut self, x: f32, y: f32, delta: f32) {
        self.input(RawEvent::Wheel(RawWheel {
            position: Point::new(x, y),
            delta: ScrollDelta::Pixels((0.0, delta).into()),
            device_id: None,
            pointer_id: None,
            modifiers: Modifiers::default(),
            timestamp: Instant::now(),
            is_inertial: false,
        }));
    }

    fn is_in(&self, node: Option<NodeId>, root: NodeId) -> bool {
        let tree = self.runtime.app().ui_runtime();
        std::iter::successors(node, |node| tree.parent(*node)).any(|node| node == root)
    }

    /// Somewhere `root`, or something in it, is hit.
    fn find(&self, root: NodeId) -> Option<(f32, f32)> {
        (0..40)
            .flat_map(|y| (0..80).map(move |x| (x as f32 * 5.0 + 2.5, y as f32 * 5.0 + 2.5)))
            .find(|(x, y)| self.is_in(self.hit(*x, *y), root))
    }

    /// A point well inside `root`: past its padding.
    fn point_in(&self, root: NodeId) -> (f32, f32) {
        let (x, y) = self.find(root).expect("it is on screen");
        (x + 20.0, y + 15.0)
    }

    fn shows(&self, root: NodeId) -> bool {
        self.find(root).is_some()
    }

    fn focused(&self, node: NodeId) -> bool {
        let tree = self.runtime.app().ui_runtime();
        tree.node(node)
            .unwrap()
            .state
            .contains(WidgetState::FOCUSED)
    }

    /// A frame `ms` after now: no more than the clock's longest step after
    /// the frame before it, which `key` and `input` put at now.
    fn after(&mut self, ms: u64) {
        self.runtime
            .frame_at(Instant::now() + Duration::from_millis(ms))
            .unwrap();
    }

    fn dismissed(&mut self) -> bool {
        LOG.with(|log| log.borrow_mut().clear());
        self.key(NamedKey::Escape);
        LOG.with(|log| *log.borrow() == ["dismiss"])
    }
}

#[test]
fn a_portal_whose_root_is_replaced_stays_what_it_was() {
    for case in [Case::Branch, Case::Rows] {
        let mut h = Harness::new(case);
        assert_eq!(h.widths(), [40.0]);
        assert!(!h.background() && h.dismissed());

        for expected in [50.0, 40.0, 50.0] {
            h.key(NamedKey::F(1));
            assert_eq!(h.widths(), [expected]);
            assert!(!h.background(), "still modal");
            assert!(h.dismissed(), "still dismissable");
        }

        // Another portal opening, or closing, leaves it there.
        h.key(NamedKey::F(2));
        assert_eq!(h.widths(), [50.0, 10.0]);
        h.key(NamedKey::F(2));
        assert_eq!(h.widths(), [50.0]);
    }
}

#[test]
fn a_portal_empty_at_first_works_once_filled_and_goes_whole() {
    let mut h = Harness::new(Case::Empty);
    let before = h.nodes();
    h.key(NamedKey::F(2));
    assert!(h.background(), "nothing is shown, so nothing is blocked");
    assert!(!h.dismissed());

    h.key(NamedKey::F(1));
    assert_eq!(h.widths(), [40.0]);
    assert!(!h.background() && h.dismissed());

    h.key(NamedKey::F(1));
    assert!(h.background(), "empty again");

    h.key(NamedKey::F(1));
    h.key(NamedKey::F(2));
    assert!(h.widths().is_empty());
    assert!(h.background());
    assert_eq!(h.nodes(), before, "nothing of it is left");
}

#[test]
fn every_root_of_a_portal_is_shown() {
    let mut h = Harness::new(Case::TwoRoots);
    assert_eq!(h.widths(), [30.0, 31.0]);
    let roots: Vec<_> = h.content().into_iter().map(|(_, node)| node).collect();
    assert_eq!(h.hit(5.0, 5.0), Some(roots[0]));
    assert_eq!(h.hit(5.0, 35.0), Some(roots[1]));
    h.key(NamedKey::F(2));
    assert_eq!(h.widths(), [30.0, 31.0, 10.0]);
}

#[test]
fn portals_do_not_push_each_other_around() {
    let h = Harness::new(Case::TwoPortals);
    let second = h.content()[1].1;
    let tree = h.runtime.app().ui_runtime();
    assert_eq!(tree.node(second).unwrap().layout.origin(), Point::zero());
}

#[test]
fn a_modal_portal_that_shows_nothing_blocks_nothing() {
    let mut h = Harness::new(Case::Hidden);
    assert!(h.background());
    assert!(!h.dismissed());
    h.key(NamedKey::F(1));
    assert!(!h.background());
    assert!(h.dismissed());
}

#[test]
fn an_anchored_portal_whose_root_is_replaced_is_still_anchored() {
    let mut h = Harness::new(Case::AnchoredBranch);
    for _ in 0..3 {
        let node = h.content()[0].1;
        // Under the 20px owner, 4px off it.
        assert_eq!(h.hit(5.0, 26.0), Some(node));
        assert_ne!(h.hit(5.0, 22.0), Some(node));
        h.key(NamedKey::F(1));
    }
}

#[test]
fn every_root_of_an_anchored_portal_is_at_the_anchor() {
    let h = Harness::new(Case::AnchoredTwoRoots);
    let content = h.content();
    assert_eq!(h.hit(5.0, 26.0), Some(content[1].1));
    assert_eq!(h.hit(35.0, 26.0), Some(content[0].1));
}

#[test]
fn a_share_of_an_anchored_portal_is_of_the_window() {
    let h = Harness::new(Case::AnchoredPercent);
    let tree = h.runtime.app().ui_runtime();
    let size = tree.node(h.content()[0].1).unwrap().layout.size();
    assert_eq!(size, Size::new(200.0, 50.0));
}

/// Directly under another portal there is no host to follow.
#[test]
fn a_portal_at_the_root_of_another_has_no_anchor_target() {
    let h = Harness::new(Case::Nested);
    let mut widths = h.widths();
    widths.sort_by(f32::total_cmp);
    assert_eq!(widths, [20.0, 30.0]);
    let inner = h.content().into_iter().find(|(w, _)| *w == 20.0).unwrap().1;
    // Painted over the outer one, at the window's corner.
    assert_eq!(h.hit(5.0, 5.0), Some(inner));
}

/// A root that is not drawn has no say in where the rest goes.
#[test]
fn a_hidden_root_of_an_anchored_portal_is_not_placed() {
    let h = Harness::new(Case::AnchoredHiddenRoot);
    let shown = h.content()[1].1;
    // Ends where the 60px owner does.
    assert_eq!(h.hit(25.0, 26.0), Some(shown));
    assert_ne!(h.hit(15.0, 26.0), Some(shown));
}

// ───────────────────────────── options that change ─────────────────────────────

#[test]
fn a_portals_options_follow_what_they_read() {
    let mut h = Harness::new(Case::Options);
    for _ in 0..2 {
        assert_eq!(h.widths(), [30.0, 10.0]);
        assert!(h.background());
        h.key(NamedKey::F(1));
        assert_eq!(h.widths(), [10.0, 30.0], "raised over the other");
        assert!(!h.background(), "modal");
        assert!(h.dismissed());
        h.key(NamedKey::F(1));
    }
}

#[test]
fn a_portals_anchor_follows_what_it_reads() {
    let mut h = Harness::new(Case::Placement);
    let node = h.content()[0].1;
    assert_eq!(h.hit(5.0, 26.0), Some(node));
    h.key(NamedKey::F(1));
    assert_ne!(h.hit(5.0, 26.0), Some(node));
    assert_eq!(h.hit(66.0, 5.0), Some(node));

    let mut h = Harness::new(Case::MatchWidth);
    for expected in [30.0, 60.0, 30.0] {
        assert_eq!(h.widths(), [expected]);
        h.key(NamedKey::F(1));
    }
}

/// Without the pointer moving: what it was over is behind a modal layer now.
#[test]
fn a_modal_portal_ends_the_hover_behind_it() {
    let mut h = Harness::new(Case::Hover);
    h.pointer_move(50.0, 50.0);
    assert_eq!(logged(), ["enter"]);
    h.key(NamedKey::F(1));
    assert_eq!(logged(), ["enter", "leave"]);
    h.key(NamedKey::F(1));
    assert_eq!(logged(), ["enter", "leave", "enter"]);

    // A pointer that is gone is not brought back.
    h.runtime
        .handle_event(RuntimeEvent::Input(RawEvent::WindowBlur(RawWindowEvent {
            timestamp: Instant::now(),
            modifiers: Modifiers::default(),
        })));
    h.key(NamedKey::F(1));
    h.key(NamedKey::F(1));
    assert_eq!(logged(), ["enter", "leave", "enter", "leave"]);
}

/// The portal stays open and only `modal` changes. When the next input
/// comes before a frame, it flushes that change and lays it out without
/// drawing; nothing else is left dirty, so the change itself has to ask for
/// the frame that settles hover.
#[test]
fn a_portal_turning_modal_ends_the_hover_behind_it() {
    let mut h = Harness::new(Case::ModalHover);
    h.pointer_move(50.0, 50.0);
    assert_eq!(logged(), ["enter"]);
    for expected in [["enter", "leave"].as_slice(), &["enter", "leave", "enter"]] {
        for state in [KeyState::Down, KeyState::Up] {
            h.runtime
                .handle_event(RuntimeEvent::Input(RawEvent::Keyboard(RawKeyboard {
                    physical_key: PhysicalKey::Unidentified,
                    named_key: Some(NamedKey::F(1)),
                    state,
                    text: None,
                    modifiers: Modifiers::default(),
                    timestamp: Instant::now(),
                    is_repeat: false,
                })));
        }
        assert!(h.runtime.app().is_dirty(), "a frame is owed");
        h.runtime.frame().unwrap();
        assert_eq!(logged(), expected);
    }
}

/// Pressing the trigger of an open popover is not a press outside it: the
/// click closes it, and nothing opens it again.
#[test]
fn a_popovers_trigger_closes_it() {
    let mut h = Harness::new(Case::Popover);
    // The trigger, at the window's corner.
    let (x, y) = (5.0, 5.0);
    for _ in 0..2 {
        h.click(x, y);
        assert_eq!(h.widths().len(), 1, "open");
        h.click(x, y);
        assert!(h.widths().is_empty(), "closed by its trigger");
    }
    assert_eq!(logged(), ["open", "close", "open", "close"]);

    // A press anywhere else still closes it.
    h.click(x, y);
    h.click(300.0, 150.0);
    assert!(h.widths().is_empty());
    assert_eq!(logged()[4..], ["open", "close"]);
}

// ─────────────────────────────────── placement ───────────────────────────────────

/// Taller than the window has room for: capped at the room below the owner,
/// then, moved down, flipped above it and capped at the room there.
#[test]
fn an_anchored_portal_is_no_higher_than_the_room_there_is() {
    let mut h = Harness::new(Case::FitHeight);
    let last = placed().last().copied().expect("told where it went");
    assert_eq!(last.side, AnchorSide::Bottom);
    // 200 high, the owner 20 of it, and the 4px gap.
    assert_eq!(last.max_height, Some(176.0));
    assert_eq!(
        last.bounds,
        Bounds::from_origin_size(Point::new(0.0, 24.0), (30.0, 176.0))
    );

    h.key(NamedKey::F(1));
    let last = placed().last().copied().unwrap();
    assert_eq!(last.side, AnchorSide::Top, "flipped");
    assert_eq!(last.max_height, Some(146.0));
    assert_eq!(
        last.bounds,
        Bounds::from_origin_size(Point::new(0.0, 0.0), (30.0, 146.0))
    );
    let tree = h.runtime.app().ui_runtime();
    assert_eq!(tree.node(h.content()[0].1).unwrap().layout.height(), 146.0);

    // Told when it changes, not every frame.
    let told = placed().len();
    h.pointer_move(300.0, 150.0);
    assert_eq!(placed().len(), told);
}

#[test]
fn a_portal_anchored_to_a_point_is_there_and_in_the_window() {
    let mut h = Harness::new(Case::AtPoint);
    let content = h.content()[0].1;
    assert_eq!(h.hit(101.0, 51.0), Some(content));
    assert_ne!(h.hit(99.0, 51.0), Some(content));
    assert_eq!(placed().last().unwrap().bounds.min, Point::new(100.0, 50.0));

    // Near the corner: above the point, and pushed back in from the edge.
    h.key(NamedKey::F(1));
    let last = placed().last().copied().unwrap();
    assert_eq!(last.side, AnchorSide::Top);
    assert_eq!(last.bounds.min, Point::new(370.0, 160.0));
    assert_eq!(h.hit(375.0, 165.0), Some(content));
}

/// Asked for near the window's corner, the menu opens where it fits.
#[test]
fn a_context_menu_stays_in_the_window() {
    let mut h = Harness::new(Case::ContextMenu);
    h.input(RawEvent::ContextMenu(RawContextMenu {
        trigger: ContextMenuTrigger::PointerSecondary,
        pointer: None,
        position: Some(Point::new(390.0, 190.0)),
        modifiers: Modifiers::default(),
        timestamp: Instant::now(),
    }));
    let (width, panel) = h.content()[0];
    let tree = h.runtime.app().ui_runtime();
    let height = tree.node(panel).unwrap().layout.height();
    // Its top left corner, as hit testing finds it.
    let (x, y) = (0..400)
        .flat_map(|x| (0..200).map(move |y| (x as f32 + 0.5, y as f32 + 0.5)))
        .filter(|(x, y)| h.is_in(h.hit(*x, *y), panel))
        .fold((f32::MAX, f32::MAX), |(mx, my), (x, y)| {
            (mx.min(x), my.min(y))
        });
    assert!(
        x + width <= 401.0 && y + height <= 201.0,
        "{x},{y} {width}x{height}"
    );
    assert!(x < 390.0 && y < 190.0, "flipped and pushed in");

    // An item can be picked.
    h.click(x + 20.0, y + 15.0);
    assert_eq!(logged(), ["picked"]);
    assert!(h.widths().is_empty());
}

// ──────────────────────────────── nested portals ────────────────────────────────

#[test]
fn a_drop_down_in_a_dialog_is_over_it_and_can_be_picked_from() {
    let mut h = Harness::new(Case::DropDownInDialog);
    let menu = h.content().last().unwrap().1;
    let (x, y) = h.point_in(menu);
    assert!(h.is_in(h.hit(x, y), menu));
    h.click(x, y);
    assert_eq!(logged(), ["picked"]);
}

#[test]
fn a_dialog_in_a_drawer_is_over_it() {
    let mut h = Harness::new(Case::DialogInDrawer);
    h.key(NamedKey::Escape);
    assert_eq!(logged(), ["inner"], "the topmost is the one that closes");
}

#[test]
fn a_nested_portal_is_stacked_with_the_one_it_is_in() {
    let h = Harness::new(Case::Siblings);
    assert_eq!(h.widths(), [30.0, 20.0, 25.0]);

    let mut h = Harness::new(Case::NestedRaised);
    assert_eq!(h.widths(), [30.0, 20.0, 25.0]);
    h.key(NamedKey::F(1));
    assert_eq!(h.widths(), [25.0, 30.0, 20.0], "raised with it");
    h.key(NamedKey::F(1));
    assert_eq!(h.widths(), [30.0, 20.0, 25.0]);
}

#[test]
fn a_nested_portal_goes_with_the_one_it_is_in() {
    let mut h = Harness::new(Case::NestedRaised);
    let before = h.nodes();
    for _ in 0..2 {
        h.key(NamedKey::F(2));
        assert_eq!(h.widths(), [25.0]);
        h.key(NamedKey::F(2));
        assert_eq!(h.nodes(), before);
    }
}

// ─────────────────────────── what an anchor is hidden with ───────────────────────────

#[test]
fn an_anchored_portal_is_hidden_with_its_owner() {
    let mut h = Harness::new(Case::OwnerHidden);
    let node = h.content()[0].1;
    h.key(NamedKey::Tab);
    assert!(h.focused(node));
    for _ in 0..2 {
        assert_eq!(h.hit(5.0, 26.0), Some(node));
        assert!(!h.background() && h.dismissed());

        h.key(NamedKey::F(1));
        assert_ne!(h.hit(5.0, 26.0), Some(node));
        assert!(h.background(), "a hidden modal portal blocks nothing");
        assert!(!h.dismissed());
        assert!(!h.focused(node));
        h.key(NamedKey::F(1));
    }
}

#[test]
fn an_anchored_portal_is_hidden_while_its_owner_is_scrolled_out() {
    let mut h = Harness::new(Case::OwnerClipped);
    let node = h.content()[0].1;
    h.key(NamedKey::Tab);
    for _ in 0..2 {
        assert!(h.shows(node));
        h.wheel(80.0, 10.0, -100.0);
        assert!(!h.shows(node), "its owner is above the viewport");
        assert!(!h.focused(node));
        h.wheel(80.0, 10.0, 100.0);
    }
    // Still in view in part.
    h.wheel(80.0, 10.0, -10.0);
    assert!(h.shows(node));
}

#[test]
fn an_owner_of_no_size_shows_its_portal() {
    let h = Harness::new(Case::OwnerEmpty);
    assert!(h.shows(h.content()[0].1));
}

#[test]
fn a_chain_of_anchored_portals_is_hidden_with_its_first_owner() {
    let mut h = Harness::new(Case::ChainHidden);
    let nodes: Vec<_> = h.content().into_iter().map(|(_, node)| node).collect();
    assert!(nodes.iter().all(|node| h.shows(*node)));
    h.key(NamedKey::F(1));
    assert!(nodes.iter().all(|node| !h.shows(*node)));
    h.key(NamedKey::F(1));
    assert!(nodes.iter().all(|node| h.shows(*node)));
}

/// Where a dialog is written is not where it is.
#[test]
fn a_portal_with_no_anchor_does_not_care_whether_its_owner_is_drawn() {
    let h = Harness::new(Case::DialogInHidden);
    assert!(h.shows(h.content()[0].1));
}

/// Closed, a portal with an `exit` stays as long, reading that it closes,
/// and in the way of nothing; then it goes.
#[test]
fn a_closing_portal_stays_for_its_exit_out_of_the_way() {
    let mut h = Harness::new(Case::Exit);
    let nodes = h.nodes();
    h.key(NamedKey::F(1));
    assert_eq!(h.widths(), [40.0]);
    assert!(!h.background());
    let probe = h.content()[0].1;
    h.click(20.0, 20.0);
    assert!(h.focused(probe));

    h.key(NamedKey::F(1));
    assert_eq!(h.widths(), [11.0]);
    assert!(!h.focused(probe), "focus leaves it");
    assert!(h.background(), "a closing modal blocks nothing");
    assert!(h.hit(5.0, 5.0).is_none_or(|hit| !h.is_in(Some(hit), probe)));
    assert!(!h.dismissed(), "nor is it dismissed again");

    h.after(60);
    assert_eq!(h.widths(), [11.0]);
    h.after(120);
    assert!(h.widths().is_empty());
    assert_eq!(h.nodes(), nodes);
}

/// Shown again while it closes, it is another portal, over the closing one.
#[test]
fn a_portal_shown_again_while_closing_is_another() {
    let mut h = Harness::new(Case::Exit);
    h.key(NamedKey::F(1));
    h.key(NamedKey::F(1));
    h.key(NamedKey::F(1));
    assert_eq!(h.widths(), [11.0, 40.0]);
    assert!(!h.background(), "the open one is modal");
    assert!(h.dismissed());
    h.after(60);
    h.after(120);
    assert_eq!(h.widths(), [40.0]);
}

/// What a closing portal was written in going away ends its exit there.
#[test]
fn a_closing_portal_goes_with_what_it_was_written_in() {
    let mut h = Harness::new(Case::ExitInRow);
    let nodes = h.nodes();
    h.key(NamedKey::F(2));
    h.key(NamedKey::F(1));
    h.key(NamedKey::F(1));
    assert_eq!(h.widths(), [11.0]);
    h.key(NamedKey::F(2));
    assert!(h.widths().is_empty());
    assert_eq!(h.nodes(), nodes);
    // Its timer, still counting, finds nothing to end.
    h.after(60);
    h.after(120);
    assert_eq!(h.nodes(), nodes);
}

/// The trigger of a closing anchored portal goes at once; the portal stays
/// for its exit (where it was: `ui_runtime` tests that).
#[test]
fn a_closing_anchored_portal_outlives_its_trigger() {
    let mut h = Harness::new(Case::ExitAnchored);
    let nodes = h.nodes();
    h.key(NamedKey::F(1));
    let probe = h.content()[0].1;
    assert_eq!(h.hit(5.0, 26.0), Some(probe));

    h.key(NamedKey::F(1));
    assert_eq!(h.widths(), [11.0]);
    assert_ne!(h.hit(5.0, 26.0), Some(probe));
    h.after(60);
    h.after(120);
    assert!(h.widths().is_empty());
    assert_eq!(h.nodes(), nodes);
}

/// A toast takes input only where it is, and is over a dialog opened after
/// it: its action can be pressed with the dialog open.
#[test]
fn a_toasts_action_can_be_pressed_over_a_modal_dialog() {
    let mut h = Harness::new(Case::Toast);
    let toast = h.content()[0].1;
    let on_toast = |h: &Harness| -> Vec<(f32, f32)> {
        (0..40)
            .flat_map(|y| (0..80).map(move |x| (x as f32 * 5.0 + 2.5, y as f32 * 5.0 + 2.5)))
            .filter(|(x, y)| h.is_in(h.hit(*x, *y), toast))
            .collect()
    };
    let points = on_toast(&h);
    // The box is about as wide as the window, but not as high.
    assert!(
        !points.is_empty() && points.len() < 1600,
        "only the box is hit"
    );
    assert!(!points.contains(&(2.5, 2.5)));
    assert!(h.background());

    h.key(NamedKey::F(2));
    let content = h.content();
    assert_eq!(
        content.last().unwrap().1,
        toast,
        "the toast is over the dialog"
    );
    assert!(
        h.is_in(h.hit(2.5, 2.5), content[0].1),
        "the dialog covers the rest"
    );
    assert_eq!(on_toast(&h), points);
    LOG.with(|log| log.borrow_mut().clear());
    for (x, y) in points {
        h.click(x, y);
        if logged() == ["action"] {
            return;
        }
    }
    panic!("no point of the toast pressed its action");
}

/// A closed dialog fades out over its exit, in the way of nothing, then goes.
#[test]
fn a_closed_dialog_fades_out_out_of_the_way() {
    let mut h = Harness::new(Case::DialogExit);
    let nodes = h.nodes();
    h.key(NamedKey::F(1));
    let dialog = h.content()[0].1;
    assert!(
        h.is_in(h.hit(2.5, 2.5), dialog),
        "the backdrop covers the window"
    );

    h.key(NamedKey::F(1));
    assert_eq!(h.content()[0].1, dialog, "still there, fading");
    assert!(!h.is_in(h.hit(2.5, 2.5), dialog), "but not in the way");
    h.after(80);
    h.after(160);
    assert!(h.content().is_empty());
    assert_eq!(h.nodes(), nodes);
}
