//! Causal single-station detection records and bounded candidate detector state.
//!
//! This crate implements what planning document 03 section 5 lane C item 1 and
//! the completion matrix's SC-SP-01 permit in parallel with DSP Gate A: the
//! detector and picker implementations, compatibility paths to the neutral
//! product contracts, bounded detector state, and synthetic invariants.
//!
//! It deliberately does **not** do three things.
//!
//! It does not select the baseline. Document 08 section 5.1 requires that
//! choice to come from a narrow development-only comparison among interpretable
//! methods, and that comparison needs the primary development corpus and Gate A.
//! What is here is one such method, implemented so the comparison has something
//! to compare.
//!
//! It does not tune on real data. Lane C item 3 forbids it until Gate A passes,
//! and every threshold in [`recursive_sta_lta::Config::unselected`] is a
//! placeholder that says so on every record it produces.
//!
//! It does not declare events. A candidate is a threshold crossing on one
//! stream. Association, location, magnitude, and any decision to tell a person
//! anything are later iterations behind their own gates.

pub mod baer_kradolfer;
pub mod candidate;
pub mod detector;
pub mod p_pick;
pub mod phase_criteria;
pub mod pick;
pub mod polarization;
pub mod recursive_sta_lta;
pub mod refine;
pub mod s_pick;
/// Compatibility path for the shared station-product timing contracts.
pub mod timing {
    pub use eew_products::timing::*;
}

pub use baer_kradolfer::{
    Config as BaerKradolferConfig, DETECTOR as BAER_KRADOLFER_DETECTOR,
    DETECTOR_VERSION as BAER_KRADOLFER_DETECTOR_VERSION, Detector as BaerKradolferDetector,
};
pub use candidate::{
    CandidateLatency, DETECTION_CANDIDATE_SCHEMA, DETECTION_CANDIDATE_SCHEMA_V1,
    DETECTION_CANDIDATE_SCHEMA_V2, DetectionCandidate, DetectorIdentity, Eligibility,
    EligibilityReason, InputCondition, InputLineage, StreamIdentity,
};
pub use detector::{
    CandidateDetector, DetectorConfiguration, Onset, Phase, ResetReason, Step, ThresholdBasis,
};
pub use p_pick::{
    ArrivalHistory, FirstMotion, Outcome as POutcome, Rejected as PRejected, Support as PSupport,
};
pub use pick::{
    ComponentEvidence, OnsetQuality, OnsetUncertainty, PHASE_PICK_SCHEMA, PHASE_PICK_SCHEMA_V1,
    PHASE_PICK_SCHEMA_V2, PhaseFamily, PhasePick, PickConfidence, PickState, PickerIdentity,
    Polarity, RefinerIdentity,
};
pub use polarization::{Covariance, Polarization, Unavailable as PolarizationUnavailable, Zne};
pub use recursive_sta_lta::{
    Config as StaLtaConfig, DETECTOR as STA_LTA_DETECTOR,
    DETECTOR_VERSION as STA_LTA_DETECTOR_VERSION, Detector as StaLtaDetector, Thresholds, Windows,
};
pub use refine::{Refinement, Refused as RefinementRefused, Window as RefinementWindow};
pub use s_pick::{
    AmplitudeEvolution, Outcome as SOutcome, Rejected as SRejected, Support as SSupport,
};
pub use timing::{
    MonotonicClockScope, MonotonicInterval, PICK_PROCESSING_TIMING_SCHEMA, PickProcessingTiming,
    RefinementWaitBasis, STATION_PROCESSING_TIMING_SCHEMA, StationMonotonicBoundaries,
    StationProcessingTiming, StationTimingError, StationUtcBoundaries,
};
