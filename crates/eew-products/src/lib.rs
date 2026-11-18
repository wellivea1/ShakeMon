//! Versioned scientific product contracts for experimental EEW visualization.
//!
//! This crate owns the types that travel between the scientific core and any
//! client. It deliberately contains contracts and the small deterministic
//! computations that define them, not detection, association, or estimation.
//!
//! Three contract rules are enforced by construction rather than by review:
//!
//! * a magnitude state of "unavailable" cannot carry a value
//!   ([`source::MagnitudeEstimate`]);
//! * a finite-fault revision cannot exist without geometry
//!   ([`source::SourceGeometry`]);
//! * there is no untagged intensity or ground-motion field — every grid names
//!   its [`ground_motion::ProductKind`], and every intensity names its scale
//!   ([`intensity::IntensityEstimate`]).
//!
//! Nothing in this crate constitutes a calibrated model, and no product it
//! describes may be presented as an official warning.

#![forbid(unsafe_code)]

pub mod arrival;
pub mod detection;
pub mod direct_motion;
pub mod geometry;
pub mod grid;
pub mod ground_motion;
pub mod ground_motion_v2;
pub mod intensity;
pub mod jma_bulletin;
pub mod local_magnitude;
pub mod motion_envelope;
pub mod phase_pick;
pub mod post_event;
pub mod rupture;
pub mod site;
pub mod site_arrival;
pub mod site_motion;
pub mod source;
pub mod source_intensity;
pub mod source_prediction;
pub mod source_v2;
pub mod station_intensity;
pub mod timing;

use thiserror::Error;

/// Errors raised when a product violates its contract.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ProductError {
    /// A field carried a value outside its declared domain.
    #[error("{field} {requirement}")]
    Invalid {
        /// The field at fault.
        field: String,
        /// What the field is required to satisfy.
        requirement: String,
    },
    /// A per-cell array did not match the grid it belongs to.
    #[error("{field} has {actual} entries but the grid has {expected} cells")]
    CellCountMismatch {
        /// The array at fault.
        field: String,
        /// Cells in the grid.
        expected: usize,
        /// Entries supplied.
        actual: usize,
    },
    /// A source-dependent product omitted its source revision.
    #[error("product kind {kind} requires a source revision identity")]
    MissingSourceRevision {
        /// The product kind that requires a revision.
        kind: &'static str,
    },
}

impl ProductError {
    pub(crate) fn invalid(field: &str, requirement: &str) -> Self {
        Self::Invalid {
            field: field.to_owned(),
            requirement: requirement.to_owned(),
        }
    }
}

/// Claim boundary that every user-facing surface must carry.
pub const CLAIM_BOUNDARY: &str = concat!(
    "EXPERIMENTAL REPLAY / RESEARCH SOFTWARE. ",
    "NOT AN OFFICIAL EARTHQUAKE WARNING SOURCE. ",
    "DO NOT USE FOR PROTECTIVE ACTION."
);

/// Whether this build claims software completion. It does not.
pub const SOFTWARE_COMPLETE: bool = false;
/// Whether this build claims operational qualification. It does not.
pub const OPERATIONALLY_QUALIFIED: bool = false;
/// Whether this build provides any warning capability. It does not.
pub const WARNING_CAPABILITY: bool = false;

/// Compile-time guard on the claim flags.
///
/// This is deliberately not a test. Flipping any of these constants should fail
/// the build outright, so the claim boundary cannot be relaxed by editing one
/// line and having only a test turn red.
const _: () = {
    assert!(!SOFTWARE_COMPLETE);
    assert!(!OPERATIONALLY_QUALIFIED);
    assert!(!WARNING_CAPABILITY);
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_claim_boundary_names_all_three_limits() {
        assert!(CLAIM_BOUNDARY.contains("EXPERIMENTAL"));
        assert!(CLAIM_BOUNDARY.contains("NOT AN OFFICIAL"));
        assert!(CLAIM_BOUNDARY.contains("DO NOT USE FOR PROTECTIVE ACTION"));
    }

    #[test]
    fn errors_describe_the_field_at_fault() {
        let error = ProductError::CellCountMismatch {
            field: "values".to_owned(),
            expected: 16,
            actual: 15,
        };
        let text = error.to_string();
        assert!(text.contains("values") && text.contains("16") && text.contains("15"));
    }
}
