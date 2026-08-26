//! Backend publication and client-local evidence for message transit timing.
//!
//! The local protocol's `generated_utc` is a deterministic replay-clock value,
//! not a backend publication timestamp. This sidecar therefore records that
//! value without subtracting it from the host's validation clock. A one-way
//! Version-3 snapshots/deltas carry one process-local writer-admission reading.
//! A one-way duration is legal only when both endpoint clocks are explicitly
//! disciplined and the backend publication boundary was actually observed.

use eew_domain::{DurationNanos, MonotonicTimestamp};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{OpaqueId, ProtocolTimestamp};

/// Current client-local message-transit timing contract.
pub const MESSAGE_TRANSIT_TIMING_SCHEMA: &str = "eew.local-client.message-transit-timing/1";
/// Current backend state-message publication-boundary contract.
pub const BACKEND_PUBLICATION_SCHEMA: &str = "eew.local-client.backend-publication/1";

/// Qualification of the clock behind an observed UTC boundary.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BoundaryClockQuality {
    /// Clock relation and uncertainty are monitored outside this contract.
    Disciplined,
    /// A host UTC reading with no monitored relation to another process.
    HostUnqualified,
    /// A deterministic replay instant, not an observed host publication time.
    ReplayExact,
}

/// The exact in-process point a backend publication timestamp names.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendPublicationBoundary {
    /// A complete, preflighted snapshot/delta draft entered the bounded frame
    /// writer. The frame may still fail or time out; this is not delivery.
    LocalStateMessageWriterAdmission,
}

/// Evidence qualifying the UTC half of one backend clock reading.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BackendUtcClockEvidence {
    pub quality: BoundaryClockQuality,
    /// Host UTC offset estimated by the named synchronization source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_offset_nanos: Option<i64>,
    /// Bound on the UTC reading. Absence means the host clock is unqualified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uncertainty: Option<DurationNanos>,
    /// Monitored synchronization source. Absence means no source was observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synchronization_source: Option<OpaqueId>,
}

impl BackendUtcClockEvidence {
    /// The only UTC evidence the current daemon can honestly publish.
    #[must_use]
    pub const fn host_unqualified() -> Self {
        Self {
            quality: BoundaryClockQuality::HostUnqualified,
            estimated_offset_nanos: None,
            uncertainty: None,
            synchronization_source: None,
        }
    }

    fn validate(&self) -> Result<(), BackendPublicationError> {
        let complete = self.estimated_offset_nanos.is_some()
            && self.uncertainty.is_some()
            && self.synchronization_source.is_some();
        let absent = self.estimated_offset_nanos.is_none()
            && self.uncertainty.is_none()
            && self.synchronization_source.is_none();
        match self.quality {
            BoundaryClockQuality::HostUnqualified if absent => Ok(()),
            BoundaryClockQuality::HostUnqualified => {
                Err(BackendPublicationError::UnqualifiedClockCarriesDiscipline)
            }
            BoundaryClockQuality::Disciplined if complete => Ok(()),
            BoundaryClockQuality::Disciplined => {
                Err(BackendPublicationError::DisciplinedClockIncomplete)
            }
            BoundaryClockQuality::ReplayExact => {
                Err(BackendPublicationError::ReplayClockAtPublication)
            }
        }
    }
}

/// One observed backend boundary attached to an exact snapshot or delta.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BackendPublication {
    pub schema_version: String,
    pub boundary: BackendPublicationBoundary,
    pub at_utc: ProtocolTimestamp,
    /// Process-local only. Values are comparable only for the same backend
    /// service instance and never with replay, producer, or client clocks.
    pub at_monotonic: MonotonicTimestamp,
    pub utc_clock: BackendUtcClockEvidence,
}

impl BackendPublication {
    /// Constructs the current unmonitored-host publication observation.
    #[must_use]
    pub fn host_unqualified(at_utc: ProtocolTimestamp, at_monotonic: MonotonicTimestamp) -> Self {
        Self {
            schema_version: BACKEND_PUBLICATION_SCHEMA.to_owned(),
            boundary: BackendPublicationBoundary::LocalStateMessageWriterAdmission,
            at_utc,
            at_monotonic,
            utc_clock: BackendUtcClockEvidence::host_unqualified(),
        }
    }

    /// Checks schema and UTC-clock evidence without comparing clock domains.
    ///
    /// # Errors
    ///
    /// Returns [`BackendPublicationError`] for an unsupported schema or a
    /// contradictory clock-evidence combination.
    pub fn validate(&self) -> Result<(), BackendPublicationError> {
        if self.schema_version != BACKEND_PUBLICATION_SCHEMA {
            return Err(BackendPublicationError::UnsupportedSchema {
                observed: self.schema_version.clone(),
            });
        }
        self.utc_clock.validate()
    }

    /// Converts the UTC half into the client-local transit evidence type.
    ///
    /// # Errors
    ///
    /// Returns [`BackendPublicationError`] when the publication contract is
    /// internally contradictory.
    pub fn utc_boundary_evidence(&self) -> Result<UtcBoundaryEvidence, BackendPublicationError> {
        self.validate()?;
        Ok(UtcBoundaryEvidence::Observed {
            at_utc: self.at_utc,
            clock_quality: self.utc_clock.quality,
            uncertainty: self.utc_clock.uncertainty,
        })
    }
}

/// Why a backend publication observation was refused.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum BackendPublicationError {
    #[error("backend publication schema {observed} is not supported")]
    UnsupportedSchema { observed: String },
    #[error(
        "an unqualified host clock cannot carry offset, uncertainty, or synchronization evidence"
    )]
    UnqualifiedClockCarriesDiscipline,
    #[error("a disciplined host clock requires offset, uncertainty, and synchronization evidence")]
    DisciplinedClockIncomplete,
    #[error("deterministic replay time cannot be used as backend publication time")]
    ReplayClockAtPublication,
}

/// Why a boundary or duration is explicitly unavailable.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BoundaryUnavailableReason {
    BackendPublicationNotInstrumented,
    ClientValidationNotObserved,
    UnmonitoredClockRelation,
}

/// An observed UTC boundary or an explicit reason it is unavailable.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum UtcBoundaryEvidence {
    Observed {
        at_utc: ProtocolTimestamp,
        clock_quality: BoundaryClockQuality,
        /// Stated bound for this clock reading. Absence means unqualified.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        uncertainty: Option<DurationNanos>,
    },
    Unavailable {
        reason: BoundaryUnavailableReason,
    },
}

/// A cross-process duration or an explicit reason it is unavailable.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum CrossProcessDuration {
    Measured { duration: DurationNanos },
    Unavailable { reason: BoundaryUnavailableReason },
}

/// Bounded local evidence retained after one message validates.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MessageTransitTiming {
    pub schema_version: String,
    pub message_id: OpaqueId,
    /// The message's existing deterministic/replay generation value. This is
    /// retained for identity and diagnostics, never treated as publication.
    pub message_generated_utc: ProtocolTimestamp,
    pub backend_publication_utc: UtcBoundaryEvidence,
    pub client_validated_utc: UtcBoundaryEvidence,
    pub one_way_delivery: CrossProcessDuration,
}

impl MessageTransitTiming {
    /// Records what the current local path can honestly observe.
    #[must_use]
    pub fn current_unavailable(
        message_id: OpaqueId,
        message_generated_utc: ProtocolTimestamp,
        client_validated_utc: ProtocolTimestamp,
    ) -> Self {
        Self {
            schema_version: MESSAGE_TRANSIT_TIMING_SCHEMA.to_owned(),
            message_id,
            message_generated_utc,
            backend_publication_utc: UtcBoundaryEvidence::Unavailable {
                reason: BoundaryUnavailableReason::BackendPublicationNotInstrumented,
            },
            client_validated_utc: UtcBoundaryEvidence::Observed {
                at_utc: client_validated_utc,
                clock_quality: BoundaryClockQuality::HostUnqualified,
                uncertainty: None,
            },
            one_way_delivery: CrossProcessDuration::Unavailable {
                reason: BoundaryUnavailableReason::UnmonitoredClockRelation,
            },
        }
    }

    /// Records an observed backend publication UTC boundary while preserving
    /// unavailable one-way delivery for the current unmonitored clock relation.
    ///
    /// # Errors
    ///
    /// Returns [`TransitTimingError`] when the backend publication record is
    /// contradictory or unsupported.
    pub fn current_with_publication(
        message_id: OpaqueId,
        message_generated_utc: ProtocolTimestamp,
        backend_publication: &BackendPublication,
        client_validated_utc: ProtocolTimestamp,
    ) -> Result<Self, TransitTimingError> {
        let timing = Self {
            schema_version: MESSAGE_TRANSIT_TIMING_SCHEMA.to_owned(),
            message_id,
            message_generated_utc,
            backend_publication_utc: backend_publication.utc_boundary_evidence()?,
            client_validated_utc: UtcBoundaryEvidence::Observed {
                at_utc: client_validated_utc,
                clock_quality: BoundaryClockQuality::HostUnqualified,
                uncertainty: None,
            },
            one_way_delivery: CrossProcessDuration::Unavailable {
                reason: BoundaryUnavailableReason::UnmonitoredClockRelation,
            },
        };
        timing.validate()?;
        Ok(timing)
    }

    /// Validates the sidecar without using message-generation time as a
    /// publication boundary.
    ///
    /// # Errors
    ///
    /// Returns [`TransitTimingError`] for an unsupported schema, absent client
    /// boundary, or a measured duration without qualified endpoint evidence.
    pub fn validate(&self) -> Result<(), TransitTimingError> {
        if self.schema_version != MESSAGE_TRANSIT_TIMING_SCHEMA {
            return Err(TransitTimingError::UnsupportedSchema {
                observed: self.schema_version.clone(),
            });
        }
        let UtcBoundaryEvidence::Observed {
            at_utc: client_at,
            clock_quality: client_quality,
            uncertainty: client_uncertainty,
        } = self.client_validated_utc
        else {
            return Err(TransitTimingError::ClientValidationUnavailable);
        };

        if let CrossProcessDuration::Measured { duration } = self.one_way_delivery {
            let UtcBoundaryEvidence::Observed {
                at_utc: publication_at,
                clock_quality: publication_quality,
                uncertainty: publication_uncertainty,
            } = self.backend_publication_utc
            else {
                return Err(TransitTimingError::PublicationUnavailableForMeasurement);
            };
            if publication_quality != BoundaryClockQuality::Disciplined
                || client_quality != BoundaryClockQuality::Disciplined
                || publication_uncertainty.is_none()
                || client_uncertainty.is_none()
            {
                return Err(TransitTimingError::UnmonitoredClockRelation);
            }
            let derived = client_at
                .unix_nanos()
                .checked_sub(publication_at.unix_nanos())
                .and_then(|value| u64::try_from(value).ok())
                .ok_or(TransitTimingError::DeliveryClockMovedBackwards)?;
            if duration.nanos() != derived {
                return Err(TransitTimingError::DurationMismatch {
                    recorded_nanos: duration.nanos(),
                    derived_nanos: derived,
                });
            }
        }
        Ok(())
    }
}

/// Why a message-transit sidecar was refused.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum TransitTimingError {
    #[error("backend publication: {0}")]
    BackendPublication(#[from] BackendPublicationError),
    #[error("message-transit timing schema {observed} is not supported")]
    UnsupportedSchema { observed: String },
    #[error("client validation UTC is unavailable")]
    ClientValidationUnavailable,
    #[error("one-way delivery cannot be measured without backend publication UTC")]
    PublicationUnavailableForMeasurement,
    #[error("one-way delivery requires disciplined endpoint clocks and uncertainty bounds")]
    UnmonitoredClockRelation,
    #[error("client validation UTC precedes backend publication UTC")]
    DeliveryClockMovedBackwards,
    #[error(
        "one-way delivery records {recorded_nanos} ns but its UTC endpoints derive {derived_nanos} ns"
    )]
    DurationMismatch {
        recorded_nanos: u64,
        derived_nanos: u64,
    },
}

#[cfg(test)]
mod tests {
    use super::{
        BackendPublication, BackendPublicationError, BackendUtcClockEvidence, BoundaryClockQuality,
        BoundaryUnavailableReason, CrossProcessDuration, MessageTransitTiming, TransitTimingError,
        UtcBoundaryEvidence,
    };
    use crate::{OpaqueId, ProtocolTimestamp};
    use eew_domain::{DurationNanos, MonotonicTimestamp, UtcTimestamp};

    fn timestamp(value: i64) -> ProtocolTimestamp {
        ProtocolTimestamp::from_utc(UtcTimestamp::from_unix_nanos(value).expect("valid UTC"))
    }

    fn message_id() -> OpaqueId {
        OpaqueId::new("test message", "message.test.1").expect("valid identity")
    }

    fn publication() -> BackendPublication {
        BackendPublication::host_unqualified(timestamp(10), MonotonicTimestamp::from_nanos(5))
    }

    #[test]
    fn backend_publication_requires_complete_clock_evidence() {
        let current = publication();
        current.validate().expect("unmonitored host is honest");
        let encoded = serde_json::to_vec(&current).expect("serialize");
        let decoded: BackendPublication =
            serde_json::from_slice(&encoded).expect("strict deserialize");
        assert_eq!(decoded, current);

        let mut replay = current.clone();
        replay.utc_clock.quality = BoundaryClockQuality::ReplayExact;
        assert_eq!(
            replay.validate(),
            Err(BackendPublicationError::ReplayClockAtPublication)
        );

        let mut incomplete = current.clone();
        incomplete.utc_clock.quality = BoundaryClockQuality::Disciplined;
        assert_eq!(
            incomplete.validate(),
            Err(BackendPublicationError::DisciplinedClockIncomplete)
        );

        let mut contradictory = current.clone();
        contradictory.utc_clock.uncertainty = Some(DurationNanos::from_nanos(2));
        assert_eq!(
            contradictory.validate(),
            Err(BackendPublicationError::UnqualifiedClockCarriesDiscipline)
        );

        let disciplined = BackendUtcClockEvidence {
            quality: BoundaryClockQuality::Disciplined,
            estimated_offset_nanos: Some(-3),
            uncertainty: Some(DurationNanos::from_nanos(2)),
            synchronization_source: Some(
                OpaqueId::new("clock source", "clock.ntp.monitor.1").expect("valid"),
            ),
        };
        let mut qualified = current;
        qualified.utc_clock = disciplined;
        qualified.validate().expect("complete discipline evidence");
    }

    #[test]
    fn observed_publication_does_not_invent_one_way_delivery() {
        let timing = MessageTransitTiming::current_with_publication(
            message_id(),
            timestamp(1),
            &publication(),
            timestamp(20),
        )
        .expect("honest current state");
        assert!(matches!(
            timing.backend_publication_utc,
            UtcBoundaryEvidence::Observed {
                at_utc,
                clock_quality: BoundaryClockQuality::HostUnqualified,
                uncertainty: None,
            } if at_utc == timestamp(10)
        ));
        assert!(matches!(
            timing.one_way_delivery,
            CrossProcessDuration::Unavailable {
                reason: BoundaryUnavailableReason::UnmonitoredClockRelation
            }
        ));
    }

    #[test]
    fn current_local_path_preserves_explicit_unavailability() {
        let timing =
            MessageTransitTiming::current_unavailable(message_id(), timestamp(10), timestamp(20));
        timing.validate().expect("honest current state");
        assert!(matches!(
            timing.backend_publication_utc,
            UtcBoundaryEvidence::Unavailable {
                reason: BoundaryUnavailableReason::BackendPublicationNotInstrumented
            }
        ));
        assert!(matches!(
            timing.one_way_delivery,
            CrossProcessDuration::Unavailable {
                reason: BoundaryUnavailableReason::UnmonitoredClockRelation
            }
        ));
        let encoded = serde_json::to_vec(&timing).expect("serialize");
        let decoded: MessageTransitTiming = serde_json::from_slice(&encoded).expect("deserialize");
        assert_eq!(decoded, timing);
    }

    #[test]
    fn measured_delivery_requires_both_disciplined_boundaries() {
        let mut timing =
            MessageTransitTiming::current_unavailable(message_id(), timestamp(1), timestamp(20));
        timing.one_way_delivery = CrossProcessDuration::Measured {
            duration: DurationNanos::from_nanos(10),
        };
        assert_eq!(
            timing.validate(),
            Err(TransitTimingError::PublicationUnavailableForMeasurement)
        );

        timing.backend_publication_utc = UtcBoundaryEvidence::Observed {
            at_utc: timestamp(10),
            clock_quality: BoundaryClockQuality::Disciplined,
            uncertainty: Some(DurationNanos::from_nanos(1)),
        };
        assert_eq!(
            timing.validate(),
            Err(TransitTimingError::UnmonitoredClockRelation)
        );
        timing.client_validated_utc = UtcBoundaryEvidence::Observed {
            at_utc: timestamp(20),
            clock_quality: BoundaryClockQuality::Disciplined,
            uncertainty: Some(DurationNanos::from_nanos(1)),
        };
        timing.validate().expect("qualified exact endpoints");
    }

    #[test]
    fn generation_time_never_substitutes_for_publication() {
        let mut timing =
            MessageTransitTiming::current_unavailable(message_id(), timestamp(10), timestamp(20));
        timing.one_way_delivery = CrossProcessDuration::Measured {
            duration: DurationNanos::from_nanos(10),
        };
        assert_eq!(
            timing.validate(),
            Err(TransitTimingError::PublicationUnavailableForMeasurement)
        );
    }
}
