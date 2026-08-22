//! Compatibility re-exports for the versioned detection-observation contract.
//!
//! The contract moved to `eew-products` so clients can read it without taking a
//! dependency on detector implementations. This module remains for every
//! existing `eew_detect::candidate` reader.

pub use eew_products::detection::*;
