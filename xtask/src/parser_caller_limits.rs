//! Selected parser ceilings shared by repository callers and fuzz harnesses.
//!
//! These are current audit-tool policies, not universal protocol limits or
//! production-service guarantees. Aggregate response and row budgets remain
//! owned by their individual workflows.

pub(crate) const SELECTED_HTTP_MAXIMUM_HEADER_BYTES: usize = 65_536;
pub(crate) const SELECTED_HTTP_MAXIMUM_HEADER_FIELDS: usize = 64;

pub(crate) const SELECTED_STANDARD_MAXIMUM_RESPONSE_BYTES: usize = 2_097_152;
pub(crate) const SELECTED_LARGE_MAXIMUM_RESPONSE_BYTES: usize = 8_388_608;

pub(crate) const SELECTED_INVENTORY_MAXIMUM_LINE_BYTES: usize = 16_384;
pub(crate) const SELECTED_STANDARD_MAXIMUM_INVENTORY_ROWS: usize = 15_000;
pub(crate) const SELECTED_LARGE_MAXIMUM_INVENTORY_ROWS: usize = 50_000;
