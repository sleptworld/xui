//! Push-based damage geometry, 32×32 stack Tile Bitmask merging, and
//! coarsening by a cost model the backend provides and may tune online.
//!
//! ## Module layout
//!
//! - [`policy`] — [`DamagePolicy`] cost-model knobs and the [`DamageOptimizer`] a
//!   backend that can time its repaints learns them with.
//! - [`region`] — [`DamageRegion`] geometry, 32×32 stack Tile Bitmask merging,
//!   and cost-model coarsening.

mod policy;
mod region;

#[cfg(test)]
mod tests;

pub use policy::{DamageCostModel, DamageOptimizer, DamagePolicy, DamageSample};
pub use region::DamageRegion;
