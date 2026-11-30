//! Isolated layers' content, kept between frames, with multi-rect partial
//! patching for both content and filtered textures.

use rustc_hash::{FxHashMap, FxHashSet};
use xui_core::render::{CachePolicy, FrameView, LayerCacheId};
use xui_interface::NodeId;
use xui_render_graph::{PixelRect, ProgramFingerprint};

use crate::filter::{FilterRenderer, Slot};

/// One cached layer's content.
pub(crate) struct Entry {
    pub owner: NodeId,
    /// What the texture covers, in the layer's physical pixels.
    pub rect: PixelRect,
    pub scale_bits: u32,
    pub policy: CachePolicy,
    pub slot: Slot,
    /// The layer branch's result, for a layer with effects.
    pub filtered: Option<Filtered>,
    last_used: u64,
}

/// A cached layer's effects, applied.
pub(crate) struct Filtered {
    pub slot: Slot,
    /// What the texture covers, in the layer's physical pixels: the content
    /// bounds grown by the effects.
    pub rect: PixelRect,
    /// The program whose layer branch made it.
    pub program: ProgramFingerprint,
}

/// A cached layer's use of its filtered result, decided by the encoder.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FilterUse {
    pub rect: PixelRect,
    pub program: ProgramFingerprint,
    pub update: CacheUpdate,
}

/// What a cached layer needs this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CacheUpdate {
    /// Nothing cached that fits: the content is drawn whole and kept.
    Fresh,
    /// Cached, with damage: one or more damaged sub-rects are drawn and copied in.
    Patch,
    /// Cached and unchanged: nothing is drawn.
    Keep,
}

/// A layer job's use of the cache, decided by the encoder.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CacheUse {
    pub id: LayerCacheId,
    pub owner: NodeId,
    pub policy: CachePolicy,
    pub rect: PixelRect,
    pub scale_bits: u32,
    pub update: CacheUpdate,
    /// For a layer with effects whose result is kept.
    pub filter: Option<FilterUse>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub hits: u64,
    pub misses: u64,
    pub patches: u64,
    pub filtered_hits: u64,
    pub filtered_misses: u64,
    pub filtered_patches: u64,
}

#[derive(Default)]
pub(crate) struct LayerCache {
    entries: FxHashMap<LayerCacheId, Entry>,
    /// Entries a job used this frame.
    used: FxHashSet<LayerCacheId>,
    frame: u64,
    counts: Counts,
}

impl LayerCache {
    pub(crate) fn get(&self, id: LayerCacheId) -> Option<&Entry> {
        self.entries.get(&id)
    }

    pub(crate) fn begin_frame(&mut self) {
        self.frame += 1;
        self.used.clear();
    }

    /// Brings the cached content texture up to date from `drawn` (`0` slots for
    /// `Keep`, `1` full slot for `Fresh`, or `1+` patch slots for `Patch`).
    pub(crate) fn apply(
        &mut self,
        device: &wgpu::Device,
        filters: &mut FilterRenderer,
        use_: CacheUse,
        mut drawn: Vec<(Slot, (i32, i32))>,
    ) -> Slot {
        self.used.insert(use_.id);
        match (use_.update, self.entries.get_mut(&use_.id)) {
            (CacheUpdate::Keep, Some(entry)) => {
                self.counts.hits += 1;
                entry.last_used = self.frame;
                for (slot, _) in drawn {
                    filters.release(slot);
                }
                entry.slot
            }
            (CacheUpdate::Patch, Some(entry)) if !drawn.is_empty() => {
                self.counts.hits += 1;
                self.counts.patches += 1;
                entry.last_used = self.frame;
                let dst = entry.slot;
                let base = (entry.rect.x, entry.rect.y);
                for (patch, origin) in drawn {
                    let at = ((origin.0 - base.0) as u32, (origin.1 - base.1) as u32);
                    filters.copy_into(device, patch, dst, at);
                    filters.release(patch);
                }
                dst
            }
            _ => {
                let (slot, _) = drawn
                    .pop()
                    .expect("the encoder draws content for every use it cannot keep");
                for (extra, _) in drawn {
                    filters.release(extra);
                }
                self.counts.misses += 1;
                filters.pin(slot);
                let entry = Entry {
                    owner: use_.owner,
                    rect: use_.rect,
                    scale_bits: use_.scale_bits,
                    policy: use_.policy,
                    slot,
                    filtered: None,
                    last_used: self.frame,
                };
                if let Some(old) = self.entries.insert(use_.id, entry) {
                    release(filters, old);
                }
                slot
            }
        }
    }

    /// Brings the cached filtered texture up to date from `filtered` (`0` slots
    /// for `Keep`, `1` full slot for `Fresh`, or `1+` patch slots for `Patch`).
    pub(crate) fn apply_filtered(
        &mut self,
        device: &wgpu::Device,
        filters: &mut FilterRenderer,
        id: LayerCacheId,
        use_: FilterUse,
        mut filtered: Vec<(Slot, (i32, i32))>,
    ) -> Slot {
        let entry = self
            .entries
            .get_mut(&id)
            .expect("the content is applied first");
        match (use_.update, &entry.filtered) {
            (CacheUpdate::Keep, Some(kept)) => {
                self.counts.filtered_hits += 1;
                for (slot, _) in filtered {
                    filters.release(slot);
                }
                kept.slot
            }
            (CacheUpdate::Patch, Some(kept)) if !filtered.is_empty() => {
                self.counts.filtered_hits += 1;
                self.counts.filtered_patches += 1;
                let dst = kept.slot;
                let base = (kept.rect.x, kept.rect.y);
                for (patch, origin) in filtered {
                    let at = ((origin.0 - base.0) as u32, (origin.1 - base.1) as u32);
                    filters.copy_into(device, patch, dst, at);
                    filters.release(patch);
                }
                dst
            }
            _ => {
                let (slot, _) = filtered
                    .pop()
                    .expect("the encoder filters for every use it cannot keep");
                for (extra, _) in filtered {
                    filters.release(extra);
                }
                self.counts.filtered_misses += 1;
                filters.pin(slot);
                let new = Filtered {
                    slot,
                    rect: use_.rect,
                    program: use_.program,
                };
                if let Some(old) = entry.filtered.replace(new) {
                    filters.unpin(old.slot);
                }
                slot
            }
        }
    }

    /// Drops entries gone from the frame, entries that changed this frame
    /// without being drawn (e.g. off-screen), and LRU `Auto` entries past
    /// `auto_budget`.
    pub(crate) fn finish_frame(
        &mut self,
        frame: &FrameView<'_>,
        filters: &mut FilterRenderer,
        auto_budget: u64,
    ) {
        let live: FxHashSet<_> = frame.live_layer_caches().iter().copied().collect();
        let used = &self.used;
        let stale: Vec<_> = self
            .entries
            .iter()
            .filter(|(id, entry)| {
                !live.contains(id)
                    || (!used.contains(id)
                        && frame
                            .layer_of_node(entry.owner)
                            .is_none_or(|l| !frame.layer_damage(l.id).is_empty()))
            })
            .map(|(id, _)| *id)
            .collect();
        for id in stale {
            self.evict(id, filters);
        }
        loop {
            let auto = || {
                self.entries
                    .iter()
                    .filter(|(_, entry)| entry.policy == CachePolicy::Auto)
            };
            let bytes: u64 = auto().map(|(_, entry)| entry_bytes(filters, entry)).sum();
            if bytes <= auto_budget {
                break;
            }
            let Some(oldest) = auto()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(id, _)| *id)
            else {
                break;
            };
            self.evict(oldest, filters);
        }
    }

    pub(crate) fn clear(&mut self, filters: &mut FilterRenderer) {
        for (_, entry) in self.entries.drain() {
            release(filters, entry);
        }
    }

    fn evict(&mut self, id: LayerCacheId, filters: &mut FilterRenderer) {
        if let Some(entry) = self.entries.remove(&id) {
            release(filters, entry);
        }
    }

    /// Entries, and the bytes of their textures, filtered results included.
    pub(crate) fn size(&self, filters: &FilterRenderer) -> (usize, u64) {
        (
            self.entries.len(),
            self.entries
                .values()
                .map(|entry| entry_bytes(filters, entry))
                .sum(),
        )
    }

    pub(crate) fn counts(&self) -> Counts {
        self.counts
    }
}

/// Gives an entry's textures back to the pool.
fn release(filters: &mut FilterRenderer, entry: Entry) {
    filters.unpin(entry.slot);
    if let Some(filtered) = entry.filtered {
        filters.unpin(filtered.slot);
    }
}

fn entry_bytes(filters: &FilterRenderer, entry: &Entry) -> u64 {
    filters.bytes(entry.slot) + entry.filtered.as_ref().map_or(0, |f| filters.bytes(f.slot))
}
