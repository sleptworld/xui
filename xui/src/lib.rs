//! Facade over `xui-core` and the platform's host: depend on `xui` alone and
//! write `use xui::prelude::*;` / `#[xui::main]`. `xui-core` does not depend on
//! the macros; this crate is where the two meet. The macros fall back to `::xui`
//! when `xui-core` is not a direct dependency, so everything they expand to
//! must stay reachable through the re-exports below.
//!
//! The host is the one for the system compiled for: `xui-macos` or
//! `xui-windows`, under the same names -- [`runner`], [`Runner`],
//! [`RunnerOptions`] -- so an application is written once. Elsewhere there is
//! none of them: an application depends on `xui-winit` itself.

pub use xui_core::*;
pub use xui_macros::{Animatable, component, defaults, main, style, view, widget, xui};

#[doc(hidden)]
pub use xui_animation;

pub mod prelude {
    pub use xui_core::prelude::*;
    pub use xui_macros::{component, defaults, style, view, widget, xui};
}

// Every platform's, on every platform: an application sets them all, and each
// host reads its own.
pub use xui_interface::{
    MacOsWindowOptions, PhysicalSize, WindowOptions, WindowSize, WindowsTitleBar,
    WindowsWindowOptions,
};

#[cfg(target_os = "macos")]
pub use xui_macos::{
    MacBackendInitError as BackendInitError, MacRunError as RunError, MacRunner as Runner,
    MacRunnerOptions as RunnerOptions, MacWindow as NativeWindow,
};
#[cfg(windows)]
pub use xui_windows::{
    WinBackendInitError as BackendInitError, WinRunError as RunError, WinRunner as Runner,
    WinRunnerOptions as RunnerOptions, WinWindow as NativeWindow,
};

#[cfg(target_os = "macos")]
pub use xui_macos::*;
#[cfg(windows)]
pub use xui_windows::*;

#[cfg(all(target_os = "macos", feature = "vello"))]
pub use xui_macos::{runner, runner_with_device};
#[cfg(all(windows, feature = "vello"))]
pub use xui_windows::{runner, runner_with_device};

#[cfg(all(target_os = "macos", feature = "skia"))]
pub use xui_macos::skia_runner;
#[cfg(all(windows, feature = "skia"))]
pub use xui_windows::skia_runner;

#[cfg(all(target_os = "macos", any(feature = "vello", feature = "skia-wgpu")))]
pub use xui_macos::wgpu;
#[cfg(all(windows, any(feature = "vello", feature = "skia-wgpu")))]
pub use xui_windows::wgpu;
