//! Opt-in, bounded observations of the actual station processing path.
use eew_detect::{
    Phase,
    candidate::Eligibility,
    p_pick,
    phase_criteria::PhaseCriteria,
    pick::PhaseFamily,
    polarization::{Polarization, Unavailable},
    refine, s_pick,
};
use eew_domain::UtcTimestamp;
use serde::Serialize;

use crate::FrameResetReason;

pub const STATION_FRAME_DIAGNOSTICS_SCHEMA: &str = "eew.station-frame-diagnostics/1";

/// Actual detector reports and candidate dispositions for one successful frame.
/// Ranges index the original canonical array, including its skipped invalid
/// prefix. They are bounded by the offered samples; candidate dispositions by
/// the processor's existing candidate bounds. No record survives a failed frame.
/// This is observation, not selected/calibrated method readiness or phase truth.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct StationFrameDiagnostics {
    pub schema_version: &'static str,
    pub method_ranges: Vec<DetectorObservationRange>,
    pub declined_picks: Vec<DeclinedPick>,
    pub deferred_picks: Vec<DeferredPick>,
    pub discarded_pending_candidates: Vec<DiscardedPendingCandidate>,
    /// Measurements supplied to phase assessment for each emitted pick.
    /// Empty frames retain their earlier serialized diagnostic shape.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pick_assessments: Vec<PickAssessment>,
    /// Original measurements for every candidate that reached AIC scoring.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub refinement_assessments: Vec<RefinementAssessment>,
}

impl Default for StationFrameDiagnostics {
    fn default() -> Self {
        Self {
            schema_version: STATION_FRAME_DIAGNOSTICS_SCHEMA,
            method_ranges: Vec::new(),
            declined_picks: Vec::new(),
            deferred_picks: Vec::new(),
            discarded_pending_candidates: Vec::new(),
            pick_assessments: Vec::new(),
            refinement_assessments: Vec::new(),
        }
    }
}

/// Read-only state around the actual detector call, plus its returned report.
/// Characteristic availability is the detector's getter before/after the call,
/// not an inference from the returned numeric placeholder during warmup.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct DetectorSampleObservation {
    pub phase_before: Phase,
    pub phase_after: Phase,
    pub characteristic_available_before: bool,
    pub characteristic_available_after: bool,
    pub noise_updated: bool,
    pub sample_count_advanced: bool,
    pub eligibility: Eligibility,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DetectorObservationRange {
    pub first_canonical_sample_index: usize,
    pub end_canonical_sample_index_exclusive: usize,
    pub observation: DetectorSampleObservation,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DeclinedPick {
    pub candidate_id: String,
    pub refusal: PickRefusal,
    /// Authoritative IEEE-754 bits for every numeric rejection field, including
    /// nonfinite values whose ordinary JSON numeric projection is null.
    pub numeric_f64_bits: Vec<RefusalNumericBits>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct RefusalNumericBits {
    pub field: &'static str,
    pub bits_le: [u8; 8],
}

impl DeclinedPick {
    pub(crate) fn new(candidate_id: String, refusal: PickRefusal) -> Self {
        let fields = match refusal {
            PickRefusal::P {
                reason:
                    p_pick::Rejected::NoArrival { measured, required }
                    | p_pick::Rejected::NotRectilinear { measured, required },
            }
            | PickRefusal::S {
                reason:
                    s_pick::Rejected::NoArrival { measured, required }
                    | s_pick::Rejected::NotRectilinear { measured, required },
                ..
            } => Some(("measured", measured, "required", required)),
            PickRefusal::P {
                reason:
                    p_pick::Rejected::OnsetNotRefined {
                        detail: refine::Refused::InsufficientSeparation { ratio, required },
                    },
            }
            | PickRefusal::S {
                reason:
                    s_pick::Rejected::OnsetNotRefined {
                        detail: refine::Refused::InsufficientSeparation { ratio, required },
                    },
                ..
            } => Some(("detail.ratio", ratio, "detail.required", required)),
            _ => None,
        };
        let numeric_f64_bits = fields.map_or_else(Vec::new, |(a, x, b, y)| {
            vec![
                RefusalNumericBits {
                    field: a,
                    bits_le: x.to_le_bytes(),
                },
                RefusalNumericBits {
                    field: b,
                    bits_le: y.to_le_bytes(),
                },
            ]
        });
        Self {
            candidate_id,
            refusal,
            numeric_f64_bits,
        }
    }
}

/// The actual terminal path's typed rejection. The S path is reached only after
/// the P path's NotFirstArrival rejection; its previous onset remains visible.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(tag = "path", rename_all = "snake_case")]
pub enum PickRefusal {
    P {
        reason: p_pick::Rejected,
    },
    S {
        previous_onset_index: u64,
        reason: s_pick::Rejected,
    },
}

/// A retryable wait, not a terminal decline or an additional candidate.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DeferredPick {
    pub candidate_id: String,
    pub refusal: refine::Refused,
}

/// Pending work cleared by an actual state reset; separate from pick rejection.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DiscardedPendingCandidate {
    pub candidate_id: String,
    pub reset_reason: FrameResetReason,
}

/// The score search and polarization from the same candidate review.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RefinementAssessment {
    pub candidate_id: String,
    pub first_crossing_index: u64,
    pub first_crossing_utc: UtcTimestamp,
    pub window: refine::ScoredWindow,
    pub window_first_utc: UtcTimestamp,
    pub window_last_utc: UtcTimestamp,
    pub winning_utc: UtcTimestamp,
    /// Explicit covariance cutoff when the configuration uses the scored end.
    /// Omission denotes covariance through the end of the frame's valid suffix.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub polarization_end_index: Option<u64>,
    pub polarization: Result<Polarization, Unavailable>,
    /// Rectilinearity, horizontality and horizontal energy fraction.
    pub polarization_bits_le: Option<[[u8; 8]; 3]>,
}

/// Actual phase-assessment arguments, not a phase correctness label.
/// Indices share the processor's sample counter since the last reset. The
/// refinement assessment records the covariance cutoff. Energy is split at the
/// candidate crossing over the recorded bounds. The phase criteria carry the
/// thresholds used to name its family. The P path ignores first motion for a
/// subsequent arrival; recording that argument does not make it S evidence.
/// The little-endian f64 arrays are authoritative even if a nonfinite ordinary
/// JSON measurement projects to null. Their order follows the named fields of
/// Polarization, AmplitudeEvolution and FirstMotion respectively.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PickAssessment {
    pub candidate_id: String,
    pub family: PhaseFamily,
    pub picker: &'static str,
    pub previous_onset_index: Option<u64>,
    pub first_crossing_index: u64,
    pub refined_onset_index: u64,
    pub energy_start_index: u64,
    pub energy_end_index_inclusive: u64,
    pub polarization: Result<Polarization, Unavailable>,
    pub amplitude_evolution: s_pick::AmplitudeEvolution,
    pub p_path_first_motion: Option<p_pick::FirstMotion>,
    pub phase_criteria: PhaseCriteria,
    /// Rectilinearity, horizontality, horizontal energy fraction.
    pub polarization_bits_le: Option<[[u8; 8]; 3]>,
    /// Horizontal growth, vertical growth.
    pub amplitude_evolution_bits_le: [[u8; 8]; 2],
    /// Vertical amplitude, background amplitude.
    pub p_path_first_motion_bits_le: Option<[[u8; 8]; 2]>,
}

impl StationFrameDiagnostics {
    pub(crate) fn record_sample(&mut self, index: usize, observation: DetectorSampleObservation) {
        if let Some(last) = self.method_ranges.last_mut()
            && last.end_canonical_sample_index_exclusive == index
            && last.observation == observation
        {
            last.end_canonical_sample_index_exclusive = index + 1;
        } else {
            self.method_ranges.push(DetectorObservationRange {
                first_canonical_sample_index: index,
                end_canonical_sample_index_exclusive: index + 1,
                observation,
            });
        }
    }
}
