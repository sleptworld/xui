use std::{
    cell::Cell,
    hash::{BuildHasher, Hash, Hasher},
    mem::{size_of, size_of_val},
    ops::Range,
    sync::Arc,
};

use quick_cache::{Lifecycle, Weighter, unsync::Cache as QuickCache};
use rustc_hash::{FxBuildHasher, FxHashMap};
use slotmap::{SlotMap, new_key_type};
use smallvec::SmallVec;
use xui_interface::{
    Affinity, FontCollection, NodeId, NodeLifecycleEvent, ParagraphLayout, ParagraphMetrics, Point,
    Rect, Shaper, Size, TextBackend, TextLayoutConstraints, TextLayoutInput, TextLayoutKey,
    TextOffset, TextOffsetUnit, TextPosition, TextRange,
};

use super::TextLayoutQuery;
use super::sequence::HeightSequence;

new_key_type! {
    /// Stable handle of one shaped layout result in [`TextHost`].
    pub struct TextLayoutHandle;

    /// Owner-local document identity.
    pub struct TextDocumentId;

    /// Document-local paragraph identity.
    pub struct ParagraphId;
}

/// Paragraph state of `B`'s shaper.
pub type ShaperState<B> = <<B as TextBackend>::Shaper as Shaper>::State;

const DEFAULT_ESTIMATED_LAYOUTS: usize = 128;
const DEFAULT_MAX_LAYOUT_BYTES: u64 = 32 * 1024 * 1024;
/// How many width measurements a probed unit remembers without a glyph layout.
const MEASURED_PER_UNIT: usize = 4;

/// Metadata kept for a virtual-document paragraph independently of shaped layouts.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParagraphInfo {
    pub id: ParagraphId,
    pub source_range: TextRange,
    pub text_revision: u64,
    pub style_revision: u64,
    pub estimated_height: f32,
    pub measured_height: Option<f32>,
}

impl ParagraphInfo {
    pub fn height(self) -> f32 {
        self.measured_height.unwrap_or(self.estimated_height)
    }
}

/// A text backend plus globally content-addressed, memory-bounded layout
/// results and per-node residency pinning.
///
/// Shaped [`ParagraphLayout`]s are pure values of `(TextLayoutInput, font_epoch)`:
/// identical labels across widgets, canvas layers, or scrolled gutter lines
/// share a single [`TextLayoutHandle`] and `Arc<ParagraphLayout>`. Only
/// layout-probed paragraphs (a node's single primary text or virtual-document
/// paragraphs) carry their own persistent [`Shaper::State`] across width probes;
/// post-layout paint text (`Canvas`, `TextSurface` gutter/hint) shapes through
/// one shared scratch state on cache miss.
pub struct TextHost<B: TextBackend> {
    backend: B,
    scratch_state: ShaperState<B>,
    entries: SlotMap<TextLayoutHandle, LayoutEntry<B>>,
    residency: GlobalLayoutCache,
    owners: FxHashMap<NodeId, OwnerCache<ShaperState<B>>>,
    access_epoch: Cell<u64>,
}

impl<B: TextBackend> TextHost<B> {
    pub fn new(backend: B) -> Self {
        Self::with_limits(backend, DEFAULT_ESTIMATED_LAYOUTS, DEFAULT_MAX_LAYOUT_BYTES)
    }

    pub fn with_limits(mut backend: B, estimated_layouts: usize, max_layout_bytes: u64) -> Self {
        let scratch_state = backend.shaper().create_state();
        Self {
            backend,
            scratch_state,
            entries: SlotMap::with_key(),
            residency: QuickCache::with(
                estimated_layouts.max(1),
                max_layout_bytes.max(1),
                LayoutWeighter,
                FxBuildHasher,
                LayoutLifecycle,
            ),
            owners: FxHashMap::default(),
            access_epoch: Cell::new(0),
        }
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }

    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    /// The backend's [`FontCollection::epoch`]: layouts shaped under another
    /// epoch may resolve fonts differently.
    pub fn font_epoch(&self) -> u64 {
        self.backend.fonts().epoch()
    }

    pub fn layout(&self, handle: TextLayoutHandle) -> Option<Arc<ParagraphLayout<B::FontId>>> {
        let entry = self.resident_entry(handle)?;
        Some(entry.layout.clone())
    }

    pub fn query(&self, handle: TextLayoutHandle) -> Option<&dyn TextLayoutQuery> {
        self.resident_entry(handle)
            .map(|entry| entry as &dyn TextLayoutQuery)
    }

    pub fn contains(&self, handle: TextLayoutHandle) -> bool {
        self.resident_entry(handle).is_some()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn clear(&mut self) {
        self.owners.clear();
        self.residency.clear();
        self.entries.clear();
        self.access_epoch.set(0);
    }

    // -------------------------------------------------------------------------
    // Primary single-paragraph host API (`<text>`, `<text_input>`)
    // -------------------------------------------------------------------------

    pub fn active_primary(&self, owner: NodeId) -> Option<TextLayoutHandle> {
        let (_, handle) = self.owners.get(&owner)?.primary.as_ref()?.active?;
        self.contains(handle).then_some(handle)
    }

    pub fn primary_state(&self, owner: NodeId) -> Option<&ShaperState<B>> {
        Some(&self.owners.get(&owner)?.primary.as_ref()?.state)
    }

    /// Measures `owner`'s primary paragraph without changing its active paint
    /// layout.
    pub fn measure_primary(&mut self, owner: NodeId, input: TextLayoutInput) -> Size<f32> {
        self.measure_primary_metrics(owner, input).size
    }

    pub(crate) fn measure_primary_metrics(
        &mut self,
        owner: NodeId,
        input: TextLayoutInput,
    ) -> ParagraphMetrics {
        self.ensure_primary(owner);
        self.measure_primary_inner(owner, input, true)
    }

    /// Measures `owner`'s primary paragraph under an intrinsic probe (min- or
    /// max-content): remembers the metrics without retaining a glyph layout.
    pub(crate) fn probe_primary_metrics(
        &mut self,
        owner: NodeId,
        input: TextLayoutInput,
    ) -> ParagraphMetrics {
        self.ensure_primary(owner);
        self.measure_primary_inner(owner, input, false)
    }

    /// Returns a cached layout for `owner`'s primary paragraph, or shapes and
    /// pins it as the active paint layout.
    pub fn activate_primary(&mut self, owner: NodeId, input: TextLayoutInput) -> TextLayoutHandle {
        self.ensure_primary(owner);
        let key = layout_key_for_input(&input);

        if let Some((active_key, active_handle)) = self
            .owners
            .get(&owner)
            .and_then(|o| o.primary.as_ref()?.active)
            && active_key == key
            && self.entry_matches_input(active_handle, &input)
        {
            return active_handle;
        }

        let handle = if let Some(existing) = self.find_global(&key, &input) {
            assert!(self.pin(existing), "found resident layout must be pinnable");
            existing
        } else {
            let (layout, cost) = {
                let unit = self
                    .owners
                    .get_mut(&owner)
                    .and_then(|o| o.primary.as_mut())
                    .expect("primary unit ensured");
                let layout = Arc::new(lay_out(self.backend.shaper(), &mut unit.state, &input));
                let cost = Self::estimated_memory_cost(&layout, &unit.state);
                (layout, cost)
            };
            self.insert_global(key, layout, input, cost, true)
                .expect("a pinned text layout must be admitted to the cache")
        };

        let (old_staged, old_active) = {
            let unit = self
                .owners
                .get_mut(&owner)
                .and_then(|o| o.primary.as_mut())
                .expect("primary unit ensured");
            (unit.staged.take(), unit.active.replace((key, handle)))
        };
        if let Some((_, staged)) = old_staged
            && staged != handle
        {
            self.remove_if_unpinned(staged);
        }
        if let Some((_, previous)) = old_active {
            if previous != handle {
                self.unpin(previous);
                self.remove_if_unpinned(previous);
            } else {
                // Balanced against the pin acquired above.
                self.unpin(previous);
            }
        }
        handle
    }

    /// Drops `owner`'s cached primary variants while keeping its persistent
    /// shaper state intact.
    pub fn invalidate_primary(&mut self, owner: NodeId) -> bool {
        let Some((active, staged)) = self
            .owners
            .get_mut(&owner)
            .and_then(|cache| cache.primary.as_mut())
            .map(|unit| {
                unit.measured.clear();
                (unit.active.take(), unit.staged.take())
            })
        else {
            return false;
        };
        let mut removed = false;
        if let Some((_, handle)) = staged {
            removed |= self.remove_if_unpinned(handle);
        }
        if let Some((_, handle)) = active {
            self.unpin(handle);
            removed |= self.remove_if_unpinned(handle);
        }
        removed
    }

    pub fn remove_primary(&mut self, owner: NodeId) -> bool {
        let Some(unit) = self
            .owners
            .get_mut(&owner)
            .and_then(|cache| cache.primary.take())
        else {
            return false;
        };
        self.release_paragraph_unit(unit);
        self.remove_owner_if_empty(owner);
        true
    }

    fn ensure_primary(&mut self, owner: NodeId) {
        let has_primary = self
            .owners
            .get(&owner)
            .is_some_and(|cache| cache.primary.is_some());
        if !has_primary {
            let state = self.backend.shaper().create_state();
            self.owners.entry(owner).or_default().primary = Some(ParagraphUnit::new(state));
        }
    }

    fn measure_primary_inner(
        &mut self,
        owner: NodeId,
        input: TextLayoutInput,
        keep_layout: bool,
    ) -> ParagraphMetrics {
        let key = layout_key_for_input(&input);
        if let Some(metrics) = self
            .owners
            .get(&owner)
            .and_then(|o| o.primary.as_ref())
            .and_then(|unit| unit.find_measured(&key))
        {
            return metrics;
        }

        if let Some(handle) = self.find_global(&key, &input)
            && let Some(layout) = self.layout(handle)
        {
            let metrics = layout.metrics();
            let dropped_staged = self
                .owners
                .get_mut(&owner)
                .and_then(|o| o.primary.as_mut())
                .and_then(|unit| unit.remember_measurement(key, metrics));
            if let Some(stale) = dropped_staged {
                self.remove_if_unpinned(stale);
            }
            return metrics;
        }

        if !keep_layout {
            let (metrics, dropped_staged) = {
                let unit = self
                    .owners
                    .get_mut(&owner)
                    .and_then(|o| o.primary.as_mut())
                    .expect("primary unit ensured");
                let metrics = if input.grid.is_some() {
                    lay_out(self.backend.shaper(), &mut unit.state, &input).metrics()
                } else {
                    self.backend
                        .shaper()
                        .measure_paragraph(&mut unit.state, input)
                };
                let dropped = unit.remember_measurement(key, metrics);
                (metrics, dropped)
            };
            if let Some(stale) = dropped_staged {
                self.remove_if_unpinned(stale);
            }
            return metrics;
        }

        let (layout, metrics, cost) = {
            let unit = self
                .owners
                .get_mut(&owner)
                .and_then(|o| o.primary.as_mut())
                .expect("primary unit ensured");
            let layout = Arc::new(lay_out(self.backend.shaper(), &mut unit.state, &input));
            let metrics = layout.metrics();
            let cost = Self::estimated_memory_cost(&layout, &unit.state);
            (layout, metrics, cost)
        };
        let new_handle = self.insert_global(key, layout, input, cost, false);
        let (dropped_on_content, prev_staged) = {
            let unit = self
                .owners
                .get_mut(&owner)
                .and_then(|o| o.primary.as_mut())
                .expect("primary unit ensured");
            let dropped = unit.remember_measurement(key, metrics);
            let prev = match new_handle {
                Some(h) => unit.staged.replace((key, h)).map(|(_, old)| old),
                None => None,
            };
            (dropped, prev)
        };
        if let Some(stale) = dropped_on_content {
            self.remove_if_unpinned(stale);
        }
        if let Some(old) = prev_staged
            && Some(old) != new_handle
        {
            self.remove_if_unpinned(old);
        }
        metrics
    }

    // -------------------------------------------------------------------------
    // Free-form content-addressed paint-time text API (`Canvas`, `TextSurface`)
    // -------------------------------------------------------------------------

    /// Returns a globally cached layout matching `input`, or shapes it once
    /// into the content-addressed pool.
    ///
    /// Pair with [`Self::set_painted_handles`] on the owning node so every
    /// handle painted in the current frame remains pinned against LRU eviction.
    pub fn shape_paint(&mut self, input: TextLayoutInput) -> TextLayoutHandle {
        self.measure_paint(input).0
    }

    /// Content-addressed [`Self::shape_paint`] also returning the paragraph's
    /// layout metrics.
    pub fn measure_paint(
        &mut self,
        input: TextLayoutInput,
    ) -> (TextLayoutHandle, ParagraphMetrics) {
        let key = layout_key_for_input(&input);
        if let Some(handle) = self.find_global(&key, &input)
            && let Some(layout) = self.layout(handle)
        {
            return (handle, layout.metrics());
        }
        let layout = Arc::new(lay_out(
            self.backend.shaper(),
            &mut self.scratch_state,
            &input,
        ));
        let metrics = layout.metrics();
        // Exclude `scratch_state` from per-entry cost since one scratch buffer
        // is shared across every free-form paint layout.
        let cost = Self::estimated_layout_bytes(&layout);
        // Insert pinned briefly only if needed; `insert_global(..., true)` +
        // `unpin` guarantees admission even if a single giant paragraph exceeds
        // soft capacity, while leaving `pin_count == 0` until an owner pins it.
        let handle = self
            .insert_global(key, layout, input, cost, true)
            .expect("admitted layout");
        self.unpin(handle);
        (handle, metrics)
    }

    /// Replaces the set of paint-time [`TextLayoutHandle`]s `owner` pins for
    /// the current frame.
    ///
    /// New handles are pinned before old ones are unpinned so unchanged labels
    /// (regardless of emission order or canvas layer) stay continuously pinned;
    /// dropped labels return to `pin_count == 0` and remain warm in the bounded
    /// global LRU.
    pub fn set_painted_handles(
        &mut self,
        owner: NodeId,
        handles: impl IntoIterator<Item = TextLayoutHandle>,
    ) {
        let mut next = Vec::new();
        for handle in handles {
            if self.pin(handle) {
                next.push(handle);
            }
        }
        let previous = if next.is_empty() {
            self.owners
                .get_mut(&owner)
                .map(|cache| std::mem::take(&mut cache.painted))
                .unwrap_or_default()
        } else {
            std::mem::replace(&mut self.owners.entry(owner).or_default().painted, next)
        };
        for old in previous {
            self.unpin(old);
        }
        self.remove_owner_if_empty(owner);
    }

    pub fn painted_handles(&self, owner: NodeId) -> &[TextLayoutHandle] {
        self.owners
            .get(&owner)
            .map_or(&[], |cache| cache.painted.as_slice())
    }

    // -------------------------------------------------------------------------
    // Residency & lifecycle
    // -------------------------------------------------------------------------

    pub fn pin(&mut self, handle: TextLayoutHandle) -> bool {
        let Some(cache_key) = self.entries.get(handle).map(|entry| entry.cache_key) else {
            return false;
        };
        let Some(mut residency) = self.residency.get_mut(&cache_key) else {
            return false;
        };
        if residency.handle != handle {
            return false;
        }
        residency.pin_count = residency
            .pin_count
            .checked_add(1)
            .expect("text layout pin count overflowed");
        true
    }

    pub fn unpin(&mut self, handle: TextLayoutHandle) -> bool {
        let Some(cache_key) = self.entries.get(handle).map(|entry| entry.cache_key) else {
            return false;
        };
        let Some(mut residency) = self.residency.get_mut(&cache_key) else {
            return false;
        };
        if residency.handle != handle || residency.pin_count == 0 {
            return false;
        }
        residency.pin_count -= 1;
        true
    }

    pub fn remove(&mut self, handle: TextLayoutHandle) -> bool {
        let Some(cache_key) = self.entries.get(handle).map(|entry| entry.cache_key) else {
            return false;
        };
        self.residency.remove(&cache_key);
        self.entries.remove(handle).is_some()
    }

    fn remove_if_unpinned(&mut self, handle: TextLayoutHandle) -> bool {
        if self.handle_is_pinned(handle) {
            return false;
        }
        self.remove(handle)
    }

    pub fn remove_owner(&mut self, owner: NodeId) -> usize {
        let Some(cache) = self.owners.remove(&owner) else {
            return 0;
        };
        let mut removed = 0;
        if let Some(primary) = cache.primary {
            removed += usize::from(self.release_paragraph_unit(primary));
        }
        for handle in cache.painted {
            self.unpin(handle);
            removed += usize::from(self.remove_if_unpinned(handle));
        }
        for (_, document) in cache.documents {
            for (_, paragraph) in document.paragraphs {
                removed += usize::from(self.release_paragraph_unit(paragraph.unit));
            }
        }
        removed
    }

    fn release_paragraph_unit(&mut self, unit: ParagraphUnit<ShaperState<B>>) -> bool {
        let mut removed = false;
        if let Some((_, staged)) = unit.staged {
            removed |= self.remove_if_unpinned(staged);
        }
        if let Some((_, active)) = unit.active {
            self.unpin(active);
            removed |= self.remove_if_unpinned(active);
        }
        removed
    }

    // -------------------------------------------------------------------------
    // Virtualized documents (`TextSurface`)
    // -------------------------------------------------------------------------

    pub fn create_document(&mut self, owner: NodeId) -> TextDocumentId {
        self.owners
            .entry(owner)
            .or_default()
            .documents
            .insert(DocumentCache::default())
    }

    pub fn remove_document(&mut self, owner: NodeId, document: TextDocumentId) -> usize {
        let Some(document_cache) = self
            .owners
            .get_mut(&owner)
            .and_then(|cache| cache.documents.remove(document))
        else {
            return 0;
        };
        let mut removed = 0;
        for (_, paragraph) in document_cache.paragraphs {
            removed += usize::from(self.release_paragraph_unit(paragraph.unit));
        }
        self.remove_owner_if_empty(owner);
        removed
    }

    /// Drops every shaped paragraph in a document while keeping its paragraph
    /// ids, ordering, revisions, and height estimates intact.
    pub fn invalidate_document(&mut self, owner: NodeId, document: TextDocumentId) -> usize {
        let Some(handles) = self
            .owners
            .get_mut(&owner)
            .and_then(|cache| cache.documents.get_mut(document))
            .map(|doc| {
                let mut pairs = Vec::new();
                for (_, record) in &mut doc.paragraphs {
                    record.unit.measured.clear();
                    pairs.push((record.unit.active.take(), record.unit.staged.take()));
                }
                pairs
            })
        else {
            return 0;
        };
        let mut removed = 0;
        for (active, staged) in handles {
            if let Some((_, h)) = staged {
                removed += usize::from(self.remove_if_unpinned(h));
            }
            if let Some((_, h)) = active {
                self.unpin(h);
                removed += usize::from(self.remove_if_unpinned(h));
            }
        }
        removed
    }

    pub fn insert_paragraph(
        &mut self,
        owner: NodeId,
        document: TextDocumentId,
        index: usize,
        source_range: TextRange,
        text_revision: u64,
        style_revision: u64,
        estimated_height: f32,
    ) -> Option<ParagraphInfo> {
        self.owners.get(&owner)?.documents.get(document)?;
        let state = self.backend.shaper().create_state();
        let document_cache = self.owners.get_mut(&owner)?.documents.get_mut(document)?;
        let height = sanitize_height(estimated_height);
        let paragraph = document_cache.paragraphs.insert(ParagraphRecord {
            source_range,
            unit: ParagraphUnit::new(state),
            text_revision,
            style_revision,
            estimated_height: height,
            measured_height: None,
        });
        document_cache.sequence.insert(index, paragraph, height);
        document_cache.clamp_visible_range();
        self.paragraph(owner, document, paragraph)
    }

    pub fn remove_paragraph(
        &mut self,
        owner: NodeId,
        document: TextDocumentId,
        paragraph: ParagraphId,
    ) -> usize {
        let Some(record) = self
            .owners
            .get_mut(&owner)
            .and_then(|cache| cache.documents.get_mut(document))
            .and_then(|document| {
                let record = document.paragraphs.remove(paragraph)?;
                document.sequence.remove(paragraph);
                document.clamp_visible_range();
                Some(record)
            })
        else {
            return 0;
        };
        usize::from(self.release_paragraph_unit(record.unit))
    }

    /// Returns a cached layout for a document paragraph, or shapes and pins it
    /// as active. `None` when the paragraph is not in the document.
    pub fn activate_paragraph(
        &mut self,
        owner: NodeId,
        document: TextDocumentId,
        paragraph: ParagraphId,
        input: TextLayoutInput,
    ) -> Option<TextLayoutHandle> {
        self.owners
            .get(&owner)?
            .documents
            .get(document)?
            .paragraphs
            .get(paragraph)?;

        let key = layout_key_for_input(&input);
        if let Some((active_key, active_handle)) = self.owners.get(&owner).and_then(|o| {
            o.documents
                .get(document)?
                .paragraphs
                .get(paragraph)?
                .unit
                .active
        }) && active_key == key
            && self.entry_matches_input(active_handle, &input)
        {
            return Some(active_handle);
        }

        let handle = if let Some(existing) = self.find_global(&key, &input) {
            assert!(self.pin(existing), "found resident layout must be pinnable");
            existing
        } else {
            let (layout, cost) = {
                let record = self
                    .owners
                    .get_mut(&owner)?
                    .documents
                    .get_mut(document)?
                    .paragraphs
                    .get_mut(paragraph)?;
                let layout = Arc::new(lay_out(
                    self.backend.shaper(),
                    &mut record.unit.state,
                    &input,
                ));
                let cost = Self::estimated_memory_cost(&layout, &record.unit.state);
                (layout, cost)
            };
            self.insert_global(key, layout, input, cost, true)?
        };

        let (old_staged, old_active) = {
            let record = self
                .owners
                .get_mut(&owner)?
                .documents
                .get_mut(document)?
                .paragraphs
                .get_mut(paragraph)?;
            (
                record.unit.staged.take(),
                record.unit.active.replace((key, handle)),
            )
        };
        if let Some((_, staged)) = old_staged
            && staged != handle
        {
            self.remove_if_unpinned(staged);
        }
        if let Some((old_key, previous)) = old_active {
            if previous != handle {
                self.unpin(previous);
                if !same_content(&old_key, &key) {
                    self.remove_if_unpinned(previous);
                }
            } else {
                self.unpin(previous);
            }
        }
        Some(handle)
    }

    pub fn active_paragraph(
        &self,
        owner: NodeId,
        document: TextDocumentId,
        paragraph: ParagraphId,
    ) -> Option<TextLayoutHandle> {
        let (_, handle) = self
            .owners
            .get(&owner)?
            .documents
            .get(document)?
            .paragraphs
            .get(paragraph)?
            .unit
            .active?;
        self.contains(handle).then_some(handle)
    }

    /// Unpins `paragraph`'s active layout once it scrolls out of view, leaving
    /// the shaped entry warm in the global LRU until capacity evicts it.
    pub fn deactivate_paragraph(
        &mut self,
        owner: NodeId,
        document: TextDocumentId,
        paragraph: ParagraphId,
    ) -> Option<TextLayoutHandle> {
        let (_, handle) = self
            .owners
            .get_mut(&owner)?
            .documents
            .get_mut(document)?
            .paragraphs
            .get_mut(paragraph)?
            .unit
            .active
            .take()?;
        self.unpin(handle);
        Some(handle)
    }

    pub fn paragraph(
        &self,
        owner: NodeId,
        document: TextDocumentId,
        paragraph: ParagraphId,
    ) -> Option<ParagraphInfo> {
        let document = self.owners.get(&owner)?.documents.get(document)?;
        let record = document.paragraphs.get(paragraph)?;
        Some(record.info(paragraph))
    }

    pub fn paragraph_at(
        &self,
        owner: NodeId,
        document: TextDocumentId,
        index: usize,
    ) -> Option<ParagraphInfo> {
        let document = self.owners.get(&owner)?.documents.get(document)?;
        let paragraph = document.sequence.at(index)?;
        Some(document.paragraphs.get(paragraph)?.info(paragraph))
    }

    pub fn document_len(&self, owner: NodeId, document: TextDocumentId) -> Option<usize> {
        Some(
            self.owners
                .get(&owner)?
                .documents
                .get(document)?
                .sequence
                .len(),
        )
    }

    pub fn document_height(&self, owner: NodeId, document: TextDocumentId) -> Option<f32> {
        let document = self.owners.get(&owner)?.documents.get(document)?;
        Some(document.sequence.total())
    }

    pub fn paragraph_top(
        &self,
        owner: NodeId,
        document: TextDocumentId,
        paragraph: ParagraphId,
    ) -> Option<f32> {
        let document = self.owners.get(&owner)?.documents.get(document)?;
        document.sequence.top_of(paragraph)
    }

    /// Where `paragraph` is in its document's order.
    pub fn paragraph_index(
        &self,
        owner: NodeId,
        document: TextDocumentId,
        paragraph: ParagraphId,
    ) -> Option<usize> {
        let document = self.owners.get(&owner)?.documents.get(document)?;
        document.sequence.index_of(paragraph)
    }

    /// The paragraphs at `range` of the document's order, in order.
    pub fn paragraphs_in(
        &self,
        owner: NodeId,
        document: TextDocumentId,
        range: Range<usize>,
    ) -> Vec<ParagraphId> {
        self.owners
            .get(&owner)
            .and_then(|cache| cache.documents.get(document))
            .map_or_else(Vec::new, |document| document.sequence.keys(range))
    }

    pub fn paragraph_at_y(
        &self,
        owner: NodeId,
        document: TextDocumentId,
        y: f32,
    ) -> Option<ParagraphInfo> {
        let document = self.owners.get(&owner)?.documents.get(document)?;
        let paragraph = document.sequence.at_y(y)?;
        Some(document.paragraphs.get(paragraph)?.info(paragraph))
    }

    pub fn update_paragraph_height(
        &mut self,
        owner: NodeId,
        document: TextDocumentId,
        paragraph: ParagraphId,
        measured_height: Option<f32>,
    ) -> bool {
        let Some(document) = self
            .owners
            .get_mut(&owner)
            .and_then(|cache| cache.documents.get_mut(document))
        else {
            return false;
        };
        let Some(record) = document.paragraphs.get_mut(paragraph) else {
            return false;
        };
        record.measured_height = measured_height.map(sanitize_height);
        let height = record.height();
        document.sequence.set_height(paragraph, height)
    }

    /// Replaces `paragraph`'s estimate, which its height is while it has no
    /// measured one.
    pub fn update_paragraph_estimate(
        &mut self,
        owner: NodeId,
        document: TextDocumentId,
        paragraph: ParagraphId,
        estimated_height: f32,
    ) -> bool {
        let Some(document) = self
            .owners
            .get_mut(&owner)
            .and_then(|cache| cache.documents.get_mut(document))
        else {
            return false;
        };
        let Some(record) = document.paragraphs.get_mut(paragraph) else {
            return false;
        };
        record.estimated_height = sanitize_height(estimated_height);
        let height = record.height();
        document.sequence.set_height(paragraph, height)
    }

    pub fn set_visible_paragraphs(
        &mut self,
        owner: NodeId,
        document: TextDocumentId,
        range: Range<usize>,
    ) -> bool {
        let Some(document) = self
            .owners
            .get_mut(&owner)
            .and_then(|cache| cache.documents.get_mut(document))
        else {
            return false;
        };
        let len = document.sequence.len();
        let start = range.start.min(len);
        let end = range.end.clamp(start, len);
        document.visible_range = start..end;
        true
    }

    pub fn visible_paragraphs(
        &self,
        owner: NodeId,
        document: TextDocumentId,
    ) -> Option<Range<usize>> {
        Some(
            self.owners
                .get(&owner)?
                .documents
                .get(document)?
                .visible_range
                .clone(),
        )
    }

    pub fn stats(&self) -> TextCacheStats {
        let documents = self
            .owners
            .values()
            .map(|owner| owner.documents.len())
            .sum();
        let paragraphs: usize = self
            .owners
            .values()
            .flat_map(|owner| owner.documents.values())
            .map(|document| document.paragraphs.len())
            .sum();
        let primaries: usize = self
            .owners
            .values()
            .filter(|owner| owner.primary.is_some())
            .count();
        TextCacheStats {
            owners: self.owners.len(),
            documents,
            paragraphs,
            units: primaries + paragraphs,
            layouts: self.entries.len(),
            resident_layouts: self.residency.len(),
            resident_bytes: self.residency.weight(),
            capacity_bytes: self.residency.capacity(),
        }
    }

    pub fn estimated_layout_bytes<F>(layout: &ParagraphLayout<F>) -> u64 {
        let bytes = size_of_val(layout)
            .saturating_add(
                layout
                    .lines
                    .capacity()
                    .saturating_mul(size_of::<xui_interface::LineLayout>()),
            )
            .saturating_add(
                layout
                    .runs
                    .capacity()
                    .saturating_mul(size_of::<xui_interface::GlyphRun<F>>()),
            )
            .saturating_add(
                layout
                    .glyphs
                    .capacity()
                    .saturating_mul(size_of::<xui_interface::GlyphInstance>()),
            )
            .saturating_add(
                layout
                    .clusters
                    .capacity()
                    .saturating_mul(size_of::<xui_interface::TextCluster>()),
            );
        u64::try_from(bytes).unwrap_or(u64::MAX).max(1)
    }

    pub fn estimated_memory_cost<F>(layout: &ParagraphLayout<F>, state: &ShaperState<B>) -> u64 {
        Self::estimated_layout_bytes(layout)
            .saturating_add(u64::try_from(size_of_val(state)).unwrap_or(0))
            .max(1)
    }

    pub(crate) fn handle_node_lifecycle(&mut self, event: &NodeLifecycleEvent) {
        if let NodeLifecycleEvent::Removed(owner) = event {
            self.remove_owner(*owner);
        }
        self.backend.shaper().handle_node_lifecycle(event);
    }

    // -------------------------------------------------------------------------
    // Internal global cache helpers
    // -------------------------------------------------------------------------

    fn entry_matches_input(&self, handle: TextLayoutHandle, input: &TextLayoutInput) -> bool {
        let Some(entry) = self.resident_entry(handle) else {
            return false;
        };
        entry
            .input
            .as_ref()
            .is_none_or(|stored| stored.text.as_str() == input.text.as_str())
    }

    fn find_global(
        &self,
        key: &TextLayoutKey,
        input: &TextLayoutInput,
    ) -> Option<TextLayoutHandle> {
        for salt in 0..=u8::MAX {
            let cache_key = LayoutCacheKey { layout: *key, salt };
            let Some(residency) = self.residency.get(&cache_key) else {
                return None;
            };
            let Some(entry) = self.entries.get(residency.handle) else {
                continue;
            };
            if entry.cache_key != cache_key {
                continue;
            }
            if entry
                .input
                .as_ref()
                .is_some_and(|stored| stored.text.as_str() != input.text.as_str())
            {
                continue;
            }
            entry.last_access.set(self.next_access_epoch());
            return Some(residency.handle);
        }
        None
    }

    fn insert_global(
        &mut self,
        key: TextLayoutKey,
        layout: Arc<ParagraphLayout<B::FontId>>,
        input: TextLayoutInput,
        memory_cost: u64,
        pinned: bool,
    ) -> Option<TextLayoutHandle> {
        let mut chosen = LayoutCacheKey {
            layout: key,
            salt: 0,
        };
        for salt in 0..=u8::MAX {
            let candidate = LayoutCacheKey { layout: key, salt };
            let occupied_by_collision = self.residency.peek(&candidate).is_some_and(|res| {
                self.entries.get(res.handle).is_some_and(|entry| {
                    entry
                        .input
                        .as_ref()
                        .is_some_and(|stored| stored.text.as_str() != input.text.as_str())
                })
            });
            if !occupied_by_collision {
                chosen = candidate;
                break;
            }
        }

        let last_access = self.next_access_epoch();
        let handle = self.entries.insert(LayoutEntry {
            cache_key: chosen,
            layout,
            input: Some(input),
            last_access: Cell::new(last_access),
        });

        let mut evicted = Vec::new();
        self.residency.insert_with_lifecycle(
            chosen,
            LayoutResidency {
                handle,
                memory_cost: memory_cost.max(1),
                pin_count: u32::from(pinned),
            },
            &mut evicted,
        );
        for stale in evicted {
            self.entries.remove(stale);
        }
        self.entries.contains_key(handle).then_some(handle)
    }

    fn resident_entry(&self, handle: TextLayoutHandle) -> Option<&LayoutEntry<B>> {
        let entry = self.entries.get(handle)?;
        let residency = self.residency.get(&entry.cache_key)?;
        if residency.handle != handle {
            return None;
        }
        entry.last_access.set(self.next_access_epoch());
        Some(entry)
    }

    fn handle_is_pinned(&self, handle: TextLayoutHandle) -> bool {
        let Some(entry) = self.entries.get(handle) else {
            return false;
        };
        self.residency
            .peek(&entry.cache_key)
            .is_some_and(|residency| residency.handle == handle && residency.is_pinned())
    }

    fn remove_owner_if_empty(&mut self, owner: NodeId) {
        let empty = self.owners.get(&owner).is_some_and(OwnerCache::is_empty);
        if empty {
            self.owners.remove(&owner);
        }
    }

    fn next_access_epoch(&self) -> u64 {
        let next = self.access_epoch.get().wrapping_add(1);
        self.access_epoch.set(next);
        next
    }
}

struct ParagraphUnit<S> {
    state: S,
    active: Option<(TextLayoutKey, TextLayoutHandle)>,
    staged: Option<(TextLayoutKey, TextLayoutHandle)>,
    measured: SmallVec<[(TextLayoutKey, ParagraphMetrics); MEASURED_PER_UNIT]>,
}

impl<S> ParagraphUnit<S> {
    fn new(state: S) -> Self {
        Self {
            state,
            active: None,
            staged: None,
            measured: SmallVec::new(),
        }
    }

    fn find_measured(&self, key: &TextLayoutKey) -> Option<ParagraphMetrics> {
        self.measured
            .iter()
            .find(|(measured, _)| measured == key)
            .map(|(_, metrics)| *metrics)
    }

    /// Remembers `(key, metrics)` for the current content. If the content
    /// moved, clears old measurements and returns any stale `staged` handle so
    /// the host can reclaim it if unpinned.
    fn remember_measurement(
        &mut self,
        key: TextLayoutKey,
        metrics: ParagraphMetrics,
    ) -> Option<TextLayoutHandle> {
        self.measured
            .retain(|(measured, _)| same_content(measured, &key));
        let dropped_staged = if self
            .staged
            .is_some_and(|(staged_key, _)| !same_content(&staged_key, &key))
        {
            self.staged.take().map(|(_, handle)| handle)
        } else {
            None
        };
        if self.measured.len() == MEASURED_PER_UNIT {
            self.measured.remove(0);
        }
        self.measured.push((key, metrics));
        dropped_staged
    }
}

struct OwnerCache<S> {
    primary: Option<ParagraphUnit<S>>,
    painted: Vec<TextLayoutHandle>,
    documents: SlotMap<TextDocumentId, DocumentCache<S>>,
}

impl<S> Default for OwnerCache<S> {
    fn default() -> Self {
        Self {
            primary: None,
            painted: Vec::new(),
            documents: SlotMap::with_key(),
        }
    }
}

impl<S> OwnerCache<S> {
    fn is_empty(&self) -> bool {
        self.primary.is_none() && self.painted.is_empty() && self.documents.is_empty()
    }
}

struct DocumentCache<S> {
    paragraphs: SlotMap<ParagraphId, ParagraphRecord<S>>,
    /// The paragraphs in order, with their heights.
    sequence: HeightSequence<ParagraphId>,
    visible_range: Range<usize>,
}

impl<S> Default for DocumentCache<S> {
    fn default() -> Self {
        Self {
            paragraphs: SlotMap::with_key(),
            sequence: HeightSequence::default(),
            visible_range: 0..0,
        }
    }
}

impl<S> DocumentCache<S> {
    fn clamp_visible_range(&mut self) {
        let len = self.sequence.len();
        let start = self.visible_range.start.min(len);
        let end = self.visible_range.end.clamp(start, len);
        self.visible_range = start..end;
    }
}

struct ParagraphRecord<S> {
    source_range: TextRange,
    unit: ParagraphUnit<S>,
    text_revision: u64,
    style_revision: u64,
    estimated_height: f32,
    measured_height: Option<f32>,
}

impl<S> ParagraphRecord<S> {
    fn height(&self) -> f32 {
        self.measured_height.unwrap_or(self.estimated_height)
    }

    fn info(&self, id: ParagraphId) -> ParagraphInfo {
        ParagraphInfo {
            id,
            source_range: self.source_range,
            text_revision: self.text_revision,
            style_revision: self.style_revision,
            estimated_height: self.estimated_height,
            measured_height: self.measured_height,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct LayoutCacheKey {
    layout: TextLayoutKey,
    salt: u8,
}

#[derive(Debug, Clone, Copy)]
struct LayoutResidency {
    handle: TextLayoutHandle,
    memory_cost: u64,
    pin_count: u32,
}

impl LayoutResidency {
    fn is_pinned(self) -> bool {
        self.pin_count > 0
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct LayoutWeighter;

impl Weighter<LayoutCacheKey, LayoutResidency> for LayoutWeighter {
    fn weight(&self, _key: &LayoutCacheKey, value: &LayoutResidency) -> u64 {
        value.memory_cost
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct LayoutLifecycle;

impl Lifecycle<LayoutCacheKey, LayoutResidency> for LayoutLifecycle {
    type RequestState = Vec<TextLayoutHandle>;

    fn is_pinned(&self, _key: &LayoutCacheKey, value: &LayoutResidency) -> bool {
        value.is_pinned()
    }

    fn on_evict(
        &self,
        evicted: &mut Self::RequestState,
        _key: LayoutCacheKey,
        value: LayoutResidency,
    ) {
        evicted.push(value.handle);
    }
}

type GlobalLayoutCache =
    QuickCache<LayoutCacheKey, LayoutResidency, LayoutWeighter, FxBuildHasher, LayoutLifecycle>;

struct LayoutEntry<B: TextBackend> {
    cache_key: LayoutCacheKey,
    layout: Arc<ParagraphLayout<B::FontId>>,
    input: Option<TextLayoutInput>,
    last_access: Cell<u64>,
}

impl<B: TextBackend> TextLayoutQuery for LayoutEntry<B> {
    fn size(&self) -> Size<f32> {
        self.layout.size()
    }

    fn hit_test_point(&self, point: Point) -> Option<TextPosition> {
        self.layout.hit_test_point(point)
    }

    fn caret_rect(&self, char_index: usize) -> Option<Rect> {
        let input = self.input.as_ref()?;
        let text = input.text.as_str();
        let offset = char_to_layout_offset(text, char_index, layout_offset_unit(&self.layout));
        self.layout.caret_rect(TextPosition {
            offset,
            affinity: Affinity::After,
        })
    }

    fn selection_rects(&self, range: TextRange) -> Vec<Rect> {
        let Some(input) = self.input.as_ref() else {
            return Vec::new();
        };
        self.layout.selection_rects(normalize_range_for_layout(
            input.text.as_str(),
            &self.layout,
            range,
        ))
    }

    fn hit_test_byte(&self, point: Point) -> Option<(usize, Affinity)> {
        let position = self.layout.hit_test_point(point)?;
        let offset = match position.offset.unit {
            TextOffsetUnit::Utf8Byte => position.offset.raw,
            _ => {
                let text = self.input.as_ref()?.text.as_str();
                char_to_byte_offset(text, text_offset_to_char(text, position.offset))
            }
        };
        Some((offset, position.affinity))
    }

    fn caret_rect_at_byte(&self, offset: usize, affinity: Affinity) -> Option<Rect> {
        let unit = layout_offset_unit(&self.layout);
        let offset = match unit {
            TextOffsetUnit::Utf8Byte => TextOffset::byte_offset(offset),
            _ => {
                let text = self.input.as_ref()?.text.as_str();
                char_to_layout_offset(text, byte_to_char_index(text, offset), unit)
            }
        };
        self.layout.caret_rect(TextPosition { offset, affinity })
    }

    fn line_rects(&self) -> Vec<Rect> {
        self.layout
            .lines
            .iter()
            .map(|line| Rect::new(line.x, line.y, line.width, line.height))
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextCacheStats {
    pub owners: usize,
    pub documents: usize,
    pub paragraphs: usize,
    pub units: usize,
    pub layouts: usize,
    pub resident_layouts: usize,
    pub resident_bytes: u64,
    pub capacity_bytes: u64,
}

fn sanitize_height(height: f32) -> f32 {
    if height.is_finite() {
        height.max(0.0)
    } else {
        0.0
    }
}

/// What a layout key's content hashes come from. A key is matched on its
/// hashes plus string verification, so the hash spreads like SipHash without
/// SipHash's cost on every measure.
const KEY_HASHER: foldhash::quality::FixedState = foldhash::quality::FixedState::with_seed(0);

fn hash_value(value: &impl Hash) -> u64 {
    KEY_HASHER.hash_one(value)
}

/// Shapes `input`, then puts it on its grid if it has one.
fn lay_out<S: xui_interface::Shaper>(
    shaper: &mut S,
    state: &mut S::State,
    input: &TextLayoutInput,
) -> ParagraphLayout<S::FontId> {
    let mut layout = shaper.layout_paragraph(state, input.clone());
    if let Some(grid) = &input.grid {
        layout.snap_to_grid(input.text.as_str(), grid);
    }
    layout
}

fn layout_key_for_input(input: &TextLayoutInput) -> TextLayoutKey {
    let max_width_bits = match input.constraints {
        TextLayoutConstraints::Definate(width) => width.to_bits(),
        TextLayoutConstraints::Unbound => f32::INFINITY.to_bits(),
        TextLayoutConstraints::MinSize => 0,
    };
    TextLayoutKey {
        text_revision: hash_value(&input.text),
        style_revision: shape_style_hash(&input.default_style, &input.shape_runs),
        layout_style_hash: hash_value(&(
            &input.paragraph_style,
            &input.text_box_style,
            &input.grid,
        )),
        max_width_bits,
        max_height_bits: f32::INFINITY.to_bits(),
        scale_factor_bits: 1.0_f32.to_bits(),
        font_context_revision: input.font_context_revision,
    }
}

/// Whether two keys lay out the same content, at possibly different sizes.
fn same_content(a: &TextLayoutKey, b: &TextLayoutKey) -> bool {
    a.text_revision == b.text_revision
        && a.style_revision == b.style_revision
        && a.layout_style_hash == b.layout_style_hash
        && a.scale_factor_bits == b.scale_factor_bits
        && a.font_context_revision == b.font_context_revision
}

fn shape_style_hash(
    style: &xui_interface::ComputedTextStyle,
    runs: &xui_interface::ShapeRuns,
) -> u64 {
    let mut hasher = KEY_HASHER.build_hasher();
    runs.hash(&mut hasher);
    style.font_family.hash(&mut hasher);
    style.font_size.to_bits().hash(&mut hasher);
    style.font_weight.hash(&mut hasher);
    style.font_style.hash(&mut hasher);
    style.line_height.hash(&mut hasher);
    style.letter_spacing.to_bits().hash(&mut hasher);
    hasher.finish()
}

fn layout_offset_unit<F>(layout: &ParagraphLayout<F>) -> TextOffsetUnit {
    layout
        .clusters
        .first()
        .map(|cluster| cluster.text_range.start.unit)
        .or_else(|| layout.lines.first().map(|line| line.text_range.start.unit))
        .unwrap_or(TextOffsetUnit::Char)
}

fn normalize_range_for_layout<F>(
    text: &str,
    layout: &ParagraphLayout<F>,
    range: TextRange,
) -> TextRange {
    let unit = layout_offset_unit(layout);
    TextRange::new(
        char_to_layout_offset(text, text_offset_to_char(text, range.start), unit),
        char_to_layout_offset(text, text_offset_to_char(text, range.end), unit),
    )
}

fn char_to_layout_offset(text: &str, char_index: usize, unit: TextOffsetUnit) -> TextOffset {
    let char_index = char_index.min(text.chars().count());
    match unit {
        TextOffsetUnit::Char => TextOffset::char_offset(char_index),
        TextOffsetUnit::Utf8Byte => TextOffset::byte_offset(char_to_byte_offset(text, char_index)),
        TextOffsetUnit::Utf16CodeUnit => {
            TextOffset::utf16_offset(char_to_utf16_offset(text, char_index))
        }
    }
}

fn text_offset_to_char(text: &str, offset: TextOffset) -> usize {
    match offset.unit {
        TextOffsetUnit::Char => offset.raw.min(text.chars().count()),
        TextOffsetUnit::Utf8Byte => byte_to_char_index(text, offset.raw),
        TextOffsetUnit::Utf16CodeUnit => utf16_to_char_index(text, offset.raw),
    }
}

fn char_to_byte_offset(text: &str, char_index: usize) -> usize {
    text.char_indices()
        .map(|(byte, _)| byte)
        .nth(char_index)
        .unwrap_or(text.len())
}

fn char_to_utf16_offset(text: &str, char_index: usize) -> usize {
    text.chars().take(char_index).map(char::len_utf16).sum()
}

fn byte_to_char_index(text: &str, byte_offset: usize) -> usize {
    let byte_offset = byte_offset.min(text.len());
    text.char_indices()
        .take_while(|(byte, _)| *byte < byte_offset)
        .count()
}

fn utf16_to_char_index(text: &str, utf16_offset: usize) -> usize {
    let mut units = 0;
    for (char_index, ch) in text.chars().enumerate() {
        if units >= utf16_offset {
            return char_index;
        }
        units += ch.len_utf16();
    }
    text.chars().count()
}
