//! Client-local evidence about a message's downstream timing boundaries.
//!
//! The local protocol's `generated_utc` is a deterministic replay-clock value,
//! not a backend publication timestamp. This sidecar therefore records that
//! value without subtracting it from the host's validation clock. A one-way
//! duration is legal only when both endpoint clocks are explicitly disciplined
//! and the backend publication boundary was actually observed.

use eew_domain::DurationNanos;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{OpaqueId, ProtocolTimestamp};

/// Current client-local message-transit timing contract.
pub const MESSAGE_TRANSIT_TIMING_SCHEMA: &str = "eew.local-client.message-transit-timing/1";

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
        BoundaryClockQuality, BoundaryUnavailableReason, CrossProcessDuration,
        MessageTransitTiming, TransitTimingError, UtcBoundaryEvidence,
    };
    use crate::{OpaqueId, ProtocolTimestamp};
    use eew_domain::{DurationNanos, UtcTimestamp};

    fn timestamp(value: i64) -> ProtocolTimestamp {
        ProtocolTimestamp::from_utc(UtcTimestamp::from_unix_nanos(value).expect("valid UTC"))
    }

    fn message_id() -> OpaqueId {
        OpaqueId::new("test message", "message.test.1").expect("valid identity")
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
