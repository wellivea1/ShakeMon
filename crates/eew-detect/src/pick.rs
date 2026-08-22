//! Compatibility re-exports for the versioned phase-pick contract.
//!
//! The contract moved to `eew-products` so clients can read it without taking a
//! dependency on picker implementations. This module preserves the released
//! `eew_detect::pick` source path.

pub use eew_products::phase_pick::*;
