//! Carrying out the commands and requests the application leaves for the host.

use std::path::Path;
use std::time::Duration;

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, POINT, WPARAM};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{SHOpenFolderAndSelectItems, SHParseDisplayName, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_STYLE, GetCursorPos, GetWindowLongPtrW, HTCAPTION, HWND_NOTOPMOST, HWND_TOPMOST, IsIconic,
    IsWindowVisible, IsZoomed, PostMessageW, SW_MINIMIZE, SW_RESTORE, SW_SHOWNORMAL,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos, ShowWindow, WINDOW_STYLE,
    WM_NCLBUTTONDOWN,
};
use windows::core::{HSTRING, PCWSTR, w};
use xui_interface::{
    ClipboardContent, ClipboardTarget, PlatformCommand, PlatformError, PlatformReply,
    PlatformRequest, Size, WindowCommand,
};
use xui_shell::Performed;

use crate::frame;
use crate::window::{set_client_size, set_fullscreen, set_maximized, with_state};

pub(crate) fn perform(hwnd: HWND, command: PlatformCommand) -> Performed {
    match command {
        PlatformCommand::WriteClipboard { target, content } => {
            write_clipboard(hwnd, target, content)
        }
        PlatformCommand::OpenUrl(url) => done(open_url(&url)),
        PlatformCommand::RevealPath(path) => done(reveal_path(&path)),
        PlatformCommand::Window(command) => window_command(hwnd, command),
        PlatformCommand::Request(_, PlatformRequest::ReadClipboard(target)) => {
            read_clipboard(hwnd, target)
        }
        // Dialogs are not implemented yet; the shell turns this into an
        // `Unsupported` reply for the caller.
        PlatformCommand::Request(..) => Performed::Unsupported,
        // Nothing this host does outlives the call that started it, so there is
        // never anything to dismiss.
        PlatformCommand::Cancel(_) => Performed::Done,
        _ => Performed::Unsupported,
    }
}

fn done(result: Result<(), PlatformError>) -> Performed {
    match result {
        Ok(()) => Performed::Done,
        Err(error) => Performed::Failed(error),
    }
}

fn failed(doing: &str) -> impl FnOnce(windows::core::Error) -> PlatformError {
    move |error| PlatformError::new(format!("{doing}: {error}"))
}

/// The clipboard, open; closed when dropped.
struct Clipboard;

impl Clipboard {
    /// Another program may have it open, for a moment each time.
    fn open(hwnd: HWND) -> Result<Self, PlatformError> {
        const ATTEMPTS: u32 = 10;

        let mut attempt = 1;
        loop {
            // SAFETY: a live window handle.
            match unsafe { OpenClipboard(Some(hwnd)) } {
                Ok(()) => return Ok(Self),
                Err(error) if attempt == ATTEMPTS => {
                    return Err(failed("opening the clipboard")(error));
                }
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
            attempt += 1;
        }
    }

    fn set_text(&self, text: &str) -> Result<(), PlatformError> {
        let units = to_clipboard(text);
        // SAFETY: the clipboard is open. The block is as large as what is copied
        // to it, and is the clipboard's once that has taken it.
        unsafe {
            EmptyClipboard().map_err(failed("emptying the clipboard"))?;
            let block = GlobalAlloc(GMEM_MOVEABLE, size_of_val(&units[..]))
                .map_err(failed("allocating for the clipboard"))?;
            let target = GlobalLock(block).cast::<u16>();
            if target.is_null() {
                let _ = GlobalFree(Some(block));
                return Err(PlatformError::new("locking the clipboard's memory failed"));
            }
            target.copy_from_nonoverlapping(units.as_ptr(), units.len());
            let _ = GlobalUnlock(block);
            if let Err(error) = SetClipboardData(CF_UNICODETEXT.0.into(), Some(HANDLE(block.0))) {
                let _ = GlobalFree(Some(block));
                return Err(failed("writing the clipboard")(error));
            }
        }
        Ok(())
    }

    /// `None` when it holds no text.
    fn text(&self) -> Result<Option<String>, PlatformError> {
        // SAFETY: the clipboard is open, and the block its own.
        unsafe {
            if IsClipboardFormatAvailable(CF_UNICODETEXT.0.into()).is_err() {
                return Ok(None);
            }
            let block = GetClipboardData(CF_UNICODETEXT.0.into())
                .map_err(failed("reading the clipboard"))?;
            text_in(HGLOBAL(block.0))
                .map(Some)
                .ok_or_else(|| PlatformError::new("locking the clipboard's memory failed"))
        }
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        // SAFETY: it is open.
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

/// The text in a `CF_UNICODETEXT` block. `None` if that cannot be locked.
pub(crate) fn text_in(block: HGLOBAL) -> Option<String> {
    // SAFETY: the block is read no further than its size, whether or not a NUL
    // ends it, and only while it is locked.
    unsafe {
        let source = GlobalLock(block).cast::<u16>();
        if source.is_null() {
            return None;
        }
        let units = std::slice::from_raw_parts(source, GlobalSize(block) / size_of::<u16>());
        let text = from_clipboard(units);
        let _ = GlobalUnlock(block);
        Some(text)
    }
}

/// The clipboard's lines end in CRLF, and its text in a NUL.
fn to_clipboard(text: &str) -> Vec<u16> {
    text.replace("\r\n", "\n")
        .replace('\n', "\r\n")
        .encode_utf16()
        .chain([0])
        .collect()
}

fn from_clipboard(units: &[u16]) -> String {
    let end = units.iter().position(|unit| *unit == 0);
    String::from_utf16_lossy(&units[..end.unwrap_or(units.len())]).replace("\r\n", "\n")
}

fn write_clipboard(hwnd: HWND, target: ClipboardTarget, content: ClipboardContent) -> Performed {
    if target != ClipboardTarget::General {
        // Windows has no primary selection.
        return Performed::Unsupported;
    }
    let ClipboardContent::Text(text) = content else {
        return Performed::Unsupported;
    };
    done(Clipboard::open(hwnd).and_then(|clipboard| clipboard.set_text(&text)))
}

fn read_clipboard(hwnd: HWND, target: ClipboardTarget) -> Performed {
    if target != ClipboardTarget::General {
        return Performed::Unsupported;
    }
    match Clipboard::open(hwnd).and_then(|clipboard| clipboard.text()) {
        Ok(text) => Performed::Reply(PlatformReply::Clipboard(text.map(ClipboardContent::Text))),
        Err(error) => Performed::Failed(error),
    }
}

/// COM, for the shell functions that want it on their thread.
struct Com(bool);

impl Com {
    fn enter() -> Self {
        // Fails where the thread has it in the other mode, which will do.
        // SAFETY: no preconditions.
        Self(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: undoes the call that succeeded.
            unsafe { CoUninitialize() };
        }
    }
}

fn open_url(url: &str) -> Result<(), PlatformError> {
    // What is opened could as well be the name of a program, which would be run.
    if !has_scheme(url) {
        return Err(PlatformError::new(format!("{url:?} is not a URL")));
    }
    let _com = Com::enter();
    // SAFETY: the strings outlive the call.
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &HSTRING::from(url),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    // Not a handle, whatever its type: more than 32 is success.
    if result.0 as isize > 32 {
        Ok(())
    } else {
        Err(PlatformError::new(format!(
            "no application could open the URL ({})",
            result.0 as isize
        )))
    }
}

/// Whether `url` starts with a scheme. One letter is a drive.
fn has_scheme(url: &str) -> bool {
    let Some((scheme, _)) = url.split_once(':') else {
        return false;
    };
    scheme.len() > 1
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
}

fn reveal_path(path: &Path) -> Result<(), PlatformError> {
    // The shell takes neither a relative path nor forward slashes.
    let path = std::path::absolute(path)
        .map_err(|error| PlatformError::new(format!("resolving the path: {error}")))?;
    let _com = Com::enter();
    // SAFETY: the list is the shell's, and freed as it says.
    unsafe {
        let mut item: *mut ITEMIDLIST = std::ptr::null_mut();
        SHParseDisplayName(&HSTRING::from(path.as_os_str()), None, &mut item, 0, None)
            .map_err(failed("finding the file"))?;
        let result = SHOpenFolderAndSelectItems(item, None, 0);
        CoTaskMemFree(Some(item.cast()));
        result.map_err(failed("showing the file"))
    }
}

fn window_command(hwnd: HWND, command: WindowCommand) -> Performed {
    let logical = |size: Size<f32>| (f64::from(size.width), f64::from(size.height));
    match command {
        WindowCommand::SetFullscreen(fullscreen) => {
            set_fullscreen(hwnd, fullscreen);
            Performed::Done
        }
        WindowCommand::SetMaximized(maximized) => {
            set_maximized(hwnd, maximized);
            Performed::Done
        }
        WindowCommand::Minimize => {
            // SAFETY: a live window handle.
            unsafe {
                if !IsWindowVisible(hwnd).as_bool() {
                    // Minimizing a window is showing it.
                    return Performed::Failed(PlatformError::new("the window is hidden"));
                }
                let _ = ShowWindow(hwnd, SW_MINIMIZE);
            }
            Performed::Done
        }
        WindowCommand::SetInnerSize(size) => {
            let (width, height) = logical(size);
            set_fullscreen(hwnd, false);
            // SAFETY: a live window handle.
            let style = unsafe {
                // A maximized or minimized window has no size of its own to set.
                if IsZoomed(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
                WINDOW_STYLE(GetWindowLongPtrW(hwnd, GWL_STYLE) as u32)
            };
            done(set_client_size(hwnd, style, width, height).map_err(failed("resizing the window")))
        }
        WindowCommand::SetSizeLimits { min, max } => {
            with_state(hwnd, |state| {
                state.min_size.set(min.map(logical));
                state.max_size.set(max.map(logical));
            });
            Performed::Done
        }
        WindowCommand::SetAlwaysOnTop(on_top) => {
            let after = if on_top { HWND_TOPMOST } else { HWND_NOTOPMOST };
            // SAFETY: a live window handle.
            let result = unsafe {
                SetWindowPos(
                    hwnd,
                    Some(after),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                )
            };
            done(result.map_err(failed("changing the window's level")))
        }
        WindowCommand::BeginMove => done(begin_drag(hwnd, HTCAPTION)),
        WindowCommand::BeginResize(edge) => done(begin_drag(hwnd, frame::edge_hit(edge))),
        _ => Performed::Unsupported,
    }
}

/// Goes on with the press as one on the part `hit` of the frame.
fn begin_drag(hwnd: HWND, hit: u32) -> Result<(), PlatformError> {
    if with_state(hwnd, |state| state.buttons_down.get()) & 1 == 0 {
        return Err(PlatformError::new(
            "the primary button is not down to start a drag from",
        ));
    }
    let mut point = POINT::default();
    // Posted: the drag runs a loop of its own until the button is up, and the
    // shell, which this is called from, could paint nothing meanwhile.
    // SAFETY: a live window handle, and `point` a valid out-parameter.
    unsafe {
        GetCursorPos(&mut point).map_err(failed("finding the pointer"))?;
        // The release goes to that loop. The runtime's press ends here.
        let _ = ReleaseCapture();
        let at = ((point.y as u16 as isize) << 16) | point.x as u16 as isize;
        PostMessageW(
            Some(hwnd),
            WM_NCLBUTTONDOWN,
            WPARAM(hit as usize),
            LPARAM(at),
        )
        .map_err(failed("starting the drag"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_end_in_crlf_on_the_clipboard_only() {
        let units = to_clipboard("a\nb\r\nc");
        assert_eq!(String::from_utf16(&units).unwrap(), "a\r\nb\r\nc\0");
        assert_eq!(from_clipboard(&units), "a\nb\nc");
    }

    #[test]
    fn text_ends_at_the_nul_or_with_the_block() {
        assert_eq!(from_clipboard(&[0x4E2D, 0, 0x61]), "中");
        assert_eq!(from_clipboard(&[0x61, 0x62]), "ab");
        assert_eq!(from_clipboard(&[]), "");
    }

    #[test]
    fn a_program_is_no_url() {
        assert!(has_scheme("https://example.com"));
        assert!(has_scheme("mailto:a"));
        assert!(!has_scheme("calc.exe"));
        assert!(!has_scheme("C:\\Windows\\notepad.exe"));
        assert!(!has_scheme("\\\\host\\share\\a:b"));
    }
}
