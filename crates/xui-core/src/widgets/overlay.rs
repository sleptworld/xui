//! The hosts the runtime puts overlays in. The overlay model itself is
//! [`crate::overlay`], kept by `UiRuntime`.

use xui_interface::{EdgeInsets, PositionStyle, Size};
use xui_macros::widget;

use crate::node::{Draft, WidgetT};

/// The host every overlay layer is mounted under: the last child of the root,
/// covering it, so overlays are laid out against the window and painted over
/// everything else. Only a marker: no props, no state; the order of its
/// children is the overlay model's paint order.
#[widget(style(box_size, position))]
#[props(derive(Debug, Clone, PartialEq))]
pub struct RootOverlayer {}

impl WidgetT for RootOverlayer {
    type State = ();

    fn create_state(_: &RootOverlayerProps) {}
}

/// What a portal's content is mounted in: the runtime's own host, so what the
/// overlay is does not hang on which hosts the content happens to have -- none
/// yet, several, or others than before.
///
/// It covers the window and is never hit itself: only content is.
pub(crate) fn overlay_layer() -> Draft<super::container::Container> {
    use super::container::container;
    container()
        .with::<container::position>(PositionStyle::Absolute)
        .with::<container::inset>(EdgeInsets::zero())
        .with::<container::size>(Size::fill())
        .with::<container::hit_test>(false)
}

/// The root overlayer, absolutely placed over the whole root.
pub(crate) fn root_overlayer() -> Draft<RootOverlayer> {
    Draft::new(RootOverlayerProps::builder().build())
        .key("__xui_root_overlayer")
        .with::<root_overlayer::position>(PositionStyle::Absolute)
        .with::<root_overlayer::inset>(EdgeInsets::zero())
        .with::<root_overlayer::size>(Size::fill())
}
