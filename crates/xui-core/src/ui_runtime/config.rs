//! Host configuration: theme, display scale, visibility, and the GPU device.

use crate::ui_runtime::UiRuntime;
use crate::ui_runtime::state::HostWorkFlags;
use crate::widgets::roles::EnvDeps;
use std::rc::Rc;

use xui_interface::{ComputedStyle, Theme};

impl UiRuntime {
    /// What a widget reaches the host through while it handles an event.
    pub(crate) fn platform(&self) -> &crate::platform::PlatformHandle {
        &self.platform
    }

    /// Shares the application's platform handle, so a widget's commands and
    /// requests join the ones the application makes itself.
    pub(crate) fn set_platform(&mut self, platform: crate::platform::PlatformHandle) {
        self.platform = platform;
    }

    /// Restyles the tree against `theme`, and re-prepares every widget whose
    /// post-layout pass reads the theme directly.
    pub(crate) fn set_theme(&mut self, theme: impl Into<Rc<Theme>>) {
        let theme = theme.into();
        if Rc::ptr_eq(&self.theme, &theme) || self.theme == theme {
            return;
        }
        self.theme = theme;
        self.style_system
            .set_default_style(ComputedStyle::initial(&self.theme));
        self.mark_work(self.root, HostWorkFlags::RESTYLE_TREE);
        self.mark_env_dirty(
            EnvDeps::THEME,
            HostWorkFlags::PREPARE_PAINT | HostWorkFlags::REBUILD_PAINT,
        );
    }

    /// Whether the window is on screen. See [`Self::set_window_visible`].
    pub(crate) fn window_visible(&self) -> bool {
        self.window_visible
    }

    /// Hands the runtime the renderer's GPU device, so GPU painters can draw
    /// on it.
    pub(crate) fn set_gpu_context(&mut self, context: crate::widgets::CanvasGpuContext) {
        self.gpu_context = Some(context);
        self.mark_env_dirty(
            EnvDeps::GPU,
            HostWorkFlags::PREPARE_PAINT | HostWorkFlags::REBUILD_PAINT,
        );
    }

    /// Tells the runtime whether the window is on screen.
    pub(crate) fn set_window_visible(&mut self, visible: bool) {
        self.window_visible = visible;
    }

    /// Physical pixels per logical pixel, for painters that snap to the device
    /// grid.
    pub(crate) fn set_scale_factor(&mut self, scale_factor: f32) {
        if self.scale_factor == scale_factor {
            return;
        }
        self.scale_factor = scale_factor;
        self.mark_env_dirty(EnvDeps::SCALE, HostWorkFlags::PREPARE_PAINT);
    }
}
