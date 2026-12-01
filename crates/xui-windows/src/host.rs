//! The bridge from window-procedure callbacks to the [`xui_shell::Shell`].

use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::Instant;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, PostQuitMessage, WM_APP};
use xui_interface::{DropAccepts, DropEffect, Point, WindowRegion};
use xui_shell::{EventSink, PublishedHandle, ShellEvent};

use crate::time::message_instant;
use crate::window::with_state;

/// Posted to wake the runtime after async work finished on another thread.
pub(crate) const WM_XUI_WAKE: u32 = WM_APP + 1;

/// The window to post wake messages to, as a raw `HWND`: the main one, for the
/// work is the application's. Read from whatever thread finished it.
static WAKE_TARGET: AtomicIsize = AtomicIsize::new(0);

/// Routes what is for `hwnd` to `sink` from now on.
pub(crate) fn set_sink(hwnd: HWND, sink: Option<Weak<dyn EventSink>>) {
    with_state(hwnd, |state| *state.sink.borrow_mut() = sink);
}

/// Lets hit tests be answered from what the runtime publishes about `hwnd`'s
/// surface, without calling into the shell.
pub(crate) fn set_published(hwnd: HWND, published: PublishedHandle) {
    with_state(hwnd, |state| {
        *state.published.borrow_mut() = Some(published)
    });
}

// Upgraded and released: what is done with the sink may call back in here.
fn sink(hwnd: HWND) -> Option<Rc<dyn EventSink>> {
    with_state(hwnd, |state| {
        state.sink.borrow().as_ref().and_then(Weak::upgrade)
    })
}

/// Sends `event` to `hwnd`'s sink, stamped with the time it is called.
pub(crate) fn send(hwnd: HWND, event: ShellEvent) {
    if let Some(sink) = sink(hwnd) {
        let _ = sink.send(Instant::now(), event);
    }
}

/// Sends `event`, which the message being handled is the input for, stamped with
/// when that happened. Whether the runtime acted on it.
pub(crate) fn send_input(hwnd: HWND, event: ShellEvent) -> bool {
    sink(hwnd).is_some_and(|sink| sink.send(message_instant(), event).consumed)
}

/// What the point `point` of the window means to the platform.
pub(crate) fn region_at(hwnd: HWND, point: Point) -> WindowRegion {
    with_state(hwnd, |state| state.published.borrow().clone())
        .map_or(WindowRegion::Content, |published| {
            published.region_at(point)
        })
}

/// What a drag carrying `kinds` would do at `point` of the window.
pub(crate) fn drop_effect_at(hwnd: HWND, point: Point, kinds: DropAccepts) -> DropEffect {
    with_state(hwnd, |state| state.published.borrow().clone())
        .map_or(DropEffect::None, |published| {
            published.drop_effect_at(point, kinds)
        })
}

pub(crate) fn set_wake_target(hwnd: HWND) {
    WAKE_TARGET.store(hwnd.0 as isize, Ordering::Release);
}

/// Wakes the runtime after async work. Callable from any thread: `PostMessage`
/// is the one documented way into a window's queue from outside its thread.
pub(crate) fn wake() {
    let hwnd = WAKE_TARGET.load(Ordering::Acquire);
    if hwnd == 0 {
        return;
    }
    // SAFETY: the handle was stored by the window that owns the queue, and is
    // cleared before that window is destroyed. A stale post fails harmlessly.
    unsafe {
        let _ = PostMessageW(
            Some(HWND(hwnd as *mut _)),
            WM_XUI_WAKE,
            WPARAM(0),
            LPARAM(0),
        );
    }
}

/// Ends the message loop.
pub(crate) fn stop_loop() {
    // SAFETY: posts WM_QUIT to this thread's queue; no preconditions.
    unsafe { PostQuitMessage(0) };
}
