//! Native AppKit host for `xui`: the macOS counterpart of `xui-winit`.
//!
//! Implements the platform half of the `xui-shell` contract directly on
//! AppKit -- an `NSApplication` run loop, an `NSWindow` whose content view is
//! an `NSView` subclass, and translation of AppKit events into
//! `xui_shell::ShellEvent`s. `xui_shell::Shell` does everything else, exactly
//! as it does under winit, and render backends see only [`MacWindow`]'s raw
//! handles.
//!
//! What the native path gives that winit does not:
//!
//! - trackpad momentum: wheel events carry `is_inertial` from the event's
//!   momentum phase;
//! - text input through `NSTextInputClient`, with marked text, commits and a
//!   candidate-window anchor;
//! - frames paced by the display: a `CADisplayLink` on the view (macOS 14 and
//!   later), which ticks only while a frame is pending, with the main queue
//!   carrying redraws on older systems;
//! - key releases that AppKit drops while Command is held, recovered by
//!   subclassing `NSApplication` -- so `NSApp` must not have been created
//!   before [`MacRunner::run`];
//! - the host contract in `xui-shell`, which `xui-winit` does not yet use: native
//!   event timestamps; frames paced to the display link's target time; resizes
//!   painted inside `windowDidResize:`; a real menu bar whose standard items
//!   (Copy, Paste, ...) reach the runtime as commands; the pointer leaving the
//!   window; context menus; clipboard, `set_title`, window commands;
//! - direct access to the `NSWindow`/`NSView` ([`MacWindow::ns_window`],
//!   [`MacWindow::ns_view`]) for anything AppKit offers beyond
//!   `xui_shell::WindowOptions`.
//!
//! A run starts on one window. The application's `window(..) { .. }` blocks
//! open more, each an `NSWindow` of its own, drawn by the backend that draws
//! the main one when it can (Vello can; Skia draws one window only for now).
//! The screen's menu bar follows the key window, and a menu item acts on it.
//! `cargo run -p xui-macos --example multi_window` checks it against real
//! AppKit. The crate is empty on other platforms.
//!
//! # Features
//!
//! - `vello` (default) — `runner`, on `xui-vello` with the `xui-f` text
//!   backend.
//! - `skia` — `skia_runner`, on `xui-skia` with the `xui-f` text backend.
//!   Independent of `vello`.
//! - `skia-wgpu` — Skia on a wgpu-owned device, so a canvas GPU painter can
//!   composite; see `xui-winit`'s feature of the same name.

#![cfg(target_os = "macos")]

mod app;
mod cursor;
mod host;
mod keycode;
mod menu;
mod perform;
mod time;
mod view;
mod window;

#[cfg(feature = "skia")]
pub use app::skia_runner;
pub use app::{MacBackendInitError, MacRunError, MacRunner, MacRunnerOptions};
#[cfg(feature = "vello")]
pub use app::{runner, runner_with_device};
pub use window::MacWindow;
pub use xui_shell::{MacOsWindowOptions, PhysicalSize, WindowOptions, WindowSize};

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
