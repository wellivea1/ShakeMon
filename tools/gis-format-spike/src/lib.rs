//! Offline GIS-3 package-format comparison.
//!
//! This crate is deliberately excluded from the production workspace. It
//! builds deterministic public/synthetic fixtures, exercises candidate local
//! readers under explicit limits, and emits evidence. It performs no runtime
//! network access and owns no scientific product.

pub mod baseline;
#[cfg(feature = "fault-harness")]
pub mod faults;
pub mod fixture;
#[cfg(feature = "geopackage-candidate")]
pub mod geopackage_stack;
pub mod model;
pub mod pe;
#[cfg(feature = "pmtiles-reader")]
pub mod pmtiles_stack;
pub mod preflight;
pub mod report;
pub mod timing;

/// Experiment schema emitted by the comparison runner.
pub const EXPERIMENT_SCHEMA: &str = "eew.gis3.format-comparison/1";

/// Maximum admitted package bytes in EXP-0006.
pub const MAX_PACKAGE_BYTES: usize = 64 * 1024 * 1024;
/// Maximum admitted compressed tile or geometry BLOB bytes.
pub const MAX_ITEM_BYTES: usize = 4 * 1024 * 1024;
/// Maximum admitted bytes after decompression.
pub const MAX_DECOMPRESSED_ITEM_BYTES: usize = 32 * 1024 * 1024;
/// Maximum features admitted from one tile or query.
pub const MAX_FEATURES_PER_ITEM: usize = 100_000;
/// Maximum coordinate tuples admitted from one tile or query.
pub const MAX_POINTS_PER_ITEM: usize = 1_000_000;
