pub mod cache;
mod sequence;

pub use cache::{
    ParagraphId, ParagraphInfo, ShaperState, TextCacheStats, TextDocumentId, TextHost,
    TextLayoutHandle,
};
use xui_interface::{Affinity, NodeId, Point, Rect, Size, TextBackend, TextPosition, TextRange};

/// Geometry queries supported by a resident shaped-text layout.
pub trait TextLayoutQuery {
    fn size(&self) -> Size<f32>;

    fn hit_test_point(&self, _point: Point) -> Option<TextPosition> {
        None
    }

    fn caret_rect(&self, _char_index: usize) -> Option<Rect> {
        None
    }

    fn selection_rects(&self, _range: TextRange) -> Vec<Rect> {
        Vec::new()
    }

    /// [`hit_test_point`](Self::hit_test_point) as a byte offset into the
    /// laid-out text, whatever unit the backend reports in.
    fn hit_test_byte(&self, _point: Point) -> Option<(usize, Affinity)> {
        None
    }

    /// The caret before byte `offset` of the laid-out text.
    fn caret_rect_at_byte(&self, _offset: usize, _affinity: Affinity) -> Option<Rect> {
        None
    }

    /// The lines' boxes, top to bottom, in layout coordinates.
    fn line_rects(&self) -> Vec<Rect> {
        Vec::new()
    }
}

/// Read access to virtual documents and their resident paragraph layouts,
/// handed to multi-paragraph document widgets via `EventContext::text_units`.
pub trait TextUnitLookup {
    fn paragraph_query(
        &self,
        owner: NodeId,
        document: TextDocumentId,
        paragraph: ParagraphId,
    ) -> Option<&dyn TextLayoutQuery>;
    fn document_len(&self, owner: NodeId, document: TextDocumentId) -> Option<usize>;
    fn document_height(&self, owner: NodeId, document: TextDocumentId) -> Option<f32>;
    fn paragraph_at(
        &self,
        owner: NodeId,
        document: TextDocumentId,
        index: usize,
    ) -> Option<ParagraphId>;
    fn paragraph_at_y(
        &self,
        owner: NodeId,
        document: TextDocumentId,
        y: f32,
    ) -> Option<ParagraphId>;
    fn paragraph_index(
        &self,
        owner: NodeId,
        document: TextDocumentId,
        paragraph: ParagraphId,
    ) -> Option<usize>;
    fn paragraph_top(
        &self,
        owner: NodeId,
        document: TextDocumentId,
        paragraph: ParagraphId,
    ) -> Option<f32>;
    fn paragraph_height(
        &self,
        owner: NodeId,
        document: TextDocumentId,
        paragraph: ParagraphId,
    ) -> Option<f32>;
}

impl<B: TextBackend> TextUnitLookup for TextHost<B> {
    fn paragraph_query(
        &self,
        owner: NodeId,
        document: TextDocumentId,
        paragraph: ParagraphId,
    ) -> Option<&dyn TextLayoutQuery> {
        self.query(self.active_paragraph(owner, document, paragraph)?)
    }

    fn document_len(&self, owner: NodeId, document: TextDocumentId) -> Option<usize> {
        TextHost::document_len(self, owner, document)
    }

    fn document_height(&self, owner: NodeId, document: TextDocumentId) -> Option<f32> {
        TextHost::document_height(self, owner, document)
    }

    fn paragraph_at(
        &self,
        owner: NodeId,
        document: TextDocumentId,
        index: usize,
    ) -> Option<ParagraphId> {
        TextHost::paragraph_at(self, owner, document, index).map(|info| info.id)
    }

    fn paragraph_at_y(
        &self,
        owner: NodeId,
        document: TextDocumentId,
        y: f32,
    ) -> Option<ParagraphId> {
        TextHost::paragraph_at_y(self, owner, document, y).map(|info| info.id)
    }

    fn paragraph_index(
        &self,
        owner: NodeId,
        document: TextDocumentId,
        paragraph: ParagraphId,
    ) -> Option<usize> {
        TextHost::paragraph_index(self, owner, document, paragraph)
    }

    fn paragraph_top(
        &self,
        owner: NodeId,
        document: TextDocumentId,
        paragraph: ParagraphId,
    ) -> Option<f32> {
        TextHost::paragraph_top(self, owner, document, paragraph)
    }

    fn paragraph_height(
        &self,
        owner: NodeId,
        document: TextDocumentId,
        paragraph: ParagraphId,
    ) -> Option<f32> {
        TextHost::paragraph(self, owner, document, paragraph).map(|info| info.height())
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use std::sync::{Arc, LazyLock};

    use xui_interface::{
        FontQuery, NoFonts, NoRasterizer, ParagraphLayout, Shaper, TextBackend, TextLayoutInput,
    };

    /// Lays every paragraph out empty, without fonts.
    pub(crate) struct ZeroTextBackend;

    static NO_FONTS: LazyLock<Arc<NoFonts<u32>>> = LazyLock::new(Arc::default);

    impl Shaper for ZeroTextBackend {
        type FontId = u32;
        type State = ();

        fn create_state(&mut self) -> Self::State {}

        fn layout_paragraph(
            &mut self,
            _state: &mut Self::State,
            _input: TextLayoutInput,
        ) -> ParagraphLayout<u32> {
            ParagraphLayout {
                lines: Vec::new(),
                runs: Vec::new(),
                glyphs: Vec::new(),
                clusters: Vec::new(),
            }
        }
    }

    impl TextBackend for ZeroTextBackend {
        type FontId = u32;
        type Fonts = NoFonts<u32>;
        type Shaper = Self;
        type Rasterizer = NoRasterizer<u32>;

        fn fonts(&self) -> &Arc<NoFonts<u32>> {
            &NO_FONTS
        }

        fn shaper(&mut self) -> &mut Self {
            self
        }

        fn rasterizer(&self) -> Option<&Arc<NoRasterizer<u32>>> {
            None
        }

        fn load_system_fonts(&mut self) {}

        fn load_font_bytes(&mut self, _bytes: Arc<[u8]>) -> Option<u32> {
            None
        }

        fn query(&mut self, _query: &FontQuery) -> Option<u32> {
            Some(0)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use slotmap::SlotMap;
    use xui_interface::{
        FontQuery, NoFonts, NoRasterizer, NodeId, NodeLifecycleEvent, ParagraphLayout,
        ParagraphStyle, Shaper, TextBackend, TextBoxStyle, TextLayoutConstraints, TextLayoutInput,
        TextStyle,
    };

    use super::*;

    struct CountingTextBackend {
        create_state_calls: usize,
        layout_calls: usize,
        lifecycle_calls: usize,
        fonts: Arc<NoFonts<u32>>,
    }

    impl CountingTextBackend {
        fn new() -> Self {
            Self {
                create_state_calls: 0,
                layout_calls: 0,
                lifecycle_calls: 0,
                fonts: Arc::default(),
            }
        }
    }

    #[derive(Default)]
    struct CountingParagraphState {
        layout_calls: usize,
    }

    impl Shaper for CountingTextBackend {
        type FontId = u32;
        type State = CountingParagraphState;

        fn create_state(&mut self) -> Self::State {
            self.create_state_calls += 1;
            CountingParagraphState::default()
        }

        fn layout_paragraph(
            &mut self,
            state: &mut Self::State,
            _input: TextLayoutInput,
        ) -> ParagraphLayout<u32> {
            self.layout_calls += 1;
            state.layout_calls += 1;
            ParagraphLayout {
                lines: Vec::new(),
                runs: Vec::new(),
                glyphs: Vec::new(),
                clusters: Vec::new(),
            }
        }

        fn handle_node_lifecycle(&mut self, _event: &NodeLifecycleEvent) {
            self.lifecycle_calls += 1;
        }
    }

    impl TextBackend for CountingTextBackend {
        type FontId = u32;
        type Fonts = NoFonts<u32>;
        type Shaper = Self;
        type Rasterizer = NoRasterizer<u32>;

        fn fonts(&self) -> &Arc<NoFonts<u32>> {
            &self.fonts
        }

        fn shaper(&mut self) -> &mut Self {
            self
        }

        fn rasterizer(&self) -> Option<&Arc<NoRasterizer<u32>>> {
            None
        }

        fn load_system_fonts(&mut self) {
            self.fonts.bump_epoch();
        }

        fn load_font_bytes(&mut self, _bytes: Arc<[u8]>) -> Option<u32> {
            self.fonts.bump_epoch();
            Some(0)
        }

        fn query(&mut self, _query: &FontQuery) -> Option<u32> {
            Some(0)
        }
    }

    fn text_input_for(
        content: &'static str,
        constraints: TextLayoutConstraints,
    ) -> TextLayoutInput {
        TextLayoutInput::new(
            content.into(),
            constraints,
            TextStyle::default().into(),
            ParagraphStyle::default(),
            TextBoxStyle::default(),
            0,
        )
    }

    fn input(constraints: TextLayoutConstraints) -> TextLayoutInput {
        text_input_for("tabs", constraints)
    }

    #[test]
    fn measurement_does_not_replace_the_active_variant() {
        let mut owners = SlotMap::<NodeId, ()>::with_key();
        let owner = owners.insert(());
        let mut host = TextHost::new(CountingTextBackend::new());

        let active = host.activate_primary(owner, input(TextLayoutConstraints::max_width(120.0)));
        assert_eq!(host.active_primary(owner), Some(active));

        host.measure_primary(owner, input(TextLayoutConstraints::MIN_SIZE));

        assert_eq!(host.backend().layout_calls, 2);
        // 1 scratch state at `TextHost::new` + 1 primary state for `owner`.
        assert_eq!(host.backend().create_state_calls, 2);
        assert_eq!(host.primary_state(owner).unwrap().layout_calls, 2);
        assert_eq!(host.active_primary(owner), Some(active));
    }

    /// Layout probes a paragraph under several constraints and then paints
    /// it at the last one: the paint reuses that layout, the paragraph keeps
    /// one layout in all, and probing again shapes nothing.
    #[test]
    fn probes_are_remembered_and_only_the_painted_layout_is_kept() {
        let mut owners = SlotMap::<NodeId, ()>::with_key();
        let owner = owners.insert(());
        let mut host = TextHost::new(CountingTextBackend::new());
        let probes = [
            TextLayoutConstraints::MIN_SIZE,
            TextLayoutConstraints::UNBOUNDED,
            TextLayoutConstraints::max_width(80.0),
        ];

        for constraints in probes {
            host.measure_primary(owner, input(constraints));
        }
        assert_eq!(host.backend().layout_calls, 3);

        host.activate_primary(owner, input(TextLayoutConstraints::max_width(80.0)));
        assert_eq!(
            host.backend().layout_calls,
            3,
            "painting shaped the final width again"
        );
        assert_eq!(host.stats().layouts, 1, "only the painted layout stays");

        for constraints in probes {
            host.measure_primary(owner, input(constraints));
        }
        assert_eq!(host.backend().layout_calls, 3, "a probe was shaped again");
    }

    /// A text input is measured and painted unbounded: one shaping.
    #[test]
    fn a_paragraph_painted_as_measured_is_shaped_once() {
        let mut owners = SlotMap::<NodeId, ()>::with_key();
        let owner = owners.insert(());
        let mut host = TextHost::new(CountingTextBackend::new());

        host.measure_primary(owner, input(TextLayoutConstraints::UNBOUNDED));
        host.activate_primary(owner, input(TextLayoutConstraints::UNBOUNDED));
        assert_eq!(host.backend().layout_calls, 1);
        assert_eq!(host.stats().layouts, 1);
    }

    #[test]
    fn new_content_drops_the_variants_of_the_old_but_not_the_active_one() {
        let mut owners = SlotMap::<NodeId, ()>::with_key();
        let owner = owners.insert(());
        let mut host = TextHost::new(CountingTextBackend::new());
        let other = |constraints| text_input_for("other", constraints);

        let active = host.activate_primary(owner, input(TextLayoutConstraints::max_width(120.0)));
        host.measure_primary(owner, input(TextLayoutConstraints::UNBOUNDED));
        host.measure_primary(owner, input(TextLayoutConstraints::UNBOUNDED));
        assert_eq!(host.backend().layout_calls, 2, "a measured variant is kept");

        host.measure_primary(owner, other(TextLayoutConstraints::UNBOUNDED));
        assert_eq!(host.backend().layout_calls, 3);
        assert_eq!(
            host.active_primary(owner),
            Some(active),
            "the variant on screen went with the old content"
        );

        host.measure_primary(owner, input(TextLayoutConstraints::UNBOUNDED));
        assert_eq!(
            host.backend().layout_calls,
            4,
            "a variant of the old content outlived the new content"
        );
    }

    #[test]
    fn identical_text_across_owners_and_reordered_paints_shares_one_layout() {
        let mut owners = SlotMap::<NodeId, ()>::with_key();
        let (first_btn, second_btn, canvas) =
            (owners.insert(()), owners.insert(()), owners.insert(()));
        let mut host = TextHost::new(CountingTextBackend::new());

        let h1 = host.activate_primary(
            first_btn,
            text_input_for("OK", TextLayoutConstraints::UNBOUNDED),
        );
        let h2 = host.activate_primary(
            second_btn,
            text_input_for("OK", TextLayoutConstraints::UNBOUNDED),
        );
        assert_eq!(h1, h2, "identical paragraphs share one handle");
        assert_eq!(host.backend().layout_calls, 1);

        // Free-form paint labels in arbitrary order hit the same pool without
        // allocating per-label shaper state.
        let before_states = host.backend().create_state_calls;
        let a = host.shape_paint(text_input_for("10", TextLayoutConstraints::UNBOUNDED));
        let b = host.shape_paint(text_input_for("20", TextLayoutConstraints::UNBOUNDED));
        host.set_painted_handles(canvas, [a, b]);
        assert_eq!(host.backend().create_state_calls, before_states);
        assert_eq!(host.backend().layout_calls, 3);

        // Reversed order (e.g. chart pan / gutter scroll): 100% cache hit.
        let b2 = host.shape_paint(text_input_for("20", TextLayoutConstraints::UNBOUNDED));
        let a2 = host.shape_paint(text_input_for("10", TextLayoutConstraints::UNBOUNDED));
        assert_eq!((a, b), (a2, b2));
        assert_eq!(host.backend().layout_calls, 3);

        // Removing `first_btn` leaves the shared `"OK"` layout alive for `second_btn`.
        host.handle_node_lifecycle(&NodeLifecycleEvent::Removed(first_btn));
        assert!(host.contains(h2));
        host.handle_node_lifecycle(&NodeLifecycleEvent::Removed(second_btn));
        assert!(!host.contains(h2));
    }

    #[test]
    fn removing_an_owner_releases_its_primary_painted_and_document_layouts() {
        let mut owners = SlotMap::<NodeId, ()>::with_key();
        let (gone, kept) = (owners.insert(()), owners.insert(()));
        let mut host = TextHost::new(CountingTextBackend::new());

        let gone_primary = host.activate_primary(
            gone,
            text_input_for("gone-primary", TextLayoutConstraints::UNBOUNDED),
        );
        let gone_painted = host.shape_paint(text_input_for(
            "gone-label",
            TextLayoutConstraints::UNBOUNDED,
        ));
        host.set_painted_handles(gone, [gone_painted]);

        let kept_primary = host.activate_primary(
            kept,
            text_input_for("kept-primary", TextLayoutConstraints::UNBOUNDED),
        );
        let range = xui_interface::TextRange::new(
            xui_interface::TextOffset::char_offset(0),
            xui_interface::TextOffset::char_offset(4),
        );
        let gone_doc = host.create_document(gone);
        let gone_para = host
            .insert_paragraph(gone, gone_doc, 0, range, 0, 0, 10.0)
            .unwrap()
            .id;
        let gone_para_handle = host
            .activate_paragraph(
                gone,
                gone_doc,
                gone_para,
                text_input_for("gone-doc", TextLayoutConstraints::UNBOUNDED),
            )
            .unwrap();

        let kept_doc = host.create_document(kept);
        let kept_para = host
            .insert_paragraph(kept, kept_doc, 0, range, 0, 0, 10.0)
            .unwrap()
            .id;

        host.handle_node_lifecycle(&NodeLifecycleEvent::Removed(gone));

        assert!(!host.contains(gone_primary));
        assert!(!host.contains(gone_painted));
        assert!(!host.contains(gone_para_handle));
        assert_eq!(host.active_primary(kept), Some(kept_primary));
        assert!(host.paragraph(kept, kept_doc, kept_para).is_some());
    }

    #[test]
    fn shaper_state_lives_for_the_primary_paragraph() {
        let mut owners = SlotMap::<NodeId, ()>::with_key();
        let owner = owners.insert(());
        let mut host = TextHost::new(CountingTextBackend::new());

        host.measure_primary(owner, input(TextLayoutConstraints::UNBOUNDED));
        host.measure_primary(owner, input(TextLayoutConstraints::max_width(80.0)));
        // 1 scratch state + 1 primary state.
        assert_eq!(host.backend().create_state_calls, 2);

        host.invalidate_primary(owner);
        host.activate_primary(owner, input(TextLayoutConstraints::max_width(40.0)));
        assert_eq!(host.backend().create_state_calls, 2);
        assert_eq!(host.primary_state(owner).unwrap().layout_calls, 3);
    }
}
