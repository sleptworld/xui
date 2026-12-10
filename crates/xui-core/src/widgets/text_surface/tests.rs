use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use xui_f::FBackend;
use xui_interface::events::{
    PointerButton, PointerButtons, PointerKind, RawEvent, RawPointerButton, RawWheel, ScrollDelta,
    XuiPointerId,
};
use xui_interface::{
    Bounds, Color, EventResult, Modifiers, NodeId, Point, Size, TextContent, Translation,
    WidgetUpdateFlags,
};

use super::*;
use crate::event_system::translator::{EventTranslator, EventTranslatorConfig};
use crate::text::TextHost;
use crate::ui_runtime::UiRuntime;
use crate::widgets::Widgets;

/// One block per line of text, with ids that survive edits.
#[derive(Default)]
struct Lines {
    lines: Vec<(BlockId, String)>,
    next_id: u64,
    changes: Vec<BlockChange>,
    reset: bool,
    decorations: Vec<SurfaceDecor>,
    caret: Option<SurfacePosition>,
    pointers: Vec<SurfacePointer>,
    typed: Vec<String>,
    /// Grid cells by block, for a grid surface.
    cells: rustc_hash::FxHashMap<BlockId, std::sync::Arc<[xui_interface::GridCell]>>,
    /// Every grid size the surface reported.
    grids: Vec<SurfaceGrid>,
}

impl Lines {
    fn new(count: usize) -> Self {
        let mut lines = Self::default();
        for index in 0..count {
            lines.push(format!("line {index}"));
        }
        lines.reset = true;
        lines
    }

    fn push(&mut self, text: String) -> BlockId {
        let id = BlockId(self.next_id);
        self.next_id += 1;
        self.lines.push((id, text));
        id
    }

    fn insert(&mut self, index: usize, text: &str) -> BlockId {
        let id = BlockId(self.next_id);
        self.next_id += 1;
        self.lines.insert(index, (id, text.to_owned()));
        self.changes.push(BlockChange::Inserted { index, id });
        id
    }

    fn remove(&mut self, index: usize) {
        let (id, _) = self.lines.remove(index);
        self.changes.push(BlockChange::Removed { id });
    }

    fn id(&self, index: usize) -> BlockId {
        self.lines[index].0
    }
}

impl TextSurfaceModel for Lines {
    fn take_changes(&mut self) -> SurfaceChanges {
        if std::mem::take(&mut self.reset) {
            self.changes.clear();
            return SurfaceChanges::Reset;
        }
        let changes = std::mem::take(&mut self.changes);
        if changes.is_empty() {
            SurfaceChanges::None
        } else {
            SurfaceChanges::Edits(changes)
        }
    }

    fn block_count(&self) -> usize {
        self.lines.len()
    }

    fn block_at(&self, index: usize) -> BlockId {
        self.lines[index].0
    }

    fn block(&self, id: BlockId) -> SurfaceBlock {
        let text = self
            .lines
            .iter()
            .find(|(line, _)| *line == id)
            .map_or_else(String::new, |(_, text)| text.clone());
        SurfaceBlock {
            text: TextContent::from(text),
            cells: self.cells.get(&id).cloned().unwrap_or_default(),
            ..SurfaceBlock::default()
        }
    }

    fn grid_resized(&mut self, grid: SurfaceGrid) {
        self.grids.push(grid);
    }

    fn decorations(&self, _visible: &[BlockId]) -> Vec<SurfaceDecor> {
        self.decorations.clone()
    }

    fn primary_caret(&self) -> Option<SurfacePosition> {
        self.caret
    }

    fn handle_input(&mut self, input: SurfaceInput<'_>, cx: &mut SurfaceCx<'_, '_>) -> EventResult {
        match input {
            SurfaceInput::Pointer(pointer) => {
                self.pointers.push(pointer);
                if let Some(at) = pointer.at {
                    self.caret = Some(at);
                    cx.changed();
                }
                EventResult::Consumed
            }
            SurfaceInput::Text(text) => {
                self.typed.push(text.to_owned());
                EventResult::Consumed
            }
            _ => EventResult::Ignored,
        }
    }
}

struct Fixture {
    arena: UiRuntime,
    text: TextHost<FBackend>,
    model: Rc<RefCell<Lines>>,
    handle: TextSurfaceHandle,
    surface: NodeId,
}

const VIEWPORT: Size<f32> = Size {
    width: 400.0,
    height: 300.0,
};

fn fixture(lines: usize, wrap: SurfaceWrap) -> Option<Fixture> {
    let backend = FBackend::new();
    if backend.face_count() == 0 {
        return None;
    }
    let model = Rc::new(RefCell::new(Lines::new(lines)));
    let handle = TextSurfaceHandle::new(model.clone());
    let mut arena = UiRuntime::new();
    let surface = arena.create_node(
        text_surface()
            .with::<text_surface::model>(handle.clone())
            .with::<text_surface::wrap>(wrap)
            .with::<text_surface::size>(Size::fix(VIEWPORT.width, VIEWPORT.height)),
    );
    let root = arena.root();
    arena.place(root, surface, None);
    let mut fixture = Fixture {
        arena,
        text: TextHost::new(backend),
        model,
        handle,
        surface,
    };
    fixture.frame();
    Some(fixture)
}

impl Fixture {
    fn frame(&mut self) {
        self.arena
            .update_tree(Size::new(800.0, 600.0), &mut self.text);
    }

    fn state<R>(&self, read: impl FnOnce(&TextSurfaceState) -> R) -> R {
        self.arena
            .node_view(self.surface)
            .widget
            .with_widgets(|widget| match widget {
                Widgets::TextSurface(surface) => read(&surface.state),
                _ => panic!("not a text surface"),
            })
    }

    fn edit_state(&mut self, edit: impl FnOnce(&mut TextSurfaceState)) {
        self.arena
            .node_view(self.surface)
            .widget
            .with_widgets_mut(|widget| match widget {
                Widgets::TextSurface(surface) => edit(&mut surface.state),
                _ => panic!("not a text surface"),
            });
        self.arena
            .request_update(self.surface, WidgetUpdateFlags::TEXT_SHAPE);
    }

    fn document(&self) -> TextDocumentId {
        self.state(|state| state.document.expect("synced"))
    }

    /// Where `index`'s block is painted, relative to the viewport's top.
    fn screen_y(&self, block: BlockId) -> Option<f32> {
        let paragraph = self.state(|state| state.paragraph_of(block))?;
        let scroll = self.state(|state| state.scroll_offset());
        self.state(|state| state.painted_blocks())
            .into_iter()
            .find(|(painted, _)| *painted == paragraph)
            .map(|(_, top)| top - scroll.y)
    }

    fn dispatch(&mut self, event: RawEvent) -> EventResult {
        let mut translator = EventTranslator::new(EventTranslatorConfig::default());
        self.arena
            .dispatch_event(&self.text, &mut translator, event)
    }

    fn bounds(&self) -> Bounds {
        self.arena.node(self.surface).unwrap().layout
    }
}

fn pointer(position: Point) -> RawPointerButton {
    RawPointerButton {
        position,
        pointer_id: XuiPointerId::new(0),
        device_id: None,
        kind: PointerKind::Mouse,
        button: PointerButton::Primary,
        buttons: PointerButtons::default(),
        modifiers: Modifiers::default(),
        timestamp: Instant::now(),
    }
}

fn wheel(position: Point, dy: f32) -> RawEvent {
    RawEvent::Wheel(RawWheel {
        position,
        delta: ScrollDelta::Pixels(Translation::new(0.0, dy)),
        device_id: None,
        pointer_id: None,
        modifiers: Modifiers::default(),
        timestamp: Instant::now(),
        is_inertial: false,
    })
}

#[test]
fn only_blocks_near_the_viewport_are_laid_out() {
    let Some(fixture) = fixture(10_000, SurfaceWrap::Width) else {
        return;
    };
    let resident = fixture.state(|state| state.resident_count());
    let painted = fixture.state(|state| state.painted_blocks());
    assert!(resident > 0 && resident < 200, "{resident} blocks laid out");
    assert!(!painted.is_empty());
    assert!(painted.len() <= resident);
    for (_, top) in painted {
        assert!(top < VIEWPORT.height, "painted a block at {top}");
    }
    let height = fixture
        .text
        .document_height(fixture.surface, fixture.document())
        .unwrap();
    assert!(
        height > 10_000.0 * 10.0,
        "the whole document has extent: {height}"
    );
}

#[test]
fn scrolling_far_lays_out_only_where_it_lands() {
    let Some(mut fixture) = fixture(10_000, SurfaceWrap::Width) else {
        return;
    };
    let bounds = fixture.bounds();
    let center = Point::new(bounds.x() + 50.0, bounds.y() + 50.0);
    // 120 000 px down, short of the end.
    for _ in 0..30 {
        assert_eq!(
            fixture.dispatch(wheel(center, -4000.0)),
            EventResult::Consumed
        );
        fixture.frame();
    }
    let scroll = fixture.state(|state| state.scroll_offset());
    assert!(scroll.y > 100_000.0, "scrolled to {}", scroll.y);
    let resident = fixture.state(|state| state.resident_count());
    assert!(resident < 200, "{resident} blocks laid out");
    // A wheel at the very top scrolls nothing, and is left for the page.
    fixture.edit_state(|state| {
        state.scroll = Point::new(0.0, 0.0);
        state.anchor = None;
    });
    fixture.frame();
    assert_eq!(fixture.dispatch(wheel(center, 40.0)), EventResult::Ignored);
}

#[test]
fn an_insertion_above_does_not_move_what_is_on_screen() {
    let Some(mut fixture) = fixture(2_000, SurfaceWrap::Width) else {
        return;
    };
    fixture.edit_state(|state| {
        state.scroll = Point::new(0.0, 5_000.0);
        state.anchor = None;
    });
    fixture.frame();
    let watched = fixture.state(|state| {
        let (paragraph, _) = state.painted_blocks()[2];
        *state.blocks.get(&paragraph).unwrap()
    });
    let before = fixture.screen_y(watched).unwrap();

    {
        let mut model = fixture.model.borrow_mut();
        for _ in 0..25 {
            model.insert(
                10,
                "inserted above, wrapping onto more than one line of the viewport",
            );
        }
        model.remove(0);
    }
    fixture.handle.invalidate();
    fixture.frame();

    let after = fixture.screen_y(watched).expect("still on screen");
    assert!(
        (after - before).abs() < 0.5,
        "moved from {before} to {after}"
    );
    let len = fixture
        .text
        .document_len(fixture.surface, fixture.document())
        .unwrap();
    assert_eq!(len, 2_024);
}

#[test]
fn a_reveal_far_away_lands_on_the_block() {
    let Some(mut fixture) = fixture(10_000, SurfaceWrap::Width) else {
        return;
    };
    let target = fixture.model.borrow().id(9_000);
    fixture.edit_state(|state| {
        state.reveal = Some((SurfacePosition::new(target, 0), 8.0));
    });
    fixture.frame();
    let y = fixture.screen_y(target).expect("revealed block is painted");
    assert!((0.0..VIEWPORT.height).contains(&y), "at {y}");
}

#[test]
fn decorations_span_blocks_and_carets_sit_at_their_position() {
    let Some(mut fixture) = fixture(50, SurfaceWrap::Width) else {
        return;
    };
    {
        let mut model = fixture.model.borrow_mut();
        let (first, third) = (model.id(1), model.id(3));
        model.decorations = vec![
            SurfaceDecor {
                range: SurfaceRange::new(
                    SurfacePosition::new(first, 2),
                    SurfacePosition::new(third, 3),
                ),
                kind: DecorKind::Background(Color::WHITE),
                layer: DecorLayer::BelowText,
            },
            SurfaceDecor {
                range: SurfaceRange::caret(SurfacePosition::new(third, 3)),
                kind: DecorKind::Caret(CaretStyle::bar(Color::BLACK, 2.0)),
                layer: DecorLayer::AboveText,
            },
        ];
    }
    fixture.handle.invalidate();
    fixture.frame();
    let rects = fixture.state(|state| state.decoration_rects());
    // Part of block 1, all of block 2, part of block 3. The caret is not a
    // shape: a shape over the text, appearing and vanishing as it blinks,
    // changed how the renderer composed the rest of the page each time.
    assert_eq!(rects.len(), 3, "{rects:?}");
    let rows: Vec<f32> = rects.iter().map(|rect| rect.y).collect();
    assert!(rows.windows(2).all(|pair| pair[0] < pair[1]), "{rows:?}");

    // It is painted with its block's glyphs instead, at its char offset.
    let third = fixture.model.borrow().id(3);
    let paragraph = fixture.state(|state| state.paragraph_of(third)).unwrap();
    let carets = fixture.state(|state| state.painted_carets());
    assert_eq!(carets.len(), 1);
    assert_eq!(carets[0].0, paragraph);
    assert_eq!(carets[0].1.char_index, 3);
    assert_eq!(carets[0].1.width, 2.0);
}

#[test]
fn a_block_caret_covers_its_character_and_recolors_it() {
    let Some(mut fixture) = fixture(50, SurfaceWrap::Width) else {
        return;
    };
    let third = fixture.model.borrow().id(3);
    fixture.model.borrow_mut().decorations = vec![SurfaceDecor {
        range: SurfaceRange::caret(SurfacePosition::new(third, 2)),
        kind: DecorKind::Caret(
            CaretStyle::block(Color::BLACK, Color::WHITE)
                .with_unfocused(Some(CaretShape::HollowBlock)),
        ),
        layer: DecorLayer::AboveText,
    }];
    fixture.handle.invalidate();
    fixture.frame();

    // The painted block's paint, focused or not, with the caret shown.
    let paint = |fixture: &mut Fixture, focused: bool| {
        fixture.edit_state(|state| {
            state.focused = focused;
            state.caret_on = true;
        });
        fixture.state(|state| {
            let block = state
                .painted
                .iter()
                .find(|block| !block.carets.is_empty())
                .expect("the caret's block is painted");
            assert_eq!(block.carets[0].covers, 2..3);
            state.block_paint(block, Color::BLACK)
        })
    };

    let focused = paint(&mut fixture, true);
    let caret = focused.carets[0];
    assert_eq!(caret.shape, CaretShape::Block);
    // As wide as the "n" of "line 3" it sits before.
    assert!(caret.advance > 1.0, "{caret:?}");
    let run = focused
        .runs
        .at(2)
        .expect("the covered character is recolored");
    assert_eq!((run.range.clone(), run.color), (2..3, Color::WHITE));

    // Unfocused, a hollow block that leaves the glyphs alone.
    let unfocused = paint(&mut fixture, false);
    assert_eq!(unfocused.carets[0].shape, CaretShape::HollowBlock);
    assert!(unfocused.runs.is_empty());
}

/// Turns `fixture`'s surface into a grid, and returns the grid it reports.
fn to_grid(fixture: &mut Fixture) -> SurfaceGrid {
    fixture.edit_state(|state| state.layout = SurfaceLayout::Grid { cell: None });
    fixture.frame();
    *fixture
        .model
        .borrow()
        .grids
        .last()
        .expect("the grid was reported")
}

/// The caret rect at `offset` of `block`, in content coordinates.
fn caret_at(fixture: &Fixture, block: BlockId, offset: usize) -> Rect {
    fixture.state(|state| {
        state
            .geometry(fixture.surface, &fixture.text)
            .caret_rect(SurfacePosition::new(block, offset))
            .expect("laid out")
    })
}

#[test]
fn a_grid_puts_every_line_in_a_row_and_every_cluster_in_a_cell() {
    let Some(mut fixture) = fixture(50, SurfaceWrap::Width) else {
        return;
    };
    let grid = to_grid(&mut fixture);
    let cell = grid.cell;
    assert!(cell.width > 1.0 && cell.height > 1.0, "{grid:?}");
    assert_eq!(grid.cols, (VIEWPORT.width / cell.width).floor() as u32);
    assert_eq!(grid.rows, (VIEWPORT.height / cell.height).floor() as u32);

    // Rows are exactly a cell apart: no estimates, no settling.
    let tops: Vec<f32> = fixture
        .state(|state| state.painted_blocks())
        .into_iter()
        .map(|(_, top)| top)
        .collect();
    for (row, top) in tops.iter().enumerate() {
        assert!((top - row as f32 * cell.height).abs() < 0.01, "{tops:?}");
    }
    // With no cells given, clusters follow one another a cell each.
    let block = fixture.model.borrow().id(3);
    for offset in 0..=6 {
        let rect = caret_at(&fixture, block, offset);
        assert!(
            (rect.x - offset as f32 * cell.width).abs() < 0.01,
            "offset {offset}: {rect:?} in cells of {cell:?}"
        );
    }
}

#[test]
fn a_grid_takes_columns_and_widths_from_the_model() {
    let Some(mut fixture) = fixture(5, SurfaceWrap::Width) else {
        return;
    };
    let block = fixture.model.borrow().id(1);
    {
        let mut model = fixture.model.borrow_mut();
        model.lines[1].1 = "a\u{4e2d}b".to_owned();
        // "a" in column 2, the wide character in 3 and 4, "b" in 5.
        model.cells.insert(
            block,
            [
                xui_interface::GridCell::new(0, 2, 1),
                xui_interface::GridCell::new(1, 3, 2),
                xui_interface::GridCell::new(4, 5, 1),
            ]
            .into(),
        );
        model.changes.push(BlockChange::Text { id: block });
        model.decorations = vec![SurfaceDecor {
            range: SurfaceRange::caret(SurfacePosition::new(block, 1)),
            kind: DecorKind::Caret(CaretStyle::block(Color::BLACK, Color::WHITE)),
            layer: DecorLayer::AboveText,
        }];
    }
    fixture.handle.invalidate();
    let cell = to_grid(&mut fixture).cell;
    let x = |offset| caret_at(&fixture, block, offset).x / cell.width;
    assert!((x(0) - 2.0).abs() < 0.01, "{}", x(0));
    assert!((x(1) - 3.0).abs() < 0.01, "{}", x(1));
    assert!((x(4) - 5.0).abs() < 0.01, "{}", x(4));
    assert!((x(5) - 6.0).abs() < 0.01, "{}", x(5));

    // A block caret on the wide character covers both its cells.
    let carets = fixture.state(|state| state.painted_carets());
    assert_eq!(carets.len(), 1);
    assert!(
        (carets[0].1.advance - 2.0 * cell.width).abs() < 0.01,
        "{:?}",
        carets[0].1
    );

    // A click in the second half of its second cell lands after it.
    let at = fixture.state(|state| {
        state
            .geometry(fixture.surface, &fixture.text)
            .hit_test(Point::new(4.8 * cell.width, cell.height * 1.5))
    });
    assert_eq!(at.map(|at| (at.block, at.offset)), Some((block, 4)));
}

#[test]
fn a_grid_reports_a_new_size_when_its_cell_changes() {
    let Some(mut fixture) = fixture(5, SurfaceWrap::Width) else {
        return;
    };
    let before = to_grid(&mut fixture);
    let wide = Size::new(before.cell.width * 2.0, before.cell.height);
    fixture.edit_state(|state| state.layout = SurfaceLayout::Grid { cell: Some(wide) });
    fixture.frame();
    let grids = fixture.model.borrow().grids.clone();
    assert_eq!(grids.len(), 2, "{grids:?}");
    assert_eq!(grids[1].cell, wide);
    assert_eq!(grids[1].rows, before.rows);
    assert_eq!(grids[1].cols, (VIEWPORT.width / wide.width).floor() as u32);
    // Laid out on the new cell too.
    let block = fixture.model.borrow().id(0);
    assert!((caret_at(&fixture, block, 2).x - 2.0 * wide.width).abs() < 0.01);
}

#[test]
fn a_click_reaches_the_model_as_a_text_position() {
    let Some(mut fixture) = fixture(100, SurfaceWrap::Width) else {
        return;
    };
    let bounds = fixture.bounds();
    // Two lines down, a little way in.
    let line = fixture.state(|state| {
        let painted = state.painted_blocks();
        painted[2].1 + 2.0
    });
    let point = Point::new(bounds.x() + 20.0, bounds.y() + line);
    fixture.dispatch(RawEvent::PointerDown(pointer(point)));
    fixture.dispatch(RawEvent::PointerUp(pointer(point)));

    let model = fixture.model.borrow();
    let down = model.pointers.first().expect("the model saw the press");
    assert_eq!(down.kind, SurfacePointerKind::Down);
    assert_eq!(down.click_count, 1);
    let at = down.at.expect("resolved to a position");
    assert_eq!(at.block, model.id(2));
    assert!(
        at.offset > 0 && at.offset < "line 2".len(),
        "offset {}",
        at.offset
    );
    assert_eq!(model.pointers.last().unwrap().kind, SurfacePointerKind::Up);
}

#[test]
fn the_ime_session_follows_the_primary_caret() {
    let Some(mut fixture) = fixture(100, SurfaceWrap::Width) else {
        return;
    };
    let target = fixture.model.borrow().id(4);
    fixture.model.borrow_mut().caret = Some(SurfacePosition::new(target, 2));
    fixture.handle.invalidate();
    fixture.frame();
    let top = fixture.screen_y(target).unwrap();
    let session = fixture
        .arena
        .node_view(fixture.surface)
        .widget
        .platform_text_input_session(Bounds::from_origin_size((10.0, 20.0), VIEWPORT), None)
        .expect("a surface has a session");
    assert!(session.multiline);
    assert!(
        (session.cursor_area.y - (20.0 + top)).abs() < 1.0,
        "{session:?} vs {top}"
    );
    assert!(session.cursor_area.x > 10.0);
}

#[test]
fn unwrapped_blocks_scroll_sideways_to_a_reveal() {
    let Some(mut fixture) = fixture(10, SurfaceWrap::None) else {
        return;
    };
    let long = "x".repeat(400);
    let target = {
        let mut model = fixture.model.borrow_mut();
        let id = model.insert(3, &long);
        model.caret = Some(SurfacePosition::new(id, long.len()));
        id
    };
    fixture.handle.invalidate();
    fixture.frame();
    fixture.edit_state(|state| {
        state.reveal = Some((SurfacePosition::new(target, long.len()), 4.0));
    });
    fixture.frame();
    let scroll = fixture.state(|state| state.scroll_offset());
    assert!(scroll.x > 0.0, "did not scroll sideways: {scroll:?}");
}

fn key_a() -> RawEvent {
    RawEvent::Keyboard(xui_interface::events::RawKeyboard {
        physical_key: xui_interface::events::PhysicalKey::KeyA,
        named_key: None,
        state: xui_interface::events::KeyState::Down,
        text: xui_interface::events::KeyText::try_new("a"),
        modifiers: Modifiers::default(),
        timestamp: Instant::now(),
        is_repeat: false,
    })
}

#[test]
fn typed_text_reaches_the_focused_model() {
    let Some(mut fixture) = fixture(10, SurfaceWrap::Width) else {
        return;
    };
    let bounds = fixture.bounds();
    let point = Point::new(bounds.x() + 10.0, bounds.y() + 5.0);
    fixture.dispatch(RawEvent::PointerDown(pointer(point)));
    fixture.dispatch(RawEvent::PointerUp(pointer(point)));
    assert_eq!(fixture.arena.focused_node(), Some(fixture.surface));
    assert_eq!(fixture.dispatch(key_a()), EventResult::Consumed);
    assert_eq!(fixture.model.borrow().typed, ["a"]);
}

#[test]
fn a_wheel_the_surface_scrolls_with_leaves_its_container_alone() {
    let backend = FBackend::new();
    if backend.face_count() == 0 {
        return;
    }
    let controller = crate::scroll::ScrollController::new();
    let model = Rc::new(RefCell::new(Lines::new(1_000)));
    let mut arena = UiRuntime::new();
    let scroller = arena.create_node(
        crate::widgets::container::container()
            .with::<crate::widgets::container::container::width>(400.0)
            .with::<crate::widgets::container::container::height>(200.0)
            .with::<crate::widgets::container::container::scroll_direction>(
                xui_interface::ScrollDirectionStyle::Vertical,
            )
            .with::<crate::widgets::container::container::scroll_controller>(controller.clone()),
    );
    let surface = arena.create_node(
        text_surface()
            .with::<text_surface::model>(TextSurfaceHandle::new(model))
            .with::<text_surface::size>(Size::fix(400.0, 600.0)),
    );
    let root = arena.root();
    arena.place(root, scroller, None);
    arena.place(scroller, surface, None);
    let mut text = TextHost::new(backend);
    arena.update_tree(Size::new(800.0, 600.0), &mut text);

    let mut translator = EventTranslator::new(EventTranslatorConfig::default());
    let result = arena.dispatch_event(&text, &mut translator, wheel(Point::new(50.0, 50.0), -40.0));
    assert_eq!(result, EventResult::Consumed);
    assert_eq!(controller.offset().y, 0.0, "the container scrolled too");
}

/// Not a gate: prints what a sync costs, for comparing changes.
#[test]
fn sync_cost_per_scroll_and_per_edit() {
    let Some(mut fixture) = fixture(100_000, SurfaceWrap::Width) else {
        return;
    };
    let bounds = fixture.bounds();
    let center = Point::new(bounds.x() + 50.0, bounds.y() + 50.0);
    let frames = 60;
    let start = Instant::now();
    for _ in 0..frames {
        fixture.dispatch(wheel(center, -120.0));
        fixture.frame();
    }
    let scroll = start.elapsed() / frames;

    let start = Instant::now();
    for edit in 0..frames as usize {
        {
            let mut model = fixture.model.borrow_mut();
            let index = 50_000 + edit;
            let id = model.id(index);
            model.lines[index].1.push('!');
            model.changes.push(BlockChange::Text { id });
        }
        fixture.handle.invalidate();
        fixture.frame();
    }
    let edit = start.elapsed() / frames;
    eprintln!("text surface, 100k blocks: {scroll:?} per scrolled frame, {edit:?} per edit");
    assert!(fixture.state(|state| state.resident_count()) < 200);
}

#[test]
fn scroll_controller_drives_both_axes_and_tracks_shrinking_content() {
    use crate::scroll::ScrollController;
    let Some(mut f) = fixture(200, SurfaceWrap::None) else {
        return;
    };
    f.model.borrow_mut().insert(0, &"wide ".repeat(200));
    let observed = Rc::new(RefCell::new(Vec::new()));
    let log = observed.clone();
    let controller =
        ScrollController::with_on_change(move |metrics| log.borrow_mut().push(metrics));
    f.arena.update_node(
        f.surface,
        Box::new(
            text_surface()
                .with::<text_surface::model>(f.handle.clone())
                .with::<text_surface::size>(Size::fix(VIEWPORT.width, VIEWPORT.height))
                .with::<text_surface::wrap>(SurfaceWrap::None)
                .with::<text_surface::scroll_controller>(controller.clone()),
        ),
    );
    f.handle.invalidate();
    f.frame();
    assert!(controller.metrics().can_scroll_x() && controller.metrics().can_scroll_y());
    let horizontal = crate::scroll::ScrollbarAxis::Horizontal;
    let track = f
        .arena
        .scrollbar_part(f.surface, horizontal)
        .expect("horizontal bar")
        .track;
    f.dispatch(RawEvent::PointerDown(pointer(Point::new(
        track.x() + track.width() * 0.75,
        track.y() + 1.0,
    ))));
    assert!(controller.offset().x > 0.0);
    assert!(f.model.borrow().pointers.is_empty());
    assert!(controller.scroll_to((150.0, 300.0)));
    assert_eq!(f.arena.apply_scroll_requests().len(), 1);
    f.frame();
    assert_eq!(controller.metrics().offset, Point::new(150.0, 300.0));
    f.model.borrow_mut().remove(0);
    f.handle.invalidate();
    f.frame();
    assert_eq!(controller.metrics().max_offset.x, 0.0);
    assert_eq!(controller.offset().x, 0.0);
    assert_eq!(observed.borrow().last(), Some(&controller.metrics()));
    let count = observed.borrow().len();
    f.frame();
    assert_eq!(observed.borrow().len(), count);
}

#[test]
fn surface_scrollbar_drag_does_not_start_a_selection() {
    use crate::scroll::ScrollbarAxis;
    let Some(mut f) = fixture(200, SurfaceWrap::Width) else {
        return;
    };
    let bar = f
        .arena
        .scrollbar_part(f.surface, ScrollbarAxis::Vertical)
        .expect("vertical bar");
    let thumb = bar.thumb.unwrap();
    let point = Point::new(thumb.x() + 1.0, thumb.y() + 1.0);
    let mut translator = EventTranslator::default();
    for event in [
        RawEvent::PointerDown(pointer(point)),
        crate::ui_runtime::tests::pointer_move(Point::new(point.x, point.y + 80.0)),
        RawEvent::PointerUp(pointer(Point::new(point.x, point.y + 80.0))),
    ] {
        f.arena.dispatch_event(&f.text, &mut translator, event);
    }
    f.frame();
    assert!(f.state(|s| s.scroll.y) > 100.0);
    assert!(f.model.borrow().pointers.is_empty());
    assert_eq!(f.arena.pointer_capture_node(), None);
}

#[test]
fn gutter_uses_visual_lines_and_keeps_text_hit_testing_and_ime_aligned() {
    struct Marks(Rc<RefCell<Vec<GutterPress>>>);
    impl GutterRenderer for Marks {
        fn draw(&self, line: GutterLine, items: &mut Vec<GutterItem>) {
            items.push(GutterItem::Label {
                x: 0.0,
                baseline: line.baseline,
                text: "1".into(),
                color: Color::BLACK,
            });
        }
        fn press(&self, press: GutterPress) {
            self.0.borrow_mut().push(press);
        }
    }
    let Some(mut f) = fixture(10, SurfaceWrap::Width) else {
        return;
    };
    let block = f.model.borrow_mut().insert(0, &"abcdefgh ".repeat(40));
    f.model.borrow_mut().caret = Some(SurfacePosition::new(block, 0));
    let presses = Rc::new(RefCell::new(Vec::new()));
    let gutter = SurfaceGutter::new(50.0, Marks(presses.clone()));
    let configure = |f: &mut Fixture, width, wrap| {
        f.arena.update_node(
            f.surface,
            Box::new(
                text_surface()
                    .with::<text_surface::model>(f.handle.clone())
                    .with::<text_surface::size>(Size::fix(width, VIEWPORT.height))
                    .with::<text_surface::wrap>(wrap)
                    .with::<text_surface::gutter>(Some(gutter.clone())),
            ),
        );
        f.frame();
    };
    configure(&mut f, 200.0, SurfaceWrap::Width);
    let row = f.state(|s| s.gutter_lines[1]);
    assert_eq!((row.block, row.block_index, row.visual_line), (block, 0, 1));
    assert_eq!(row.rect.width, 50.0);
    assert!(row.baseline >= row.rect.y && row.baseline <= row.rect.y + row.rect.height);
    let y = row.rect.y + row.rect.height * 0.5;
    f.dispatch(RawEvent::PointerDown(pointer(Point::new(10.0, y))));
    assert_eq!(presses.borrow()[0].line, row);
    assert!(f.model.borrow().pointers.is_empty());
    let ime = f
        .arena
        .node_view(f.surface)
        .widget
        .platform_text_input_session(Bounds::from_origin_size((0.0, 0.0), VIEWPORT), None)
        .unwrap();
    assert!((ime.cursor_area.x - 50.0).abs() < 1.0);
    configure(&mut f, 250.0, SurfaceWrap::None);
    f.edit_state(|s| s.apply_scroll(Point::new(120.0, 0.0)));
    f.frame();
    let first = f.state(|s| s.gutter_lines[0]);
    assert_eq!(first.rect.x, 0.0);
    assert_eq!(first.block, block);
    assert_eq!(f.state(|s| s.viewport.width), 200.0);
    let y = first.rect.y + first.rect.height * 0.5;
    f.dispatch(RawEvent::PointerDown(pointer(Point::new(51.0, y))));
    let p = f.model.borrow().pointers[0];
    assert_eq!(p.point.x, 121.0);
    assert!(p.at.unwrap().offset > 0);
}

/// Every window drains its own queue, so a handle shown in two windows has to
/// send each surface to its own: one queue for both drops the other window's.
#[test]
fn a_handle_shown_in_two_windows_invalidates_both() {
    let backend = FBackend::new();
    if backend.face_count() == 0 {
        return;
    }
    let mut text = TextHost::new(backend);
    let handle = TextSurfaceHandle::new(Rc::new(RefCell::new(Lines::new(3))));
    let mut windows = [UiRuntime::new(), UiRuntime::new()];
    let mut surfaces = Vec::new();
    for arena in &mut windows {
        let surface = arena.create_node(
            text_surface()
                .with::<text_surface::model>(handle.clone())
                .with::<text_surface::size>(Size::fix(VIEWPORT.width, VIEWPORT.height)),
        );
        let root = arena.root();
        arena.place(root, surface, None);
        arena.update_tree(Size::new(800.0, 600.0), &mut text);
        surfaces.push(surface);
    }

    handle.invalidate();
    for arena in &mut windows {
        assert!(
            arena.has_queued_repaints(),
            "each window hears about its own surface"
        );
        arena.update_tree(Size::new(800.0, 600.0), &mut text);
        assert!(!arena.has_queued_repaints());
    }

    // Leaving one window leaves the other bound.
    windows[0].remove_subtree(surfaces[0]);
    handle.invalidate();
    assert!(!windows[0].has_queued_repaints());
    assert!(windows[1].has_queued_repaints());
}

#[test]
fn a_hint_shows_while_the_model_has_no_text_and_survives_the_gutter() {
    struct Numbers;
    impl GutterRenderer for Numbers {
        fn draw(&self, line: GutterLine, items: &mut Vec<GutterItem>) {
            items.push(GutterItem::Label {
                x: 0.0,
                baseline: line.baseline,
                text: "1".into(),
                color: Color::BLACK,
            });
        }
        fn press(&self, _press: GutterPress) {}
    }
    let Some(mut f) = fixture(0, SurfaceWrap::Width) else {
        return;
    };
    let line = f.model.borrow_mut().insert(0, "");
    f.arena.update_node(
        f.surface,
        Box::new(
            text_surface()
                .with::<text_surface::model>(f.handle.clone())
                .with::<text_surface::size>(Size::fix(VIEWPORT.width, VIEWPORT.height))
                .with::<text_surface::gutter>(Some(SurfaceGutter::new(30.0, Numbers)))
                .with::<text_surface::hint>(TextContent::from("Write something")),
        ),
    );
    f.frame();
    let shown = |f: &Fixture| {
        let pinned = f
            .state(|s| s.hint_paint.as_ref().map(|h| h.handle))
            .is_some_and(|h| f.text.painted_handles(f.surface).contains(&h) && f.text.contains(h));
        assert_eq!(f.state(|s| s.hint_shown()), pinned, "painted iff pinned");
        pinned
    };
    assert!(shown(&f), "one empty block");
    assert!(
        f.state(|s| !s.gutter_paint.is_empty()),
        "with the gutter's labels"
    );
    // A second frame: the gutter's slots are reconciled again.
    f.edit_state(|_| {});
    f.frame();
    assert!(shown(&f), "the gutter left the hint's slot alone");

    let set = |f: &mut Fixture, text: &str| {
        let mut model = f.model.borrow_mut();
        model.lines[0].1 = text.to_owned();
        model.changes.push(BlockChange::Text { id: line });
        drop(model);
        f.edit_state(|_| {});
        f.frame();
    };
    set(&mut f, "x");
    assert!(!shown(&f), "gone with the first character");
    set(&mut f, "");
    assert!(shown(&f), "back once it is empty again");
    f.model.borrow_mut().remove(0);
    f.edit_state(|_| {});
    f.frame();
    assert!(shown(&f), "no blocks at all");
}
