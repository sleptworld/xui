//! The title bar's window regions, and what its buttons show of the pointer.

use std::time::Instant;

use xui_components::title_bar;
use xui_core::prelude::*;
use xui_core::runtime::{GuiRuntime, RuntimeEvent};
use xui_cosmic::CosmicEngine;
use xui_interface::events::{RawEvent, XuiPointerId};
use xui_interface::{
    HostCapabilities, Modifiers, PointerButtons, PointerKind, RawPointerMove, RawWindowEvent,
};
use xui_macros::{component, view};

#[component]
fn bar_window() {
    view! {
        container(width: 400.0, height: 200.0) {
            title_bar {
                container(width: 50.0, height: 30.0, window_region: WindowRegion::Content)
            }
        }
    }
}

type Runtime = GuiRuntime<MockRenderBackend, CosmicEngine>;

fn start(capabilities: HostCapabilities) -> Runtime {
    let mut runtime = GuiRuntime::new(
        App::new(|app| {
            app.mount::<BarWindow>(BarWindowProps {});
        }),
        MockRenderBackend::default(),
        CosmicEngine::new(1.0),
    );
    runtime.handle_event(RuntimeEvent::Capabilities(capabilities));
    runtime.handle_event(RuntimeEvent::Resize(Size::new(400.0, 200.0)));
    settle(&mut runtime);
    runtime
}

fn settle(runtime: &mut Runtime) {
    for _ in 0..4 {
        runtime.frame().unwrap();
    }
}

fn region(runtime: &Runtime, x: f32, y: f32) -> WindowRegion {
    runtime
        .platform_output()
        .surface
        .region_at(Point::new(x, y))
}

#[test]
fn the_bar_and_its_buttons_are_regions_where_the_host_draws_none() {
    let runtime = start(HostCapabilities::APP_CAPTION_BUTTONS);
    assert_eq!(region(&runtime, 200.0, 15.0), WindowRegion::Caption);
    assert_eq!(region(&runtime, 20.0, 15.0), WindowRegion::Content);
    assert_eq!(region(&runtime, 200.0, 100.0), WindowRegion::Content);
    // 45, 46 and 46 wide, from the right.
    assert_eq!(region(&runtime, 262.0, 15.0), WindowRegion::Caption);
    assert_eq!(region(&runtime, 264.0, 15.0), WindowRegion::Minimize);
    assert_eq!(region(&runtime, 309.0, 15.0), WindowRegion::Maximize);
    assert_eq!(region(&runtime, 355.0, 15.0), WindowRegion::Close);
}

#[test]
fn a_host_with_buttons_of_its_own_gets_the_bar_alone() {
    let runtime = start(HostCapabilities::NONE);
    assert_eq!(region(&runtime, 380.0, 15.0), WindowRegion::Caption);
}

thread_local! {
    static LEFT: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

#[component]
fn hover_window() {
    view! {
        container(
            width: 400.0,
            height: 200.0,
            on_pointer_leave: |_cx| LEFT.set(LEFT.get() + 1),
        )
    }
}

/// Forgetting what was hovered, rather than ending it, left it hovered for good:
/// the leave that came afterwards had nothing to leave.
#[test]
fn a_window_that_loses_focus_ends_the_hover() {
    let mut runtime = GuiRuntime::new(
        App::new(|app| {
            app.mount::<HoverWindow>(HoverWindowProps {});
        }),
        MockRenderBackend::default(),
        CosmicEngine::new(1.0),
    );
    runtime.handle_event(RuntimeEvent::Resize(Size::new(400.0, 200.0)));
    settle(&mut runtime);
    runtime.handle_event(RuntimeEvent::Input(RawEvent::PointerMove(RawPointerMove {
        position: Point::new(10.0, 10.0),
        device_id: None,
        pointer_id: XuiPointerId::new(0),
        kind: PointerKind::Mouse,
        button: None,
        buttons: PointerButtons::default(),
        modifiers: Modifiers::default(),
        timestamp: Instant::now(),
    })));
    assert_eq!(LEFT.get(), 0);
    runtime.handle_event(RuntimeEvent::Input(RawEvent::WindowBlur(RawWindowEvent {
        timestamp: Instant::now(),
        modifiers: Modifiers::default(),
    })));
    assert_eq!(LEFT.get(), 1);
}
