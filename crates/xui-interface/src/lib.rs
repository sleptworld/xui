//! Shared type vocabulary for the `xui` framework.
//!
//! Zero-runtime contracts every other crate agrees on: geometry (`Color`,
//! `Point`, `Rect`, `Size`, `Sizing`, `EdgeInsets`), style values
//! (`ComputedStyle`, units, tokens, themes, state matchers), input and
//! semantic events, widget contracts (`Component`, `NodeId`, `Key`), platform
//! integration (`TextInputSession`), animation timing (`Easing`, `Transition`),
//! text traits and layout data, and dirty-tracking flags. Has no dependency on
//! the runtime or any backend, which keeps the type surface stable.
//!
//! Modules: `core`, `style`, `events`, `widget`, `platform`, `transition`,
//! `text`, `dirty`, `runtime`, `render`. All items are re-exported at the crate
//! root for convenience.

pub mod core;

/// Ordered `f64`, as accessibility values carry it.
pub use ordered_float::OrderedFloat;
pub mod dirty;
pub mod events;
pub mod platform;
pub mod render;
pub mod runtime;
pub mod state;
pub mod style;
pub mod styles;
pub mod text;
pub mod text_runs;
pub mod tokens;
pub mod transition;
pub mod widget;

pub use core::{Bounds, Color, EdgeInsets, Point, Rect, Size, Sizing, Translation};
pub use dirty::{StyleDiffFlags, WidgetUpdateFlags};
#[allow(deprecated)]
pub use events::{
    CommandEvent, CommandId, ContextMenuTrigger, DropEvent, Event, EventPhase, EventRef,
    EventRequest, EventRequests, EventResult, FocusReason, GestureKind, GesturePhase, KeyState,
    KeyText, Modifiers, NamedKey, PhysicalKey, PlatformReplyEvent, PointerBoundaryEvent,
    PointerButton, PointerButtons, PointerCoords, PointerKind, PointerMoveEvent, PointerSnapshot,
    RawContextMenu, RawGesture, RawIme, RawKeyInput, RawKeyboard, RawPointerButton,
    RawPointerCancel, RawPointerLeave, RawPointerMove, RawWheel, RawWindowEvent, ScrollDelta,
    Shortcut, ShortcutBinding, ShortcutKey, ShortcutModifiers, SwipeDirection, TextPayload,
    WakeEvent, XuiDeviceId, XuiPointerId,
};
pub use platform::{
    Appearance, ClipboardContent, ClipboardTarget, ColorScheme, DragEvent, DragPayload,
    DropAccepts, DropEffect, DropTarget, FileDialog, FileFilter, HostCapabilities,
    MacOsWindowOptions, Menu, MenuBar, MenuEntry, MenuItem, MenuRole, MessageBox, MessageLevel,
    PhysicalSize, PlatformCommand, PlatformError, PlatformOutput, PlatformReply, PlatformRequest,
    PublishedSurface, RegionRect, RequestId, ResizeEdge, TextDocument, TextInputPurpose,
    TextInputSession, WindowCommand, WindowGeometry, WindowId, WindowMenu, WindowOptions,
    WindowRegion, WindowSize, WindowState, WindowsTitleBar, WindowsWindowOptions, commands,
};
pub use render::*;
pub use runtime::EventSource;
pub use style::{
    AlignStyle, BackdropFilter, BackdropMask, BackdropStyle, BlendMode, ColorMatrix, ColorRef,
    ColorStyle, ColorValue, ComputedBackdropFilter, ComputedBackdropMask, ComputedBackdropStyle,
    ComputedColorStyle, ComputedEffect, ComputedEffectStyle, ComputedLayoutStyle,
    ComputedLinearGradientStyle, ComputedMaskShape, ComputedPaintStyle,
    ComputedRadialGradientStyle, ComputedScrollStyle, ComputedScrollbarStyle, ComputedShadowStyle,
    ComputedStrokeStyle, ComputedStyle, ComputedTextStyle, CursorIcon, DisplayStyle, Effect,
    FilterQuality, FlexDirectionStyle, JustifyStyle, LengthValue, LinearGradientStyle, MaskShape,
    PositionStyle, RadialGradientStyle, ScrollDirectionStyle, ScrollbarStyle,
    ScrollbarVisibilityStyle, ShadowStyle, Stroke, StrokeLineStyle, StrokeStyle, StyleValue, Theme,
    ThemeMode, ThemeValue, Themes, Token, TransformStyle, VisibilityStyle, WidgetStateMatcher,
};
pub use text::*;
pub use text_runs::*;
pub use transition::{
    Animation, AnimationDirection, AnimationProgress, Easing, Iterations, Transition,
};
pub use widget::{
    AccessibilityChecked, AccessibilityLiveRegion, AccessibilityOrientation, AccessibilityPopup,
    AccessibilityProperties, AccessibilityRole, Component, FocusProperties, Focusability, Key,
    NodeId, NodeLifecycleEvent,
};

pub use state::{WidgetNodeState, WidgetState};
