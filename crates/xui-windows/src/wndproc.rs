//! The window procedure: `WM_*` in, [`ShellEvent`] out.

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ValidateRect;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_PROCESSKEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, HTCLIENT, MINMAXINFO, MSG, PM_REMOVE, PeekMessageW, PostQuitMessage,
    SC_KEYMENU, SWP_NOACTIVATE, SWP_NOZORDER, SWP_SHOWWINDOW, SendMessageW, SetWindowPos,
    WINDOWPOS, WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE, WM_CONTEXTMENU, WM_DESTROY, WM_DPICHANGED,
    WM_DWMCOLORIZATIONCOLORCHANGED, WM_GETMINMAXINFO, WM_IME_COMPOSITION, WM_IME_ENDCOMPOSITION,
    WM_IME_STARTCOMPOSITION, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCREATE,
    WM_NCDESTROY, WM_NCHITTEST, WM_PAINT, WM_QUIT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR,
    WM_SETFOCUS, WM_SETTINGCHANGE, WM_SIZE, WM_SYSCHAR, WM_SYSCOLORCHANGE, WM_SYSCOMMAND,
    WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER, WM_WINDOWPOSCHANGED, WM_XBUTTONDOWN, WM_XBUTTONUP,
};
use xui_interface::events::{KeyState, KeyText};
use xui_interface::{ContextMenuTrigger, PointerButton, ScrollDelta, Translation};
use xui_shell::{KeyInput, ShellEvent};

use crate::frames::WM_XUI_FRAME;
use crate::host::{WM_XUI_WAKE, send, send_input};
use crate::window::{
    bind, client_size, mouse_position, repaint, report_state, scale_of, screen_to_client,
    track_limits, unbind, wheel_delta, with_state,
};
use crate::{appearance, cursor, drop, frame, frames, ime, keycode, timer};

/// `WM_SIZE`'s `wparam` when the window was minimized.
const SIZE_MINIMIZED: usize = 1;

/// SAFETY: registered as a window class's procedure; Windows calls it with the
/// arguments its signature declares, on the thread that owns the window.
pub(crate) unsafe extern "system" fn wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        // SAFETY: only `WinWindow::new` creates windows of this class, and it
        // passes the state.
        unsafe { bind(hwnd, lparam) };
    }
    if let Some(result) = frame::message(hwnd, msg, wparam, lparam) {
        return result;
    }
    match msg {
        WM_CLOSE => {
            // The shell decides. When it exits, the loop ends and the window is
            // destroyed with it.
            send(hwnd, ShellEvent::CloseRequested);
            LRESULT(0)
        }
        WM_DESTROY => {
            // Something outside this crate destroyed the window, unless it is
            // `WinWindow` going away. Without a quit the loop would wait on a
            // main window that no longer exists; another is the application's
            // to let go of.
            drop::revoke(hwnd);
            let (owned, main) = with_state(hwnd, |state| (state.owned.get(), state.main.get()));
            if owned && main {
                unsafe { PostQuitMessage(0) };
            } else if owned {
                send(hwnd, ShellEvent::CloseRequested);
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            let result = unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            unbind(hwnd);
            result
        }
        WM_PAINT => {
            // What Windows wants redrawn. The frames the runtime asks for come by
            // `WM_XUI_FRAME`.
            //
            // Validated rather than painted through GDI: the render backend
            // owns these pixels, and leaving the region invalid would have
            // Windows ask for it again immediately, forever.
            unsafe {
                let _ = ValidateRect(Some(hwnd), None);
            }
            with_state(hwnd, |state| state.redraw_pending.set(false));
            send(hwnd, ShellEvent::RedrawRequested);
            LRESULT(0)
        }
        WM_WINDOWPOSCHANGED => {
            // First what `DefWindowProc` makes of it: `WM_SIZE`, `WM_MOVE`.
            let result = unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            let pos = lparam.0 as *const WINDOWPOS;
            // SAFETY: the message carries a `WINDOWPOS`.
            let flags = unsafe { pos.as_ref() }.map(|pos| pos.flags);
            if flags.is_some_and(|flags| flags.contains(SWP_SHOWWINDOW)) {
                // What was presented while it was hidden is lost, and the
                // runtime has no reason of its own to draw it again.
                repaint(hwnd);
            }
            result
        }
        WM_SIZE => {
            let minimized = wparam.0 == SIZE_MINIMIZED;
            let was_minimized = with_state(hwnd, |state| state.minimized.replace(minimized));
            if minimized {
                // Not a resize, though Windows says 0x0: laying out and
                // configuring a surface for that would only be undone later.
                // The pointer was on the button that did this, and nothing else
                // says it no longer is.
                with_state(hwnd, |state| state.last_position.set(None));
                send(hwnd, ShellEvent::PointerLeft);
                send(hwnd, ShellEvent::Occluded(true));
                return LRESULT(0);
            }
            if was_minimized {
                send(hwnd, ShellEvent::Occluded(false));
            }
            report_state(hwnd);
            if was_minimized {
                repaint(hwnd);
            }
            // Any resize, not only a drag, has the new geometry on screen
            // already: the shell paints inside it rather than on the next turn
            // of the loop, which would show the old frame stretched meanwhile.
            with_state(hwnd, |state| state.redraw_pending.set(false));
            send(hwnd, ShellEvent::LiveResize(true));
            send(hwnd, ShellEvent::Resized(client_size(hwnd)));
            send(hwnd, ShellEvent::LiveResize(false));
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let dpi = (wparam.0 & 0xFFFF) as u32;
            // Windows suggests where the window should go to keep its apparent
            // size across the change; not taking it leaves the window the wrong
            // size on the new monitor.
            let suggested = lparam.0 as *const RECT;
            // Before the move: the `WM_SIZE` it sends paints a frame, which has
            // to be at the new scale already.
            send(
                hwnd,
                ShellEvent::ScaleFactorChanged(f64::from(dpi) / crate::window::BASE_DPI),
            );
            if !suggested.is_null() {
                let rect = unsafe { *suggested };
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        rect.left,
                        rect.top,
                        rect.right - rect.left,
                        rect.bottom - rect.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            send(hwnd, ShellEvent::Resized(client_size(hwnd)));
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            // SAFETY: the message carries a `MINMAXINFO`, ours to change until
            // it is answered.
            if let Some(info) = unsafe { (lparam.0 as *mut MINMAXINFO).as_mut() } {
                let [min, max] = track_limits(hwnd);
                if let Some((width, height)) = min {
                    info.ptMinTrackSize = POINT {
                        x: width,
                        y: height,
                    };
                }
                if let Some((width, height)) = max {
                    info.ptMaxTrackSize = POINT {
                        x: width,
                        y: height,
                    };
                }
            }
            LRESULT(0)
        }
        WM_SETFOCUS => {
            send(hwnd, ShellEvent::Focused(true));
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            send(hwnd, ShellEvent::Focused(false));
            LRESULT(0)
        }
        WM_SETCURSOR => {
            // Only the client area is ours; the frame's own cursors -- the
            // resize arrows on the border -- are Windows' business.
            if (lparam.0 & 0xFFFF) as u32 == HTCLIENT {
                cursor::set_current(hwnd);
                return LRESULT(1);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_MOUSEMOVE => {
            pointer_moved(hwnd, lparam);
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            let held = with_state(hwnd, |state| {
                state.tracking_leave.set(false);
                state.buttons_down.get()
            });
            // Captured, the pointer is still ours; `button` asks again once the
            // last button is up.
            if held == 0 {
                with_state(hwnd, |state| state.last_position.set(None));
                send(hwnd, ShellEvent::PointerLeft);
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            // Our own release clears the buttons first, so anything still held
            // here lost its capture to something else.
            if lparam.0 != hwnd.0 as isize
                && with_state(hwnd, |state| state.buttons_down.replace(0)) != 0
            {
                with_state(hwnd, |state| state.pressed_region.set(None));
                send(hwnd, ShellEvent::PointerCancelled);
                track_leave(hwnd);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => button(hwnd, lparam, PointerButton::Primary, true),
        WM_LBUTTONUP => button(hwnd, lparam, PointerButton::Primary, false),
        WM_RBUTTONDOWN => button(hwnd, lparam, PointerButton::Secondary, true),
        WM_RBUTTONUP => {
            button(hwnd, lparam, PointerButton::Secondary, false);
            // On the release, where Windows has it. `DefWindowProc` would make a
            // `WM_CONTEXTMENU` of this one, which is not for a drag's end.
            let position = mouse_position(lparam, scale_of(hwnd));
            if contains(hwnd, lparam) {
                send_input(
                    hwnd,
                    ShellEvent::ContextMenuRequested {
                        position: Some(position),
                        trigger: ContextMenuTrigger::PointerSecondary,
                    },
                );
            }
            LRESULT(0)
        }
        // Shift+F10, or one another program sent. The menu key is a key to the
        // runtime, which asks for the menu itself.
        WM_CONTEXTMENU => {
            let keyboard = lparam.0 as i32 == -1;
            if !keyboard
                && unsafe { SendMessageW(hwnd, WM_NCHITTEST, None, Some(lparam)) }.0
                    != HTCLIENT as isize
            {
                // The frame's own menu.
                return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            }
            let (position, trigger) = if keyboard {
                (None, ContextMenuTrigger::Keyboard)
            } else {
                (
                    Some(screen_to_client(hwnd, lparam, scale_of(hwnd))),
                    ContextMenuTrigger::PointerSecondary,
                )
            };
            send_input(hwnd, ShellEvent::ContextMenuRequested { position, trigger });
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == timer::REDRAW => {
            timer::fired(hwnd);
            LRESULT(0)
        }
        WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_DWMCOLORIZATIONCOLORCHANGED => {
            appearance::refresh(hwnd);
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_MBUTTONDOWN => button(hwnd, lparam, PointerButton::Auxiliary, true),
        WM_MBUTTONUP => button(hwnd, lparam, PointerButton::Auxiliary, false),
        WM_XBUTTONDOWN | WM_XBUTTONUP => {
            let pressed = msg == WM_XBUTTONDOWN;
            let which = ((wparam.0 >> 16) & 0xFFFF) as u16;
            let which = if which == 1 {
                PointerButton::Back
            } else {
                PointerButton::Forward
            };
            button(hwnd, lparam, which, pressed);
            // The X buttons are the one pair whose handler must report back.
            LRESULT(1)
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            let scale = scale_of(hwnd);
            let position = screen_to_client(hwnd, lparam, scale);
            track_position(hwnd, position);
            let notches = wheel_delta(wparam);
            let delta = if msg == WM_MOUSEWHEEL {
                Translation::new(0.0, notches)
            } else {
                // Horizontal wheels report the direction the content should
                // move, which is the opposite sign of the vertical one.
                Translation::new(-notches, 0.0)
            };
            send_input(
                hwnd,
                ShellEvent::Wheel {
                    delta: ScrollDelta::Lines(delta),
                    device_id: None,
                    // Win32 wheel messages carry no phase; a precision touchpad's
                    // fling arrives as ordinary wheel messages.
                    is_inertial: false,
                },
            );
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let consumed = key(hwnd, wparam, lparam, KeyState::Down);
            // A system key the runtime has no use for still reaches
            // `DefWindowProc`, which is what keeps Alt+F4 and the window menu
            // working. One it acted on does not, nor does its character.
            if msg == WM_SYSKEYDOWN && consumed {
                discard(hwnd, WM_SYSCHAR);
            } else if msg == WM_SYSKEYDOWN {
                return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            }
            LRESULT(0)
        }
        WM_KEYUP | WM_SYSKEYUP => {
            key(hwnd, wparam, lparam, KeyState::Up);
            if msg == WM_SYSKEYUP {
                return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            }
            LRESULT(0)
        }
        WM_CHAR => {
            // A key takes its own characters off the queue (see `key`), so one
            // that gets here came without a key: Alt+numpad, the emoji panel,
            // another process.
            if let Some(ch) = push_unit(hwnd, wparam.0 as u16) {
                ime::commit_text(hwnd, ch.encode_utf8(&mut [0; 4]));
            }
            LRESULT(0)
        }
        // Alt+Space opens the window menu from here. Any other character only
        // gets a beep from `DefWindowProc`, there being no menu bar to match.
        WM_SYSCHAR if wparam.0 != usize::from(b' ') => LRESULT(0),
        // Alt or F10 on its own: with no menu bar, Windows would run a modal
        // loop that swallows the next key. Alt+Space carries its character.
        WM_SYSCOMMAND if (wparam.0 & 0xFFF0) as u32 == SC_KEYMENU && lparam.0 == 0 => LRESULT(0),
        WM_IME_STARTCOMPOSITION => {
            ime::move_candidate_window(hwnd);
            // Answered here so IMM32 does not also draw a composition window of
            // its own over the one the runtime is drawing.
            LRESULT(0)
        }
        WM_IME_COMPOSITION => {
            ime::composition(hwnd, lparam.0 as u32);
            LRESULT(0)
        }
        WM_IME_ENDCOMPOSITION => {
            ime::end_composition(hwnd);
            LRESULT(0)
        }
        WM_XUI_FRAME => {
            frames::tick();
            LRESULT(0)
        }
        WM_XUI_WAKE => {
            send(hwnd, ShellEvent::Wake);
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// The shell reports buttons and wheels at the last moved-to position, and a
/// message is not always preceded by a move to where it happened.
pub(crate) fn track_position(hwnd: HWND, position: xui_interface::Point) {
    let changed =
        with_state(hwnd, |state| state.last_position.replace(Some(position))) != Some(position);
    if changed {
        send_input(
            hwnd,
            ShellEvent::PointerMoved {
                position,
                device_id: None,
            },
        );
    }
}

fn pointer_moved(hwnd: HWND, lparam: LPARAM) {
    sync_modifiers(hwnd);
    track_leave(hwnd);
    let position = mouse_position(lparam, scale_of(hwnd));
    with_state(hwnd, |state| state.last_position.set(Some(position)));
    send_input(
        hwnd,
        ShellEvent::PointerMoved {
            position,
            device_id: None,
        },
    );
}

/// Asks for a `WM_MOUSELEAVE`, which Windows sends once per request. Asking with
/// the pointer already outside has it sent right away.
fn track_leave(hwnd: HWND) {
    if with_state(hwnd, |state| state.tracking_leave.replace(true)) {
        return;
    }
    let mut event = TRACKMOUSEEVENT {
        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    // SAFETY: a live window handle, and `event` outlives the call.
    if unsafe { TrackMouseEvent(&mut event) }.is_err() {
        with_state(hwnd, |state| state.tracking_leave.set(false));
    }
}

pub(crate) fn button(hwnd: HWND, lparam: LPARAM, button: PointerButton, pressed: bool) -> LRESULT {
    sync_modifiers(hwnd);
    track_position(hwnd, mouse_position(lparam, scale_of(hwnd)));

    // Captured while anything is held, so a drag that leaves the window keeps
    // reporting; released when the last button comes up, so the window stops
    // swallowing the rest of the desktop's input.
    let bit = 1u32 << button_index(button);
    let held = with_state(hwnd, |state| {
        let held = if pressed {
            state.buttons_down.get() | bit
        } else {
            state.buttons_down.get() & !bit
        };
        state.buttons_down.set(held);
        held
    });
    // SAFETY: a live window handle, on its own thread.
    unsafe {
        if pressed {
            SetCapture(hwnd);
        } else if held == 0 {
            let _ = ReleaseCapture();
        }
    }

    send_input(
        hwnd,
        ShellEvent::PointerButton {
            button,
            pressed,
            device_id: None,
        },
    );
    if !pressed && button == PointerButton::Primary {
        frame::released(hwnd, mouse_position(lparam, scale_of(hwnd)));
    }
    if held == 0 {
        // The drag may have ended outside the window.
        track_leave(hwnd);
    }
    LRESULT(0)
}

/// Whether a mouse message's client position is in the client area.
fn contains(hwnd: HWND, lparam: LPARAM) -> bool {
    let size = client_size(hwnd);
    let x = (lparam.0 & 0xFFFF) as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    (0..size.width as i32).contains(&x) && (0..size.height as i32).contains(&y)
}

fn button_index(button: PointerButton) -> u32 {
    match button {
        PointerButton::Primary => 0,
        PointerButton::Secondary => 1,
        PointerButton::Auxiliary => 2,
        PointerButton::Back => 3,
        PointerButton::Forward => 4,
        PointerButton::Other(other) => 5 + u32::from(other % 8),
    }
}

/// Whether the runtime acted on the key.
fn key(hwnd: HWND, wparam: WPARAM, lparam: LPARAM, state: KeyState) -> bool {
    sync_modifiers(hwnd);
    let vk = wparam.0 as u16;
    // Taken even when the key is dropped below, so its characters are too.
    let text = if state == KeyState::Down {
        take_chars(hwnd)
    } else {
        String::new()
    };
    // A key the input method is using belongs to the composition, not to the
    // runtime -- the same rule the macOS host applies. `VK_PROCESSKEY` is the
    // input method saying so, which it does before the first preedit.
    if vk == VK_PROCESSKEY.0 || ime::is_composing(hwnd) {
        return false;
    }
    let scancode = ((lparam.0 >> 16) & 0xFF) as u16;
    let extended = (lparam.0 >> 24) & 1 != 0;
    let is_repeat = state == KeyState::Down && (lparam.0 >> 30) & 1 != 0;

    send_input(
        hwnd,
        ShellEvent::Keyboard(KeyInput {
            physical_key: keycode::physical_key(scancode, extended),
            named_key: keycode::named_key(vk),
            state,
            text: KeyText::try_new(&text),
            is_repeat,
        }),
    )
}

/// Takes the `kind` messages a key posted off the queue, unread.
fn discard(hwnd: HWND, kind: u32) {
    let mut msg = MSG::default();
    // SAFETY: `msg` is a valid out-parameter.
    while unsafe { PeekMessageW(&mut msg, Some(hwnd), kind, kind, PM_REMOVE) }.as_bool() {
        if msg.message == WM_QUIT {
            // SAFETY: no preconditions.
            unsafe { PostQuitMessage(msg.wParam.0 as i32) };
            return;
        }
    }
}

/// The text this key produces, taken off the queue.
///
/// `TranslateMessage` posts `WM_CHAR` before the key message is dispatched, so
/// by the time this runs the characters are already in the queue. Reading them
/// there keeps the layout's own translation -- dead keys, AltGr, everything --
/// instead of reimplementing it over `ToUnicode`.
fn take_chars(hwnd: HWND) -> String {
    let mut text = String::new();
    let mut msg = MSG::default();
    // SAFETY: `msg` is a valid out-parameter.
    while unsafe { PeekMessageW(&mut msg, Some(hwnd), WM_CHAR, WM_CHAR, PM_REMOVE) }.as_bool() {
        if msg.message == WM_QUIT {
            // Retrieved whatever the filter; it belongs to the message loop.
            // SAFETY: no preconditions.
            unsafe { PostQuitMessage(msg.wParam.0 as i32) };
            break;
        }
        text.extend(push_unit(hwnd, msg.wParam.0 as u16));
    }
    text
}

/// The character `unit` completes, if it is one that is text. The first half of
/// a pair waits for the second, which can come with a later message.
fn push_unit(hwnd: HWND, unit: u16) -> Option<char> {
    let high = with_state(hwnd, |state| state.high_surrogate.take());
    if (0xD800..0xDC00).contains(&unit) {
        with_state(hwnd, |state| state.high_surrogate.set(Some(unit)));
        return None;
    }
    let pair = [high.unwrap_or(unit), unit];
    let units = if high.is_some() {
        &pair[..]
    } else {
        &pair[1..]
    };
    // A half left without its other one is dropped.
    let ch = char::decode_utf16(units.iter().copied()).flatten().last()?;
    (!ch.is_control()).then_some(ch)
}

fn sync_modifiers(hwnd: HWND) {
    let modifiers = keycode::modifiers();
    let changed = with_state(hwnd, |state| state.modifiers.replace(modifiers)) != modifiers;
    if changed {
        send(hwnd, ShellEvent::ModifiersChanged(modifiers));
    }
}
