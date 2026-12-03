//! Portal-mounted dialogs, popovers, hints, menus, drawers, and toasts.
//!
//! [`dialog`], [`drawer`], [`popover`], [`tooltip`], [`menu`], [`context_menu`], and
//! [`toast`] share runtime stacking and dismissal behavior. Anchored components use
//! [`xui_core::anchor::AnchorPlacement`]. Modal portals block background pointer
//! input and trap keyboard focus: they take it when they open, and focus in an
//! overlay goes back to what had it before once the overlay closes.
//!
//! # Components
//!
//! | Component | Purpose |
//! | --- | --- |
//! | [`dialog`](fn@self::dialog) | A modal portal containing a titled dialog panel and backdrop. |
//! | [`popover`](fn@self::popover) | An anchored portal opened by a focusable trigger. |
//! | [`tooltip`](fn@self::tooltip) | A non-interactive anchored hint shown on pointer hover or descendant focus. |
//! | [`drawer`](fn@self::drawer) | An edge-mounted modal sheet with a configurable side and backdrop. |
//! | [`menu`](fn@self::menu) | A trigger-based menu with disabled actions and keyboard focus navigation. |
//! | [`context_menu`](fn@self::context_menu) | A menu opened by semantic context-menu events at a pointer or keyboard-requested position. |
//! | [`toast`](fn@self::toast) | A portal-mounted transient message with a semantic tone and live announcement. |

use xui_core::prelude::*;
use xui_core::tokens::{color, font_size, radius};
use xui_macros::component;

use std::cell::Cell;
use std::time::Duration;

use crate::button::{ButtonSize, button};
use crate::controls::commit;

/// How long a dialog or drawer takes to fade out once closed.
const OVERLAY_EXIT: Duration = Duration::from_millis(150);

/// Fills the portal it is in, and fades what is in it out while `closing`.
/// Takes no input itself.
#[component]
#[defaults(duration = OVERLAY_EXIT)]
fn overlay_fade(children: &Children, #[source] closing: &bool, duration: &Duration) {
    view! {
        container(
            hit_test: false,
            style: StyleOf::new()
                .with::<container::position>(PositionStyle::Absolute)
                .with::<container::inset>(EdgeInsets::zero())
                .with::<container::size>(Size::fill())
                .with::<container::opacity>(if *closing { 0.0 } else { 1.0 }),
            transition: Transition::new(*duration),
        ) {
            slot(children)
        }
    }
}

/// One frame of an overlay's way out: once `closing` has lasted
/// `OVERLAY_EXIT`, unmounts the portal by clearing `mounted`.
fn exit_tick(
    cx: &mut Cx<'_>,
    frame: FrameTime,
    closing: &Memo<bool>,
    mounted: &Signal<bool>,
    closed_at: &Cell<Option<Duration>>,
) -> Tick {
    if !closing.get() {
        return Tick::Stop;
    }
    // From the frame it started closing in, which came before this one.
    let start = closed_at
        .get()
        .unwrap_or_else(|| frame.timestamp().saturating_sub(frame.delta()));
    closed_at.set(Some(start));
    if frame.timestamp().saturating_sub(start) < OVERLAY_EXIT {
        return Tick::Continue;
    }
    mounted.set(cx, false);
    Tick::Stop
}

fn overlay_panel_style() -> StyleOf<Container> {
    StyleOf::new()
        .with::<container::padding>(EdgeInsets::all(16.0))
        .with::<container::background>(color::CARD)
        .with::<container::border_width>(1.0)
        .with::<container::border_color>(color::BORDER)
        .with::<container::border_radius>(radius::LG)
}

/// A modal portal containing a titled dialog panel and backdrop.
///
/// `open` controls visibility or `default_open` seeds internal state. `on_open_change`
/// reports dismiss requests. Escape and backdrop/pointer-outside dismissal can be
/// configured separately. `style`, `title_style`, and `backdrop_style` customize the
/// panel, title, and overlay. Modal stacking blocks background pointer input and traps
/// keyboard focus; focus moves into the dialog when it opens -- to `initial_focus`,
/// else its first control -- and goes back to `restore_focus`, else what had it, as soon
/// as it starts fading out. The panel itself is no tab stop: it takes focus only when
/// there is nothing in it that does.
///
/// # Props
///
/// | Prop | Type | Default |
/// | --- | --- | --- |
/// | `content` | `ElementDesc` | **Required** |
/// | `open` | `Option<bool>` | `None` |
/// | `default_open` | `bool` | `false` |
/// | `title` | `Option<String>` | `None` |
/// | `on_open_change` | `Option<BoolChangeCallback>` | `None` |
/// | `close_on_escape` | `bool` | `true` |
/// | `close_on_pointer_outside` | `bool` | `true` |
/// | `z_index` | `i32` | `2000` |
/// | `style` | `StyleOf<Container>` | `StyleOf::new()` |
/// | `title_style` | `StyleOf<Container>` | `StyleOf::new()` |
/// | `backdrop_style` | `StyleOf<Container>` | `StyleOf::new()` |
/// | `initial_focus` | `Option<FocusHandle>` | `None` |
/// | `restore_focus` | `Option<FocusHandle>` | `None` |
///
/// # Example
///
/// ```rust
/// use xui_core::prelude::*;
/// use xui_components::*;
/// use xui_macros::component;
///
/// #[component]
/// fn example() {
///     view! { dialog(title: Some("Settings".to_owned()), open: Some(true)) { text("Dialog content") } }
/// }
/// ```
#[component]
#[defaults(
    open = None::<bool>,
    default_open = false,
    title = None::<String>,
    close_on_escape = true,
    close_on_pointer_outside = true,
    z_index = 2000,
    style = StyleOf::new(),
    title_style = StyleOf::new(),
    backdrop_style = StyleOf::new(),
    initial_focus = None::<FocusHandle>,
    restore_focus = None::<FocusHandle>,
)]
pub fn dialog(
    children: &Children,
    #[source] open: &Option<bool>,
    default_open: &bool,
    #[source] title: &Option<String>,
    on_open_change: &Callback<bool>,
    close_on_escape: &bool,
    close_on_pointer_outside: &bool,
    z_index: &i32,
    style: &StyleOf<Container>,
    title_style: &StyleOf<Text>,
    backdrop_style: &StyleOf<Container>,
    initial_focus: &Option<FocusHandle>,
    restore_focus: &Option<FocusHandle>,
) {
    let own: bool = state!(*default_open);
    let shown: bool = memo!(open.unwrap_or(*own));
    // The portal outlives `shown` by `OVERLAY_EXIT`, inert, while it fades.
    let mounted: bool = state!(shown.get());
    let closing: bool = memo!(*mounted && !*shown);
    let closed_at: Cell<Option<Duration>> = Cell::new(None);
    let exit: Ticker = ticker!(|cx, frame| exit_tick(cx, frame, closing, mounted, &closed_at));
    effect!(|cx| if shown.get() && !mounted.get() {
        mounted.set(cx, true)
    });
    effect!(|_cx| if closing.get() {
        closed_at.set(None);
        exit.start();
    });
    let mut panel_style: StyleOf<Container> = overlay_panel_style()
        .with::<container::min_width>(0.0)
        .with::<container::width>(Sizing::percent(0.9))
        .with::<container::max_width>(640.0)
        .with::<container::max_height>(Sizing::percent(0.9))
        .with::<container::scroll_direction>(ScrollDirectionStyle::Vertical);
    panel_style.merge(style);
    view! {
        container(accessibility_hidden: !*shown) {
            if *mounted {
                portal(
                    z_index: *z_index,
                    modal: !*closing,
                    hit_test: !*closing,
                    initial_focus: initial_focus.clone(),
                    restore_focus: restore_focus.clone(),
                    on_dismiss: |cx, reason| {
                        if (reason == DismissReason::Escape && *close_on_escape)
                            || (reason == DismissReason::PointerOutside && *close_on_pointer_outside)
                        {
                            commit(cx, false, open, own, on_open_change);
                        }
                    },
                ) {
                    overlay_fade(closing: *closing) {
                        container(
                            style: StyleOf::new()
                                .with::<container::position>(PositionStyle::Absolute)
                                .with::<container::inset>(EdgeInsets::zero())
                                .with::<container::size>(Size::fill())
                                .with::<container::align>(AlignStyle::Center)
                                .with::<container::justify>(JustifyStyle::Center)
                                .with::<container::background>(Color::rgba(0.0, 0.0, 0.0, 0.46))
                                .merged(backdrop_style),
                            on_click: |cx| {
                                if *close_on_pointer_outside {
                                    commit(cx, false, open, own, on_open_change);
                                }
                                EventResult::Consumed
                            },
                        ) {
                            container(
                                style: panel_style.clone(),
                                flex_direction: FlexDirectionStyle::Column,
                                gap: 12.0,
                                // The trap's last resort, not a stop of its own.
                                focusable: true,
                                tab_index: -1,
                                accessibility_role: AccessibilityRole::Dialog,
                                accessibility_label: title.clone().unwrap_or_default(),
                                on_click: |_cx| EventResult::Consumed,
                            ) {
                                if let Some(title) = title.clone() {
                                    text(
                                        title.clone(),
                                        style: StyleOf::new()
                                            .with::<container::font_size>(font_size::LG)
                                            .with::<container::font_weight>(FontWeight::Bold)
                                            .merged(title_style),
                                    )
                                }
                                slot(children)
                            }
                        }
                    }
                }
            }
        }
    }
}

/// An anchored portal opened by a focusable trigger.
///
/// `open` controls visibility or `default_open` seeds internal state. `on_open_change`
/// reports trigger and dismissal requests. `placement` configures side, alignment, gap,
/// width matching, and collision handling. `modal` controls background pointer blocking
/// and keyboard focus: a modal popover traps focus as a dialog does, taking it when it
/// opens (`initial_focus`, else its first control); a non-modal one takes none, and Tab
/// reaches it after its trigger. Focus in it goes back to `restore_focus`, else to what
/// had it, when it closes.
/// `disabled` suppresses the trigger and open content; `trigger_style` and `style`
/// customize the trigger and panel.
///
/// # Props
///
/// | Prop | Type | Default |
/// | --- | --- | --- |
/// | `trigger` | `ElementDesc` | **Required** |
/// | `content` | `ElementDesc` | **Required** |
/// | `open` | `Option<bool>` | `None` |
/// | `default_open` | `bool` | `false` |
/// | `on_open_change` | `Option<BoolChangeCallback>` | `None` |
/// | `placement` | `AnchorPlacement` | `AnchorPlacement::default()` |
/// | `modal` | `bool` | `false` |
/// | `z_index` | `i32` | `1500` |
/// | `style` | `StyleOf<Container>` | `StyleOf::new()` |
/// | `trigger_style` | `StyleOf<Container>` | `StyleOf::new()` |
/// | `disabled` | `bool` | `false` |
/// | `initial_focus` | `Option<FocusHandle>` | `None` |
/// | `restore_focus` | `Option<FocusHandle>` | `None` |
///
/// # Example
///
/// ```rust
/// use xui_core::prelude::*;
/// use xui_components::*;
/// use xui_macros::component;
///
/// #[component]
/// fn example() {
///     view! { popover(trigger: view! { text("More") }) { text("Additional details") } }
/// }
/// ```
#[component]
#[defaults(
    open = None::<bool>,
    default_open = false,
    placement = AnchorPlacement::default(),
    modal = false,
    z_index = 1500,
    style = StyleOf::new(),
    trigger_style = StyleOf::new(),
    disabled = false,
    initial_focus = None::<FocusHandle>,
    restore_focus = None::<FocusHandle>,
)]
pub fn popover(
    trigger: &Children,
    children: &Children,
    #[source] open: &Option<bool>,
    default_open: &bool,
    on_open_change: &Callback<bool>,
    placement: &AnchorPlacement,
    modal: &bool,
    z_index: &i32,
    style: &StyleOf<Container>,
    trigger_style: &StyleOf<Container>,
    #[source] disabled: &bool,
    initial_focus: &Option<FocusHandle>,
    restore_focus: &Option<FocusHandle>,
) {
    let own: bool = state!(*default_open);
    let shown: bool = memo!(!*disabled && open.unwrap_or(*own));
    let mut panel_style: StyleOf<Container> = overlay_panel_style();
    panel_style.merge(style);
    view! {
        container() {
            container(
                style: crate::layout::control_style(*disabled).merged(trigger_style),
                accessibility_role: AccessibilityRole::Button,
                accessibility_expanded: *shown,
                focusable: !*disabled,
                tab_index: if *disabled { -1 } else { 0 },
                accessibility_disabled: *disabled,
                on_click: |cx, _event, _event_cx| {
                    if disabled.get() {
                        return EventResult::Ignored;
                    }
                    commit(cx, !shown.get(), open, own, on_open_change);
                    EventResult::Consumed
                },
            ) {
                slot(trigger)
                if *shown {
                    portal(
                        z_index: *z_index,
                        modal: *modal,
                        anchor: *placement,
                        initial_focus: initial_focus.clone(),
                        restore_focus: restore_focus.clone(),
                        on_dismiss: |cx, _reason| commit(cx, false, open, own, on_open_change),
                    ) {
                        container(
                            style: panel_style.clone().with::<container::position>(PositionStyle::Absolute),
                            on_click: |_cx| EventResult::Consumed,
                        ) {
                            slot(children)
                        }
                    }
                }
            }
        }
    }
}

/// A non-interactive anchored hint shown on pointer hover or descendant focus.
///
/// The hint remains visible while either hover or focus is active. `placement` configures
/// the anchor and the component uses a six-point gap. `trigger_style` and `style`
/// customize the trigger wrapper and hint panel. The portal does not intercept pointer
/// input.
///
/// # Props
///
/// | Prop | Type | Default |
/// | --- | --- | --- |
/// | `trigger` | `ElementDesc` | **Required** |
/// | `text` | `String` | **Required** |
/// | `placement` | `AnchorPlacement` | `AnchorPlacement::new(AnchorSide::Top).align(AnchorAlign::Center)` |
/// | `z_index` | `i32` | `3000` |
/// | `style` | `StyleOf<Container>` | `StyleOf::new()` |
/// | `trigger_style` | `StyleOf<Container>` | `StyleOf::new()` |
///
/// # Example
///
/// ```rust
/// use xui_core::prelude::*;
/// use xui_components::*;
/// use xui_macros::component;
///
/// #[component]
/// fn example() {
///     view! { tooltip(trigger: view! { text("Help") }, text: "Show help") }
/// }
/// ```
#[component]
#[defaults(
    placement = AnchorPlacement::new(AnchorSide::Top).align(AnchorAlign::Center),
    z_index = 3000,
    style = StyleOf::new(),
    trigger_style = StyleOf::new(),
)]
pub fn tooltip(
    trigger: &Children,
    #[source] text: &String,
    placement: &AnchorPlacement,
    z_index: &i32,
    style: &StyleOf<Container>,
    trigger_style: &StyleOf<Container>,
) {
    let hovered: bool = state!(false);
    let focused: bool = state!(false);
    let mut tooltip_style: StyleOf<Container> = StyleOf::new()
        .with::<container::position>(PositionStyle::Absolute)
        .with::<container::padding>(EdgeInsets::symmetric(8.0, 5.0))
        .with::<container::background>(color::FOREGROUND)
        .with::<container::color>(color::BACKGROUND)
        .with::<container::border_radius>(radius::SM)
        .with::<container::max_width>(280.0)
        .with::<container::font_size>(font_size::SM);
    tooltip_style.merge(style);
    view! {
        container(
            style: trigger_style.clone(),
            on_pointer_enter: |cx| {
                hovered.set(cx, true);
                EventResult::Ignored
            },
            on_pointer_leave: |cx| {
                hovered.set(cx, false);
                EventResult::Ignored
            },
            on_focus_in: |cx| {
                focused.set(cx, true);
                EventResult::Ignored
            },
            on_focus_out: |cx| {
                focused.set(cx, false);
                EventResult::Ignored
            },
        ) {
            slot(trigger)
            if *hovered || *focused {
                portal(z_index: *z_index, hit_test: false, anchor: placement.offset(6.0)) {
                    container(
                        style: tooltip_style.clone(),
                        accessibility_role: AccessibilityRole::Tooltip,
                        accessibility_label: text.clone(),
                    ) {
                        xui_core::prelude::text(text.clone())
                    }
                }
            }
        }
    }
}

/// The viewport edge from which a drawer panel is positioned.
#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq)]
pub enum DrawerSide {
    Left,
    #[default]
    Right,
    Top,
    Bottom,
}

/// An edge-mounted modal sheet with a configurable side and backdrop.
///
/// `side` chooses the edge and panel dimensions. `open` controls visibility or
/// `default_open` seeds internal state; dismiss requests notify `on_open_change`. `style`
/// customizes the panel and `backdrop_style` customizes the full-window backdrop. The
/// panel is sized to fit narrow windows; no opening/closing motion is currently added.
///
/// # Props
///
/// | Prop | Type | Default |
/// | --- | --- | --- |
/// | `content` | `ElementDesc` | **Required** |
/// | `open` | `Option<bool>` | `None` |
/// | `side` | `DrawerSide` | `DrawerSide::Right` |
/// | `on_open_change` | `Option<BoolChangeCallback>` | `None` |
/// | `z_index` | `i32` | `2200` |
/// | `style` | `StyleOf<Container>` | `StyleOf::new()` |
/// | `backdrop_style` | `StyleOf<Container>` | `StyleOf::new()` |
/// | `default_open` | `bool` | `false` |
/// | `initial_focus` | `Option<FocusHandle>` | `None` |
/// | `restore_focus` | `Option<FocusHandle>` | `None` |
///
/// Focus moves in and back as it does for a [`dialog`](fn@dialog).
///
/// # Example
///
/// ```rust
/// use xui_core::prelude::*;
/// use xui_components::*;
/// use xui_macros::component;
///
/// #[component]
/// fn example() {
///     view! { drawer(side: DrawerSide::Right, open: Some(true)) { text("Settings") } }
/// }
/// ```
#[component]
#[defaults(
    open = None::<bool>,
    side = DrawerSide::Right,
    z_index = 2200,
    style = StyleOf::new(),
    backdrop_style = StyleOf::new(),
    default_open = false,
    initial_focus = None::<FocusHandle>,
    restore_focus = None::<FocusHandle>,
)]
pub fn drawer(
    children: &Children,
    #[source] open: &Option<bool>,
    side: &DrawerSide,
    on_open_change: &Callback<bool>,
    z_index: &i32,
    style: &StyleOf<Container>,
    backdrop_style: &StyleOf<Container>,
    default_open: &bool,
    initial_focus: &Option<FocusHandle>,
    restore_focus: &Option<FocusHandle>,
) {
    let own: bool = state!(*default_open);
    let shown: bool = memo!(open.unwrap_or(*own));
    // The portal outlives `shown` by `OVERLAY_EXIT`, inert, while it fades.
    let mounted: bool = state!(shown.get());
    let closing: bool = memo!(*mounted && !*shown);
    let closed_at: Cell<Option<Duration>> = Cell::new(None);
    let exit: Ticker = ticker!(|cx, frame| exit_tick(cx, frame, closing, mounted, &closed_at));
    effect!(|cx| if shown.get() && !mounted.get() {
        mounted.set(cx, true)
    });
    effect!(|_cx| if closing.get() {
        closed_at.set(None);
        exit.start();
    });
    let (layout_direction, justify, sizing) = match side {
        DrawerSide::Left => (
            FlexDirectionStyle::Row,
            JustifyStyle::Start,
            StyleOf::new()
                .with::<container::width>(Sizing::percent(0.9))
                .with::<container::max_width>(360.0)
                .with::<container::height>(Sizing::Fill),
        ),
        DrawerSide::Right => (
            FlexDirectionStyle::Row,
            JustifyStyle::End,
            StyleOf::new()
                .with::<container::width>(Sizing::percent(0.9))
                .with::<container::max_width>(360.0)
                .with::<container::height>(Sizing::Fill),
        ),
        DrawerSide::Top => (
            FlexDirectionStyle::Column,
            JustifyStyle::Start,
            StyleOf::new()
                .with::<container::width>(Sizing::Fill)
                .with::<container::height>(Sizing::percent(0.8))
                .with::<container::max_height>(280.0),
        ),
        DrawerSide::Bottom => (
            FlexDirectionStyle::Column,
            JustifyStyle::End,
            StyleOf::new()
                .with::<container::width>(Sizing::Fill)
                .with::<container::height>(Sizing::percent(0.8))
                .with::<container::max_height>(280.0),
        ),
    };
    let direction: FlexDirectionStyle = layout_direction;
    let backdrop: StyleOf<Container> = StyleOf::new()
        .with::<container::position>(PositionStyle::Absolute)
        .with::<container::inset>(EdgeInsets::zero())
        .with::<container::size>(Size::fill())
        .with::<container::justify>(justify)
        .with::<container::background>(Color::rgba(0.0, 0.0, 0.0, 0.4))
        .merged(backdrop_style);
    let mut panel_style: StyleOf<Container> = sizing
        .with::<container::padding>(EdgeInsets::all(20.0))
        .with::<container::background>(color::CARD);
    panel_style.merge(style);
    view! {
        container(accessibility_hidden: !*shown) {
            if *mounted {
                portal(
                    z_index: *z_index,
                    modal: !*closing,
                    hit_test: !*closing,
                    initial_focus: initial_focus.clone(),
                    restore_focus: restore_focus.clone(),
                    on_dismiss: |cx, _reason| commit(cx, false, open, own, on_open_change),
                ) {
                    overlay_fade(closing: *closing) {
                        container(
                            style: backdrop.clone(),
                            flex_direction: *direction,
                            on_click: |cx| {
                                commit(cx, false, open, own, on_open_change);
                                EventResult::Consumed
                            },
                        ) {
                            container(
                                style: panel_style.clone(),
                                // The trap's last resort, not a stop of its own.
                                focusable: true,
                                tab_index: -1,
                                accessibility_role: AccessibilityRole::Dialog,
                                on_click: |_cx| EventResult::Consumed,
                            ) {
                                slot(children)
                            }
                        }
                    }
                }
            }
        }
    }
}

/// An identified menu action with a display label and disabled state.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct MenuItem {
    pub id: String,
    pub label: String,
    pub disabled: bool,
}

impl MenuItem {
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            disabled: false,
        }
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

/// Callback requesting an enabled menu action by its zero-based index.
pub type MenuSelectCallback = Callback<usize>;

/// A trigger-based menu with disabled actions and keyboard focus navigation.
///
/// `open` controls visibility or `default_open` seeds internal state. Selecting an
/// enabled item calls `on_select` with its index and requests closure through
/// `on_open_change`. Opening it focuses its first enabled item; Up/Down/Home/End move
/// focus past disabled entries; Enter/Space activate the focused item; Tab, Shift+Tab
/// and Escape close it, and focus goes back to the trigger. The option subtree is built only while open. `item_style`
/// customizes entries and `style` customizes the menu content.
///
/// # Props
///
/// | Prop | Type | Default |
/// | --- | --- | --- |
/// | `trigger` | `ElementDesc` | **Required** |
/// | `items` | `Vec<MenuItem>` | **Required** |
/// | `open` | `Option<bool>` | `None` |
/// | `default_open` | `bool` | `false` |
/// | `on_open_change` | `Option<BoolChangeCallback>` | `None` |
/// | `on_select` | `Option<MenuSelectCallback>` | `None` |
/// | `placement` | `AnchorPlacement` | `AnchorPlacement::default()` |
/// | `z_index` | `i32` | `1600` |
/// | `style` | `StyleOf<Container>` | `StyleOf::new()` |
/// | `item_style` | `StyleOf<Container>` | `StyleOf::new()` |
///
/// # Example
///
/// ```rust
/// use xui_core::prelude::*;
/// use xui_components::*;
/// use xui_macros::component;
///
/// #[component]
/// fn example() {
///     view! { menu(trigger: view! { text("Actions") }, items: vec![MenuItem::new("copy", "Copy")]) }
/// }
/// ```
#[component]
#[defaults(
    open = None::<bool>,
    default_open = false,
    placement = AnchorPlacement::default(),
    z_index = 1600,
    style = StyleOf::new(),
    item_style = StyleOf::new(),
)]
pub fn menu(
    trigger: &Children,
    #[source] items: &Vec<MenuItem>,
    #[source] open: &Option<bool>,
    default_open: &bool,
    on_open_change: &Callback<bool>,
    on_select: &Callback<usize>,
    placement: &AnchorPlacement,
    z_index: &i32,
    style: &StyleOf<Container>,
    item_style: &StyleOf<Container>,
) {
    let handles: Vec<FocusHandle> = memo!((0..items.len()).map(|_| FocusHandle::new()).collect());
    let model: crate::SelectionModel =
        memo!(crate::SelectionModel::new(items.iter().map(|item| {
            crate::SelectionItem::new(item.id.clone(), item.label.clone(), item.disabled)
        })));
    let own: bool = state!(*default_open);
    let shown: bool = memo!(open.unwrap_or(*own));
    let mut content_style: StyleOf<Container> = StyleOf::new()
        .with::<container::min_width>(180.0)
        .with::<container::padding>(EdgeInsets::all(4.0))
        .with::<container::scroll_direction>(ScrollDirectionStyle::Vertical);
    content_style.merge(style);
    view! {
        container() {
            popover(
                trigger: trigger,
                open: Some(*shown),
                on_open_change: |cx, next| commit(cx, next, open, own, on_open_change),
                placement: *placement,
                modal: true,
                z_index: *z_index,
            ) {
                container(
                    style: content_style.clone(),
                    flex_direction: FlexDirectionStyle::Column,
                    accessibility_role: AccessibilityRole::Menu,
                    shortcuts: crate::selection::close_menu_shortcuts(),
                    on_command: |cx, event| {
                        if event.command != crate::selection::CLOSE_MENU {
                            return EventResult::Ignored;
                        }
                        commit(cx, false, open, own, on_open_change);
                        EventResult::Consumed
                    },
                ) {
                    for (index, item) in items.iter().cloned().enumerate() {
                        container(
                    style: StyleOf::new()
                        .with::<container::padding>(EdgeInsets::symmetric(10.0, 7.0))
                        .with::<container::border_radius>(radius::SM)
                        .when_style(
                            WidgetStateMatcher::all(WidgetState::HOVERED),
                            StyleOf::<Container>::new().with::<container::background>(color::ACCENT),
                        )
                        .merged(&crate::layout::control_style(item.disabled))
                        .merged(item_style),
                    focus_handle: handles[*index].clone(),
                    shortcuts: crate::selection::selection_shortcuts()
                        .map(|(shortcut, command)| ShortcutBinding { shortcut, command })
                        .to_vec(),
                    on_command: |_cx, event, event_cx| {
                        if item.disabled {
                            return EventResult::Ignored;
                        }
                        let Some(target) = crate::selection::selection_target(&model.read(), *index, event.command) else {
                            return EventResult::Ignored;
                        };
                        handles.read()[target].request_focus(event_cx);
                        EventResult::Consumed
                    },
                    focusable: !item.disabled,
                    tab_index: if item.disabled { -1 } else { 0 },
                    accessibility_role: AccessibilityRole::MenuItem,
                    accessibility_label: item.label.clone(),
                    accessibility_disabled: item.disabled,
                    on_click: |cx| {
                        if item.disabled {
                            return EventResult::Ignored;
                        }
                        on_select.call(cx, *index);
                        commit(cx, false, open, own, on_open_change);
                        EventResult::Consumed
                    },
                ) {
                    text(item.label.clone())
                }
                .key(item.id.clone())
                    }
                }
            }
        }
    }
}

/// A menu opened by semantic context-menu events at a pointer or keyboard-requested
/// position.
///
/// `open` controls visibility or `default_open` seeds internal state. Enabled actions
/// notify `on_select` and request closure; keyboard navigation skips disabled items.
/// It takes focus when it opens, and Tab, Shift+Tab and Escape close it.
/// `item_style` customizes entries and `style` customizes the panel. The requested window
/// position is stored when a context-menu event arrives.
///
/// # Props
///
/// | Prop | Type | Default |
/// | --- | --- | --- |
/// | `trigger` | `ElementDesc` | **Required** |
/// | `items` | `Vec<MenuItem>` | **Required** |
/// | `open` | `Option<bool>` | `None` |
/// | `default_open` | `bool` | `false` |
/// | `on_open_change` | `Option<BoolChangeCallback>` | `None` |
/// | `on_select` | `Option<MenuSelectCallback>` | `None` |
/// | `z_index` | `i32` | `1700` |
/// | `style` | `StyleOf<Container>` | `StyleOf::new()` |
/// | `item_style` | `StyleOf<Container>` | `StyleOf::new()` |
///
/// # Example
///
/// ```rust
/// use xui_core::prelude::*;
/// use xui_components::*;
/// use xui_macros::component;
///
/// #[component]
/// fn example() {
///     view! { context_menu(trigger: view! { text("Right-click here") }, items: vec![MenuItem::new("copy", "Copy")]) }
/// }
/// ```
#[component]
#[defaults(
    open = None::<bool>,
    default_open = false,
    z_index = 1700,
    style = StyleOf::new(),
    item_style = StyleOf::new(),
)]
pub fn context_menu(
    trigger: &Children,
    #[source] items: &Vec<MenuItem>,
    #[source] open: &Option<bool>,
    default_open: &bool,
    on_open_change: &Callback<bool>,
    on_select: &Callback<usize>,
    z_index: &i32,
    style: &StyleOf<Container>,
    item_style: &StyleOf<Container>,
) {
    let handles: Vec<FocusHandle> = memo!((0..items.len()).map(|_| FocusHandle::new()).collect());
    let model: crate::SelectionModel =
        memo!(crate::SelectionModel::new(items.iter().map(|item| {
            crate::SelectionItem::new(item.id.clone(), item.label.clone(), item.disabled)
        })));
    let own: bool = state!(*default_open);
    let shown: bool = memo!(open.unwrap_or(*own));
    let position: Point = state!(Point::new(0.0, 0.0));
    let panel_style: StyleOf<Container> = memo!({
        let mut panel_style = overlay_panel_style()
            .with::<container::min_width>(180.0)
            .with::<container::padding>(EdgeInsets::all(4.0))
            .with::<container::scroll_direction>(ScrollDirectionStyle::Vertical);
        panel_style.merge(style);
        panel_style
    });
    view! {
        container(
            on_context_menu: |cx, event, event_cx| {
                let point = event
                    .position
                    .or_else(|| event.pointer.map(|pointer| pointer.coords.window))
                    .unwrap_or(event_cx.node_ref.world_origin);
                position.set(cx, point);
                commit(cx, true, open, own, on_open_change);
                EventResult::Consumed
            },
        ) {
            slot(trigger)
            if *shown {
                portal(
                    z_index: *z_index,
                    modal: true,
                    // Where it was asked for; flipped and kept inside the
                    // window when there is no room there.
                    anchor: AnchorPlacement::default().offset(0.0).at(*position),
                    on_dismiss: |cx, _reason| commit(cx, false, open, own, on_open_change),
                ) {
                        container(
                            style: panel_style.clone(),
                            flex_direction: FlexDirectionStyle::Column,
                            accessibility_role: AccessibilityRole::Menu,
                            on_click: |_cx| EventResult::Consumed,
                            shortcuts: crate::selection::close_menu_shortcuts(),
                            on_command: |cx, event| {
                                if event.command != crate::selection::CLOSE_MENU {
                                    return EventResult::Ignored;
                                }
                                commit(cx, false, open, own, on_open_change);
                                EventResult::Consumed
                            },
                        ) {
                            for (index, item) in items.iter().cloned().enumerate() {
                                container(
                    style: StyleOf::new()
                        .with::<container::padding>(EdgeInsets::symmetric(10.0, 7.0))
                        .with::<container::border_radius>(radius::SM)
                        .when_style(
                            WidgetStateMatcher::all(WidgetState::HOVERED),
                            StyleOf::<Container>::new().with::<container::background>(color::ACCENT),
                        )
                        .merged(&crate::layout::control_style(item.disabled))
                        .merged(item_style),
                    focus_handle: handles[*index].clone(),
                    shortcuts: crate::selection::selection_shortcuts()
                        .map(|(shortcut, command)| ShortcutBinding { shortcut, command })
                        .to_vec(),
                    on_command: |_cx, event, event_cx| {
                        if item.disabled {
                            return EventResult::Ignored;
                        }
                        let Some(target) = crate::selection::selection_target(&model.read(), *index, event.command) else {
                            return EventResult::Ignored;
                        };
                        handles.read()[target].request_focus(event_cx);
                        EventResult::Consumed
                    },
                    focusable: !item.disabled,
                    tab_index: if item.disabled { -1 } else { 0 },
                    accessibility_role: AccessibilityRole::MenuItem,
                    accessibility_label: item.label.clone(),
                    accessibility_disabled: item.disabled,
                    on_click: |cx| {
                        if item.disabled {
                            return EventResult::Ignored;
                        }
                        on_select.call(cx, *index);
                        commit(cx, false, open, own, on_open_change);
                        EventResult::Consumed
                    },
                ) {
                    text(item.label.clone())
                }
                .key(item.id.clone())
                            }
                        }
                }
            }
        }
    }
}

/// The accent emphasis of a transient message.
#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq)]
pub enum ToastTone {
    #[default]
    Neutral,
    Success,
    Warning,
    Danger,
}

/// The tier toasts are stacked in: over every other overlay, wherever the toast is
/// written -- in a dialog, in a popover -- and over dialogs opened later.
pub const TOASTS: OverlayTier = OverlayTier::new("xui.toasts", 4000);

/// A portal-mounted transient message with a semantic tone and live announcement.
///
/// `open` is caller-controlled; the component does not schedule automatic dismissal.
/// `tone` selects the message accent, `z_index` orders toasts among themselves (they
/// are all in the [`TOASTS`] tier), and `style` overrides the message box. `action`
/// adds a button that calls `on_action`. Only the message box takes pointer input:
/// around it, input goes to what is below.
///
/// # Props
///
/// | Prop | Type | Default |
/// | --- | --- | --- |
/// | `message` | `String` | **Required** |
/// | `open` | `bool` | `true` |
/// | `tone` | `ToastTone` | `ToastTone::Neutral` |
/// | `action` | `Option<String>` | `None` |
/// | `on_action` | `Callback<()>` | none |
/// | `z_index` | `i32` | `0` |
/// | `style` | `StyleOf<Container>` | `StyleOf::new()` |
///
/// # Example
///
/// ```rust
/// use xui_core::prelude::*;
/// use xui_components::*;
/// use xui_macros::component;
///
/// #[component]
/// fn example() {
///     view! { toast(message: "Saved", open: true) }
/// }
/// ```
#[component]
#[defaults(
    open = true,
    tone = ToastTone::Neutral,
    action = None::<String>,
    z_index = 0,
    style = StyleOf::new(),
)]
pub fn toast(
    #[source] message: &String,
    #[source] open: &bool,
    #[source] tone: &ToastTone,
    #[source] action: &Option<String>,
    on_action: &Callback<()>,
    z_index: &i32,
    style: &StyleOf<Container>,
) {
    let toast_style: StyleOf<Container> = memo!({
        let background: ColorStyle = match tone {
            ToastTone::Neutral => color::CARD.into(),
            ToastTone::Success => Color::hex("#166534").into(),
            ToastTone::Warning => Color::hex("#92400e").into(),
            ToastTone::Danger => Color::hex("#991b1b").into(),
        };
        let mut toast_style = StyleOf::new()
            .with::<container::max_width>(420.0)
            .with::<container::padding>(EdgeInsets::all(12.0))
            .with::<container::background>(background)
            .with::<container::border_radius>(radius::MD);
        toast_style.merge(style);
        toast_style
    });
    view! {
        container(accessibility_hidden: !*open) {
            if *open {
                portal(tier: TOASTS, z_index: *z_index, focus: OverlayFocus::Ignore) {
                    // Only places the toast: input around it goes below.
                    container(
                        hit_test: false,
                        style: StyleOf::new()
                            .with::<container::position>(PositionStyle::Absolute)
                            .with::<container::inset>(EdgeInsets::zero())
                            .with::<container::size>(Size::fill())
                            .with::<container::padding>(EdgeInsets::all(16.0))
                            .with::<container::align>(AlignStyle::End)
                            .with::<container::justify>(JustifyStyle::Start),
                    ) {
                        container(
                            style: toast_style.clone(),
                            flex_direction: FlexDirectionStyle::Row,
                            align: AlignStyle::Center,
                            gap: 12.0,
                            accessibility_live_region: AccessibilityLiveRegion::Polite,
                            accessibility_label: message.clone(),
                        ) {
                            text(message.clone())
                            if let Some(action) = action.clone() {
                                button(
                                    text: action.clone(),
                                    size: ButtonSize::Small,
                                    on_click: |cx| on_action.call(cx, ()),
                                )
                            }
                        }
                    }
                }
            }
        }
    }
}
