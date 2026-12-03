//! Portal overlay vocabulary: tiers, focus policies, entry options, and
//! dismissal.
//!
//! The runtime side -- how Portal layers are stacked under a window's root
//! overlayer and where focus goes as they open and close -- lives in
//! `ui_runtime::overlay::OverlaySystem`.

use std::fmt;
use std::rc::Rc;

/// A tier of overlays at the root of every window's, for portals that belong
/// above everything else -- or below -- whatever overlay they are written in:
/// toasts, a HUD.
///
/// Without one a portal stacks with the overlay it is written in, if any,
/// right over it; and its `z_index` orders it only among those. With one it
/// goes in the tier, at the root, and its `z_index` orders it among the
/// tier's. Tiers are ordered against each other, and against the portals
/// written outside any overlay, by their own `z_index`.
///
/// Declared once, as a constant; two tiers are the same tier when their name
/// and `z_index` are.
///
/// ```ignore
/// pub const TOASTS: OverlayTier = OverlayTier::new("toasts", 4000);
/// view! { portal(tier: TOASTS) { .. } }
/// ```
#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
pub struct OverlayTier {
    name: &'static str,
    z_index: i32,
}

impl OverlayTier {
    pub const fn new(name: &'static str, z_index: i32) -> Self {
        Self { name, z_index }
    }

    pub fn name(&self) -> &'static str {
        self.name
    }

    pub fn z_index(&self) -> i32 {
        self.z_index
    }
}

/// How an overlay participates in keyboard focus.
#[derive(Debug, Default, Clone, Copy, Hash, PartialEq, Eq)]
pub enum OverlayFocus {
    /// Modal entries trap focus; other interactive entries join the tab
    /// order, and entries with `hit_test: false` are ignored.
    #[default]
    Auto,
    /// Takes focus when it becomes the topmost trap, and limits keyboard
    /// navigation and focus requests to this entry and the reachable
    /// overlays above it while it is.
    Trap,
    /// Joins the tab order after the host the portal is written under, and
    /// takes no focus by itself.
    Flow,
    /// Excludes this entry's content from keyboard focus.
    Ignore,
}

#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
pub struct OverlayEntryOptions {
    pub z_index: i32,
    pub hit_test: bool,
    pub modal: bool,
    pub focus: OverlayFocus,
}

impl Default for OverlayEntryOptions {
    fn default() -> Self {
        Self {
            z_index: 0,
            hit_test: true,
            modal: false,
            focus: OverlayFocus::Auto,
        }
    }
}

/// Why a Portal is being asked to close.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DismissReason {
    /// A pointer went down outside it, or on a layer painted below it.
    PointerOutside,
    /// Escape was pressed and nothing focused handled it.
    Escape,
}

/// A Portal's `on_dismiss` handler. Compared by identity, like event handlers.
#[derive(Clone)]
pub struct DismissHandler(Rc<dyn Fn(DismissReason)>);

impl DismissHandler {
    pub fn new(handler: impl Fn(DismissReason) + 'static) -> Self {
        Self(Rc::new(handler))
    }

    pub fn call(&self, reason: DismissReason) {
        (self.0)(reason);
    }
}

impl PartialEq for DismissHandler {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for DismissHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DismissHandler").finish_non_exhaustive()
    }
}
