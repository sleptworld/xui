//! Rectangle set representation, 32×32 stack Tile Bitmask coarsening, and
//! geometric propagation helpers for [`DamageRegion`].

use xui_interface::Bounds;
use xui_render_graph::SampleExpansion;

use super::policy::{DEFAULT_MAX_RECTS, DamagePolicy};
use crate::{Affine, Point};

/// Above this count, simplification rasterizes into a 32×32 stack bitgrid
/// before cost-model coarsening, keeping worst-case time O(n) with zero heap
/// allocations for the grid.
pub(super) const TILE_GRID_THRESHOLD: usize = 32;
const TILE_DIM: usize = 32;

pub(super) fn contains(outer: Bounds, inner: Bounds) -> bool {
    outer.min.x <= inner.min.x
        && outer.min.y <= inner.min.y
        && outer.max.x >= inner.max.x
        && outer.max.y >= inner.max.y
}

/// Exact dead area introduced when replacing `a` and `b` with `a.union(b)`.
/// Zero when `a` and `b` overlap tightly or one contains the other.
#[inline]
fn dead_area(a: Bounds, b: Bounds) -> f32 {
    let union_area = a.union(b).area();
    let overlap_area = (a & b).map_or(0.0, |r| r.area());
    let covered = a.area() + b.area() - overlap_area;
    (union_area - covered).max(0.0)
}

#[derive(Debug, Clone, Default)]
pub struct DamageRegion {
    rects: Vec<Bounds>,
}

impl DamageRegion {
    pub const fn empty_const() -> Self {
        Self { rects: Vec::new() }
    }

    pub fn full(rect: Bounds) -> Self {
        let mut region = Self::default();
        region.add(rect);
        region
    }

    pub fn add(&mut self, rect: Bounds) {
        if rect.width() > 0.0 && rect.height() > 0.0 {
            self.rects.push(rect);
        }
    }

    pub fn extend(&mut self, other: Self) {
        self.rects.extend(other.rects);
    }

    pub fn rects(&self) -> &[Bounds] {
        &self.rects
    }

    pub fn is_empty(&self) -> bool {
        self.rects.is_empty()
    }

    pub fn bounds(&self) -> Option<Bounds> {
        self.rects.iter().copied().reduce(Bounds::union)
    }

    /// True when any damaged rect touches `bounds`. Used to cull scene items
    /// that cannot contribute to this repaint.
    pub fn intersects(&self, bounds: Bounds) -> bool {
        self.rects.iter().any(|rect| rect.intersects(bounds))
    }

    /// Simplifies the region using the default [`DamagePolicy`].
    ///
    /// Every operation only ever *grows* the covered area, so a simplified
    /// region is always safe to repaint: it can waste work, never lose it.
    pub fn simplify(&mut self) {
        self.simplify_with(DamagePolicy::default(), None);
    }

    /// Simplifies the region under `policy`, optionally collapsing to
    /// `full_bounds` when partial repaint cost exceeds a full repaint.
    pub fn simplify_with(&mut self, policy: DamagePolicy, full_bounds: Option<Bounds>) {
        if self.rects.is_empty() {
            return;
        }
        let max_rects = policy.max_rects.max(1);
        if self.rects.len() > TILE_GRID_THRESHOLD.max(max_rects) {
            self.tile_grid_merge(full_bounds);
        }
        if self.rects.len() >= 2 {
            self.drop_contained();
            self.cost_merge(policy.merge_cost_pixels, max_rects);
        }
        if let Some(full) = full_bounds
            && full.width() > 0.0
            && full.height() > 0.0
            && policy.full_repaint_ratio < 1.0
        {
            let total_area: f32 = self.rects.iter().map(|r| r.area()).sum();
            let effective_cost =
                total_area + (self.rects.len().saturating_sub(1) as f32) * policy.merge_cost_pixels;
            if effective_cost >= full.area() * policy.full_repaint_ratio {
                self.rects.clear();
                self.rects.push(full);
            }
        }
    }

    /// Rasterizes `self.rects` into a stack-allocated 32×32 bitgrid (128 bytes,
    /// zero heap allocation) and extracts disjoint maximal rectangles.
    ///
    /// Guarantees conservative coverage (never drops a pixel) while preserving
    /// 2D spatial separation (e.g. left and right sidebars stay separate instead
    /// of collapsing into full-width strips).
    fn tile_grid_merge(&mut self, clip_bounds: Option<Bounds>) {
        let Some(envelope) = self.bounds() else {
            self.rects.clear();
            return;
        };
        let width = envelope.width();
        let height = envelope.height();
        if width <= 0.0 || height <= 0.0 {
            self.rects.clear();
            return;
        }

        let cell_w = width / TILE_DIM as f32;
        let cell_h = height / TILE_DIM as f32;
        let mut grid = [0u32; TILE_DIM];

        for rect in &self.rects {
            let mut x0 = (((rect.min.x - envelope.min.x) / cell_w).floor() as i32)
                .clamp(0, (TILE_DIM - 1) as i32) as usize;
            let mut x1 = (((rect.max.x - envelope.min.x) / cell_w).ceil() as i32 - 1)
                .clamp(x0 as i32, (TILE_DIM - 1) as i32) as usize;
            let mut y0 = (((rect.min.y - envelope.min.y) / cell_h).floor() as i32)
                .clamp(0, (TILE_DIM - 1) as i32) as usize;
            let mut y1 = (((rect.max.y - envelope.min.y) / cell_h).ceil() as i32 - 1)
                .clamp(y0 as i32, (TILE_DIM - 1) as i32) as usize;

            // Guard against 1-ULP rounding at interior cell edges.
            if x0 > 0 && envelope.min.x + x0 as f32 * cell_w > rect.min.x {
                x0 -= 1;
            }
            if x1 + 1 < TILE_DIM && envelope.min.x + (x1 + 1) as f32 * cell_w < rect.max.x {
                x1 += 1;
            }
            if y0 > 0 && envelope.min.y + y0 as f32 * cell_h > rect.min.y {
                y0 -= 1;
            }
            if y1 + 1 < TILE_DIM && envelope.min.y + (y1 + 1) as f32 * cell_h < rect.max.y {
                y1 += 1;
            }

            let span = x1 - x0 + 1;
            let row_mask = if span >= TILE_DIM {
                u32::MAX
            } else {
                ((1u32 << span) - 1) << x0
            };
            for row in &mut grid[y0..=y1] {
                *row |= row_mask;
            }
        }

        let mut extracted = Vec::with_capacity(DEFAULT_MAX_RECTS);
        for y0 in 0..TILE_DIM {
            while grid[y0] != 0 {
                let x0 = grid[y0].trailing_zeros() as usize;
                let run_len = (grid[y0] >> x0).trailing_ones() as usize;
                let x1 = x0 + run_len - 1;
                let row_mask = if run_len >= TILE_DIM {
                    u32::MAX
                } else {
                    ((1u32 << run_len) - 1) << x0
                };
                let mut y1 = y0;
                while y1 + 1 < TILE_DIM && (grid[y1 + 1] & row_mask) == row_mask {
                    y1 += 1;
                }
                for row in &mut grid[y0..=y1] {
                    *row &= !row_mask;
                }

                let min_x = if x0 == 0 {
                    envelope.min.x
                } else {
                    envelope.min.x + x0 as f32 * cell_w
                };
                let max_x = if x1 + 1 == TILE_DIM {
                    envelope.max.x
                } else {
                    envelope.min.x + (x1 + 1) as f32 * cell_w
                };
                let min_y = if y0 == 0 {
                    envelope.min.y
                } else {
                    envelope.min.y + y0 as f32 * cell_h
                };
                let max_y = if y1 + 1 == TILE_DIM {
                    envelope.max.y
                } else {
                    envelope.min.y + (y1 + 1) as f32 * cell_h
                };
                let rect = Bounds::new(Point::new(min_x, min_y), Point::new(max_x, max_y));
                let rect = match clip_bounds {
                    Some(clip) => match rect & clip {
                        Some(clipped) => clipped,
                        None => continue,
                    },
                    None => rect,
                };
                if rect.width() > 0.0 && rect.height() > 0.0 {
                    extracted.push(rect);
                }
            }
        }
        self.rects = extracted;
    }

    /// Removes any rectangle completely covered by another.
    fn drop_contained(&mut self) {
        let mut kept: Vec<Bounds> = Vec::with_capacity(self.rects.len());
        'next: for rect in std::mem::take(&mut self.rects) {
            for existing in &mut kept {
                if contains(*existing, rect) {
                    continue 'next;
                }
                if contains(rect, *existing) {
                    *existing = rect;
                    continue 'next;
                }
            }
            kept.push(rect);
        }
        self.rects = kept;
    }

    /// Greedily merges pairs whose union introduces less dead area than
    /// `merge_cost_pixels`, and continues merging the lowest-dead-area pair
    /// until `self.rects.len() <= max_rects`.
    fn cost_merge(&mut self, merge_cost_pixels: f32, max_rects: usize) {
        while self.rects.len() > 1 {
            let mut best: Option<(usize, usize, f32)> = None;
            for (i, a) in self.rects.iter().enumerate() {
                for (j, b) in self.rects.iter().enumerate().skip(i + 1) {
                    let waste = dead_area(*a, *b);
                    if best.is_none_or(|(_, _, current)| waste < current) {
                        best = Some((i, j, waste));
                    }
                }
            }
            let Some((i, j, waste)) = best else {
                break;
            };
            if self.rects.len() <= max_rects && waste >= merge_cost_pixels {
                break;
            }
            let merged = self.rects[i].union(self.rects[j]);
            self.rects.swap_remove(j);
            self.rects[i] = merged;
        }
    }

    pub(crate) fn backdrop_damage(
        &self,
        output_bounds: Bounds,
        expansion: SampleExpansion,
    ) -> Self {
        let mut damage = Self::default();
        for rect in &self.rects {
            let expanded = expansion.apply_to_bounds(*rect);
            if let Some(affected) = expanded & output_bounds {
                damage.add(affected);
            }
        }
        damage
    }

    pub(crate) fn expand_sample(&mut self, expansion: SampleExpansion, clip_bounds: Bounds) {
        if expansion == SampleExpansion::ZERO {
            return;
        }
        let mut i = 0;
        while i < self.rects.len() {
            let expanded = expansion.apply_to_bounds(self.rects[i]);
            if let Some(clipped) = expanded & clip_bounds {
                self.rects[i] = clipped;
                i += 1;
            } else {
                self.rects.swap_remove(i);
            }
        }
    }

    pub(crate) fn add_transformed(&mut self, other: &Self, transform: Affine, clip: Bounds) {
        for rect in &other.rects {
            if let Some(clipped) = transform.transform_bounds(*rect) & clip {
                self.add(clipped);
            }
        }
    }

    pub(crate) fn through_prefix_placement(
        &self,
        child_to_parent: Affine,
        parent_clip: Bounds,
        expansion: SampleExpansion,
        child_clip: Bounds,
    ) -> Self {
        let Some(parent_to_child) = child_to_parent.invert() else {
            return Self::default();
        };
        let mut result = Self::default();
        for rect in &self.rects {
            let expanded = expansion.apply_to_bounds(*rect);
            let Some(parent_visible) = expanded & parent_clip else {
                continue;
            };
            if let Some(child) = parent_to_child.transform_bounds(parent_visible) & child_clip {
                result.add(child);
            }
        }
        result
    }
}
