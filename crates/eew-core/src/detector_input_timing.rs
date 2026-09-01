//! Disjoint timing semantics for detector-input frames.
//!
//! `DetectorInputFrameSummary::observation_wait_nanos` was introduced with
//! arrival-to-output semantics: it includes both pre-processing accumulation
//! and the measured processing interval. This module provides the explicit
//! decomposition required by the detector/picker evaluation contract without
//! changing or ambiguously reinterpreting the released summary field.

use eew_domain::{MonotonicTimestamp, UtcTimestamp};
use serde::Serialize;
use thiserror::Error;

use crate::{DetectorInputFrame, DetectorInputFrameSummary};

/// Stable identity for the disjoint timing decomposition.
pub const DETECTOR_INPUT_TIMING_BREAKDOWN_IDENTITY: &str =
    "eew-core/detector-input-timing-breakdown/1";

/// Disjoint timing intervals for one detector-input frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct DetectorInputTimingBreakdown {
    pub schema_version: &'static str,
    pub method_identity: &'static str,
    pub first_observed_at_monotonic: MonotonicTimestamp,
    pub processing_started_at_monotonic: MonotonicTimestamp,
    pub processing_completed_at_monotonic: MonotonicTimestamp,
    pub processing_started_at_utc: UtcTimestamp,
    pub processing_completed_at_utc: UtcTimestamp,
    /// Time from the first observed component to the start of this processing
    /// call. It includes bounded component accumulation, deadline wait, and any
    /// caller scheduling delay, but excludes measured processing time.
    pub pre_processing_wait_nanos: u64,
    /// Time measured inside the processing call.
    pub processing_duration_nanos: u64,
    /// End-to-end elapsed time from first observation to frame availability.
    pub arrival_to_output_nanos: u64,
}

/// Inconsistent or non-monotonic timing retained by a frame summary.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum DetectorInputTimingError {
    #[error(
        "processing started at {processing_started_nanos} before first observation at {first_observed_nanos}"
    )]
    ProcessingStartedBeforeFirstObservation {
        first_observed_nanos: u64,
        processing_started_nanos: u64,
    },
    #[error(
        "processing completed at {processing_completed_nanos} before it started at {processing_started_nanos}"
    )]
    ProcessingCompletedBeforeStart {
        processing_started_nanos: u64,
        processing_completed_nanos: u64,
    },
    #[error(
        "recorded processing duration {recorded_nanos} does not equal derived duration {derived_nanos}"
    )]
    ProcessingDurationMismatch {
        recorded_nanos: u64,
        derived_nanos: u64,
    },
    #[error(
        "legacy arrival-to-output duration {recorded_nanos} does not equal derived duration {derived_nanos}"
    )]
    ArrivalToOutputMismatch {
        recorded_nanos: u64,
        derived_nanos: u64,
    },
    #[error("detector-input timing decomposition overflowed")]
    Overflow,
}

impl DetectorInputFrameSummary {
    /// Returns disjoint pre-processing, processing, and arrival-to-output
    /// intervals after validating the retained clock relationships.
    ///
    /// # Errors
    ///
    /// Returns an error if timestamps move backwards, a retained duration does
    /// not match the timestamps, or the decomposition cannot be represented.
    pub fn timing_breakdown(
        &self,
    ) -> Result<DetectorInputTimingBreakdown, DetectorInputTimingError> {
        timing_breakdown_from_boundaries(
            self.first_observed_at_monotonic,
            self.processing_started_at_monotonic,
            self.processing_completed_at_monotonic,
            self.processing_started_at_utc,
            self.processing_completed_at_utc,
            self.processing_duration_nanos,
            self.observation_wait_nanos,
        )
    }
}

pub(crate) fn timing_breakdown_from_boundaries(
    first_observed_at_monotonic: MonotonicTimestamp,
    processing_started_at_monotonic: MonotonicTimestamp,
    processing_completed_at_monotonic: MonotonicTimestamp,
    processing_started_at_utc: UtcTimestamp,
    processing_completed_at_utc: UtcTimestamp,
    processing_duration_nanos: u64,
    observation_wait_nanos: u64,
) -> Result<DetectorInputTimingBreakdown, DetectorInputTimingError> {
    let first_observed_nanos = first_observed_at_monotonic.nanos();
    let processing_started_nanos = processing_started_at_monotonic.nanos();
    let processing_completed_nanos = processing_completed_at_monotonic.nanos();

    let pre_processing_wait_nanos = processing_started_nanos
        .checked_sub(first_observed_nanos)
        .ok_or(
            DetectorInputTimingError::ProcessingStartedBeforeFirstObservation {
                first_observed_nanos,
                processing_started_nanos,
            },
        )?;
    let derived_processing_duration_nanos = processing_completed_nanos
        .checked_sub(processing_started_nanos)
        .ok_or(DetectorInputTimingError::ProcessingCompletedBeforeStart {
            processing_started_nanos,
            processing_completed_nanos,
        })?;
    if derived_processing_duration_nanos != processing_duration_nanos {
        return Err(DetectorInputTimingError::ProcessingDurationMismatch {
            recorded_nanos: processing_duration_nanos,
            derived_nanos: derived_processing_duration_nanos,
        });
    }

    let arrival_to_output_nanos = pre_processing_wait_nanos
        .checked_add(derived_processing_duration_nanos)
        .ok_or(DetectorInputTimingError::Overflow)?;
    if arrival_to_output_nanos != observation_wait_nanos {
        return Err(DetectorInputTimingError::ArrivalToOutputMismatch {
            recorded_nanos: observation_wait_nanos,
            derived_nanos: arrival_to_output_nanos,
        });
    }

    Ok(DetectorInputTimingBreakdown {
        schema_version: "eew.detector-input-timing-breakdown/1",
        method_identity: DETECTOR_INPUT_TIMING_BREAKDOWN_IDENTITY,
        first_observed_at_monotonic,
        processing_started_at_monotonic,
        processing_completed_at_monotonic,
        processing_started_at_utc,
        processing_completed_at_utc,
        pre_processing_wait_nanos,
        processing_duration_nanos: derived_processing_duration_nanos,
        arrival_to_output_nanos,
    })
}

impl DetectorInputFrame {
    /// Returns the validated disjoint timing breakdown for this frame.
    ///
    /// # Errors
    ///
    /// Returns an error when the retained summary clocks or durations are
    /// internally inconsistent.
    pub fn timing_breakdown(
        &self,
    ) -> Result<DetectorInputTimingBreakdown, DetectorInputTimingError> {
        self.summary().timing_breakdown()
    }
}
