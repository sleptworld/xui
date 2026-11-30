//! A run of text.

// The text backend's layout input; `TextProps` is this widget's own props.
use xui_interface::TextProps as LayoutProps;
use xui_interface::{
    Bounds, ComputedStyle, ParagraphStyle, TextBackend, TextBoxStyle, TextContent,
    TextLayoutConstraints, TextLayoutInput, TextPaintProps, TextPaintStyle, TextRun, TextRuns,
};
use xui_macros::widget;

use super::props_hash;
use super::roles::{
    EnvDeps, PaintContent, PrepareOutcome, PreparePaint, PreparePaintCx, TextSource,
};
use crate::node::{Draft, WidgetInstance, WidgetT};
use crate::render::{PaintSink, TextPrimitive};
use crate::text::TextLayoutSlot;

/// Text, laid out and painted by the runtime's text backend in the style it
/// computes — so it selects typography, and no decoration: a text paints its
/// glyphs, not a box.
#[widget(
    style(
        box_size, margin, padding, position, display, typography, visibility, transform, effects,
        cursor
    ),
    behavior(
        focus,
        accessibility,
        shortcuts,
        motion,
        focus_binding,
        size_observation,
        events
    )
)]
#[props(derive(Debug, Clone, PartialEq))]
pub struct Text {
    /// What it says.
    #[default]
    #[dirty(LAYOUT_INPUT | PAINT_OUTPUT)]
    pub content: TextContent,
    /// Styles over byte ranges of `content`, on top of the computed style.
    /// Font overrides reshape the text; color and decoration only repaint it.
    #[default]
    #[dirty(LAYOUT_INPUT | PAINT_OUTPUT)]
    pub runs: TextRuns<TextRun>,
    /// How lines break and align.
    #[default]
    #[dirty(LAYOUT_INPUT | PAINT_OUTPUT)]
    pub paragraph: ParagraphStyle,
    /// How the text fits its box: overflow, line limit.
    #[default]
    #[dirty(LAYOUT_INPUT | PAINT_OUTPUT)]
    pub text_box: TextBoxStyle,
}

impl WidgetT for Text {
    type State = ();

    fn create_state(_: &TextProps) {}
}

pub fn text() -> Draft<Text> {
    Draft::new(TextProps::builder().build())
}

pub(super) fn apply_text_style(text_props: &mut LayoutProps, style: &ComputedStyle) {
    text_props.style.color = style.text.color;
    text_props.style.font_family = style.text.font_family.clone();
    text_props.style.font_size = style.text.font_size;
    text_props.style.font_weight = style.text.font_weight;
    text_props.style.font_style = style.text.font_style;
    text_props.style.line_height = style.text.line_height;
    text_props.style.letter_spacing = style.text.letter_spacing;
    text_props.style.decoration = style.text.decoration;
}

impl PaintContent for WidgetInstance<Text> {
    fn paint(
        &self,
        node_id: xui_interface::NodeId,
        rect: Bounds,
        style: &ComputedStyle,
        sink: &mut PaintSink,
    ) {
        // The paragraph was measured and wrapped inside the content box, so it
        // is painted there too; backends place glyphs at the bounds' origin.
        let padding = style.layout.padding;
        let content = Bounds::from_origin_size(
            xui_interface::Point::new(rect.x() + padding.left(), rect.y() + padding.top()),
            xui_interface::Size::new(
                (rect.width() - padding.left() - padding.right()).max(0.0),
                (rect.height() - padding.top() - padding.bottom()).max(0.0),
            ),
        );
        sink.text(TextPrimitive {
            node_id,
            bounds: content,
            unit: TextLayoutSlot::PRIMARY.into(),
            layout_revision: props_hash(&self.text_layout(style)),
            vertical_align: self.props.paragraph.vertical_align,
            paint: TextPaintProps::new(TextPaintStyle::from_computed(&style.text))
                .with_runs(self.props.runs.split(&style.text).1),
        });
    }
}

impl TextSource for WidgetInstance<Text> {
    fn text(&self) -> TextContent {
        self.props.content.clone()
    }

    fn text_layout(&self, style: &ComputedStyle) -> LayoutProps {
        let mut props = LayoutProps::new(self.props.content.clone());
        props.paragraph = self.props.paragraph.clone();
        props.text_box = self.props.text_box.clone();
        apply_text_style(&mut props, style);
        props.shape_runs = self.props.runs.split(&style.text).0;
        props
    }
}

impl PreparePaint for WidgetInstance<Text> {
    const ENV_DEPS: EnvDeps = EnvDeps::FONT_EPOCH;

    fn prepare_paint<T: TextBackend>(&mut self, cx: PreparePaintCx<'_, T>) -> PrepareOutcome {
        // Taffy measured the paragraph against the content box. Wrapping the
        // painted variant at the border-box width instead gave a padded
        // paragraph fewer, longer lines than its box was sized for.
        let padding = cx.style.layout.padding;
        let content_width = (cx.bounds.width() - padding.left() - padding.right()).max(0.0);
        let props = self.text_layout(cx.style);
        let input = TextLayoutInput::from_props(
            props,
            TextLayoutConstraints::max_width(content_width),
            cx.measurer.font_epoch(),
        );
        cx.measurer
            .activate_slot(cx.node_id, TextLayoutSlot::PRIMARY, input);
        PrepareOutcome::default()
    }
}
