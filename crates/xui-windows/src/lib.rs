//! Native Win32 host for `xui`: the Windows counterpart of `xui-macos`.
//!
//! Implements the platform half of the `xui-shell` contract directly on Win32 --
//! a window class with its own window procedure, a `GetMessage` loop, and
//! translation of `WM_*` messages into `xui_shell::ShellEvent`s.
//! `xui_shell::Shell` does everything else, exactly as it does under winit and
//! AppKit, and render backends see only [`WinWindow`]'s raw handles.
//!
//! What the native path gives that winit does not:
//!
//! - text input through IMM32, with preedit, commits and a candidate-window
//!   anchor placed from the runtime's cursor area;
//! - direct access to the `HWND` ([`WinWindow::hwnd`]) for anything Win32
//!   offers beyond `xui_shell::WindowOptions`.
//!
//! Per-Monitor V2 DPI awareness is requested at startup, so `WM_DPICHANGED`
//! carries a real scale change through to the runtime.
//!
//! An application's `window(..) { .. }` blocks open windows beside the main
//! one, where the backend draws more than one. The crate is empty on other platforms.
//!
//! # Features
//!
//! - `vello` (default) — `runner`, on `xui-vello` with the `xui-f` text
//!   backend.
//! - `skia` — `skia_runner`, on `xui-skia` with the `xui-f` text backend.
//!   Independent of `vello`.
//! - `skia-wgpu` — Skia on a wgpu-owned device, so a canvas GPU painter can
//!   composite; see `xui-winit`'s feature of the same name.

#![cfg(windows)]

mod app;
mod appearance;
mod cursor;
mod drop;
mod frame;
mod frames;
mod host;
mod ime;
mod keycode;
mod perform;
mod time;
mod timer;
mod window;
mod wndproc;

#[cfg(feature = "skia")]
pub use app::skia_runner;
pub use app::{WinBackendInitError, WinRunError, WinRunner, WinRunnerOptions};
#[cfg(feature = "vello")]
pub use app::{runner, runner_with_device};
pub use window::WinWindow;
#[cfg(feature = "vello")]
pub use xui_vello::{
    DeviceChoice, DeviceNeeds, Otherwise, Refusal, Rejected, VelloBackend, VelloBackendOptions,
    wgpu,
};

#[cfg(feature = "skia-wgpu")]
pub use xui_skia::{WgpuContext, WgpuImage};
// The same crate either way; named once.
#[cfg(all(feature = "skia-wgpu", not(feature = "vello")))]
pub use xui_skia::wgpu;

pub use xui_shell::{
    MacOsWindowOptions, PhysicalSize, WindowOptions, WindowSize, WindowsTitleBar,
    WindowsWindowOptions,
};
