//! What a backend says repainting costs, and how it learns it.

/// Default upper bound on rectangles kept after simplification.
pub(super) const DEFAULT_MAX_RECTS: usize = 32;

/// How damage is coarsened before a backend gets it. A backend provides its
/// own through [`RenderBackend::damage_policy`](crate::render::RenderBackend::damage_policy):
/// what a separate rectangle costs depends on how it draws one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DamagePolicy {
    /// What one more rectangle costs, in pixels of fill. Two rectangles are
    /// merged when their union adds less dead area than this.
    pub merge_cost_pixels: f32,
    /// Hard cap on the number of rectangles kept after simplification.
    pub max_rects: usize,
    /// When the effective cost of partial damage reaches this fraction of a
    /// full-surface repaint, collapse to a single full-bounds rectangle.
    /// Set to `>= 1.0` to disable full-frame collapse.
    pub full_repaint_ratio: f32,
}

impl DamagePolicy {
    /// For a GPU backend where a rectangle is a scissor: moderate setup
    /// relative to fill.
    pub const fn gpu_default() -> Self {
        Self {
            merge_cost_pixels: 2048.0,
            max_rects: DEFAULT_MAX_RECTS,
            full_repaint_ratio: 0.70,
        }
    }

    /// For CPU raster, where fill is expensive relative to setup.
    pub const fn software_default() -> Self {
        Self {
            merge_cost_pixels: 512.0,
            max_rects: DEFAULT_MAX_RECTS,
            full_repaint_ratio: 0.85,
        }
    }

    /// The same policy for areas in logical pixels, given one in physical.
    pub fn to_logical(self, scale: f32) -> Self {
        Self {
            merge_cost_pixels: self.merge_cost_pixels / (scale * scale).max(f32::EPSILON),
            ..self
        }
    }
}

impl Default for DamagePolicy {
    fn default() -> Self {
        Self::gpu_default()
    }
}

/// What a partial repaint is expected to cost before any is measured:
/// `frame_us + rect_us * (rects - 1) + kilopixel_us * pixels / 1000`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DamageCostModel {
    pub frame_us: f64,
    pub rect_us: f64,
    pub kilopixel_us: f64,
}

/// A measured partial repaint. `cost_us` must cover everything the model
/// prices: a submit-only time on a GPU says nothing about pixels, and
/// teaches that they are free.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DamageSample {
    pub rects: usize,
    /// Physical pixels drawn.
    pub pixels: f64,
    pub cost_us: f64,
}

const TERMS: usize = 3;
/// Weight a past sample keeps per new one; about the last fifty count.
const DECAY: f64 = 0.98;
/// How many samples' worth the prior counts for, forever.
const PRIOR_WEIGHT: f64 = 1.0;
/// The unit of the pixel term, so that all three are of a size.
const PIXEL_UNIT: f64 = 100_000.0;
/// First samples dropped: pipelines and caches are still being filled.
const WARMUP: u32 = 8;
const MIN_SAMPLES: u32 = 16;
/// How far learning may move the merge cost from its seed, either way.
const MAX_DRIFT: f64 = 8.0;
/// How much of the way to a new estimate one sample moves the policy.
const STEP: f64 = 0.1;

/// A backend's damage policy, tuned online to what its repaints cost.
///
/// Exponentially forgetting least squares, ridge-regularized towards the
/// seed model rather than towards zero. A term the workload does not exercise
/// (one rectangle, the same size, frame after frame) therefore falls back to
/// its seed instead of drifting, and nothing grows without bound.
///
/// Being wrong only costs time: a policy decides how damage is merged, and
/// merging never loses any of it.
#[derive(Debug, Clone)]
pub struct DamageOptimizer {
    policy: DamagePolicy,
    seed: f64,
    prior: [f64; TERMS],
    /// The decayed `sum(x xᵀ)` and `sum(x (y - x·prior))`.
    gram: [[f64; TERMS]; TERMS],
    moment: [f64; TERMS],
    /// Typical absolute error, to bound what one outlier can teach.
    spread: f64,
    seen: u32,
}

impl DamageOptimizer {
    /// Starts from `model`. `policy` gives the knobs that are not learned;
    /// its merge cost is replaced by the model's. Areas are physical pixels.
    pub fn new(policy: DamagePolicy, model: DamageCostModel) -> Self {
        let seed = (model.rect_us / model.kilopixel_us * 1000.0).max(1.0);
        Self {
            policy: DamagePolicy {
                merge_cost_pixels: seed as f32,
                ..policy
            },
            seed,
            prior: [
                model.frame_us,
                model.rect_us,
                model.kilopixel_us * PIXEL_UNIT / 1000.0,
            ],
            gram: [[0.0; TERMS]; TERMS],
            moment: [0.0; TERMS],
            spread: (model.frame_us + model.rect_us).max(1.0),
            seen: 0,
        }
    }

    /// The policy as it stands, in physical pixels.
    pub fn policy(&self) -> DamagePolicy {
        self.policy
    }

    /// Learns from a measured partial repaint. Full repaints do not belong
    /// here: what forces one (a resize, a theme) costs time of its own.
    pub fn observe(&mut self, sample: DamageSample) {
        if sample.rects == 0
            || !(sample.pixels > 0.0 && sample.pixels.is_finite())
            || !(sample.cost_us > 0.0 && sample.cost_us.is_finite())
        {
            return;
        }
        self.seen = self.seen.saturating_add(1);
        if self.seen <= WARMUP {
            return;
        }
        let x = [1.0, (sample.rects - 1) as f64, sample.pixels / PIXEL_UNIT];
        let offset = self.solve();
        let predicted: f64 = (0..TERMS).map(|i| x[i] * (self.prior[i] + offset[i])).sum();
        // Clipped, not rejected: a spike teaches little, and a workload that
        // really got heavier widens the spread until it is learned.
        let error = sample.cost_us - predicted;
        let limit = self.spread * 3.0;
        let clipped = error.clamp(-limit, limit);
        self.spread = (self.spread * 0.9 + clipped.abs() * 0.1).max(1.0);

        let base: f64 = (0..TERMS).map(|i| x[i] * self.prior[i]).sum();
        let target = predicted + clipped - base;
        for i in 0..TERMS {
            for j in 0..TERMS {
                self.gram[i][j] = self.gram[i][j] * DECAY + x[i] * x[j];
            }
            self.moment[i] = self.moment[i] * DECAY + x[i] * target;
        }
        if self.seen >= WARMUP + MIN_SAMPLES {
            self.step();
        }
    }

    /// Moves the merge cost towards what the samples say, in log space.
    fn step(&mut self) {
        let offset = self.solve();
        let rect = self.prior[1] + offset[1];
        let kilopixel = (self.prior[2] + offset[2]) / (PIXEL_UNIT / 1000.0);
        let (low, high) = (self.seed / MAX_DRIFT, self.seed * MAX_DRIFT);
        let estimate = if rect <= 0.0 {
            low
        } else if kilopixel <= 0.0 {
            high
        } else {
            (rect / kilopixel * 1000.0).clamp(low, high)
        };
        let current = f64::from(self.policy.merge_cost_pixels);
        let next = (current.ln() * (1.0 - STEP) + estimate.ln() * STEP).exp();
        if next.is_finite() {
            self.policy.merge_cost_pixels = next as f32;
        }
    }

    /// The ridge solution, as an offset from the prior. The matrix is
    /// symmetric positive definite, so elimination needs no pivoting.
    fn solve(&self) -> [f64; TERMS] {
        let mut a = self.gram;
        let mut b = self.moment;
        for (i, row) in a.iter_mut().enumerate() {
            row[i] += PRIOR_WEIGHT;
        }
        for i in 0..TERMS {
            let pivot_row = a[i];
            for k in i + 1..TERMS {
                let factor = a[k][i] / pivot_row[i];
                for (value, pivot) in a[k].iter_mut().zip(pivot_row).skip(i) {
                    *value -= factor * pivot;
                }
                b[k] -= factor * b[i];
            }
        }
        for i in (0..TERMS).rev() {
            let known: f64 = (i + 1..TERMS).map(|j| a[i][j] * b[j]).sum();
            b[i] = (b[i] - known) / a[i][i];
        }
        b
    }
}
