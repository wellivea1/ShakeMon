use serde::{Deserialize, Serialize};

use crate::DomainError;
use crate::{MonotonicTimestamp, RecordIdentity, ServerReceiptTimestamp};

/// Evidence class attached to an input record or result, ordered from
/// prospective operation to isolated component evidence.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceClass {
    /// Frozen future operation whose outcomes were not known in advance.
    Prospective,
    /// Replay of original transport payloads and captured arrival timestamps.
    CapturedLatencyReplay,
    /// Historical input using a versioned modeled latency distribution.
    ModeledLatencyReplay,
    /// Historical scientific replay without a latency claim.
    HistoricalScientificReplay,
    /// Synthetic data or registered fault injection.
    SyntheticFaultInjection,
    /// Isolated component evidence.
    ComponentOnly,
}

impl EvidenceClass {
    /// Bounds evidence produced using an authored historical delivery schedule.
    #[must_use]
    pub const fn for_historical_replay(self) -> Self {
        match self {
            Self::Prospective
            | Self::CapturedLatencyReplay
            | Self::ModeledLatencyReplay
            | Self::HistoricalScientificReplay => Self::HistoricalScientificReplay,
            Self::SyntheticFaultInjection | Self::ComponentOnly => self,
        }
    }
}

/// Validated metadata attached to byte-exact raw transport payloads.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct RawRecordMetadata {
    identity: RecordIdentity,
    arrival_utc: ServerReceiptTimestamp,
    arrival_monotonic: MonotonicTimestamp,
    evidence_class: EvidenceClass,
}

impl RawRecordMetadata {
    /// Constructs validated record metadata.
    #[must_use]
    pub const fn new(
        identity: RecordIdentity,
        arrival_utc: ServerReceiptTimestamp,
        arrival_monotonic: MonotonicTimestamp,
        evidence_class: EvidenceClass,
    ) -> Self {
        Self {
            identity,
            arrival_utc,
            arrival_monotonic,
            evidence_class,
        }
    }

    /// Returns the complete transport identity.
    #[must_use]
    pub const fn identity(&self) -> &RecordIdentity {
        &self.identity
    }

    /// Returns the authoritative server UTC arrival timestamp.
    #[must_use]
    pub const fn arrival_utc(&self) -> ServerReceiptTimestamp {
        self.arrival_utc
    }

    /// Returns the process-monotonic arrival timestamp.
    #[must_use]
    pub const fn arrival_monotonic(&self) -> MonotonicTimestamp {
        self.arrival_monotonic
    }

    /// Returns the evidence class.
    #[must_use]
    pub const fn evidence_class(&self) -> EvidenceClass {
        self.evidence_class
    }
}

/// An immutable-in-use transport record with exact original payload bytes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RawTransportRecord {
    metadata: RawRecordMetadata,
    payload: Vec<u8>,
}

impl RawTransportRecord {
    /// Constructs a record and rejects an empty transport payload.
    pub fn new(metadata: RawRecordMetadata, payload: Vec<u8>) -> Result<Self, DomainError> {
        if payload.is_empty() {
            return Err(DomainError::EmptyPayload);
        }
        Ok(Self { metadata, payload })
    }

    /// Returns validated record metadata.
    #[must_use]
    pub const fn metadata(&self) -> &RawRecordMetadata {
        &self.metadata
    }

    /// Returns the exact original payload bytes.
    #[must_use]
    pub fn payload(&self) -> &[u8] {
        &self.payload
    }

    /// Consumes the record into metadata and exact bytes.
    #[must_use]
    pub fn into_parts(self) -> (RawRecordMetadata, Vec<u8>) {
        (self.metadata, self.payload)
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        EndpointId, EvidenceClass, MonotonicTimestamp, ProviderId, RawRecordMetadata,
        RawTransportRecord, RecordIdentity, RecordSequence, ServerReceiptTimestamp, SourceIdentity,
        TransportSessionId, UtcTimestamp,
    };

    fn metadata() -> Result<RawRecordMetadata, crate::DomainError> {
        let identity = RecordIdentity::new(
            ProviderId::new("fixture-provider")?,
            EndpointId::new("fixture://local")?,
            TransportSessionId::new("fixture-session-1")?,
            SourceIdentity::new("FDSN:XX_TEST_00_BHZ", "FDSN:XX_TEST_00_BHZ")?,
            RecordSequence::new(1)?,
        );
        Ok(RawRecordMetadata::new(
            identity,
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000)?),
            MonotonicTimestamp::from_nanos(42),
            EvidenceClass::SyntheticFaultInjection,
        ))
    }

    #[test]
    fn payload_is_preserved_exactly() -> Result<(), crate::DomainError> {
        let payload = vec![0, 1, 2, 0, 255];
        let record = RawTransportRecord::new(metadata()?, payload.clone())?;
        assert_eq!(record.payload(), payload);
        Ok(())
    }

    #[test]
    fn empty_payload_is_rejected() -> Result<(), crate::DomainError> {
        assert!(RawTransportRecord::new(metadata()?, Vec::new()).is_err());
        Ok(())
    }
}
