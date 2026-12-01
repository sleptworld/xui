use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::num::NonZeroIsize;
use std::rc::{Rc, Weak};
use std::sync::Mutex;
use std::time::Instant;

use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawWindowHandle,
    Win32WindowHandle, WindowHandle,
};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, HBRUSH, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, CreateWindowExW, DestroyWindow,
    GCLP_WNDPROC, GWL_STYLE, GWLP_USERDATA, GetClassLongPtrW, GetClientRect, GetWindowLongPtrW,
    GetWindowRect, GetWindowThreadProcessId, HCURSOR, HICON, HMENU, IsIconic, IsWindowVisible,
    IsZoomed, RegisterClassExW, SW_HIDE, SW_MAXIMIZE, SW_RESTORE, SW_SHOW, SW_SHOWNA,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SetForegroundWindow,
    SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE,
    WNDCLASSEXW, WS_CAPTION, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_MAXIMIZEBOX, WS_MINIMIZEBOX,
    WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
};
use windows::core::{BOOL, HSTRING, PCWSTR};
use xui_interface::{
    Appearance, CursorIcon, HostCapabilities, PlatformCommand, Rect, WindowsTitleBar,
};
use xui_shell::{
    EventSink, Performed, PhysicalSize, PlatformWindow, PublishedHandle, ShellEvent, SurfaceTarget,
    WindowOptions, WindowSize,
};

use crate::drop::Ole;
use crate::host::send;
use crate::wndproc::wndproc;
use crate::{appearance, cursor, drop, frame, frames, ime, perform, timer};

/// The DPI Windows reports for an unscaled display; every scale factor is a
/// ratio against it.
pub(crate) const BASE_DPI: f64 = 96.0;

const CLASS_NAME: PCWSTR = windows::core::w!("XuiWindow");

/// Binds a new window to the state it was created with, on its `WM_NCCREATE`.
/// The window holds a reference of its own in `GWLP_USERDATA`, until [`unbind`].
///
/// # Safety
///
/// `lparam` is that message's, and the window's `lpParam` is what
/// [`Rc::as_ptr`] said of a live state.
pub(crate) unsafe fn bind(hwnd: HWND, lparam: LPARAM) {
    unsafe {
        let state = (*(lparam.0 as *const CREATESTRUCTW))
            .lpCreateParams
            .cast_const()
            .cast::<WindowState>();
        Rc::increment_strong_count(state);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize);
    }
}

/// Lets go of the window's state, on `WM_NCDESTROY`: its last message.
pub(crate) fn unbind(hwnd: HWND) {
    let Some(state) = state_of(hwnd) else {
        return;
    };
    // SAFETY: the reference `bind` left, which nothing finds from here on.
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        Rc::decrement_strong_count(Rc::as_ptr(&state));
    }
}

/// `hwnd`'s state, while it has one.
///
/// A handle outlives its window in a [`WinWindow`] if something else destroyed
/// that, and Windows gives handles out again. What another class keeps in
/// `GWLP_USERDATA` is not a state, and another thread's is not to be touched.
fn state_of(hwnd: HWND) -> Option<Rc<WindowState>> {
    // SAFETY: any handle may be asked about. The class is ours whatever the
    // window was subclassed to, so the data is what `bind` put there or null.
    unsafe {
        if GetWindowThreadProcessId(hwnd, None) != GetCurrentThreadId()
            || GetClassLongPtrW(hwnd, GCLP_WNDPROC) != wndproc as *const () as usize
        {
            return None;
        }
        let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WindowState;
        if state.is_null() {
            return None;
        }
        Rc::increment_strong_count(state);
        Some(Rc::from_raw(state))
    }
}

/// Runs `f` on `hwnd`'s state: a blank one, before `WM_NCCREATE` and after
/// `WM_NCDESTROY`.
///
/// No borrow is held meanwhile, and every field is a cell: the window procedure
/// is reentrant, and what `f` calls may send a message to any window, or destroy
/// this one.
pub(crate) fn with_state<R>(hwnd: HWND, f: impl FnOnce(&WindowState) -> R) -> R {
    f(&state_of(hwnd).unwrap_or_default())
}

/// What the window procedure and [`WinWindow`] both touch of a window.
#[derive(Default)]
pub(crate) struct WindowState {
    /// Where the window's events go.
    pub(crate) sink: RefCell<Option<Weak<dyn EventSink>>>,
    pub(crate) takes_drops: Cell<bool>,
    /// What the runtime publishes about the window's surface.
    pub(crate) published: RefCell<Option<PublishedHandle>>,
    /// The window the run started on, which ends with it.
    pub(crate) main: Cell<bool>,
    /// Until its [`WinWindow`] is dropped, which destroys it.
    pub(crate) owned: Cell<bool>,
    pub(crate) modifiers: Cell<xui_interface::Modifiers>,
    pub(crate) last_position: Cell<Option<xui_interface::Point>>,
    /// Buttons currently down, as a bitmask, so the mouse is captured for as
    /// long as any of them is -- a drag that leaves the window still reports.
    pub(crate) buttons_down: Cell<u32>,
    /// Whether `WM_MOUSELEAVE` has been asked for since the last one arrived.
    pub(crate) tracking_leave: Cell<bool>,
    /// The first half of a character `WM_CHAR` delivers in two messages.
    pub(crate) high_surrogate: Cell<Option<u16>>,
    /// Shown to the compositor but not yet to the user; see [`cloak`].
    pub(crate) cloaked: Cell<bool>,
    pub(crate) minimized: Cell<bool>,
    /// What was last reported; see [`report_state`].
    pub(crate) reported: Cell<xui_interface::WindowState>,
    /// To be maximized when it is shown.
    pub(crate) maximize_on_show: Cell<bool>,
    /// What leaving fullscreen goes back to.
    pub(crate) fullscreen: Cell<Option<Windowed>>,
    /// The deadline the redraw timer runs for.
    pub(crate) redraw_at: Cell<Option<Instant>>,
    pub(crate) appearance: Cell<Appearance>,
    /// The application draws the title bar; see [`crate::frame`].
    pub(crate) custom_frame: Cell<bool>,
    /// The caption button the primary button went down on.
    pub(crate) pressed_region: Cell<Option<xui_interface::WindowRegion>>,
    pub(crate) tracking_nc_leave: Cell<bool>,
    pub(crate) cursor: Cell<isize>,
    pub(crate) cursor_hidden: Cell<bool>,
    pub(crate) ime_allowed: Cell<bool>,
    /// The candidate-window anchor, in logical window coordinates.
    pub(crate) ime_area: Cell<Rect>,
    pub(crate) composing: Cell<bool>,
    /// Set when a redraw has been asked for and no frame has been drawn since.
    pub(crate) redraw_pending: Cell<bool>,
    /// Limits of the client size in logical units, enforced in
    /// `WM_GETMINMAXINFO`.
    pub(crate) min_size: Cell<Option<(f64, f64)>>,
    pub(crate) max_size: Cell<Option<(f64, f64)>>,
}

/// A Win32 window with an `xui` client area.
///
/// The handle is kept as a raw `isize` so the window is `Send + Sync`, as
/// `SurfaceTarget` requires. Every call that touches it has to happen on the
/// thread that created it -- Win32's rule, not this crate's -- so a
/// `PlatformWindow` request from any other thread is ignored, and size queries
/// there answer from the last value read on the owning thread.
pub struct WinWindow {
    hwnd: isize,
    /// The thread that owns the window's message queue.
    thread: u32,
    metrics: Mutex<(PhysicalSize, f64)>,
    /// Whether OLE was initialized for it, on its thread.
    ole: bool,
}

impl WinWindow {
    /// Creates the window, hidden, as `Shell::new` requires.
    pub(crate) fn new(options: &WindowOptions) -> windows::core::Result<Self> {
        // SAFETY: every call below is a plain Win32 call with checked
        // arguments; the class is registered before it is named.
        unsafe {
            let instance = GetModuleHandleW(None)?;
            let class = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                // Resizing invalidates the whole client area, so a frame is
                // asked for as part of the resize rather than after it.
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(wndproc),
                hInstance: instance.into(),
                // No class cursor: `WM_SETCURSOR` sets whatever the runtime
                // last asked for. No background brush: every pixel is painted
                // by the render backend, and letting GDI erase first flickers.
                hCursor: HCURSOR::default(),
                hbrBackground: HBRUSH::default(),
                hIcon: HICON::default(),
                lpszClassName: CLASS_NAME,
                ..Default::default()
            };
            // Registering a class that already exists fails, which is fine and
            // expected on a second run in the same process.
            let _ = RegisterClassExW(&class);

            let mut style = if options.decorations {
                WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN | WS_CLIPSIBLINGS
            } else {
                WS_POPUP | WS_CLIPCHILDREN | WS_CLIPSIBLINGS
            };
            if options.resizable {
                style |= WS_THICKFRAME | WS_MAXIMIZEBOX;
            }

            let state = Rc::new(WindowState::default());
            state.owned.set(true);
            state
                .custom_frame
                .set(options.decorations && options.windows.title_bar == WindowsTitleBar::Custom);
            let ole = Ole::enter();
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                CLASS_NAME,
                &HSTRING::from(options.title.as_str()),
                style,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                None,
                None::<HMENU>,
                Some(instance.into()),
                Some(Rc::as_ptr(&state).cast::<c_void>()),
            );
            let hwnd = match hwnd {
                Ok(hwnd) => hwnd,
                Err(error) => {
                    if ole.is_some() {
                        Ole::leave();
                    }
                    return Err(error);
                }
            };

            let window = Self {
                hwnd: hwnd.0 as isize,
                thread: GetCurrentThreadId(),
                metrics: Mutex::new((PhysicalSize::default(), 1.0)),
                ole: ole.is_some(),
            };
            state.min_size.set(
                options
                    .min_inner_size
                    .map(|size| logical_size(size, window.scale_factor())),
            );
            ime::detach(hwnd);
            let drops = ole.is_some_and(|ole| drop::register(hwnd, &ole));
            state.takes_drops.set(drops);
            appearance::adopt(hwnd);
            frame::apply(hwnd, &options.windows);

            // Sized after creation rather than in `CreateWindowExW`: the window
            // has no DPI until it exists, and on a scaled monitor the size the
            // caller asked for means something different than it would at 96.
            let (width, height) = options
                .inner_size
                .map(|size| logical_size(size, window.scale_factor()))
                .unwrap_or((800.0, 600.0));
            set_client_size(hwnd, style, width, height)?;
            window.refresh_metrics();
            if options.visible && cloak(hwnd, true) {
                let _ = ShowWindow(hwnd, SW_SHOWNA);
            }
            Ok(window)
        }
    }

    /// Takes the window off the screen and its events off their route, for good.
    /// It is destroyed when the last reference to it goes.
    pub(crate) fn close(&self) {
        let hwnd = self.handle();
        crate::host::set_sink(hwnd, None);
        // Out of the taskbar and the focus order now, not whenever that is.
        // SAFETY: a live window handle.
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }

    /// The window's handle, for anything Win32 offers that this crate does not.
    /// `GWLP_USERDATA` is taken: what it holds must not be changed.
    pub fn hwnd(&self) -> isize {
        self.hwnd
    }

    pub(crate) fn handle(&self) -> HWND {
        HWND(self.hwnd as *mut _)
    }

    /// Whether the caller is on the thread that owns the window.
    fn owned_here(&self) -> bool {
        // SAFETY: no preconditions.
        unsafe { GetCurrentThreadId() == self.thread }
    }

    pub(crate) fn refresh_metrics(&self) -> (PhysicalSize, f64) {
        let mut cached = self.metrics.lock().unwrap();
        if self.owned_here() {
            *cached = (client_size(self.handle()), scale_of(self.handle()));
        }
        *cached
    }
}

impl Drop for WinWindow {
    fn drop(&mut self) {
        if !self.owned_here() {
            return;
        }
        with_state(self.handle(), |state| state.owned.set(false));
        // SAFETY: the window belongs to this thread and has not been destroyed
        // -- `WM_CLOSE` is answered without destroying it.
        unsafe {
            let _ = DestroyWindow(self.handle());
        }
        if self.ole {
            // After the window, which is registered with it.
            Ole::leave();
        }
    }
}

impl HasWindowHandle for WinWindow {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let hwnd = NonZeroIsize::new(self.hwnd).ok_or(HandleError::Unavailable)?;
        let mut handle = Win32WindowHandle::new(hwnd);
        // SAFETY: no preconditions; the module handle is process-wide.
        if let Ok(instance) = unsafe { GetModuleHandleW(None) } {
            handle.hinstance = NonZeroIsize::new(instance.0 as isize);
        }
        let raw = RawWindowHandle::Win32(handle);
        // SAFETY: the window is alive for as long as `self`, which outlives the
        // borrow.
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }
}

impl HasDisplayHandle for WinWindow {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        Ok(DisplayHandle::windows())
    }
}

impl SurfaceTarget for WinWindow {
    fn surface_size(&self) -> PhysicalSize {
        self.refresh_metrics().0
    }

    fn scale_factor(&self) -> f64 {
        if self.owned_here() {
            scale_of(self.handle())
        } else {
            self.metrics.lock().unwrap().1
        }
    }
}

impl PlatformWindow for WinWindow {
    fn request_redraw(&self) {
        if !self.owned_here() {
            return;
        }
        with_state(self.handle(), |state| state.redraw_pending.set(true));
        if frames::request(self.handle()) {
            return;
        }
        // Coalesced by the window manager: repeated invalidations before the
        // queue is drained still produce one `WM_PAINT`.
        // SAFETY: a live window handle; a null rect means the whole client area.
        unsafe {
            let _ = InvalidateRect(Some(self.handle()), None, false);
        }
    }

    fn set_visible(&self, visible: bool) {
        if !self.owned_here() {
            return;
        }
        let hwnd = self.handle();
        // SAFETY: a live window handle.
        unsafe {
            let show = if !visible {
                SW_HIDE
            } else if with_state(hwnd, |state| state.maximize_on_show.take()) {
                SW_MAXIMIZE
            } else {
                SW_SHOW
            };
            let _ = ShowWindow(hwnd, show);
            if visible && with_state(hwnd, |state| state.cloaked.get()) {
                cloak(hwnd, false);
            }
        }
    }

    fn focus(&self) {
        if !self.owned_here() {
            return;
        }
        // SAFETY: a live window handle.
        unsafe {
            let _ = SetForegroundWindow(self.handle());
        }
    }

    fn capabilities(&self) -> HostCapabilities {
        let caption = if with_state(self.handle(), |state| state.custom_frame.get()) {
            HostCapabilities::APP_CAPTION_BUTTONS
        } else if frame::supports_caption_colors() {
            HostCapabilities::CAPTION_COLORS
        } else {
            HostCapabilities::NONE
        };
        let drops = if with_state(self.handle(), |state| state.takes_drops.get()) {
            HostCapabilities::DRAG_DROP
        } else {
            HostCapabilities::NONE
        };
        caption
            | drops
            | HostCapabilities::CLIPBOARD
            | HostCapabilities::FULLSCREEN
            | HostCapabilities::WINDOW_DRAG
            | HostCapabilities::OPEN_URL
            | HostCapabilities::SYSTEM_APPEARANCE
            | HostCapabilities::TIMED_REDRAW
    }

    fn appearance(&self) -> Appearance {
        appearance::current()
    }

    fn request_redraw_at(&self, at: Instant) {
        if self.owned_here() {
            timer::request(self.handle(), at);
        }
    }

    fn set_title(&self, title: &str) {
        if !self.owned_here() {
            return;
        }
        // SAFETY: a live window handle.
        unsafe {
            let _ = SetWindowTextW(self.handle(), &HSTRING::from(title));
        }
    }

    fn perform(&self, command: PlatformCommand) -> Performed {
        if !self.owned_here() {
            return Performed::Unsupported;
        }
        perform::perform(self.handle(), command)
    }

    fn is_minimized(&self) -> Option<bool> {
        if !self.owned_here() {
            return None;
        }
        // SAFETY: a live window handle.
        Some(unsafe { IsIconic(self.handle()).as_bool() })
    }

    fn set_cursor(&self, icon: CursorIcon) {
        if self.owned_here() {
            cursor::apply(self.handle(), icon);
        }
    }

    fn set_ime_allowed(&self, allowed: bool) {
        if self.owned_here() {
            ime::set_allowed(self.handle(), allowed);
        }
    }

    fn set_ime_cursor_area(&self, area: Rect) {
        if !self.owned_here() {
            return;
        }
        with_state(self.handle(), |state| state.ime_area.set(area));
        ime::move_candidate_window(self.handle());
    }
}

/// Resizes so that the *client* area is the requested logical size.
pub(crate) fn set_client_size(
    hwnd: HWND,
    style: WINDOW_STYLE,
    width: f64,
    height: f64,
) -> windows::core::Result<()> {
    let (width, height) = outer_size(hwnd, style, width, height, scale_of(hwnd))?;
    // SAFETY: a live window handle, on its own thread.
    unsafe {
        SetWindowPos(
            hwnd,
            None,
            0,
            0,
            width,
            height,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        )
    }
}

pub(crate) fn set_maximized(hwnd: HWND, maximized: bool) {
    set_fullscreen(hwnd, false);
    // SAFETY: a live window handle.
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            // Maximizing a window is showing it.
            with_state(hwnd, |state| state.maximize_on_show.set(maximized));
        } else if maximized {
            let _ = ShowWindow(hwnd, SW_MAXIMIZE);
        } else if IsZoomed(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
    }
}

/// What a window has when it is not fullscreen.
#[derive(Clone, Copy)]
pub(crate) struct Windowed {
    frame: u32,
    rect: RECT,
}

pub(crate) fn is_fullscreen(hwnd: HWND) -> bool {
    with_state(hwnd, |state| state.fullscreen.get()).is_some()
}

/// Covers the monitor with the window, without its frame, or puts it back as it
/// was: maximized, if it was that.
pub(crate) fn set_fullscreen(hwnd: HWND, on: bool) {
    let windowed = with_state(hwnd, |state| state.fullscreen.get());
    if windowed.is_some() == on {
        return;
    }
    // SAFETY: a live window handle, and out-parameters that outlive the calls.
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        let (style, rect) = match windowed {
            Some(windowed) => {
                with_state(hwnd, |state| state.fullscreen.set(None));
                (style | windowed.frame, windowed.rect)
            }
            None => {
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
                let mut monitor = MONITORINFO {
                    cbSize: size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                let mut rect = RECT::default();
                if GetWindowRect(hwnd, &mut rect).is_err()
                    || !GetMonitorInfoW(
                        MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
                        &mut monitor,
                    )
                    .as_bool()
                {
                    return;
                }
                let frame = style & (WS_CAPTION | WS_THICKFRAME | WS_MAXIMIZEBOX).0;
                with_state(hwnd, |state| {
                    state.fullscreen.set(Some(Windowed { frame, rect }));
                });
                (style & !frame, monitor.rcMonitor)
            }
        };
        SetWindowLongPtrW(hwnd, GWL_STYLE, style as isize);
        let _ = SetWindowPos(
            hwnd,
            None,
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
            SWP_FRAMECHANGED | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
    report_state(hwnd);
}

/// Tells the runtime of the window's state, if it is not what it was last told.
pub(crate) fn report_state(hwnd: HWND) {
    let now = xui_interface::WindowState {
        fullscreen: is_fullscreen(hwnd),
        // SAFETY: a live window handle.
        maximized: unsafe { IsZoomed(hwnd) }.as_bool(),
    };
    if with_state(hwnd, |state| state.reported.replace(now)) != now {
        send(hwnd, ShellEvent::WindowStateChanged(now));
    }
}

/// The whole window's size, in pixels, around a client area of the given
/// logical size.
fn outer_size(
    hwnd: HWND,
    style: WINDOW_STYLE,
    width: f64,
    height: f64,
    scale: f64,
) -> windows::core::Result<(i32, i32)> {
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: (width * scale).round() as i32,
        bottom: (height * scale).round() as i32,
    };
    // SAFETY: `rect` is a valid out-parameter for the lifetime of the call.
    unsafe {
        AdjustWindowRectExForDpi(
            &mut rect,
            style,
            false,
            WINDOW_EX_STYLE::default(),
            (scale * BASE_DPI).round() as u32,
        )?;
    }
    if with_state(hwnd, |state| state.custom_frame.get()) {
        // The caption is part of the client area.
        rect.top = 0;
    }
    Ok((rect.right - rect.left, rect.bottom - rect.top))
}

/// The smallest and the largest the window may be dragged to, in pixels, frame
/// included.
pub(crate) fn track_limits(hwnd: HWND) -> [Option<(i32, i32)>; 2] {
    if is_fullscreen(hwnd) {
        return [None, None];
    }
    let (min, max) = with_state(hwnd, |state| (state.min_size.get(), state.max_size.get()));
    // SAFETY: a live window handle.
    let style = WINDOW_STYLE(unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32);
    let outer = |(width, height)| outer_size(hwnd, style, width, height, scale_of(hwnd)).ok();
    [min.and_then(outer), max.and_then(outer)]
}

/// Hides `hwnd` from the user while the compositor still takes its frames, or
/// reveals it again. A window waits for its first frame this way rather than
/// hidden, because a frame presented to a hidden window never appears.
fn cloak(hwnd: HWND, on: bool) -> bool {
    let value = BOOL::from(on);
    // SAFETY: a live window handle, and the attribute is a `BOOL`.
    let done = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_CLOAK,
            (&raw const value).cast(),
            size_of::<BOOL>() as u32,
        )
    }
    .is_ok();
    if done {
        with_state(hwnd, |state| state.cloaked.set(on));
    }
    done
}

/// Has everything drawn and presented again: what a scale change does, so the
/// scale there already is is reported as one.
pub(crate) fn repaint(hwnd: HWND) {
    send(hwnd, ShellEvent::ScaleFactorChanged(scale_of(hwnd)));
}

pub(crate) fn scale_of(hwnd: HWND) -> f64 {
    // SAFETY: a live window handle. Returns 0 for an invalid one, which the
    // guard below turns into an unscaled display rather than a division by zero.
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 {
        1.0
    } else {
        f64::from(dpi) / BASE_DPI
    }
}

pub(crate) fn client_size(hwnd: HWND) -> PhysicalSize {
    let mut rect = RECT::default();
    // SAFETY: `rect` is a valid out-parameter for the lifetime of the call.
    if unsafe { GetClientRect(hwnd, &mut rect) }.is_err() {
        return PhysicalSize::default();
    }
    PhysicalSize::new(
        (rect.right - rect.left).max(0) as u32,
        (rect.bottom - rect.top).max(0) as u32,
    )
}

/// A requested window size in logical units.
fn logical_size(size: WindowSize, scale: f64) -> (f64, f64) {
    match size {
        WindowSize::Logical(size) => (size.width as f64, size.height as f64),
        WindowSize::Physical(size) => (
            f64::from(size.width) / scale,
            f64::from(size.height) / scale,
        ),
    }
}

/// The client-area position carried by a mouse message, in logical units.
pub(crate) fn mouse_position(lparam: LPARAM, scale: f64) -> xui_interface::Point {
    let x = (lparam.0 & 0xFFFF) as i16 as f64;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f64;
    xui_interface::Point::new((x / scale) as f32, (y / scale) as f32)
}

/// The wheel delta carried by `WM_MOUSEWHEEL`, in notches.
pub(crate) fn wheel_delta(wparam: WPARAM) -> f32 {
    const WHEEL_DELTA: f32 = 120.0;
    (((wparam.0 >> 16) & 0xFFFF) as i16 as f32) / WHEEL_DELTA
}

/// Converts a screen point to client coordinates, for the wheel messages,
/// which report where the pointer is on the desktop rather than in the window.
pub(crate) fn screen_to_client(hwnd: HWND, lparam: LPARAM, scale: f64) -> xui_interface::Point {
    let mut point = POINT {
        x: (lparam.0 & 0xFFFF) as i16 as i32,
        y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
    };
    // SAFETY: `point` is a valid in-out parameter for the lifetime of the call.
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut point);
    }
    xui_interface::Point::new(
        (f64::from(point.x) / scale) as f32,
        (f64::from(point.y) / scale) as f32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::WS_OVERLAPPEDWINDOW;

    fn hidden() -> WinWindow {
        WinWindow::new(&WindowOptions::default().with_visible(false)).unwrap()
    }

    fn weak_state(window: &WinWindow) -> Weak<WindowState> {
        Rc::downgrade(&state_of(window.handle()).expect("a window has its state"))
    }

    #[test]
    fn a_window_has_its_own_state_until_it_is_destroyed() {
        let (a, b) = (hidden(), hidden());
        with_state(a.handle(), |state| state.buttons_down.set(1));
        assert_eq!(with_state(b.handle(), |state| state.buttons_down.get()), 0);

        let (state_a, state_b) = (weak_state(&a), weak_state(&b));
        let hwnd = a.handle();
        drop(a);
        assert_eq!(state_a.strong_count(), 0);
        assert!(state_of(hwnd).is_none());
        assert_eq!(state_b.strong_count(), 1, "the window's own, and no other");
    }

    #[test]
    fn a_window_destroyed_behind_its_back_lets_its_state_go() {
        let window = hidden();
        let state = weak_state(&window);
        // SAFETY: a window of this thread.
        unsafe { DestroyWindow(window.handle()) }.unwrap();
        assert_eq!(state.strong_count(), 0);
        // What the shell may still call.
        window.set_cursor(CursorIcon::Text);
        window.set_ime_cursor_area(Rect::new(0.0, 0.0, 1.0, 1.0));
        assert!(state_of(window.handle()).is_none());
    }

    #[test]
    fn a_window_may_be_destroyed_with_its_state_in_use() {
        let window = hidden();
        let hwnd = window.handle();
        with_state(hwnd, |state| {
            state.buttons_down.set(7);
            drop(window);
            assert_eq!(state.buttons_down.get(), 7);
        });
        assert!(state_of(hwnd).is_none());
    }

    /// Windows gives a handle out again, and the next window may be anyone's.
    #[test]
    fn the_data_of_another_class_is_not_taken_for_a_state() {
        // SAFETY: a window of a system class, whose data is ours to set.
        unsafe {
            let other = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                windows::core::w!("STATIC"),
                None,
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                10,
                10,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            SetWindowLongPtrW(other, GWLP_USERDATA, 0x10);
            assert!(state_of(other).is_none());
            DestroyWindow(other).unwrap();
        }
    }

    #[test]
    fn the_state_of_another_thread_is_not_taken() {
        let window = hidden();
        let hwnd = window.hwnd();
        std::thread::spawn(move || assert!(state_of(HWND(hwnd as *mut _)).is_none()))
            .join()
            .unwrap();
        assert!(state_of(window.handle()).is_some());
    }
}
