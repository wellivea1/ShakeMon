//! The `DetectionCandidate` record contract, from planning document 08
//! section 3.1.
//!
//! A candidate is a statement that a detector's characteristic value crossed
//! its threshold on one stream. It is **not** an event, not a phase, and not a
//! reason to alert anyone. Section 5.1 requires that candidates be created
//! "without declaring an event", and the type is built so that it cannot: it
//! carries no location, no magnitude, no association, and no severity.
//!
//! Every field document 08 lists is present or explicitly unavailable. A record
//! that silently omitted its detector version, its eligibility state, or its
//! latency decomposition would be one that could not be compared with another
//! run, and comparison is the entire purpose of keeping it.

use eew_domain::{MonotonicTimestamp, UtcTimestamp};
use serde::Serialize;

/// This record's contract.
pub const DETECTION_CANDIDATE_SCHEMA: &str = "eew.detection-candidate/1";

/// The exact stream a candidate came from, and the metadata it was read under.
///
/// The epoch travels with the identity because a station's response, azimuth,
/// or sample rate can change underneath a canonical name. Two candidates from
/// one stream under different epochs are not two observations of one
/// instrument.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct StreamIdentity {
    /// FDSN canonical source identifier.
    pub canonical_source: String,
    /// The network and station, kept separately so a consumer does not parse.
    pub network: String,
    pub station: String,
    /// The provider the samples arrived from.
    pub provider: String,
    /// The metadata epoch the samples were interpreted under.
    pub metadata_epoch: String,
    /// The component this candidate was computed on, when it was one component.
    ///
    /// `None` for a detector reading a composed multi-component representation,
    /// which is a different claim from reading a named component.
    pub component: Option<String>,
}

/// Which detector produced a candidate, and under what configuration.
///
/// Both, because a threshold change is not a code change and a code change is
/// not a threshold change. A comparison that could not tell them apart would
/// attribute a difference to the wrong cause.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DetectorIdentity {
    /// The method, named rather than implied.
    pub detector: String,
    /// The implementation version.
    pub detector_version: String,
    /// A digest of the exact configuration in force.
    pub configuration_sha256: String,
    /// The threshold set's own version, which moves independently of the code.
    pub threshold_version: String,
}

/// Where the time between ground motion and a candidate went.
///
/// Separate components rather than one total: document 08 section 8.2 requires
/// observation wait, preprocessing, queue, and compute to be reported
/// separately, and a total that cannot be decomposed cannot be improved or
/// checked. `None` means not measured, never zero.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct CandidateLatency {
    /// Waiting for enough samples to exist to decide at all.
    pub observation_wait_nanos: Option<u64>,
    /// Filtering, response correction, resampling, orientation.
    pub preprocessing_nanos: Option<u64>,
    /// Time spent queued before this stage ran.
    pub queue_nanos: Option<u64>,
    /// The detector's own compute for this decision.
    pub compute_nanos: Option<u64>,
}

/// Whether the detector was permitted to use this stream, and why not.
///
/// Section 5.1 requires noise state to update "only under explicit eligibility
/// rules". This is that rule's answer, retained on the record so a candidate
/// can be read without re-deriving the health it was judged under.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Eligibility {
    /// Usable, and the noise state may learn from it.
    Eligible,
    /// Usable for detection, but not permitted to update the noise state.
    ///
    /// The distinction that keeps a detector from learning that an earthquake
    /// is the new normal.
    DetectOnly,
    /// Not usable. No candidate is produced and no state is updated.
    Excluded,
}

/// Why a stream was not fully eligible.
///
/// Carried as this project's own vocabulary rather than free text, so a
/// consumer can count them.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum EligibilityReason {
    /// Health said to exclude the stream.
    HealthExcluded,
    /// Health said to downweight it.
    HealthDegraded,
    /// Health could not judge it.
    HealthUnknown,
    /// The noise estimate has not converged since the last reset.
    NoiseWarmup { samples_remaining: u32 },
    /// The window is not continuous with the previous one.
    Discontinuity,
    /// Samples are present but their timing basis is not trustworthy.
    TimingUnqualified,
    /// The detector is above threshold, so the noise state is held.
    ///
    /// Not a fault. This is the rule working: a detector that updated its
    /// background during a signal would raise its own threshold out from under
    /// the arrival it is measuring.
    AboveThreshold,
}

/// The state of the input at the moment a candidate was formed.
///
/// Document 08 section 3.1 requires gap, overlap, clipping, saturation, warmup,
/// and degraded state to be retained. They are flags rather than a single
/// "quality" number because they are not interchangeable and a consumer needs
/// to know which one happened.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub struct InputCondition {
    pub gap: bool,
    pub overlap: bool,
    pub clipped: bool,
    pub saturated: bool,
    pub warming_up: bool,
    pub degraded: bool,
}

/// What produced the representation the detector read.
///
/// Document 08 section 3.1 requires filter, response, resampling, orientation,
/// and reset lineage. Without it, two candidates computed from differently
/// processed samples are indistinguishable.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct InputLineage {
    /// The composed pipeline that produced the samples.
    pub pipeline_identity: String,
    /// The physical or count unit the detector read.
    pub unit: String,
    /// Whether the representation is response-corrected.
    pub response_corrected: bool,
    /// The sample rate the detector actually ran at.
    pub sample_rate_hz: f64,
    /// Whether the samples are in a canonical orientation.
    pub canonical_orientation: bool,
    /// Why the detector's own state was last reset, if it was.
    pub reset_reasons: Vec<String>,
    /// The raw capture or archive this ultimately came from, when known.
    pub source_reference: Option<String>,
}

/// One candidate detection on one stream.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DetectionCandidate {
    pub schema_version: &'static str,
    /// Stable identity for this candidate.
    pub candidate_id: String,
    pub stream: StreamIdentity,
    pub detector: DetectorIdentity,

    /// The first sample time the detector's current state was built from.
    pub first_sample_utc: UtcTimestamp,
    /// The latest sample time used to reach this decision.
    pub latest_sample_utc: UtcTimestamp,
    /// When the candidate was created, on the wall clock.
    pub created_at_utc: UtcTimestamp,
    /// When it was created, on the monotonic clock latency is measured against.
    pub created_at_monotonic: MonotonicTimestamp,

    /// The instant the characteristic value first crossed the threshold.
    ///
    /// Retained separately from the creation time and never revised. Section
    /// 5.1 requires the first crossing to be kept: a detector that reported the
    /// moment it finished deciding would report a later onset for a stronger
    /// signal, which is backwards.
    pub first_crossing_utc: UtcTimestamp,

    /// The characteristic value at the crossing.
    pub characteristic_value: f64,
    /// The threshold it crossed.
    pub threshold: f64,
    /// The peak characteristic value seen while above threshold.
    pub peak_characteristic_value: f64,

    pub eligibility: Eligibility,
    pub eligibility_reasons: Vec<EligibilityReason>,
    pub condition: InputCondition,
    pub lineage: InputLineage,
    pub latency: CandidateLatency,

    /// Always false. A candidate is not an event and this record cannot carry
    /// one; the field exists so that a reader looking for the claim finds it
    /// denied rather than absent.
    pub declares_event: bool,
    pub experimental: bool,
    pub warning_capability: bool,
}

impl DetectionCandidate {
    /// Whether this record is internally coherent.
    ///
    /// # Errors
    ///
    /// Returns [`CandidateError`] when the record contradicts itself. A record
    /// that cannot be trusted to describe its own production is worse than no
    /// record, because it will be counted.
    pub fn validate(&self) -> Result<(), CandidateError> {
        if self.schema_version != DETECTION_CANDIDATE_SCHEMA {
            return Err(CandidateError::UnsupportedSchema {
                observed: self.schema_version.to_owned(),
            });
        }
        if self.declares_event || self.warning_capability {
            return Err(CandidateError::DeclaresMoreThanACandidate);
        }
        if self.latest_sample_utc < self.first_sample_utc {
            return Err(CandidateError::SampleRangeReversed);
        }
        if self.first_crossing_utc < self.first_sample_utc
            || self.first_crossing_utc > self.latest_sample_utc
        {
            return Err(CandidateError::CrossingOutsideSamples);
        }
        if !self.characteristic_value.is_finite()
            || !self.threshold.is_finite()
            || !self.peak_characteristic_value.is_finite()
        {
            return Err(CandidateError::NonFiniteValue);
        }
        if self.peak_characteristic_value < self.characteristic_value {
            return Err(CandidateError::PeakBelowCrossing);
        }
        if self.eligibility == Eligibility::Excluded {
            // An excluded stream produces no candidate at all. One that exists
            // and says it was excluded is a contradiction, not a record.
            return Err(CandidateError::ExcludedStreamProducedACandidate);
        }
        if self.eligibility == Eligibility::DetectOnly && self.eligibility_reasons.is_empty() {
            return Err(CandidateError::RestrictedWithoutReason);
        }
        if self.lineage.sample_rate_hz <= 0.0 || !self.lineage.sample_rate_hz.is_finite() {
            return Err(CandidateError::UnusableSampleRate);
        }
        Ok(())
    }
}

/// Why a candidate record was refused.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CandidateError {
    #[error("schema {observed} is not supported")]
    UnsupportedSchema { observed: String },
    #[error("a candidate may not declare an event or a warning capability")]
    DeclaresMoreThanACandidate,
    #[error("the latest sample precedes the first")]
    SampleRangeReversed,
    #[error("the first crossing lies outside the samples it was found in")]
    CrossingOutsideSamples,
    #[error("a characteristic value, threshold, or peak is not finite")]
    NonFiniteValue,
    #[error("the peak characteristic value is below the crossing value")]
    PeakBelowCrossing,
    #[error("an excluded stream produced a candidate")]
    ExcludedStreamProducedACandidate,
    #[error("a restricted stream produced a candidate without saying why it was restricted")]
    RestrictedWithoutReason,
    #[error("the sample rate is not usable")]
    UnusableSampleRate,
}
