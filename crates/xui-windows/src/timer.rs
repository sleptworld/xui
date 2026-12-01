//! A frame at a time given: what a blinking caret waits on.

use std::time::Instant;

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};
use xui_shell::ShellEvent;

use crate::host::send;
use crate::window::with_state;

/// The timer's id among its window's.
pub(crate) const REDRAW: usize = 1;

/// Has the window draw at `at`, instead of at whatever was asked for before. A
/// window's timer rather than a wait in the message loop, because that is not
/// the loop that runs while the window is dragged.
pub(crate) fn request(hwnd: HWND, at: Instant) {
    with_state(hwnd, |state| state.redraw_at.set(Some(at)));
    arm(hwnd, at);
}

fn arm(hwnd: HWND, at: Instant) {
    let left = at.saturating_duration_since(Instant::now());
    let millis = left.as_micros().div_ceil(1000).min(i32::MAX as u128) as u32;
    // Replaces a timer of the same id.
    // SAFETY: a live window handle.
    unsafe {
        SetTimer(Some(hwnd), REDRAW, millis, None);
    }
}

pub(crate) fn fired(hwnd: HWND) {
    let Some(at) = with_state(hwnd, |state| state.redraw_at.get()) else {
        return;
    };
    // The tick it runs on can come just before the time it was set for.
    if at > Instant::now() {
        arm(hwnd, at);
        return;
    }
    // It would go on repeating.
    // SAFETY: a live window handle.
    unsafe {
        let _ = KillTimer(Some(hwnd), REDRAW);
    }
    with_state(hwnd, |state| state.redraw_at.set(None));
    send(hwnd, ShellEvent::RedrawRequested);
}
