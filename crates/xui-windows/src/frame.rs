//! The window frame when the application draws the title bar
//! ([`WindowsTitleBar::Custom`](xui_interface::WindowsTitleBar)).
//!
//! The window keeps the styles of an ordinary one, and with them its shadow,
//! resize borders, snapping and animations; only the caption's height is given
//! to the client area. What the points in there mean comes from the regions the
//! runtime published, so Windows still drags, snaps and zooms by them.
//!
//! Windows sends the pointer over a caption button as `WM_NC*` messages, in
//! screen coordinates. Those are passed on as pointer events, for the
//! application's hover and press, and the click itself is carried out here.

use std::ffi::c_void;

use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, ScreenToClient,
};
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::Shell::{
    ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_GETAUTOHIDEBAREX, APPBARDATA, SHAppBarMessage,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, GWL_STYLE, GetWindowLongPtrW, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION,
    HTCLIENT, HTCLOSE, HTLEFT, HTMAXBUTTON, HTMINBUTTON, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT,
    IsZoomed, NCCALCSIZE_PARAMS, PostMessageW, SC_CLOSE, SC_MAXIMIZE, SC_MINIMIZE, SC_RESTORE,
    SM_CXPADDEDBORDER, SM_CYSIZEFRAME, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SetWindowPos, WM_NCCALCSIZE, WM_NCHITTEST, WM_NCLBUTTONDBLCLK, WM_NCLBUTTONDOWN,
    WM_NCMOUSELEAVE, WM_NCMOUSEMOVE, WM_SYSCOMMAND, WS_MAXIMIZEBOX, WS_THICKFRAME,
};
use xui_interface::{Color, Point, PointerButton, ResizeEdge, WindowRegion, WindowsWindowOptions};
use xui_shell::ShellEvent;

use crate::host::{region_at, send};
use crate::window::{is_fullscreen, scale_of, screen_to_client, with_state};
use crate::wndproc::{button, track_position};

/// Applies the options a new window was asked for.
pub(crate) fn apply(hwnd: HWND, options: &WindowsWindowOptions) {
    if with_state(hwnd, |state| state.custom_frame.get()) {
        // The `WM_NCCALCSIZE` of a window being created has no parameters for
        // `calc_size` to change.
        // SAFETY: a live window handle.
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        return;
    }
    // Refused before Windows 11, which is what having no colours means.
    for (attribute, color) in [
        (DWMWA_CAPTION_COLOR, options.caption_color),
        (DWMWA_TEXT_COLOR, options.text_color),
    ] {
        let Some(color) = color else { continue };
        let value = color_ref(color);
        // SAFETY: a live window handle, and the attribute is a `COLORREF`.
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                attribute,
                (&raw const value).cast::<c_void>(),
                size_of::<COLORREF>() as u32,
            );
        }
    }
}

/// Whether the system's caption takes colours: Windows 11, from build 22000.
pub(crate) fn supports_caption_colors() -> bool {
    let mut version = OSVERSIONINFOW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    // Not `GetVersionEx`, which answers what the manifest claims to support.
    // SAFETY: `version` is a valid out-parameter with its size set.
    let _ = unsafe { RtlGetVersion(&mut version) };
    version.dwBuildNumber >= 22000
}

fn color_ref(color: Color) -> COLORREF {
    let byte = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u32;
    COLORREF(byte(color.r) | byte(color.g) << 8 | byte(color.b) << 16)
}

/// Handles what is different about a window that draws its own title bar.
/// `None` leaves the message to the window procedure.
pub(crate) fn message(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    if !with_state(hwnd, |state| state.custom_frame.get()) {
        return None;
    }
    match msg {
        WM_NCCALCSIZE if wparam.0 != 0 => Some(calc_size(hwnd, wparam, lparam)),
        WM_NCHITTEST => Some(LRESULT(hit_test(hwnd, wparam, lparam) as isize)),
        WM_NCMOUSEMOVE => {
            track_nc_leave(hwnd);
            track_position(hwnd, screen_to_client(hwnd, lparam, scale_of(hwnd)));
            // For a caption button `DefWindowProc` would draw the classic one.
            caption_button(wparam).map(|_| LRESULT(0))
        }
        WM_NCMOUSELEAVE => {
            let held = with_state(hwnd, |state| {
                state.tracking_nc_leave.set(false);
                state.buttons_down.get()
            });
            if held == 0 {
                // Forgotten, so that coming back to the same point is a move.
                with_state(hwnd, |state| state.last_position.set(None));
                send(hwnd, ShellEvent::PointerLeft);
            }
            None
        }
        WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK => {
            let region = caption_button(wparam)?;
            with_state(hwnd, |state| state.pressed_region.set(Some(region)));
            // Takes the capture, so the release comes back as `WM_LBUTTONUP`.
            button(hwnd, to_client(hwnd, lparam), PointerButton::Primary, true);
            Some(LRESULT(0))
        }
        _ => None,
    }
}

/// Finishes a press on a caption button: released over the same one, it does
/// what it says.
pub(crate) fn released(hwnd: HWND, position: Point) {
    let Some(pressed) = with_state(hwnd, |state| state.pressed_region.take()) else {
        return;
    };
    if region_at(hwnd, position) != pressed {
        return;
    }
    // SAFETY: a live window handle.
    let zoomed = unsafe { IsZoomed(hwnd) }.as_bool();
    let command = match pressed {
        WindowRegion::Minimize => SC_MINIMIZE,
        WindowRegion::Maximize if zoomed => SC_RESTORE,
        WindowRegion::Maximize => SC_MAXIMIZE,
        _ => SC_CLOSE,
    };
    // SAFETY: as above.
    unsafe {
        let _ = PostMessageW(
            Some(hwnd),
            WM_SYSCOMMAND,
            WPARAM(command as usize),
            LPARAM(0),
        );
    }
}

fn caption_button(hit: WPARAM) -> Option<WindowRegion> {
    match hit.0 as u32 {
        HTMINBUTTON => Some(WindowRegion::Minimize),
        HTMAXBUTTON => Some(WindowRegion::Maximize),
        HTCLOSE => Some(WindowRegion::Close),
        _ => None,
    }
}

/// A mouse message's screen position as the client one of `WM_LBUTTONDOWN`.
fn to_client(hwnd: HWND, lparam: LPARAM) -> LPARAM {
    let mut point = POINT {
        x: (lparam.0 & 0xFFFF) as i16 as i32,
        y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
    };
    // SAFETY: `point` is a valid in-out parameter.
    unsafe {
        let _ = ScreenToClient(hwnd, &mut point);
    }
    LPARAM(((point.y as u16 as isize) << 16) | point.x as u16 as isize)
}

/// How far the frame reaches into the window at its top: the resize border.
fn border(hwnd: HWND) -> i32 {
    // SAFETY: a live window handle.
    unsafe {
        let dpi = GetDpiForWindow(hwnd);
        GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
    }
}

fn calc_size(hwnd: HWND, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: with a non-zero `wparam` the message carries these parameters,
    // which are ours to change until it is answered.
    unsafe {
        let params = lparam.0 as *mut NCCALCSIZE_PARAMS;
        let top = (*params).rgrc[0].top;
        // The sides and the bottom stay as Windows has them.
        let result = DefWindowProcW(hwnd, WM_NCCALCSIZE, wparam, lparam);
        if result.0 != 0 {
            return result;
        }
        let mut client = (*params).rgrc[0];
        client.top = top;
        // Fullscreen it fills the screen exactly, zoomed before or not.
        if IsZoomed(hwnd).as_bool() && !is_fullscreen(hwnd) {
            // A maximized window reaches past the screen by its border.
            client.top += border(hwnd);
            leave_auto_hidden_taskbar(hwnd, &mut client);
        }
        (*params).rgrc[0] = client;
        LRESULT(0)
    }
}

/// Keeps a maximized window one pixel off an edge with an auto-hidden taskbar,
/// which cannot be summoned from under a window that covers it.
fn leave_auto_hidden_taskbar(hwnd: HWND, client: &mut RECT) {
    let mut monitor = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: a live window handle, and an out-parameter with its size set.
    let found = unsafe {
        GetMonitorInfoW(
            MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
            &mut monitor,
        )
    };
    if !found.as_bool() {
        return;
    }
    for edge in [ABE_LEFT, ABE_TOP, ABE_RIGHT, ABE_BOTTOM] {
        let mut data = APPBARDATA {
            cbSize: size_of::<APPBARDATA>() as u32,
            uEdge: edge,
            rc: monitor.rcMonitor,
            ..Default::default()
        };
        // SAFETY: `data` is valid, with its size set.
        if unsafe { SHAppBarMessage(ABM_GETAUTOHIDEBAREX, &mut data) } == 0 {
            continue;
        }
        match edge {
            ABE_LEFT => client.left = client.left.max(monitor.rcMonitor.left + 1),
            ABE_TOP => client.top = client.top.max(monitor.rcMonitor.top + 1),
            ABE_RIGHT => client.right = client.right.min(monitor.rcMonitor.right - 1),
            _ => client.bottom = client.bottom.min(monitor.rcMonitor.bottom - 1),
        }
    }
}

fn hit_test(hwnd: HWND, wparam: WPARAM, lparam: LPARAM) -> u32 {
    // The sides and the bottom are still frame, which Windows knows best.
    // SAFETY: a live window handle.
    let hit = unsafe { DefWindowProcW(hwnd, WM_NCHITTEST, wparam, lparam) }.0 as u32;
    if matches!(
        hit,
        HTLEFT | HTRIGHT | HTBOTTOM | HTBOTTOMLEFT | HTBOTTOMRIGHT
    ) {
        return hit;
    }
    let scale = scale_of(hwnd);
    let point = screen_to_client(hwnd, lparam, scale);
    // SAFETY: a live window handle.
    let (style, zoomed) = unsafe {
        (
            GetWindowLongPtrW(hwnd, GWL_STYLE) as u32,
            IsZoomed(hwnd).as_bool(),
        )
    };
    // The top border lies over the content, and goes before it.
    if style & WS_THICKFRAME.0 != 0
        && !zoomed
        && f64::from(point.y) * scale < f64::from(border(hwnd))
    {
        return match hit {
            HTTOPLEFT | HTTOPRIGHT => hit,
            _ => HTTOP,
        };
    }
    match region_at(hwnd, point) {
        WindowRegion::Content => HTCLIENT,
        // Nowhere to move it to.
        WindowRegion::Caption if is_fullscreen(hwnd) => HTCLIENT,
        WindowRegion::Caption => HTCAPTION,
        WindowRegion::Minimize => HTMINBUTTON,
        WindowRegion::Maximize if style & WS_MAXIMIZEBOX.0 != 0 => HTMAXBUTTON,
        WindowRegion::Maximize => HTCLIENT,
        WindowRegion::Close => HTCLOSE,
        WindowRegion::Resize(edge) => edge_hit(edge),
    }
}

pub(crate) fn edge_hit(edge: ResizeEdge) -> u32 {
    match edge {
        ResizeEdge::Top => HTTOP,
        ResizeEdge::Bottom => HTBOTTOM,
        ResizeEdge::Left => HTLEFT,
        ResizeEdge::Right => HTRIGHT,
        ResizeEdge::TopLeft => HTTOPLEFT,
        ResizeEdge::TopRight => HTTOPRIGHT,
        ResizeEdge::BottomLeft => HTBOTTOMLEFT,
        ResizeEdge::BottomRight => HTBOTTOMRIGHT,
    }
}

fn track_nc_leave(hwnd: HWND) {
    if with_state(hwnd, |state| state.tracking_nc_leave.replace(true)) {
        return;
    }
    let mut event = TRACKMOUSEEVENT {
        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE | TME_NONCLIENT,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    // SAFETY: a live window handle, and `event` outlives the call.
    if unsafe { TrackMouseEvent(&mut event) }.is_err() {
        with_state(hwnd, |state| state.tracking_nc_leave.set(false));
    }
}
