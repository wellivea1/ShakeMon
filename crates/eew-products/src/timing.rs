//! Disjoint station-observation processing timing.
//!
//! Every duration here is computed only from process-monotonic endpoints. UTC
//! values remain separately typed boundary evidence and are never subtracted
//! from monotonic time. The serialized endpoints are comparable only within
//! this one producer timeline; a monotonic origin has no cross-process meaning.

use eew_domain::{DurationNanos, MonotonicTimestamp, UtcTimestamp};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Current disjoint station-processing timing contract.
pub const STATION_PROCESSING_TIMING_SCHEMA: &str = "eew.station-processing-timing/1";
/// Current phase-pick timing contract.
pub const PICK_PROCESSING_TIMING_SCHEMA: &str = "eew.pick-processing-timing/1";

/// Where serialized monotonic endpoints may be compared.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MonotonicClockScope {
    /// Endpoints share the producing process's injected monotonic origin.
    ProducerProcessTimeline,
}

/// One measured interval in a single process-monotonic clock domain.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MonotonicInterval {
    pub started_at: MonotonicTimestamp,
    pub completed_at: MonotonicTimestamp,
    pub duration: DurationNanos,
}

impl MonotonicInterval {
    /// Builds one interval and proves that it does not run backwards.
    ///
    /// # Errors
    ///
    /// Returns [`StationTimingError`] when completion precedes start.
    pub fn measured(
        started_at: MonotonicTimestamp,
        completed_at: MonotonicTimestamp,
    ) -> Result<Self, StationTimingError> {
        measured_interval("interval", started_at, completed_at)
    }

    fn validate_named(self, interval: &'static str) -> Result<(), StationTimingError> {
        let derived = self
            .completed_at
            .nanos()
            .checked_sub(self.started_at.nanos())
            .ok_or(StationTimingError::IntervalReversed { interval })?;
        if self.duration.nanos() != derived {
            return Err(StationTimingError::DurationMismatch {
                interval,
                recorded_nanos: self.duration.nanos(),
                derived_nanos: derived,
            });
        }
        Ok(())
    }
}

/// UTC boundaries retained without using them for duration arithmetic.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StationUtcBoundaries {
    pub preprocessing_started_at: UtcTimestamp,
    pub preprocessing_completed_at: UtcTimestamp,
    pub product_created_at: UtcTimestamp,
}

/// Monotonic endpoints from which every disjoint interval is derived.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StationMonotonicBoundaries {
    pub first_observed_at: MonotonicTimestamp,
    pub preprocessing_started_at: MonotonicTimestamp,
    pub preprocessing_completed_at: MonotonicTimestamp,
    pub adapter_started_at: MonotonicTimestamp,
    pub product_created_at: MonotonicTimestamp,
}

/// Disjoint timing for one completed detection or pick production call.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StationProcessingTiming {
    pub schema_version: String,
    pub monotonic_clock_scope: MonotonicClockScope,
    pub utc: StationUtcBoundaries,
    /// First component observation through preprocessing start.
    pub observation_accumulation: MonotonicInterval,
    /// Work inside the detector-input preprocessing call.
    pub preprocessing_compute: MonotonicInterval,
    /// Completed detector input through station-adapter start.
    pub adapter_handoff: MonotonicInterval,
    /// Work inside the station adapter, including completed refinement.
    pub adapter_compute: MonotonicInterval,
    /// First component observation through completed station product.
    pub arrival_to_product: MonotonicInterval,
}

impl StationProcessingTiming {
    /// Derives the complete timeline from separately typed UTC and monotonic
    /// boundaries.
    ///
    /// # Errors
    ///
    /// Returns [`StationTimingError`] when a boundary moves backwards or the
    /// intervals cannot be represented.
    pub fn from_boundaries(
        utc: StationUtcBoundaries,
        monotonic: StationMonotonicBoundaries,
    ) -> Result<Self, StationTimingError> {
        let timing = Self {
            schema_version: STATION_PROCESSING_TIMING_SCHEMA.to_owned(),
            monotonic_clock_scope: MonotonicClockScope::ProducerProcessTimeline,
            utc,
            observation_accumulation: measured_interval(
                "observation_accumulation",
                monotonic.first_observed_at,
                monotonic.preprocessing_started_at,
            )?,
            preprocessing_compute: measured_interval(
                "preprocessing_compute",
                monotonic.preprocessing_started_at,
                monotonic.preprocessing_completed_at,
            )?,
            adapter_handoff: measured_interval(
                "adapter_handoff",
                monotonic.preprocessing_completed_at,
                monotonic.adapter_started_at,
            )?,
            adapter_compute: measured_interval(
                "adapter_compute",
                monotonic.adapter_started_at,
                monotonic.product_created_at,
            )?,
            arrival_to_product: measured_interval(
                "arrival_to_product",
                monotonic.first_observed_at,
                monotonic.product_created_at,
            )?,
        };
        timing.validate()?;
        Ok(timing)
    }

    /// Validates a decoded timeline and exact recomposition.
    ///
    /// # Errors
    ///
    /// Returns [`StationTimingError`] for an unsupported schema, invalid
    /// interval, discontinuity, or total mismatch.
    pub fn validate(&self) -> Result<(), StationTimingError> {
        if self.schema_version != STATION_PROCESSING_TIMING_SCHEMA {
            return Err(StationTimingError::UnsupportedSchema {
                observed: self.schema_version.clone(),
            });
        }
        if self.utc.preprocessing_completed_at < self.utc.preprocessing_started_at {
            return Err(StationTimingError::UtcBoundaryReversed {
                earlier: "preprocessing_started_at",
                later: "preprocessing_completed_at",
            });
        }
        if self.utc.product_created_at < self.utc.preprocessing_completed_at {
            return Err(StationTimingError::UtcBoundaryReversed {
                earlier: "preprocessing_completed_at",
                later: "product_created_at",
            });
        }
        for (name, interval) in [
            ("observation_accumulation", self.observation_accumulation),
            ("preprocessing_compute", self.preprocessing_compute),
            ("adapter_handoff", self.adapter_handoff),
            ("adapter_compute", self.adapter_compute),
            ("arrival_to_product", self.arrival_to_product),
        ] {
            interval.validate_named(name)?;
        }
        for (earlier_name, earlier, later_name, later) in [
            (
                "observation_accumulation",
                self.observation_accumulation,
                "preprocessing_compute",
                self.preprocessing_compute,
            ),
            (
                "preprocessing_compute",
                self.preprocessing_compute,
                "adapter_handoff",
                self.adapter_handoff,
            ),
            (
                "adapter_handoff",
                self.adapter_handoff,
                "adapter_compute",
                self.adapter_compute,
            ),
        ] {
            if earlier.completed_at != later.started_at {
                return Err(StationTimingError::Discontinuous {
                    earlier: earlier_name,
                    later: later_name,
                });
            }
        }
        if self.arrival_to_product.started_at != self.observation_accumulation.started_at
            || self.arrival_to_product.completed_at != self.adapter_compute.completed_at
        {
            return Err(StationTimingError::TotalBoundaryMismatch);
        }
        let recomposed = [
            self.observation_accumulation.duration.nanos(),
            self.preprocessing_compute.duration.nanos(),
            self.adapter_handoff.duration.nanos(),
            self.adapter_compute.duration.nanos(),
        ]
        .into_iter()
        .try_fold(0_u64, u64::checked_add)
        .ok_or(StationTimingError::Overflow)?;
        if recomposed != self.arrival_to_product.duration.nanos() {
            return Err(StationTimingError::TotalDurationMismatch {
                recorded_nanos: self.arrival_to_product.duration.nanos(),
                recomposed_nanos: recomposed,
            });
        }
        Ok(())
    }
}

/// How a phase-refinement observation duration was obtained.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RefinementWaitBasis {
    /// Exact declared sample count divided by the detector sample rate.
    DetectorSampleGrid,
}

/// Timing carried by a completed phase pick.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PickProcessingTiming {
    pub schema_version: String,
    pub station_processing: StationProcessingTiming,
    /// Post-candidate samples consumed by the refiner. This is observation,
    /// not compute, and therefore has no invented monotonic start boundary.
    pub refinement_observation_wait: DurationNanos,
    pub refinement_wait_basis: RefinementWaitBasis,
}

impl PickProcessingTiming {
    /// Creates the current pick timing contract.
    #[must_use]
    pub fn new(
        station_processing: StationProcessingTiming,
        refinement_observation_wait: DurationNanos,
    ) -> Self {
        Self {
            schema_version: PICK_PROCESSING_TIMING_SCHEMA.to_owned(),
            station_processing,
            refinement_observation_wait,
            refinement_wait_basis: RefinementWaitBasis::DetectorSampleGrid,
        }
    }

    /// Validates the schema and embedded station timeline.
    ///
    /// # Errors
    ///
    /// Returns [`StationTimingError`] when either contract is invalid.
    pub fn validate(&self) -> Result<(), StationTimingError> {
        if self.schema_version != PICK_PROCESSING_TIMING_SCHEMA {
            return Err(StationTimingError::UnsupportedSchema {
                observed: self.schema_version.clone(),
            });
        }
        self.station_processing.validate()
    }
}

/// Why a decoded or constructed station timeline was refused.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum StationTimingError {
    #[error("station timing schema {observed} is not supported")]
    UnsupportedSchema { observed: String },
    #[error("{interval} completes before it starts")]
    IntervalReversed { interval: &'static str },
    #[error("UTC boundary {later} precedes {earlier}")]
    UtcBoundaryReversed {
        earlier: &'static str,
        later: &'static str,
    },
    #[error("{interval} records {recorded_nanos} ns but its endpoints derive {derived_nanos} ns")]
    DurationMismatch {
        interval: &'static str,
        recorded_nanos: u64,
        derived_nanos: u64,
    },
    #[error("{earlier} does not end where {later} starts")]
    Discontinuous {
        earlier: &'static str,
        later: &'static str,
    },
    #[error("arrival-to-product endpoints do not cover the four disjoint intervals")]
    TotalBoundaryMismatch,
    #[error(
        "arrival-to-product records {recorded_nanos} ns but disjoint intervals sum to {recomposed_nanos} ns"
    )]
    TotalDurationMismatch {
        recorded_nanos: u64,
        recomposed_nanos: u64,
    },
    #[error("station timing duration overflowed")]
    Overflow,
}

fn measured_interval(
    interval: &'static str,
    started_at: MonotonicTimestamp,
    completed_at: MonotonicTimestamp,
) -> Result<MonotonicInterval, StationTimingError> {
    let duration = completed_at
        .nanos()
        .checked_sub(started_at.nanos())
        .ok_or(StationTimingError::IntervalReversed { interval })?;
    Ok(MonotonicInterval {
        started_at,
        completed_at,
        duration: DurationNanos::from_nanos(duration),
    })
}

#[cfg(test)]
mod tests {
    use super::{
        MonotonicInterval, StationMonotonicBoundaries, StationProcessingTiming, StationTimingError,
        StationUtcBoundaries,
    };
    use eew_domain::{DurationNanos, MonotonicTimestamp, UtcTimestamp};

    fn utc(value: i64) -> UtcTimestamp {
        UtcTimestamp::from_unix_nanos(value).expect("valid test UTC")
    }

    fn timing() -> StationProcessingTiming {
        StationProcessingTiming::from_boundaries(
            StationUtcBoundaries {
                preprocessing_started_at: utc(100),
                preprocessing_completed_at: utc(110),
                product_created_at: utc(120),
            },
            StationMonotonicBoundaries {
                first_observed_at: MonotonicTimestamp::from_nanos(1),
                preprocessing_started_at: MonotonicTimestamp::from_nanos(4),
                preprocessing_completed_at: MonotonicTimestamp::from_nanos(10),
                adapter_started_at: MonotonicTimestamp::from_nanos(12),
                product_created_at: MonotonicTimestamp::from_nanos(20),
            },
        )
        .expect("coherent timeline")
    }

    #[test]
    fn disjoint_intervals_recompose_the_total() {
        let timing = timing();
        assert_eq!(timing.observation_accumulation.duration.nanos(), 3);
        assert_eq!(timing.preprocessing_compute.duration.nanos(), 6);
        assert_eq!(timing.adapter_handoff.duration.nanos(), 2);
        assert_eq!(timing.adapter_compute.duration.nanos(), 8);
        assert_eq!(timing.arrival_to_product.duration.nanos(), 19);
        timing.validate().expect("valid");
    }

    #[test]
    fn reverse_and_discontinuous_intervals_are_refused() {
        assert_eq!(
            MonotonicInterval::measured(
                MonotonicTimestamp::from_nanos(2),
                MonotonicTimestamp::from_nanos(1),
            ),
            Err(StationTimingError::IntervalReversed {
                interval: "interval"
            })
        );

        let mut timing = timing();
        timing.preprocessing_compute.started_at = MonotonicTimestamp::from_nanos(5);
        timing.preprocessing_compute.duration = DurationNanos::from_nanos(5);
        assert!(matches!(
            timing.validate(),
            Err(StationTimingError::Discontinuous { .. })
        ));
    }

    #[test]
    fn serialized_duration_must_equal_its_endpoints() {
        let mut timing = timing();
        timing.adapter_compute.duration = DurationNanos::from_nanos(7);
        assert!(matches!(
            timing.validate(),
            Err(StationTimingError::DurationMismatch {
                interval: "adapter_compute",
                ..
            })
        ));
    }

    #[test]
    fn total_interval_must_cover_the_disjoint_timeline() {
        let mut timing = timing();
        timing.arrival_to_product = MonotonicInterval::measured(
            MonotonicTimestamp::from_nanos(2),
            MonotonicTimestamp::from_nanos(20),
        )
        .expect("forward interval");
        assert_eq!(
            timing.validate(),
            Err(StationTimingError::TotalBoundaryMismatch)
        );
    }

    #[test]
    fn utc_boundaries_may_not_move_backwards() {
        let mut timing = timing();
        timing.utc.product_created_at = utc(109);
        assert_eq!(
            timing.validate(),
            Err(StationTimingError::UtcBoundaryReversed {
                earlier: "preprocessing_completed_at",
                later: "product_created_at",
            })
        );
    }
}
