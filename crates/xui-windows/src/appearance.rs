//! The system's appearance preferences.

use std::ffi::c_void;

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::WindowsAndMessaging::{
    SPI_GETCLIENTAREAANIMATION, SPI_GETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_ACTION,
    SystemParametersInfoW,
};
use windows::core::{BOOL, PCWSTR, w};
use xui_interface::{Appearance, Color, ColorScheme};
use xui_shell::ShellEvent;

use crate::host::send;
use crate::window::with_state;

const PERSONALIZE: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
const DWM: PCWSTR = w!("Software\\Microsoft\\Windows\\DWM");

pub(crate) fn current() -> Appearance {
    let animated = parameter(SPI_GETCLIENTAREAANIMATION, 0, BOOL::from(true));
    let contrast = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    let contrast = parameter(SPI_GETHIGHCONTRAST, contrast.cbSize, contrast);
    Appearance {
        // Only the registry says, and it says nothing before Windows 10 1607.
        color_scheme: if dword(PERSONALIZE, w!("AppsUseLightTheme")) == Some(0) {
            ColorScheme::Dark
        } else {
            ColorScheme::Light
        },
        reduce_motion: !animated.as_bool(),
        reduce_transparency: dword(PERSONALIZE, w!("EnableTransparency")) == Some(0),
        high_contrast: contrast.dwFlags.contains(HCF_HIGHCONTRASTON),
        accent: dword(DWM, w!("AccentColor")).map(accent),
    }
}

/// Starts a new window off: what it will be compared with, and its title bar,
/// which is light unless told.
pub(crate) fn adopt(hwnd: HWND) {
    let now = current();
    with_state(hwnd, |state| state.appearance.set(now));
    let dark = BOOL::from(now.color_scheme == ColorScheme::Dark);
    // Refused by a Windows that has no dark title bars.
    // SAFETY: a live window handle, and the attribute is a `BOOL`.
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const dark).cast::<c_void>(),
            size_of::<BOOL>() as u32,
        );
    }
}

/// Something changed, and it may have been this.
pub(crate) fn refresh(hwnd: HWND) {
    let last = with_state(hwnd, |state| state.appearance.get());
    let now = current();
    if now != last {
        adopt(hwnd);
        send(hwnd, ShellEvent::AppearanceChanged(now));
    }
}

/// `0xAABBGGRR`, whose alpha is no part of the colour.
fn accent(value: u32) -> Color {
    let [r, g, b, _] = value.to_le_bytes().map(|byte| f32::from(byte) / 255.0);
    Color::rgb(r, g, b)
}

fn parameter<V>(action: SYSTEM_PARAMETERS_INFO_ACTION, size: u32, mut value: V) -> V {
    // SAFETY: each caller passes what its action fills in.
    unsafe {
        let _ = SystemParametersInfoW(
            action,
            size,
            Some((&raw mut value).cast::<c_void>()),
            Default::default(),
        );
    }
    value
}

fn dword(key: PCWSTR, name: PCWSTR) -> Option<u32> {
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: the buffer is as large as `size` says, and only a `DWORD` is
    // accepted into it.
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            name,
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast::<c_void>()),
            Some(&mut size),
        )
    };
    result.is_ok().then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_accent_is_stored_red_first() {
        assert_eq!(accent(0xFF00_00FF), Color::rgb(1.0, 0.0, 0.0));
        assert_eq!(accent(0x00FF_0000), Color::rgb(0.0, 0.0, 1.0));
    }
}
