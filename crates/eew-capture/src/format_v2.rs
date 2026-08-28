use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Cursor, Read, Write},
    sync::Arc,
};

use eew_domain::{
    ContentHash, EndpointId, EvidenceClass, MonotonicTimestamp, ProviderId, RawRecordMetadata,
    RawTransportRecord, RecordIdentity, RecordSequence, ServerReceiptTimestamp, SourceIdentity,
    TransportSessionId, UtcTimestamp,
};
use flate2::{Compression, bufread::ZlibDecoder, write::ZlibEncoder};
use serde::{Deserialize, Serialize};

use crate::{
    CaptureError, CaptureRunExecutionContext, CaptureRunExecutionMode, CaptureStorage,
    VerifiedCapture, envelope::sha256, run_ledger, verify_manifest_bytes, verify_manifest_file,
};

const CHUNK_MAGIC_V2: [u8; 8] = *b"EEWCHK02";
const CHUNK_SUFFIX: &str = ".eewc";
const MANIFEST_SUFFIX: &str = ".manifest.json";
const RECORD_FRAME_PREFIX_BYTES: usize = 4 + 8;
const COMPRESSION_LEVEL: u32 = 6;
const COMPRESSION_EXPANSION_DIVISOR: usize = 8;
const COMPRESSION_FIXED_RESERVE_BYTES: usize = 64 * 1024;

/// Versioned per-record envelope identity used inside a format-2 chunk.
pub const CAPTURE_ENVELOPE_SCHEMA_V2: &str = "eew.capture-envelope/2";
/// Versioned compressed chunk identity.
pub const CAPTURE_CHUNK_SCHEMA_V2: &str = "eew.capture-chunk/2";
/// Versioned content-addressed manifest identity.
pub const CAPTURE_MANIFEST_SCHEMA_V2: &str = "eew.capture-manifest/2";
/// Versioned reader identity.
pub const CAPTURE_READER_SCHEMA_V2: &str = "eew.capture-reader/2";
/// Versioned writer/read-back receipt identity.
pub const CAPTURE_RECEIPT_SCHEMA_V2: &str = "eew.capture-receipt/2";
/// Exact zlib-wrapped DEFLATE profile selected by ADR-0066.
pub const CAPTURE_COMPRESSION_PROFILE_V2: &str = "eew.capture-compression.zlib-deflate/1";

/// Format number encoded in every format-2 chunk and manifest.
pub const CAPTURE_FORMAT_V2_VERSION: u16 = 2;
/// Fixed byte length of the format-2 chunk prefix.
pub const CAPTURE_FORMAT_V2_CHUNK_PREFIX_BYTES: usize = 8 + 2 + 4 + 8 + 8;
/// Maximum canonical chunk-header JSON length (16 KiB).
pub const MAX_CAPTURE_FORMAT_V2_CHUNK_HEADER_BYTES: usize = 16 * 1024;
/// Maximum canonical per-record header JSON length (4 KiB).
pub const MAX_CAPTURE_FORMAT_V2_RECORD_HEADER_BYTES: usize = 4 * 1024;
/// Maximum original bytes in one record (16 MiB).
pub const MAX_CAPTURE_FORMAT_V2_PAYLOAD_BYTES: usize = 16 * 1024 * 1024;
/// Maximum records in one closed chunk.
pub const MAX_CAPTURE_FORMAT_V2_RECORDS_PER_CHUNK: usize = 256;
/// Maximum original payload bytes in one closed chunk (16 MiB).
pub const MAX_CAPTURE_FORMAT_V2_ORIGINAL_BYTES_PER_CHUNK: usize = 16 * 1024 * 1024;
/// Maximum canonical manifest length (128 KiB).
pub const MAX_CAPTURE_FORMAT_V2_MANIFEST_BYTES: usize = 128 * 1024;
/// ADR-0065 maximum records in one bounded run.
pub const MAX_CAPTURE_FORMAT_V2_RUN_RECORDS: u64 = 4_096;
/// ADR-0065 maximum original payload bytes in one bounded run (64 MiB).
pub const MAX_CAPTURE_FORMAT_V2_RUN_ORIGINAL_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum uncompressed framed body in one chunk.
pub const MAX_CAPTURE_FORMAT_V2_UNCOMPRESSED_BODY_BYTES: usize =
    MAX_CAPTURE_FORMAT_V2_ORIGINAL_BYTES_PER_CHUNK
        + MAX_CAPTURE_FORMAT_V2_RECORDS_PER_CHUNK
            * (RECORD_FRAME_PREFIX_BYTES + MAX_CAPTURE_FORMAT_V2_RECORD_HEADER_BYTES);
/// Maximum accepted compressed body in one chunk.
pub const MAX_CAPTURE_FORMAT_V2_COMPRESSED_BODY_BYTES: usize =
    MAX_CAPTURE_FORMAT_V2_UNCOMPRESSED_BODY_BYTES
        + MAX_CAPTURE_FORMAT_V2_UNCOMPRESSED_BODY_BYTES.div_ceil(COMPRESSION_EXPANSION_DIVISOR)
        + COMPRESSION_FIXED_RESERVE_BYTES;
/// Maximum complete format-2 chunk bytes.
pub const MAX_CAPTURE_FORMAT_V2_CHUNK_BYTES: usize = CAPTURE_FORMAT_V2_CHUNK_PREFIX_BYTES
    + MAX_CAPTURE_FORMAT_V2_CHUNK_HEADER_BYTES
    + MAX_CAPTURE_FORMAT_V2_COMPRESSED_BODY_BYTES;

/// Clock-health state observed when a complete transport frame was received.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureClockStateV2 {
    /// The registered clock monitor reported valid state.
    Valid,
    /// The monitor reported a bounded degraded state.
    Degraded,
    /// An observed offset or uncertainty crossed the registered stop boundary.
    InvalidStop,
    /// The clock monitor became unavailable and required stop.
    MonitorLostStop,
    /// Sleep/resume discontinuity required stop.
    SleepResumeStop,
}

/// Exact clock observation retained with a format-2 record.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureClockObservationV2 {
    state: CaptureClockStateV2,
    offset_micros: Option<i64>,
    uncertainty_micros: Option<u64>,
}

impl CaptureClockObservationV2 {
    /// Validates an observed state and optional measured offset/uncertainty pair.
    pub fn new(
        state: CaptureClockStateV2,
        offset_micros: Option<i64>,
        uncertainty_micros: Option<u64>,
    ) -> Result<Self, CaptureError> {
        let value = Self {
            state,
            offset_micros,
            uncertainty_micros,
        };
        value.validate()?;
        Ok(value)
    }

    /// Returns the registered clock state.
    #[must_use]
    pub const fn state(&self) -> CaptureClockStateV2 {
        self.state
    }

    /// Returns the measured signed UTC offset when available.
    #[must_use]
    pub const fn offset_micros(&self) -> Option<i64> {
        self.offset_micros
    }

    /// Returns the measured uncertainty when available.
    #[must_use]
    pub const fn uncertainty_micros(&self) -> Option<u64> {
        self.uncertainty_micros
    }

    fn validate(&self) -> Result<(), CaptureError> {
        if self.uncertainty_micros == Some(0) {
            return invalid_v2(
                "clock.uncertainty_micros",
                "an observed uncertainty must be nonzero",
            );
        }
        let paired = self.offset_micros.is_some() == self.uncertainty_micros.is_some();
        if !paired {
            return invalid_v2(
                "clock",
                "offset and uncertainty must be both present or both absent",
            );
        }
        match self.state {
            CaptureClockStateV2::Valid | CaptureClockStateV2::Degraded
                if self.offset_micros.is_none() =>
            {
                invalid_v2(
                    "clock",
                    "valid and degraded states require measured offset and uncertainty",
                )
            }
            CaptureClockStateV2::MonitorLostStop | CaptureClockStateV2::SleepResumeStop
                if self.offset_micros.is_some() =>
            {
                invalid_v2(
                    "clock",
                    "monitor-loss and sleep/resume stop states cannot invent measurements",
                )
            }
            _ => Ok(()),
        }
    }
}

/// Resume negotiation disposition observed for a captured frame.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureResumeDispositionV2 {
    /// No resume cursor was requested for this session.
    NotRequested,
    /// A requested cursor was accepted and an exact accepted sequence is known.
    RequestedAccepted,
    /// The provider reset a requested cursor.
    RequestedReset,
    /// Resume was unavailable for the transport/session.
    Unavailable,
}

/// Exact requested/accepted resume cursor observation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureResumeObservationV2 {
    disposition: CaptureResumeDispositionV2,
    requested_sequence: Option<u64>,
    accepted_sequence: Option<u64>,
}

impl CaptureResumeObservationV2 {
    /// Validates a resume disposition and its exact optional cursors.
    pub fn new(
        disposition: CaptureResumeDispositionV2,
        requested_sequence: Option<u64>,
        accepted_sequence: Option<u64>,
    ) -> Result<Self, CaptureError> {
        let value = Self {
            disposition,
            requested_sequence,
            accepted_sequence,
        };
        value.validate()?;
        Ok(value)
    }

    /// Returns the stable resume disposition.
    #[must_use]
    pub const fn disposition(&self) -> CaptureResumeDispositionV2 {
        self.disposition
    }

    /// Returns the requested sequence when one was sent.
    #[must_use]
    pub const fn requested_sequence(&self) -> Option<u64> {
        self.requested_sequence
    }

    /// Returns the accepted sequence when the provider supplied one.
    #[must_use]
    pub const fn accepted_sequence(&self) -> Option<u64> {
        self.accepted_sequence
    }

    fn validate(&self) -> Result<(), CaptureError> {
        let valid = match self.disposition {
            CaptureResumeDispositionV2::NotRequested => {
                self.requested_sequence.is_none() && self.accepted_sequence.is_none()
            }
            CaptureResumeDispositionV2::RequestedAccepted => {
                self.requested_sequence.is_some() && self.accepted_sequence.is_some()
            }
            CaptureResumeDispositionV2::RequestedReset => {
                self.requested_sequence.is_some() && self.accepted_sequence.is_none()
            }
            CaptureResumeDispositionV2::Unavailable => self.accepted_sequence.is_none(),
        };
        if valid {
            Ok(())
        } else {
            invalid_v2(
                "transport.resume",
                "resume cursors disagree with the registered disposition",
            )
        }
    }
}

/// Sequence transition observed before a record entered persistence.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureSequenceDispositionV2 {
    /// First sequence in a new durable session basis.
    First,
    /// Exactly contiguous with the prior durable sequence.
    Contiguous,
    /// A numerical discontinuity was observed.
    Discontinuity,
    /// The source sequence reset.
    Reset,
    /// A registered legacy sequence wrap was observed.
    LegacyWrap,
}

/// Gap/loss interpretation retained separately from numerical sequence state.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureGapLossDispositionV2 {
    /// No gap or loss boundary was observed for this record.
    NoneObserved,
    /// A numerical gap exists but transport-record loss is not proven.
    NumericalDiscontinuityNotProvenLoss,
    /// Reset or wrap created an explicit continuity break.
    ResetOrWrapContinuityBreak,
    /// A prior durable branch loss prevents a complete-exposure claim.
    PriorLossBarrier,
}

/// Stable parser outcome available for a persisted opaque complete frame.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureParserDispositionV2 {
    /// Transport framing accepted one complete opaque frame; samples remain unparsed.
    TransportFrameAcceptedOpaque,
}

/// Connection and reconnect ordinals for one transport session.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureConnectionObservationV2 {
    connection_ordinal: u64,
    reconnect_ordinal: u64,
}

impl CaptureConnectionObservationV2 {
    /// Constructs the exact one-based connection and zero-based reconnect pair.
    pub fn new(connection_ordinal: u64, reconnect_ordinal: u64) -> Result<Self, CaptureError> {
        if connection_ordinal == 0 || connection_ordinal != reconnect_ordinal.saturating_add(1) {
            return invalid_v2(
                "transport.connection",
                "connection ordinal must equal reconnect ordinal plus one",
            );
        }
        Ok(Self {
            connection_ordinal,
            reconnect_ordinal,
        })
    }

    /// Returns the one-based connection ordinal.
    #[must_use]
    pub const fn connection_ordinal(self) -> u64 {
        self.connection_ordinal
    }

    /// Returns the zero-based reconnect ordinal.
    #[must_use]
    pub const fn reconnect_ordinal(self) -> u64 {
        self.reconnect_ordinal
    }

    fn validate(self) -> Result<(), CaptureError> {
        Self::new(self.connection_ordinal, self.reconnect_ordinal).map(|_| ())
    }
}

/// Exact acquisition-exposure event reference for one captured record.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureExposureReferenceV2 {
    event_ordinal: u64,
    event_sha256: String,
}

impl CaptureExposureReferenceV2 {
    /// Validates a nonzero event ordinal and canonical SHA-256.
    pub fn new(event_ordinal: u64, event_sha256: impl Into<String>) -> Result<Self, CaptureError> {
        if event_ordinal == 0 {
            return invalid_v2(
                "transport.exposure_event_ordinal",
                "exposure event ordinal must be nonzero",
            );
        }
        let event_sha256 = canonical_hash("transport.exposure_event_sha256", &event_sha256.into())?;
        Ok(Self {
            event_ordinal,
            event_sha256,
        })
    }

    /// Returns the durable exposure event ordinal.
    #[must_use]
    pub const fn event_ordinal(&self) -> u64 {
        self.event_ordinal
    }

    /// Returns the durable exposure event object hash.
    #[must_use]
    pub fn event_sha256(&self) -> &str {
        &self.event_sha256
    }

    fn validate(&self) -> Result<(), CaptureError> {
        Self::new(self.event_ordinal, self.event_sha256.clone()).map(|_| ())
    }
}

/// Causal transport observations retained with one exact payload.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureTransportObservationV2 {
    connection: CaptureConnectionObservationV2,
    resume: CaptureResumeObservationV2,
    sequence: CaptureSequenceDispositionV2,
    gap_loss: CaptureGapLossDispositionV2,
    parser: CaptureParserDispositionV2,
    continuity_generation: u64,
    exposure: CaptureExposureReferenceV2,
}

impl CaptureTransportObservationV2 {
    /// Validates the complete transport observation without free-form fields.
    pub fn new(
        connection: CaptureConnectionObservationV2,
        resume: CaptureResumeObservationV2,
        sequence: CaptureSequenceDispositionV2,
        gap_loss: CaptureGapLossDispositionV2,
        parser: CaptureParserDispositionV2,
        continuity_generation: u64,
        exposure: CaptureExposureReferenceV2,
    ) -> Result<Self, CaptureError> {
        let value = Self {
            connection,
            resume,
            sequence,
            gap_loss,
            parser,
            continuity_generation,
            exposure,
        };
        value.validate()?;
        Ok(value)
    }

    /// Returns connection/reconnect ordinals.
    #[must_use]
    pub const fn connection(&self) -> CaptureConnectionObservationV2 {
        self.connection
    }

    /// Returns the resume observation.
    #[must_use]
    pub const fn resume(&self) -> &CaptureResumeObservationV2 {
        &self.resume
    }

    /// Returns the sequence transition.
    #[must_use]
    pub const fn sequence(&self) -> CaptureSequenceDispositionV2 {
        self.sequence
    }

    /// Returns the gap/loss interpretation.
    #[must_use]
    pub const fn gap_loss(&self) -> CaptureGapLossDispositionV2 {
        self.gap_loss
    }

    /// Returns the stable parser outcome.
    #[must_use]
    pub const fn parser(&self) -> CaptureParserDispositionV2 {
        self.parser
    }

    /// Returns the downstream continuity generation.
    #[must_use]
    pub const fn continuity_generation(&self) -> u64 {
        self.continuity_generation
    }

    /// Returns the exact acquisition-exposure event reference.
    #[must_use]
    pub const fn exposure(&self) -> &CaptureExposureReferenceV2 {
        &self.exposure
    }

    fn validate(&self) -> Result<(), CaptureError> {
        self.connection.validate()?;
        self.resume.validate()?;
        self.exposure.validate()?;
        if self.continuity_generation == 0 {
            return invalid_v2(
                "transport.continuity_generation",
                "continuity generation must be nonzero",
            );
        }
        if self.gap_loss != CaptureGapLossDispositionV2::PriorLossBarrier {
            let pair_is_valid = matches!(
                (self.sequence, self.gap_loss),
                (
                    CaptureSequenceDispositionV2::First | CaptureSequenceDispositionV2::Contiguous,
                    CaptureGapLossDispositionV2::NoneObserved
                ) | (
                    CaptureSequenceDispositionV2::Discontinuity,
                    CaptureGapLossDispositionV2::NumericalDiscontinuityNotProvenLoss
                ) | (
                    CaptureSequenceDispositionV2::Reset | CaptureSequenceDispositionV2::LegacyWrap,
                    CaptureGapLossDispositionV2::ResetOrWrapContinuityBreak
                )
            );
            if !pair_is_valid {
                return invalid_v2(
                    "transport.sequence_gap_loss",
                    "sequence and gap/loss dispositions disagree",
                );
            }
        }
        Ok(())
    }
}

/// One exact transport record plus the operational observations required by format 2.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CaptureFormatV2Record {
    ingress_ordinal: u64,
    record: RawTransportRecord,
    clock: CaptureClockObservationV2,
    transport: CaptureTransportObservationV2,
}

impl CaptureFormatV2Record {
    /// Constructs a record with a nonzero run-local ingress ordinal.
    pub fn new(
        ingress_ordinal: u64,
        record: RawTransportRecord,
        clock: CaptureClockObservationV2,
        transport: CaptureTransportObservationV2,
    ) -> Result<Self, CaptureError> {
        if ingress_ordinal == 0 {
            return invalid_v2("record.ingress_ordinal", "ingress ordinal must be nonzero");
        }
        if record.payload().len() > MAX_CAPTURE_FORMAT_V2_PAYLOAD_BYTES {
            return Err(CaptureError::MalformedLength {
                reason: "format-2 record payload exceeds 16 MiB",
            });
        }
        clock.validate()?;
        transport.validate()?;
        Ok(Self {
            ingress_ordinal,
            record,
            clock,
            transport,
        })
    }

    /// Returns the contiguous run-local ingress ordinal.
    #[must_use]
    pub const fn ingress_ordinal(&self) -> u64 {
        self.ingress_ordinal
    }

    /// Returns the exact raw transport record.
    #[must_use]
    pub const fn record(&self) -> &RawTransportRecord {
        &self.record
    }

    /// Returns the exact clock observation.
    #[must_use]
    pub const fn clock(&self) -> &CaptureClockObservationV2 {
        &self.clock
    }

    /// Returns the exact transport observation.
    #[must_use]
    pub const fn transport(&self) -> &CaptureTransportObservationV2 {
        &self.transport
    }
}

/// Run, activation, provider, and profile identity bound to every chunk record.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CaptureFormatV2Registration {
    run_id: String,
    run_id_sha256: String,
    execution_context: CaptureRunExecutionContext,
    provider: ProviderId,
    endpoint: EndpointId,
    clock_profile_sha256: String,
    parser_profile_sha256: String,
}

impl CaptureFormatV2Registration {
    /// Constructs a strict format-2 registration. It validates structure only.
    pub fn new(
        run_id: impl Into<String>,
        execution_context: CaptureRunExecutionContext,
        provider: ProviderId,
        endpoint: EndpointId,
        clock_profile_sha256: impl Into<String>,
        parser_profile_sha256: impl Into<String>,
    ) -> Result<Self, CaptureError> {
        let run_id = run_id.into();
        run_ledger::validate_run_id(&run_id).map_err(|_| CaptureError::InvalidFormatV2Field {
            field: "registration.run_id",
            reason: "run ID is not a valid bounded identifier",
        })?;
        let run_id_sha256 = sha256(run_id.as_bytes()).to_hex();
        let clock_profile_sha256 = canonical_hash(
            "registration.clock_profile_sha256",
            &clock_profile_sha256.into(),
        )?;
        let parser_profile_sha256 = canonical_hash(
            "registration.parser_profile_sha256",
            &parser_profile_sha256.into(),
        )?;
        Ok(Self {
            run_id,
            run_id_sha256,
            execution_context,
            provider,
            endpoint,
            clock_profile_sha256,
            parser_profile_sha256,
        })
    }

    /// Returns the run identifier.
    #[must_use]
    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    /// Returns SHA-256 over the exact run identifier bytes.
    #[must_use]
    pub fn run_id_sha256(&self) -> &str {
        &self.run_id_sha256
    }

    /// Returns the non-forgeable execution context.
    #[must_use]
    pub const fn execution_context(&self) -> &CaptureRunExecutionContext {
        &self.execution_context
    }

    /// Returns the exact provider identity.
    #[must_use]
    pub const fn provider(&self) -> &ProviderId {
        &self.provider
    }

    /// Returns the exact endpoint identity.
    #[must_use]
    pub const fn endpoint(&self) -> &EndpointId {
        &self.endpoint
    }

    /// Returns the registered clock-profile hash.
    #[must_use]
    pub fn clock_profile_sha256(&self) -> &str {
        &self.clock_profile_sha256
    }

    /// Returns the registered parser-profile hash.
    #[must_use]
    pub fn parser_profile_sha256(&self) -> &str {
        &self.parser_profile_sha256
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredExecutionContextV2 {
    mode: CaptureRunExecutionMode,
    evidence_class: EvidenceClass,
    activation_registration_id: Option<String>,
    activation_registration_sha256: Option<String>,
    provider_contacted: bool,
}

impl StoredExecutionContextV2 {
    fn from_context(context: &CaptureRunExecutionContext) -> Self {
        Self {
            mode: context.mode(),
            evidence_class: context.evidence_class(),
            activation_registration_id: context.activation_registration_id().map(str::to_owned),
            activation_registration_sha256: context
                .activation_registration_sha256()
                .map(str::to_owned),
            provider_contacted: context.provider_contacted(),
        }
    }

    fn into_context(self) -> Result<CaptureRunExecutionContext, CaptureError> {
        CaptureRunExecutionContext::from_stored(
            self.mode,
            self.evidence_class,
            self.activation_registration_id,
            self.activation_registration_sha256,
            self.provider_contacted,
        )
        .map_err(|_| CaptureError::InvalidFormatV2Field {
            field: "chunk.execution_context",
            reason: "stored execution context is inconsistent",
        })
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct ClaimLimitsV2 {
    experimental: bool,
    complete_exposure: bool,
    scientific_processing: bool,
    warning_capability: bool,
    provider_qualified: bool,
    latency_or_throughput_claim: bool,
    availability_claim: bool,
    operationally_qualified: bool,
}

impl ClaimLimitsV2 {
    const fn conservative() -> Self {
        Self {
            experimental: true,
            complete_exposure: false,
            scientific_processing: false,
            warning_capability: false,
            provider_qualified: false,
            latency_or_throughput_claim: false,
            availability_claim: false,
            operationally_qualified: false,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct ChunkHeaderV2 {
    schema_version: String,
    capture_format_version: u16,
    reader_schema: String,
    compression_profile: String,
    compression_level: u32,
    preset_dictionary: bool,
    concatenated_members: bool,
    run_id: String,
    run_id_sha256: String,
    execution_context: StoredExecutionContextV2,
    provider: String,
    endpoint: String,
    clock_profile_sha256: String,
    parser_profile_sha256: String,
    chunk_ordinal: u64,
    first_ingress_ordinal: u64,
    last_ingress_ordinal: u64,
    record_count: u64,
    original_payload_bytes: u64,
    uncompressed_body_bytes: u64,
    compressed_body_bytes: u64,
    uncompressed_body_sha256: String,
    claims: ClaimLimitsV2,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct RecordHeaderV2 {
    schema_version: String,
    ingress_ordinal: u64,
    record_id: String,
    provider: String,
    endpoint: String,
    session: String,
    source_original: String,
    source_canonical: String,
    sequence: u64,
    arrival_utc_unix_nanos: i64,
    arrival_monotonic_nanos: u64,
    evidence_class: EvidenceClass,
    payload_length: u64,
    payload_sha256: String,
    clock_profile_sha256: String,
    parser_profile_sha256: String,
    clock: CaptureClockObservationV2,
    transport: CaptureTransportObservationV2,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct ManifestRecordV2 {
    ingress_ordinal: u64,
    record_id: String,
    payload_sha256: String,
    payload_size_bytes: u64,
    record_header_sha256: String,
    frame_offset_bytes: u64,
    frame_size_bytes: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct ManifestV2 {
    schema_version: String,
    manifest_format_version: u16,
    capture_format_version: u16,
    reader_schema: String,
    compression_profile: String,
    run_id: String,
    run_id_sha256: String,
    chunk_ordinal: u64,
    chunk_id: String,
    chunk_file: String,
    chunk_size_bytes: u64,
    chunk_header_sha256: String,
    uncompressed_body_sha256: String,
    uncompressed_body_bytes: u64,
    compressed_body_bytes: u64,
    record_count: u64,
    original_payload_bytes: u64,
    records: Vec<ManifestRecordV2>,
}

#[derive(Deserialize)]
struct ManifestVersionProbe {
    manifest_format_version: u16,
}

/// Per-record identity returned by a verified format-2 write/read-back.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CaptureFormatV2RecordReceipt {
    /// Run-local ingress ordinal.
    pub ingress_ordinal: u64,
    /// Canonical transport-record identity hash.
    pub record_id: String,
    /// Exact original payload hash.
    pub payload_sha256: String,
    /// Exact original payload byte count.
    pub payload_size_bytes: u64,
    /// Canonical per-record header hash.
    pub record_header_sha256: String,
}

/// Canonical uncompressed frame for one format-2 record.
///
/// Incremental owners persist these exact bytes before a closed compressed
/// chunk exists. Concatenating verified frames in ingress order produces the
/// uncompressed body consumed by [`prepare_capture_chunk_v2`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EncodedCaptureFormatV2RecordFrame {
    bytes: Vec<u8>,
    receipt: CaptureFormatV2RecordReceipt,
}

impl EncodedCaptureFormatV2RecordFrame {
    /// Exact canonical frame bytes: header length, payload length, header, payload.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Stable identities derived from the exact frame.
    #[must_use]
    pub const fn receipt(&self) -> &CaptureFormatV2RecordReceipt {
        &self.receipt
    }
}

/// Stable receipt returned only after chunk and manifest read-back verification.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CaptureFormatV2ChunkReceipt {
    /// Versioned receipt schema.
    pub result_schema_version: &'static str,
    /// Exact run ID.
    pub run_id: String,
    /// Chunk ordinal within the run.
    pub chunk_ordinal: u64,
    /// Complete content-addressed chunk SHA-256.
    pub chunk_id: String,
    /// Canonical content-addressed manifest SHA-256.
    pub manifest_sha256: String,
    /// Immutable content-addressed chunk file name.
    pub chunk_file: String,
    /// Immutable content-addressed manifest file name.
    pub manifest_file: String,
    /// Exact number of verified records.
    pub record_count: u64,
    /// Exact total original payload bytes.
    pub original_payload_bytes: u64,
    /// Exact complete chunk bytes.
    pub chunk_size_bytes: u64,
    /// Exact canonical manifest bytes.
    pub manifest_size_bytes: u64,
    /// Exact per-record receipt identities in ingress order.
    pub records: Vec<CaptureFormatV2RecordReceipt>,
}

/// Exact immutable object plan for one closed format-2 chunk.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CaptureFormatV2ChunkObjectPlan {
    chunk_id: String,
    manifest_sha256: String,
    chunk_file: String,
    manifest_file: String,
    record_count: u64,
    original_payload_bytes: u64,
    chunk_size_bytes: u64,
    manifest_size_bytes: u64,
}

impl CaptureFormatV2ChunkObjectPlan {
    /// Returns the complete chunk content hash.
    #[must_use]
    pub fn chunk_id(&self) -> &str {
        &self.chunk_id
    }

    /// Returns the canonical manifest content hash.
    #[must_use]
    pub fn manifest_sha256(&self) -> &str {
        &self.manifest_sha256
    }

    /// Returns the immutable chunk file name.
    #[must_use]
    pub fn chunk_file(&self) -> &str {
        &self.chunk_file
    }

    /// Returns the immutable manifest file name.
    #[must_use]
    pub fn manifest_file(&self) -> &str {
        &self.manifest_file
    }

    /// Returns the number of records in the chunk.
    #[must_use]
    pub const fn record_count(&self) -> u64 {
        self.record_count
    }

    /// Returns the exact original payload-byte total.
    #[must_use]
    pub const fn original_payload_bytes(&self) -> u64 {
        self.original_payload_bytes
    }

    /// Returns exact complete chunk bytes.
    #[must_use]
    pub const fn chunk_size_bytes(&self) -> u64 {
        self.chunk_size_bytes
    }

    /// Returns exact canonical manifest bytes.
    #[must_use]
    pub const fn manifest_size_bytes(&self) -> u64 {
        self.manifest_size_bytes
    }

    /// Checks all immutable identities and sizes in a verified receipt.
    #[must_use]
    pub fn matches_receipt(&self, receipt: &CaptureFormatV2ChunkReceipt) -> bool {
        receipt.result_schema_version == CAPTURE_RECEIPT_SCHEMA_V2
            && receipt.chunk_id == self.chunk_id
            && receipt.manifest_sha256 == self.manifest_sha256
            && receipt.chunk_file == self.chunk_file
            && receipt.manifest_file == self.manifest_file
            && receipt.record_count == self.record_count
            && receipt.original_payload_bytes == self.original_payload_bytes
            && receipt.chunk_size_bytes == self.chunk_size_bytes
            && receipt.manifest_size_bytes == self.manifest_size_bytes
    }
}

/// Fully encoded but not yet persisted format-2 chunk and manifest.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreparedCaptureChunkV2 {
    chunk_bytes: Vec<u8>,
    manifest_bytes: Vec<u8>,
    plan: CaptureFormatV2ChunkObjectPlan,
}

impl PreparedCaptureChunkV2 {
    /// Returns the complete compressed chunk bytes.
    #[must_use]
    pub fn chunk_bytes(&self) -> &[u8] {
        &self.chunk_bytes
    }

    /// Returns the canonical content-addressed manifest bytes.
    #[must_use]
    pub fn manifest_bytes(&self) -> &[u8] {
        &self.manifest_bytes
    }

    /// Returns the exact immutable object plan.
    #[must_use]
    pub const fn plan(&self) -> &CaptureFormatV2ChunkObjectPlan {
        &self.plan
    }
}

/// Decoded, internally verified chunk before manifest cross-check.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecodedCaptureChunkV2 {
    registration: CaptureFormatV2Registration,
    chunk_ordinal: u64,
    records: Vec<CaptureFormatV2Record>,
    frame_summaries: Vec<ManifestRecordV2>,
    chunk_header_sha256: String,
    uncompressed_body_sha256: String,
    compressed_body_bytes: u64,
    original_payload_bytes: u64,
}

impl DecodedCaptureChunkV2 {
    /// Returns the strict run/profile registration reconstructed from the chunk.
    #[must_use]
    pub const fn registration(&self) -> &CaptureFormatV2Registration {
        &self.registration
    }

    /// Returns the chunk ordinal.
    #[must_use]
    pub const fn chunk_ordinal(&self) -> u64 {
        self.chunk_ordinal
    }

    /// Returns every exact reconstructed record in ingress order.
    #[must_use]
    pub fn records(&self) -> &[CaptureFormatV2Record] {
        &self.records
    }
}

/// Fully verified format-2 manifest, compressed chunk, and exact records.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifiedCaptureChunkV2 {
    receipt: CaptureFormatV2ChunkReceipt,
    decoded: DecodedCaptureChunkV2,
}

impl VerifiedCaptureChunkV2 {
    /// Returns the stable read-back receipt.
    #[must_use]
    pub const fn receipt(&self) -> &CaptureFormatV2ChunkReceipt {
        &self.receipt
    }

    /// Returns the exact decoded chunk and records.
    #[must_use]
    pub const fn decoded(&self) -> &DecodedCaptureChunkV2 {
        &self.decoded
    }
}

/// Strict result from the explicit format-1/format-2 compatibility reader.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum VerifiedCaptureVersioned {
    /// Unchanged released format-1 capture.
    Format1(VerifiedCapture),
    /// Bounded compressed format-2 chunk.
    Format2(VerifiedCaptureChunkV2),
}

impl VerifiedCaptureVersioned {
    /// Returns the immutable chunk filename without changing format-specific claims.
    #[must_use]
    pub fn chunk_file(&self) -> &str {
        match self {
            Self::Format1(value) => &value.receipt().chunk_file,
            Self::Format2(value) => &value.receipt().chunk_file,
        }
    }
}

/// Conservative whole-run format-2 storage reservation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CaptureFormatV2RunStorageBudget {
    maximum_records: u64,
    maximum_original_payload_bytes: u64,
    maximum_chunks: u64,
    worst_case_uncompressed_body_bytes: u64,
    worst_case_finalized_bytes: u64,
    worst_case_temporary_bytes: u64,
    finalized_file_count: u64,
}

impl CaptureFormatV2RunStorageBudget {
    /// Computes checked conservative reservations for caller-selected run limits.
    pub fn for_limits(
        maximum_records: u64,
        maximum_original_payload_bytes: u64,
    ) -> Result<Self, CaptureError> {
        if maximum_records == 0 || maximum_records > MAX_CAPTURE_FORMAT_V2_RUN_RECORDS {
            return invalid_v2(
                "budget.maximum_records",
                "record maximum must be within 1..=4096",
            );
        }
        if maximum_original_payload_bytes == 0
            || maximum_original_payload_bytes > MAX_CAPTURE_FORMAT_V2_RUN_ORIGINAL_BYTES
        {
            return invalid_v2(
                "budget.maximum_original_payload_bytes",
                "original-byte maximum must be within 1..=64 MiB",
            );
        }
        let record_chunks = ceil_div_u64(
            maximum_records,
            u64::try_from(MAX_CAPTURE_FORMAT_V2_RECORDS_PER_CHUNK).unwrap_or(u64::MAX),
        );
        let byte_chunks = ceil_div_u64(
            maximum_original_payload_bytes,
            u64::try_from(MAX_CAPTURE_FORMAT_V2_ORIGINAL_BYTES_PER_CHUNK).unwrap_or(u64::MAX),
        );
        let maximum_chunks = checked_add(record_chunks, byte_chunks, "format-2 chunk bound")?;
        let per_record_overhead =
            u64::try_from(RECORD_FRAME_PREFIX_BYTES + MAX_CAPTURE_FORMAT_V2_RECORD_HEADER_BYTES)
                .map_err(|_| CaptureError::MalformedLength {
                    reason: "format-2 record overhead does not fit u64",
                })?;
        let record_overhead = checked_mul(
            maximum_records,
            per_record_overhead,
            "format-2 record overhead",
        )?;
        let worst_case_uncompressed_body_bytes = checked_add(
            maximum_original_payload_bytes,
            record_overhead,
            "format-2 uncompressed body",
        )?;
        let expansion = ceil_div_u64(
            worst_case_uncompressed_body_bytes,
            u64::try_from(COMPRESSION_EXPANSION_DIVISOR).unwrap_or(u64::MAX),
        );
        let fixed_compression = checked_mul(
            maximum_chunks,
            u64::try_from(COMPRESSION_FIXED_RESERVE_BYTES).unwrap_or(u64::MAX),
            "format-2 compression fixed reserve",
        )?;
        let compressed = checked_add(
            checked_add(
                worst_case_uncompressed_body_bytes,
                expansion,
                "format-2 compression expansion",
            )?,
            fixed_compression,
            "format-2 compressed body reservation",
        )?;
        let chunk_header_bytes = checked_mul(
            maximum_chunks,
            u64::try_from(
                CAPTURE_FORMAT_V2_CHUNK_PREFIX_BYTES + MAX_CAPTURE_FORMAT_V2_CHUNK_HEADER_BYTES,
            )
            .unwrap_or(u64::MAX),
            "format-2 chunk headers",
        )?;
        let manifest_bytes = checked_mul(
            maximum_chunks,
            u64::try_from(MAX_CAPTURE_FORMAT_V2_MANIFEST_BYTES).unwrap_or(u64::MAX),
            "format-2 manifests",
        )?;
        let worst_case_finalized_bytes = checked_add(
            checked_add(compressed, chunk_header_bytes, "format-2 chunk objects")?,
            manifest_bytes,
            "format-2 finalized objects",
        )?;
        let worst_case_temporary_bytes =
            u64::try_from(MAX_CAPTURE_FORMAT_V2_CHUNK_BYTES).map_err(|_| {
                CaptureError::MalformedLength {
                    reason: "format-2 maximum chunk does not fit u64",
                }
            })?;
        let finalized_file_count = checked_mul(maximum_chunks, 2, "format-2 file count")?;
        Ok(Self {
            maximum_records,
            maximum_original_payload_bytes,
            maximum_chunks,
            worst_case_uncompressed_body_bytes,
            worst_case_finalized_bytes,
            worst_case_temporary_bytes,
            finalized_file_count,
        })
    }

    /// Returns the registered record maximum.
    #[must_use]
    pub const fn maximum_records(self) -> u64 {
        self.maximum_records
    }

    /// Returns the registered original-byte maximum.
    #[must_use]
    pub const fn maximum_original_payload_bytes(self) -> u64 {
        self.maximum_original_payload_bytes
    }

    /// Returns the conservative closed-chunk count.
    #[must_use]
    pub const fn maximum_chunks(self) -> u64 {
        self.maximum_chunks
    }

    /// Returns the conservative aggregate uncompressed framed bytes.
    #[must_use]
    pub const fn worst_case_uncompressed_body_bytes(self) -> u64 {
        self.worst_case_uncompressed_body_bytes
    }

    /// Returns the conservative aggregate finalized bytes.
    #[must_use]
    pub const fn worst_case_finalized_bytes(self) -> u64 {
        self.worst_case_finalized_bytes
    }

    /// Returns the largest single temporary object.
    #[must_use]
    pub const fn worst_case_temporary_bytes(self) -> u64 {
        self.worst_case_temporary_bytes
    }

    /// Returns the conservative finalized file count.
    #[must_use]
    pub const fn finalized_file_count(self) -> u64 {
        self.finalized_file_count
    }
}

/// Encodes one exact record frame using the same canonical bytes embedded in a
/// closed format-2 chunk.
pub fn encode_capture_format_v2_record_frame(
    registration: &CaptureFormatV2Registration,
    value: &CaptureFormatV2Record,
) -> Result<EncodedCaptureFormatV2RecordFrame, CaptureError> {
    validate_record_against_registration(registration, value)?;
    let record_header = record_header(registration, value)?;
    let header_bytes = canonical_json(&record_header, "format-2 record header")?;
    if header_bytes.len() > MAX_CAPTURE_FORMAT_V2_RECORD_HEADER_BYTES {
        return Err(CaptureError::MalformedLength {
            reason: "format-2 record header exceeds 4 KiB",
        });
    }
    let header_length =
        u32::try_from(header_bytes.len()).map_err(|_| CaptureError::MalformedLength {
            reason: "format-2 record header length does not fit u32",
        })?;
    let payload_length = u64::try_from(value.record().payload().len()).map_err(|_| {
        CaptureError::MalformedLength {
            reason: "format-2 payload length does not fit u64",
        }
    })?;
    let capacity = RECORD_FRAME_PREFIX_BYTES
        .checked_add(header_bytes.len())
        .and_then(|length| length.checked_add(value.record().payload().len()))
        .ok_or(CaptureError::MalformedLength {
            reason: "format-2 record frame length overflowed",
        })?;
    let mut bytes = Vec::with_capacity(capacity);
    bytes.extend_from_slice(&header_length.to_be_bytes());
    bytes.extend_from_slice(&payload_length.to_be_bytes());
    bytes.extend_from_slice(&header_bytes);
    bytes.extend_from_slice(value.record().payload());
    if bytes.len()
        > MAX_CAPTURE_FORMAT_V2_PAYLOAD_BYTES
            + MAX_CAPTURE_FORMAT_V2_RECORD_HEADER_BYTES
            + RECORD_FRAME_PREFIX_BYTES
    {
        return Err(CaptureError::MalformedLength {
            reason: "format-2 record frame exceeds its bound",
        });
    }
    Ok(EncodedCaptureFormatV2RecordFrame {
        bytes,
        receipt: CaptureFormatV2RecordReceipt {
            ingress_ordinal: value.ingress_ordinal(),
            record_id: record_header.record_id,
            payload_sha256: record_header.payload_sha256,
            payload_size_bytes: payload_length,
            record_header_sha256: sha256(&header_bytes).to_hex(),
        },
    })
}

/// Encodes a complete, closed, bounded format-2 chunk and canonical manifest.
pub fn prepare_capture_chunk_v2(
    registration: &CaptureFormatV2Registration,
    chunk_ordinal: u64,
    records: &[CaptureFormatV2Record],
) -> Result<PreparedCaptureChunkV2, CaptureError> {
    if chunk_ordinal == 0 {
        return invalid_v2("chunk.chunk_ordinal", "chunk ordinal must be nonzero");
    }
    if records.is_empty() || records.len() > MAX_CAPTURE_FORMAT_V2_RECORDS_PER_CHUNK {
        return Err(CaptureError::MalformedLength {
            reason: "format-2 chunk record count must be within 1..=256",
        });
    }

    let mut body = Vec::new();
    let mut entries = Vec::with_capacity(records.len());
    let mut identities = BTreeMap::new();
    let mut original_payload_bytes = 0_u64;
    let first_ingress_ordinal = records[0].ingress_ordinal();
    for (index, value) in records.iter().enumerate() {
        let expected_ordinal = first_ingress_ordinal
            .checked_add(
                u64::try_from(index).map_err(|_| CaptureError::MalformedLength {
                    reason: "format-2 record index does not fit u64",
                })?,
            )
            .ok_or(CaptureError::MalformedLength {
                reason: "format-2 ingress ordinal overflowed u64",
            })?;
        compare_u64(
            "record.ingress_ordinal",
            expected_ordinal,
            value.ingress_ordinal(),
        )?;
        let encoded = encode_capture_format_v2_record_frame(registration, value)?;
        let receipt = encoded.receipt();
        original_payload_bytes = checked_add(
            original_payload_bytes,
            receipt.payload_size_bytes,
            "format-2 original payload bytes",
        )?;
        if original_payload_bytes
            > u64::try_from(MAX_CAPTURE_FORMAT_V2_ORIGINAL_BYTES_PER_CHUNK).unwrap_or(u64::MAX)
        {
            return Err(CaptureError::MalformedLength {
                reason: "format-2 chunk original payload exceeds 16 MiB",
            });
        }

        register_record_identity(&mut identities, &receipt.record_id, &receipt.payload_sha256)?;
        let frame_offset_bytes =
            u64::try_from(body.len()).map_err(|_| CaptureError::MalformedLength {
                reason: "format-2 frame offset does not fit u64",
            })?;
        body.extend_from_slice(encoded.bytes());
        if body.len() > MAX_CAPTURE_FORMAT_V2_UNCOMPRESSED_BODY_BYTES {
            return Err(CaptureError::MalformedLength {
                reason: "format-2 uncompressed chunk body exceeds its bound",
            });
        }
        let frame_size_bytes = u64::try_from(body.len())
            .map_err(|_| CaptureError::MalformedLength {
                reason: "format-2 frame end does not fit u64",
            })?
            .checked_sub(frame_offset_bytes)
            .ok_or(CaptureError::MalformedLength {
                reason: "format-2 frame size underflowed",
            })?;
        entries.push(ManifestRecordV2 {
            ingress_ordinal: value.ingress_ordinal(),
            record_id: receipt.record_id.clone(),
            payload_sha256: receipt.payload_sha256.clone(),
            payload_size_bytes: receipt.payload_size_bytes,
            record_header_sha256: receipt.record_header_sha256.clone(),
            frame_offset_bytes,
            frame_size_bytes,
        });
    }

    let body_hash = sha256(&body).to_hex();
    let compressed = compress_body(&body)?;
    let record_count = u64::try_from(records.len()).map_err(|_| CaptureError::MalformedLength {
        reason: "format-2 record count does not fit u64",
    })?;
    let uncompressed_body_bytes =
        u64::try_from(body.len()).map_err(|_| CaptureError::MalformedLength {
            reason: "format-2 uncompressed length does not fit u64",
        })?;
    let compressed_body_bytes =
        u64::try_from(compressed.len()).map_err(|_| CaptureError::MalformedLength {
            reason: "format-2 compressed length does not fit u64",
        })?;
    let last_ingress_ordinal = records
        .last()
        .map(CaptureFormatV2Record::ingress_ordinal)
        .ok_or(CaptureError::MalformedLength {
            reason: "format-2 chunk has no last record",
        })?;
    let chunk_header = ChunkHeaderV2 {
        schema_version: CAPTURE_CHUNK_SCHEMA_V2.to_owned(),
        capture_format_version: CAPTURE_FORMAT_V2_VERSION,
        reader_schema: CAPTURE_READER_SCHEMA_V2.to_owned(),
        compression_profile: CAPTURE_COMPRESSION_PROFILE_V2.to_owned(),
        compression_level: COMPRESSION_LEVEL,
        preset_dictionary: false,
        concatenated_members: false,
        run_id: registration.run_id.clone(),
        run_id_sha256: registration.run_id_sha256.clone(),
        execution_context: StoredExecutionContextV2::from_context(&registration.execution_context),
        provider: registration.provider.as_str().to_owned(),
        endpoint: registration.endpoint.as_str().to_owned(),
        clock_profile_sha256: registration.clock_profile_sha256.clone(),
        parser_profile_sha256: registration.parser_profile_sha256.clone(),
        chunk_ordinal,
        first_ingress_ordinal,
        last_ingress_ordinal,
        record_count,
        original_payload_bytes,
        uncompressed_body_bytes,
        compressed_body_bytes,
        uncompressed_body_sha256: body_hash.clone(),
        claims: ClaimLimitsV2::conservative(),
    };
    let chunk_header_bytes = canonical_json(&chunk_header, "format-2 chunk header")?;
    if chunk_header_bytes.len() > MAX_CAPTURE_FORMAT_V2_CHUNK_HEADER_BYTES {
        return Err(CaptureError::MalformedLength {
            reason: "format-2 chunk header exceeds 16 KiB",
        });
    }
    let chunk_header_length =
        u32::try_from(chunk_header_bytes.len()).map_err(|_| CaptureError::MalformedLength {
            reason: "format-2 chunk header length does not fit u32",
        })?;
    let capacity = CAPTURE_FORMAT_V2_CHUNK_PREFIX_BYTES
        .checked_add(chunk_header_bytes.len())
        .and_then(|value| value.checked_add(compressed.len()))
        .ok_or(CaptureError::MalformedLength {
            reason: "format-2 complete chunk length overflowed",
        })?;
    if capacity > MAX_CAPTURE_FORMAT_V2_CHUNK_BYTES {
        return Err(CaptureError::MalformedLength {
            reason: "format-2 complete chunk exceeds its bound",
        });
    }
    let mut chunk_bytes = Vec::with_capacity(capacity);
    chunk_bytes.extend_from_slice(&CHUNK_MAGIC_V2);
    chunk_bytes.extend_from_slice(&CAPTURE_FORMAT_V2_VERSION.to_be_bytes());
    chunk_bytes.extend_from_slice(&chunk_header_length.to_be_bytes());
    chunk_bytes.extend_from_slice(&compressed_body_bytes.to_be_bytes());
    chunk_bytes.extend_from_slice(&uncompressed_body_bytes.to_be_bytes());
    chunk_bytes.extend_from_slice(&chunk_header_bytes);
    chunk_bytes.extend_from_slice(&compressed);
    let chunk_id = sha256(&chunk_bytes).to_hex();
    let chunk_file = format!("{chunk_id}{CHUNK_SUFFIX}");
    let chunk_size_bytes =
        u64::try_from(chunk_bytes.len()).map_err(|_| CaptureError::MalformedLength {
            reason: "format-2 chunk length does not fit u64",
        })?;
    let manifest = ManifestV2 {
        schema_version: CAPTURE_MANIFEST_SCHEMA_V2.to_owned(),
        manifest_format_version: CAPTURE_FORMAT_V2_VERSION,
        capture_format_version: CAPTURE_FORMAT_V2_VERSION,
        reader_schema: CAPTURE_READER_SCHEMA_V2.to_owned(),
        compression_profile: CAPTURE_COMPRESSION_PROFILE_V2.to_owned(),
        run_id: registration.run_id.clone(),
        run_id_sha256: registration.run_id_sha256.clone(),
        chunk_ordinal,
        chunk_id: chunk_id.clone(),
        chunk_file: chunk_file.clone(),
        chunk_size_bytes,
        chunk_header_sha256: sha256(&chunk_header_bytes).to_hex(),
        uncompressed_body_sha256: body_hash,
        uncompressed_body_bytes,
        compressed_body_bytes,
        record_count,
        original_payload_bytes,
        records: entries,
    };
    let manifest_bytes = canonical_json(&manifest, "format-2 manifest")?;
    if manifest_bytes.len() > MAX_CAPTURE_FORMAT_V2_MANIFEST_BYTES {
        return Err(CaptureError::MalformedLength {
            reason: "format-2 manifest exceeds 128 KiB",
        });
    }
    let manifest_sha256 = sha256(&manifest_bytes).to_hex();
    let manifest_file = format!("{manifest_sha256}{MANIFEST_SUFFIX}");
    let manifest_size_bytes =
        u64::try_from(manifest_bytes.len()).map_err(|_| CaptureError::MalformedLength {
            reason: "format-2 manifest length does not fit u64",
        })?;
    let plan = CaptureFormatV2ChunkObjectPlan {
        chunk_id,
        manifest_sha256,
        chunk_file,
        manifest_file,
        record_count,
        original_payload_bytes,
        chunk_size_bytes,
        manifest_size_bytes,
    };
    Ok(PreparedCaptureChunkV2 {
        chunk_bytes,
        manifest_bytes,
        plan,
    })
}

/// Decodes one untrusted compressed format-2 chunk with exact output bounds.
pub fn decode_capture_chunk_v2(bytes: &[u8]) -> Result<DecodedCaptureChunkV2, CaptureError> {
    if bytes.len() < CAPTURE_FORMAT_V2_CHUNK_PREFIX_BYTES {
        return Err(CaptureError::MalformedLength {
            reason: "format-2 chunk is shorter than its fixed prefix",
        });
    }
    if bytes.len() > MAX_CAPTURE_FORMAT_V2_CHUNK_BYTES {
        return Err(CaptureError::MalformedLength {
            reason: "format-2 complete chunk exceeds its bound",
        });
    }
    if bytes.get(..8) != Some(CHUNK_MAGIC_V2.as_slice()) {
        return Err(CaptureError::InvalidMagic);
    }
    let version = read_u16(bytes, 8)?;
    if version != CAPTURE_FORMAT_V2_VERSION {
        return Err(CaptureError::UnsupportedVersion {
            kind: "capture chunk",
            found: version,
            supported: CAPTURE_FORMAT_V2_VERSION,
        });
    }
    let header_length =
        usize::try_from(read_u32(bytes, 10)?).map_err(|_| CaptureError::MalformedLength {
            reason: "format-2 chunk header length does not fit this platform",
        })?;
    let compressed_length =
        usize::try_from(read_u64(bytes, 14)?).map_err(|_| CaptureError::MalformedLength {
            reason: "format-2 compressed length does not fit this platform",
        })?;
    let uncompressed_length =
        usize::try_from(read_u64(bytes, 22)?).map_err(|_| CaptureError::MalformedLength {
            reason: "format-2 uncompressed length does not fit this platform",
        })?;
    if header_length > MAX_CAPTURE_FORMAT_V2_CHUNK_HEADER_BYTES {
        return Err(CaptureError::MalformedLength {
            reason: "format-2 chunk header exceeds 16 KiB",
        });
    }
    if compressed_length > MAX_CAPTURE_FORMAT_V2_COMPRESSED_BODY_BYTES {
        return Err(CaptureError::MalformedLength {
            reason: "format-2 compressed body exceeds its bound",
        });
    }
    if uncompressed_length > MAX_CAPTURE_FORMAT_V2_UNCOMPRESSED_BODY_BYTES {
        return Err(CaptureError::MalformedLength {
            reason: "format-2 uncompressed body exceeds its bound",
        });
    }
    let header_end = CAPTURE_FORMAT_V2_CHUNK_PREFIX_BYTES
        .checked_add(header_length)
        .ok_or(CaptureError::MalformedLength {
            reason: "format-2 chunk header end overflowed",
        })?;
    let chunk_end =
        header_end
            .checked_add(compressed_length)
            .ok_or(CaptureError::MalformedLength {
                reason: "format-2 chunk end overflowed",
            })?;
    if chunk_end != bytes.len() {
        return Err(CaptureError::MalformedLength {
            reason: "format-2 declared lengths do not equal complete chunk length",
        });
    }
    let header_bytes = bytes
        .get(CAPTURE_FORMAT_V2_CHUNK_PREFIX_BYTES..header_end)
        .ok_or(CaptureError::MalformedLength {
            reason: "format-2 chunk header is truncated",
        })?;
    let compressed = bytes
        .get(header_end..chunk_end)
        .ok_or(CaptureError::MalformedLength {
            reason: "format-2 compressed body is truncated",
        })?;
    let header: ChunkHeaderV2 = parse_canonical_json(header_bytes, "format-2 chunk header")?;
    validate_chunk_header(&header, compressed_length, uncompressed_length)?;
    let registration = registration_from_header(&header)?;
    let body = decompress_body(compressed, uncompressed_length)?;
    let observed_body_hash = sha256(&body).to_hex();
    compare_text(
        "chunk.uncompressed_body_sha256",
        &header.uncompressed_body_sha256,
        &observed_body_hash,
    )?;
    let (records, frame_summaries, original_payload_bytes) =
        decode_record_frames(&registration, &header, &body)?;
    compare_u64(
        "chunk.original_payload_bytes",
        header.original_payload_bytes,
        original_payload_bytes,
    )?;
    Ok(DecodedCaptureChunkV2 {
        registration,
        chunk_ordinal: header.chunk_ordinal,
        records,
        frame_summaries,
        chunk_header_sha256: sha256(header_bytes).to_hex(),
        uncompressed_body_sha256: observed_body_hash,
        compressed_body_bytes: u64::try_from(compressed_length).map_err(|_| {
            CaptureError::MalformedLength {
                reason: "format-2 compressed length does not fit u64",
            }
        })?,
        original_payload_bytes,
    })
}

/// Verifies an untrusted canonical format-2 manifest and referenced chunk bytes.
pub fn verify_capture_manifest_v2_bytes(
    manifest_file: &str,
    manifest_bytes: &[u8],
    chunk_bytes: &[u8],
) -> Result<VerifiedCaptureChunkV2, CaptureError> {
    let manifest = parse_manifest_v2(manifest_file, manifest_bytes)?;
    let chunk_size_bytes =
        u64::try_from(chunk_bytes.len()).map_err(|_| CaptureError::MalformedLength {
            reason: "format-2 chunk length does not fit u64",
        })?;
    compare_u64(
        "manifest.chunk_size_bytes",
        manifest.chunk_size_bytes,
        chunk_size_bytes,
    )?;
    let observed_chunk_id = sha256(chunk_bytes).to_hex();
    compare_text("manifest.chunk_id", &manifest.chunk_id, &observed_chunk_id)?;
    compare_text(
        "manifest.chunk_file",
        &manifest.chunk_file,
        &format!("{observed_chunk_id}{CHUNK_SUFFIX}"),
    )?;
    let decoded = decode_capture_chunk_v2(chunk_bytes)?;
    compare_manifest_and_chunk(&manifest, &decoded)?;
    let records = manifest
        .records
        .iter()
        .map(|record| CaptureFormatV2RecordReceipt {
            ingress_ordinal: record.ingress_ordinal,
            record_id: record.record_id.clone(),
            payload_sha256: record.payload_sha256.clone(),
            payload_size_bytes: record.payload_size_bytes,
            record_header_sha256: record.record_header_sha256.clone(),
        })
        .collect();
    let receipt = CaptureFormatV2ChunkReceipt {
        result_schema_version: CAPTURE_RECEIPT_SCHEMA_V2,
        run_id: manifest.run_id,
        chunk_ordinal: manifest.chunk_ordinal,
        chunk_id: manifest.chunk_id,
        manifest_sha256: sha256(manifest_bytes).to_hex(),
        chunk_file: manifest.chunk_file,
        manifest_file: manifest_file.to_owned(),
        record_count: manifest.record_count,
        original_payload_bytes: manifest.original_payload_bytes,
        chunk_size_bytes: manifest.chunk_size_bytes,
        manifest_size_bytes: u64::try_from(manifest_bytes.len()).map_err(|_| {
            CaptureError::MalformedLength {
                reason: "format-2 manifest length does not fit u64",
            }
        })?,
        records,
    };
    Ok(VerifiedCaptureChunkV2 { receipt, decoded })
}

/// Verifies a stored canonical format-2 manifest and its named chunk.
pub fn verify_capture_manifest_v2_file(
    storage: &dyn CaptureStorage,
    manifest_file: &str,
) -> Result<VerifiedCaptureChunkV2, CaptureError> {
    let manifest_bytes = storage.read(manifest_file)?;
    let manifest = parse_manifest_v2(manifest_file, &manifest_bytes)?;
    let chunk_bytes = storage
        .read_optional(&manifest.chunk_file)?
        .ok_or_else(|| CaptureError::MissingChunk {
            file_name: manifest.chunk_file.clone(),
        })?;
    verify_capture_manifest_v2_bytes(manifest_file, &manifest_bytes, &chunk_bytes)
}

/// Dispatches an untrusted manifest/chunk pair through strict version-1 or version-2 readers.
pub fn verify_capture_manifest_bytes_versioned(
    manifest_file: &str,
    manifest_bytes: &[u8],
    chunk_bytes: &[u8],
) -> Result<VerifiedCaptureVersioned, CaptureError> {
    if manifest_bytes.len() > MAX_CAPTURE_FORMAT_V2_MANIFEST_BYTES {
        return Err(CaptureError::MalformedLength {
            reason: "versioned capture manifest exceeds 128 KiB",
        });
    }
    let probe: ManifestVersionProbe =
        serde_json::from_slice(manifest_bytes).map_err(|source| CaptureError::JsonParse {
            kind: "capture manifest version",
            source,
        })?;
    match probe.manifest_format_version {
        1 => verify_manifest_bytes(manifest_file, manifest_bytes, chunk_bytes)
            .map(VerifiedCaptureVersioned::Format1),
        CAPTURE_FORMAT_V2_VERSION => {
            verify_capture_manifest_v2_bytes(manifest_file, manifest_bytes, chunk_bytes)
                .map(VerifiedCaptureVersioned::Format2)
        }
        found => Err(CaptureError::UnsupportedVersion {
            kind: "capture manifest",
            found,
            supported: CAPTURE_FORMAT_V2_VERSION,
        }),
    }
}

/// Dispatches a stored manifest through strict version-1 or version-2 readers.
pub fn verify_capture_manifest_file_versioned(
    storage: &dyn CaptureStorage,
    manifest_file: &str,
) -> Result<VerifiedCaptureVersioned, CaptureError> {
    let manifest_bytes = storage.read(manifest_file)?;
    if manifest_bytes.len() > MAX_CAPTURE_FORMAT_V2_MANIFEST_BYTES {
        return Err(CaptureError::MalformedLength {
            reason: "versioned capture manifest exceeds 128 KiB",
        });
    }
    let probe: ManifestVersionProbe =
        serde_json::from_slice(&manifest_bytes).map_err(|source| CaptureError::JsonParse {
            kind: "capture manifest version",
            source,
        })?;
    match probe.manifest_format_version {
        1 => verify_manifest_file(storage, manifest_file).map(VerifiedCaptureVersioned::Format1),
        CAPTURE_FORMAT_V2_VERSION => verify_capture_manifest_v2_file(storage, manifest_file)
            .map(VerifiedCaptureVersioned::Format2),
        found => Err(CaptureError::UnsupportedVersion {
            kind: "capture manifest",
            found,
            supported: CAPTURE_FORMAT_V2_VERSION,
        }),
    }
}

/// Verifies a bounded flat directory containing any strict mixture of released formats 1 and 2.
pub fn verify_capture_directory_versioned_bounded(
    storage: &dyn CaptureStorage,
    maximum_manifests: usize,
) -> Result<Vec<VerifiedCaptureVersioned>, CaptureError> {
    if maximum_manifests == 0 {
        return Err(CaptureError::InvalidVerificationLimit);
    }
    let names = storage.list_file_names()?;
    for name in &names {
        if (name.starts_with(".eew-capture-") || name.starts_with(".eew-object-"))
            && name.ends_with(".tmp")
        {
            return Err(CaptureError::IncompleteTemporaryWrite {
                file_name: name.clone(),
            });
        }
        if !name.ends_with(MANIFEST_SUFFIX) && !name.ends_with(CHUNK_SUFFIX) {
            return Err(CaptureError::UnexpectedStorageEntry {
                file_name: name.clone(),
            });
        }
    }
    let manifests: Vec<_> = names
        .iter()
        .filter(|name| name.ends_with(MANIFEST_SUFFIX))
        .cloned()
        .collect();
    if manifests.len() > maximum_manifests {
        return Err(CaptureError::CaptureDirectoryLimitExceeded {
            observed: manifests.len(),
            maximum: maximum_manifests,
        });
    }
    let chunks: BTreeSet<_> = names
        .iter()
        .filter(|name| name.ends_with(CHUNK_SUFFIX))
        .cloned()
        .collect();
    let mut referenced = BTreeSet::new();
    let mut identities = BTreeMap::new();
    let mut format_two_run_id: Option<String> = None;
    let mut format_two_chunks = Vec::new();
    let mut verified = Vec::with_capacity(manifests.len());
    for manifest in manifests {
        let value = verify_capture_manifest_file_versioned(storage, &manifest)?;
        referenced.insert(value.chunk_file().to_owned());
        match &value {
            VerifiedCaptureVersioned::Format1(capture) => {
                register_record_identity(
                    &mut identities,
                    &capture.receipt().record_id,
                    &capture.receipt().payload_sha256,
                )?;
            }
            VerifiedCaptureVersioned::Format2(capture) => {
                let run_id = capture.decoded().registration().run_id();
                if let Some(expected) = &format_two_run_id {
                    compare_text("directory.format_v2_run_id", expected, run_id)?;
                } else {
                    format_two_run_id = Some(run_id.to_owned());
                }
                for record in &capture.receipt().records {
                    register_record_identity(
                        &mut identities,
                        &record.record_id,
                        &record.payload_sha256,
                    )?;
                }
                let first = capture
                    .receipt()
                    .records
                    .first()
                    .map(|record| record.ingress_ordinal)
                    .ok_or(CaptureError::MalformedLength {
                        reason: "format-2 verified chunk contains no record receipts",
                    })?;
                let last = capture
                    .receipt()
                    .records
                    .last()
                    .map(|record| record.ingress_ordinal)
                    .ok_or(CaptureError::MalformedLength {
                        reason: "format-2 verified chunk contains no final record receipt",
                    })?;
                format_two_chunks.push((capture.receipt().chunk_ordinal, first, last));
            }
        }
        verified.push(value);
    }
    for chunk in chunks {
        if !referenced.contains(&chunk) {
            return Err(CaptureError::OrphanChunk { file_name: chunk });
        }
    }
    format_two_chunks.sort_unstable_by_key(|value| value.0);
    let mut next_ingress = 1_u64;
    for (index, (chunk_ordinal, first_ingress, last_ingress)) in
        format_two_chunks.into_iter().enumerate()
    {
        compare_u64(
            "directory.format_v2_chunk_ordinal",
            u64::try_from(index)
                .map_err(|_| CaptureError::MalformedLength {
                    reason: "format-2 directory chunk index does not fit u64",
                })?
                .checked_add(1)
                .ok_or(CaptureError::MalformedLength {
                    reason: "format-2 directory chunk ordinal overflowed",
                })?,
            chunk_ordinal,
        )?;
        compare_u64(
            "directory.format_v2_first_ingress_ordinal",
            next_ingress,
            first_ingress,
        )?;
        next_ingress = last_ingress
            .checked_add(1)
            .ok_or(CaptureError::MalformedLength {
                reason: "format-2 directory ingress ordinal overflowed",
            })?;
    }
    Ok(verified)
}

/// Closed-chunk immutable format-2 writer using the existing storage seam.
#[derive(Clone)]
pub struct CaptureFormatV2Writer {
    storage: Arc<dyn CaptureStorage>,
}

impl CaptureFormatV2Writer {
    /// Constructs a writer with explicit immutable storage ownership.
    #[must_use]
    pub fn new(storage: Arc<dyn CaptureStorage>) -> Self {
        Self { storage }
    }

    /// Writes chunk then manifest no-clobber and returns only after exact read-back.
    pub fn capture_chunk(
        &self,
        registration: &CaptureFormatV2Registration,
        chunk_ordinal: u64,
        records: &[CaptureFormatV2Record],
    ) -> Result<CaptureFormatV2ChunkReceipt, CaptureError> {
        let prepared = prepare_capture_chunk_v2(registration, chunk_ordinal, records)?;
        self.storage
            .write_immutable(prepared.plan.chunk_file(), prepared.chunk_bytes())?;
        self.storage
            .write_immutable(prepared.plan.manifest_file(), prepared.manifest_bytes())?;
        let verified =
            verify_capture_manifest_v2_file(self.storage.as_ref(), prepared.plan.manifest_file())?;
        let receipt = verified.receipt().clone();
        if !prepared.plan.matches_receipt(&receipt) {
            return Err(CaptureError::FieldMismatch {
                field: "format_v2_prepared_receipt",
                expected: prepared.plan.manifest_sha256().to_owned(),
                observed: receipt.manifest_sha256,
            });
        }
        tracing::info!(
            component = "capture",
            schema = CAPTURE_CHUNK_SCHEMA_V2,
            record_count = receipt.record_count,
            original_payload_bytes = receipt.original_payload_bytes,
            "immutable compressed transport chunk captured and read back"
        );
        Ok(receipt)
    }
}

fn record_header(
    registration: &CaptureFormatV2Registration,
    value: &CaptureFormatV2Record,
) -> Result<RecordHeaderV2, CaptureError> {
    let identity = value.record.metadata().identity();
    let payload_length =
        u64::try_from(value.record.payload().len()).map_err(|_| CaptureError::MalformedLength {
            reason: "format-2 payload length does not fit u64",
        })?;
    Ok(RecordHeaderV2 {
        schema_version: CAPTURE_ENVELOPE_SCHEMA_V2.to_owned(),
        ingress_ordinal: value.ingress_ordinal,
        record_id: crate::capture_record_identity_hash(identity)?.to_hex(),
        provider: identity.provider().as_str().to_owned(),
        endpoint: identity.endpoint().as_str().to_owned(),
        session: identity.session().as_str().to_owned(),
        source_original: identity.source().original().to_owned(),
        source_canonical: identity.source().canonical().to_owned(),
        sequence: identity.sequence().get(),
        arrival_utc_unix_nanos: value.record.metadata().arrival_utc().utc().unix_nanos(),
        arrival_monotonic_nanos: value.record.metadata().arrival_monotonic().nanos(),
        evidence_class: value.record.metadata().evidence_class(),
        payload_length,
        payload_sha256: sha256(value.record.payload()).to_hex(),
        clock_profile_sha256: registration.clock_profile_sha256.clone(),
        parser_profile_sha256: registration.parser_profile_sha256.clone(),
        clock: value.clock.clone(),
        transport: value.transport.clone(),
    })
}

fn validate_record_against_registration(
    registration: &CaptureFormatV2Registration,
    value: &CaptureFormatV2Record,
) -> Result<(), CaptureError> {
    value.clock.validate()?;
    value.transport.validate()?;
    let identity = value.record.metadata().identity();
    compare_text(
        "record.provider",
        registration.provider.as_str(),
        identity.provider().as_str(),
    )?;
    compare_text(
        "record.endpoint",
        registration.endpoint.as_str(),
        identity.endpoint().as_str(),
    )?;
    if value.record.metadata().evidence_class() != registration.execution_context.evidence_class() {
        return invalid_v2(
            "record.evidence_class",
            "record evidence class disagrees with execution context",
        );
    }
    if value.record.payload().len() > MAX_CAPTURE_FORMAT_V2_PAYLOAD_BYTES {
        return Err(CaptureError::MalformedLength {
            reason: "format-2 record payload exceeds 16 MiB",
        });
    }
    Ok(())
}

fn validate_chunk_header(
    header: &ChunkHeaderV2,
    compressed_length: usize,
    uncompressed_length: usize,
) -> Result<(), CaptureError> {
    compare_text(
        "chunk.schema_version",
        CAPTURE_CHUNK_SCHEMA_V2,
        &header.schema_version,
    )?;
    compare_u64(
        "chunk.capture_format_version",
        u64::from(CAPTURE_FORMAT_V2_VERSION),
        u64::from(header.capture_format_version),
    )?;
    compare_text(
        "chunk.reader_schema",
        CAPTURE_READER_SCHEMA_V2,
        &header.reader_schema,
    )?;
    compare_text(
        "chunk.compression_profile",
        CAPTURE_COMPRESSION_PROFILE_V2,
        &header.compression_profile,
    )?;
    compare_u64(
        "chunk.compression_level",
        u64::from(COMPRESSION_LEVEL),
        u64::from(header.compression_level),
    )?;
    if header.preset_dictionary || header.concatenated_members {
        return invalid_v2(
            "chunk.compression",
            "dictionaries and concatenated members are prohibited",
        );
    }
    if header.chunk_ordinal == 0
        || header.first_ingress_ordinal == 0
        || header.record_count == 0
        || header.record_count
            > u64::try_from(MAX_CAPTURE_FORMAT_V2_RECORDS_PER_CHUNK).unwrap_or(u64::MAX)
    {
        return invalid_v2(
            "chunk.ordinals",
            "chunk and first ingress ordinals and record count must be bounded and nonzero",
        );
    }
    let expected_last = header
        .first_ingress_ordinal
        .checked_add(header.record_count.saturating_sub(1))
        .ok_or(CaptureError::MalformedLength {
            reason: "format-2 last ingress ordinal overflowed",
        })?;
    compare_u64(
        "chunk.last_ingress_ordinal",
        expected_last,
        header.last_ingress_ordinal,
    )?;
    compare_u64(
        "chunk.compressed_body_bytes",
        u64::try_from(compressed_length).map_err(|_| CaptureError::MalformedLength {
            reason: "format-2 compressed length does not fit u64",
        })?,
        header.compressed_body_bytes,
    )?;
    compare_u64(
        "chunk.uncompressed_body_bytes",
        u64::try_from(uncompressed_length).map_err(|_| CaptureError::MalformedLength {
            reason: "format-2 uncompressed length does not fit u64",
        })?,
        header.uncompressed_body_bytes,
    )?;
    canonical_hash(
        "chunk.uncompressed_body_sha256",
        &header.uncompressed_body_sha256,
    )?;
    if header.claims != ClaimLimitsV2::conservative() {
        return invalid_v2("chunk.claims", "format-2 claims must remain conservative");
    }
    Ok(())
}

fn registration_from_header(
    header: &ChunkHeaderV2,
) -> Result<CaptureFormatV2Registration, CaptureError> {
    let context = header.execution_context.clone().into_context()?;
    let registration = CaptureFormatV2Registration::new(
        header.run_id.clone(),
        context,
        ProviderId::new(header.provider.clone())?,
        EndpointId::new(header.endpoint.clone())?,
        header.clock_profile_sha256.clone(),
        header.parser_profile_sha256.clone(),
    )?;
    compare_text(
        "chunk.run_id_sha256",
        registration.run_id_sha256(),
        &header.run_id_sha256,
    )?;
    Ok(registration)
}

/// Decodes and strictly verifies one canonical uncompressed record frame.
///
/// This is the incremental counterpart to
/// [`encode_capture_format_v2_record_frame`]. It accepts exactly one frame and
/// rejects trailing bytes, registration drift, or an unexpected ingress
/// ordinal.
pub fn decode_capture_format_v2_record_frame(
    registration: &CaptureFormatV2Registration,
    expected_ingress_ordinal: u64,
    bytes: &[u8],
) -> Result<(CaptureFormatV2Record, CaptureFormatV2RecordReceipt), CaptureError> {
    if expected_ingress_ordinal == 0 {
        return invalid_v2(
            "record.ingress_ordinal",
            "expected ingress ordinal must be nonzero",
        );
    }
    if bytes.len()
        > MAX_CAPTURE_FORMAT_V2_PAYLOAD_BYTES
            + MAX_CAPTURE_FORMAT_V2_RECORD_HEADER_BYTES
            + RECORD_FRAME_PREFIX_BYTES
    {
        return Err(CaptureError::MalformedLength {
            reason: "format-2 record frame exceeds its bound",
        });
    }
    let synthetic_header = ChunkHeaderV2 {
        schema_version: CAPTURE_CHUNK_SCHEMA_V2.to_owned(),
        capture_format_version: CAPTURE_FORMAT_V2_VERSION,
        reader_schema: CAPTURE_READER_SCHEMA_V2.to_owned(),
        compression_profile: CAPTURE_COMPRESSION_PROFILE_V2.to_owned(),
        compression_level: COMPRESSION_LEVEL,
        preset_dictionary: false,
        concatenated_members: false,
        run_id: registration.run_id.clone(),
        run_id_sha256: registration.run_id_sha256.clone(),
        execution_context: StoredExecutionContextV2::from_context(&registration.execution_context),
        provider: registration.provider.as_str().to_owned(),
        endpoint: registration.endpoint.as_str().to_owned(),
        clock_profile_sha256: registration.clock_profile_sha256.clone(),
        parser_profile_sha256: registration.parser_profile_sha256.clone(),
        chunk_ordinal: 1,
        first_ingress_ordinal: expected_ingress_ordinal,
        last_ingress_ordinal: expected_ingress_ordinal,
        record_count: 1,
        original_payload_bytes: 0,
        uncompressed_body_bytes: u64::try_from(bytes.len()).map_err(|_| {
            CaptureError::MalformedLength {
                reason: "format-2 record frame length does not fit u64",
            }
        })?,
        compressed_body_bytes: 0,
        uncompressed_body_sha256: sha256(bytes).to_hex(),
        claims: ClaimLimitsV2::conservative(),
    };
    let (mut records, mut summaries, _original_payload_bytes) =
        decode_record_frames(registration, &synthetic_header, bytes)?;
    let record = records.pop().ok_or(CaptureError::MalformedLength {
        reason: "format-2 record frame decoded no record",
    })?;
    let summary = summaries.pop().ok_or(CaptureError::MalformedLength {
        reason: "format-2 record frame decoded no receipt",
    })?;
    Ok((
        record,
        CaptureFormatV2RecordReceipt {
            ingress_ordinal: summary.ingress_ordinal,
            record_id: summary.record_id,
            payload_sha256: summary.payload_sha256,
            payload_size_bytes: summary.payload_size_bytes,
            record_header_sha256: summary.record_header_sha256,
        },
    ))
}

fn decode_record_frames(
    registration: &CaptureFormatV2Registration,
    chunk_header: &ChunkHeaderV2,
    body: &[u8],
) -> Result<(Vec<CaptureFormatV2Record>, Vec<ManifestRecordV2>, u64), CaptureError> {
    let record_count =
        usize::try_from(chunk_header.record_count).map_err(|_| CaptureError::MalformedLength {
            reason: "format-2 record count does not fit this platform",
        })?;
    let mut records = Vec::with_capacity(record_count);
    let mut summaries = Vec::with_capacity(record_count);
    let mut identities = BTreeMap::new();
    let mut offset = 0_usize;
    let mut original_payload_bytes = 0_u64;
    for index in 0..record_count {
        let frame_offset = offset;
        let header_length = usize::try_from(read_u32(body, offset)?).map_err(|_| {
            CaptureError::MalformedLength {
                reason: "format-2 record header length does not fit this platform",
            }
        })?;
        offset = offset.checked_add(4).ok_or(CaptureError::MalformedLength {
            reason: "format-2 record header offset overflowed",
        })?;
        let payload_length = usize::try_from(read_u64(body, offset)?).map_err(|_| {
            CaptureError::MalformedLength {
                reason: "format-2 payload length does not fit this platform",
            }
        })?;
        offset = offset.checked_add(8).ok_or(CaptureError::MalformedLength {
            reason: "format-2 payload offset overflowed",
        })?;
        if header_length > MAX_CAPTURE_FORMAT_V2_RECORD_HEADER_BYTES {
            return Err(CaptureError::MalformedLength {
                reason: "format-2 record header exceeds 4 KiB",
            });
        }
        if payload_length == 0 || payload_length > MAX_CAPTURE_FORMAT_V2_PAYLOAD_BYTES {
            return Err(CaptureError::MalformedLength {
                reason: "format-2 payload length must be within 1 byte..=16 MiB",
            });
        }
        let header_end =
            offset
                .checked_add(header_length)
                .ok_or(CaptureError::MalformedLength {
                    reason: "format-2 record header end overflowed",
                })?;
        let payload_end =
            header_end
                .checked_add(payload_length)
                .ok_or(CaptureError::MalformedLength {
                    reason: "format-2 record payload end overflowed",
                })?;
        let header_bytes = body
            .get(offset..header_end)
            .ok_or(CaptureError::MalformedLength {
                reason: "format-2 record header is truncated",
            })?;
        let payload = body
            .get(header_end..payload_end)
            .ok_or(CaptureError::MalformedLength {
                reason: "format-2 record payload is truncated",
            })?;
        offset = payload_end;
        let header: RecordHeaderV2 = parse_canonical_json(header_bytes, "format-2 record header")?;
        compare_text(
            "record.schema_version",
            CAPTURE_ENVELOPE_SCHEMA_V2,
            &header.schema_version,
        )?;
        let expected_ordinal = chunk_header
            .first_ingress_ordinal
            .checked_add(
                u64::try_from(index).map_err(|_| CaptureError::MalformedLength {
                    reason: "format-2 record index does not fit u64",
                })?,
            )
            .ok_or(CaptureError::MalformedLength {
                reason: "format-2 ingress ordinal overflowed",
            })?;
        compare_u64(
            "record.ingress_ordinal",
            expected_ordinal,
            header.ingress_ordinal,
        )?;
        compare_u64(
            "record.payload_length",
            u64::try_from(payload_length).map_err(|_| CaptureError::MalformedLength {
                reason: "format-2 payload length does not fit u64",
            })?,
            header.payload_length,
        )?;
        compare_text(
            "record.payload_sha256",
            &sha256(payload).to_hex(),
            &header.payload_sha256,
        )?;
        register_record_identity(&mut identities, &header.record_id, &header.payload_sha256)?;
        compare_text(
            "record.clock_profile_sha256",
            registration.clock_profile_sha256(),
            &header.clock_profile_sha256,
        )?;
        compare_text(
            "record.parser_profile_sha256",
            registration.parser_profile_sha256(),
            &header.parser_profile_sha256,
        )?;
        header.clock.validate()?;
        header.transport.validate()?;
        let identity = RecordIdentity::new(
            ProviderId::new(header.provider.clone())?,
            EndpointId::new(header.endpoint.clone())?,
            TransportSessionId::new(header.session)?,
            SourceIdentity::new(header.source_original, header.source_canonical)?,
            RecordSequence::new(header.sequence)?,
        );
        compare_text(
            "record.record_id",
            &crate::capture_record_identity_hash(&identity)?.to_hex(),
            &header.record_id,
        )?;
        let metadata = RawRecordMetadata::new(
            identity,
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
                header.arrival_utc_unix_nanos,
            )?),
            MonotonicTimestamp::from_nanos(header.arrival_monotonic_nanos),
            header.evidence_class,
        );
        let record = RawTransportRecord::new(metadata, payload.to_vec())?;
        let captured = CaptureFormatV2Record::new(
            header.ingress_ordinal,
            record,
            header.clock,
            header.transport,
        )?;
        validate_record_against_registration(registration, &captured)?;
        let frame_size = offset
            .checked_sub(frame_offset)
            .ok_or(CaptureError::MalformedLength {
                reason: "format-2 frame size underflowed",
            })?;
        summaries.push(ManifestRecordV2 {
            ingress_ordinal: captured.ingress_ordinal,
            record_id: header.record_id,
            payload_sha256: header.payload_sha256,
            payload_size_bytes: header.payload_length,
            record_header_sha256: sha256(header_bytes).to_hex(),
            frame_offset_bytes: u64::try_from(frame_offset).map_err(|_| {
                CaptureError::MalformedLength {
                    reason: "format-2 frame offset does not fit u64",
                }
            })?,
            frame_size_bytes: u64::try_from(frame_size).map_err(|_| {
                CaptureError::MalformedLength {
                    reason: "format-2 frame size does not fit u64",
                }
            })?,
        });
        original_payload_bytes = checked_add(
            original_payload_bytes,
            header.payload_length,
            "format-2 decoded original bytes",
        )?;
        records.push(captured);
    }
    if offset != body.len() {
        return Err(CaptureError::MalformedLength {
            reason: "format-2 framed body contains trailing bytes",
        });
    }
    Ok((records, summaries, original_payload_bytes))
}

fn parse_manifest_v2(
    manifest_file: &str,
    manifest_bytes: &[u8],
) -> Result<ManifestV2, CaptureError> {
    if manifest_bytes.len() > MAX_CAPTURE_FORMAT_V2_MANIFEST_BYTES {
        return Err(CaptureError::MalformedLength {
            reason: "format-2 manifest exceeds 128 KiB",
        });
    }
    if !manifest_file.ends_with(MANIFEST_SUFFIX) {
        return Err(CaptureError::InvalidFileName {
            name: manifest_file.to_owned(),
        });
    }
    let manifest: ManifestV2 = parse_canonical_json(manifest_bytes, "format-2 manifest")?;
    compare_text(
        "manifest.schema_version",
        CAPTURE_MANIFEST_SCHEMA_V2,
        &manifest.schema_version,
    )?;
    compare_u64(
        "manifest.manifest_format_version",
        u64::from(CAPTURE_FORMAT_V2_VERSION),
        u64::from(manifest.manifest_format_version),
    )?;
    compare_u64(
        "manifest.capture_format_version",
        u64::from(CAPTURE_FORMAT_V2_VERSION),
        u64::from(manifest.capture_format_version),
    )?;
    compare_text(
        "manifest.reader_schema",
        CAPTURE_READER_SCHEMA_V2,
        &manifest.reader_schema,
    )?;
    compare_text(
        "manifest.compression_profile",
        CAPTURE_COMPRESSION_PROFILE_V2,
        &manifest.compression_profile,
    )?;
    canonical_hash("manifest.run_id_sha256", &manifest.run_id_sha256)?;
    canonical_hash("manifest.chunk_id", &manifest.chunk_id)?;
    canonical_hash(
        "manifest.chunk_header_sha256",
        &manifest.chunk_header_sha256,
    )?;
    canonical_hash(
        "manifest.uncompressed_body_sha256",
        &manifest.uncompressed_body_sha256,
    )?;
    let manifest_id = sha256(manifest_bytes).to_hex();
    compare_text(
        "manifest.file_name",
        &format!("{manifest_id}{MANIFEST_SUFFIX}"),
        manifest_file,
    )?;
    compare_text(
        "manifest.chunk_file",
        &format!("{}{CHUNK_SUFFIX}", manifest.chunk_id),
        &manifest.chunk_file,
    )?;
    if manifest.chunk_ordinal == 0
        || manifest.record_count == 0
        || manifest.records.len() != usize::try_from(manifest.record_count).unwrap_or(usize::MAX)
    {
        return invalid_v2(
            "manifest.records",
            "chunk ordinal and records must be nonzero and count-exact",
        );
    }
    for (index, record) in manifest.records.iter().enumerate() {
        canonical_hash("manifest.records.record_id", &record.record_id)?;
        canonical_hash("manifest.records.payload_sha256", &record.payload_sha256)?;
        canonical_hash(
            "manifest.records.record_header_sha256",
            &record.record_header_sha256,
        )?;
        if index > 0 {
            compare_u64(
                "manifest.records.ingress_ordinal",
                manifest.records[index - 1]
                    .ingress_ordinal
                    .checked_add(1)
                    .ok_or(CaptureError::MalformedLength {
                        reason: "format-2 manifest ingress ordinal overflowed",
                    })?,
                record.ingress_ordinal,
            )?;
        }
    }
    Ok(manifest)
}

fn compare_manifest_and_chunk(
    manifest: &ManifestV2,
    decoded: &DecodedCaptureChunkV2,
) -> Result<(), CaptureError> {
    compare_text(
        "manifest.run_id",
        decoded.registration.run_id(),
        &manifest.run_id,
    )?;
    compare_text(
        "manifest.run_id_sha256",
        decoded.registration.run_id_sha256(),
        &manifest.run_id_sha256,
    )?;
    compare_u64(
        "manifest.chunk_ordinal",
        decoded.chunk_ordinal,
        manifest.chunk_ordinal,
    )?;
    compare_text(
        "manifest.chunk_header_sha256",
        &decoded.chunk_header_sha256,
        &manifest.chunk_header_sha256,
    )?;
    compare_text(
        "manifest.uncompressed_body_sha256",
        &decoded.uncompressed_body_sha256,
        &manifest.uncompressed_body_sha256,
    )?;
    compare_u64(
        "manifest.uncompressed_body_bytes",
        decoded
            .frame_summaries
            .last()
            .map(|value| value.frame_offset_bytes + value.frame_size_bytes)
            .unwrap_or(0),
        manifest.uncompressed_body_bytes,
    )?;
    compare_u64(
        "manifest.compressed_body_bytes",
        decoded.compressed_body_bytes,
        manifest.compressed_body_bytes,
    )?;
    compare_u64(
        "manifest.record_count",
        u64::try_from(decoded.records.len()).map_err(|_| CaptureError::MalformedLength {
            reason: "format-2 decoded record count does not fit u64",
        })?,
        manifest.record_count,
    )?;
    compare_u64(
        "manifest.original_payload_bytes",
        decoded.original_payload_bytes,
        manifest.original_payload_bytes,
    )?;
    if manifest.records != decoded.frame_summaries {
        return invalid_v2(
            "manifest.records",
            "manifest record entries disagree with decoded frames",
        );
    }
    Ok(())
}

fn compress_body(body: &[u8]) -> Result<Vec<u8>, CaptureError> {
    let per_input_bound = body
        .len()
        .checked_add(body.len().div_ceil(COMPRESSION_EXPANSION_DIVISOR))
        .and_then(|value| value.checked_add(COMPRESSION_FIXED_RESERVE_BYTES))
        .ok_or(CaptureError::MalformedLength {
            reason: "format-2 compression bound overflowed",
        })?;
    let mut encoder = ZlibEncoder::new(
        BoundedVecWriter::new(per_input_bound),
        Compression::new(COMPRESSION_LEVEL),
    );
    encoder
        .write_all(body)
        .map_err(|source| CaptureError::Compression {
            operation: "compress_format_v2_body",
            source,
        })?;
    let compressed = encoder
        .finish()
        .map_err(|source| CaptureError::Compression {
            operation: "finish_format_v2_compression",
            source,
        })?
        .into_bytes();
    if compressed.len() > MAX_CAPTURE_FORMAT_V2_COMPRESSED_BODY_BYTES {
        return Err(CaptureError::MalformedLength {
            reason: "format-2 compressed body exceeds its admission bound",
        });
    }
    if compressed.len() > per_input_bound {
        return Err(CaptureError::MalformedLength {
            reason: "format-2 compressed body exceeds the input-specific bound",
        });
    }
    Ok(compressed)
}

fn decompress_body(compressed: &[u8], expected: usize) -> Result<Vec<u8>, CaptureError> {
    let mut decoder = ZlibDecoder::new(Cursor::new(compressed));
    let allocation = expected
        .checked_add(1)
        .ok_or(CaptureError::MalformedLength {
            reason: "format-2 decompression allocation overflowed",
        })?;
    let mut body = vec![0_u8; allocation];
    let mut written = 0_usize;
    while written < body.len() {
        let read =
            decoder
                .read(&mut body[written..])
                .map_err(|source| CaptureError::Compression {
                    operation: "decompress_format_v2_body",
                    source,
                })?;
        if read == 0 {
            break;
        }
        written = written
            .checked_add(read)
            .ok_or(CaptureError::MalformedLength {
                reason: "format-2 decompressed byte count overflowed",
            })?;
    }
    if written != expected {
        return Err(CaptureError::MalformedLength {
            reason: "format-2 decompressed length differs from the declared exact length",
        });
    }
    let mut extra = [0_u8; 1];
    if decoder
        .read(&mut extra)
        .map_err(|source| CaptureError::Compression {
            operation: "finish_format_v2_decompression",
            source,
        })?
        != 0
    {
        return Err(CaptureError::MalformedLength {
            reason: "format-2 compressed stream expands beyond the declared bound",
        });
    }
    let compressed_length =
        u64::try_from(compressed.len()).map_err(|_| CaptureError::MalformedLength {
            reason: "format-2 compressed length does not fit u64",
        })?;
    if decoder.total_in() != compressed_length || decoder.get_ref().position() != compressed_length
    {
        return Err(CaptureError::MalformedLength {
            reason: "format-2 stream contains a trailing or concatenated member",
        });
    }
    body.truncate(expected);
    Ok(body)
}

struct BoundedVecWriter {
    bytes: Vec<u8>,
    maximum: usize,
}

impl BoundedVecWriter {
    fn new(maximum: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(maximum),
            maximum,
        }
    }

    fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
}

impl Write for BoundedVecWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let next = self.bytes.len().checked_add(bytes.len()).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::FileTooLarge,
                "format-2 compressed output length overflowed",
            )
        })?;
        if next > self.maximum {
            return Err(std::io::Error::new(
                std::io::ErrorKind::FileTooLarge,
                "format-2 compressed output exceeded its registered bound",
            ));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn canonical_json<T: Serialize>(value: &T, kind: &'static str) -> Result<Vec<u8>, CaptureError> {
    serde_json::to_vec(value).map_err(|source| CaptureError::JsonEncode { kind, source })
}

fn parse_canonical_json<T>(bytes: &[u8], kind: &'static str) -> Result<T, CaptureError>
where
    T: for<'de> Deserialize<'de> + Serialize,
{
    let value: T =
        serde_json::from_slice(bytes).map_err(|source| CaptureError::JsonParse { kind, source })?;
    let canonical = canonical_json(&value, kind)?;
    if canonical != bytes {
        return Err(CaptureError::NonCanonicalJson { kind });
    }
    Ok(value)
}

fn canonical_hash(field: &'static str, value: &str) -> Result<String, CaptureError> {
    let canonical = ContentHash::from_hex(value)?.to_hex();
    compare_text(field, &canonical, value)?;
    Ok(canonical)
}

fn register_record_identity(
    identities: &mut BTreeMap<String, String>,
    record_id: &str,
    payload_sha256: &str,
) -> Result<(), CaptureError> {
    match identities.get(record_id) {
        Some(existing) if existing == payload_sha256 => Err(CaptureError::DuplicateRecord {
            record_id: record_id.to_owned(),
        }),
        Some(existing) => Err(CaptureError::IdentityConflict {
            record_id: record_id.to_owned(),
            existing_payload_hash: existing.clone(),
            new_payload_hash: payload_sha256.to_owned(),
        }),
        None => {
            identities.insert(record_id.to_owned(), payload_sha256.to_owned());
            Ok(())
        }
    }
}

fn compare_text(field: &'static str, expected: &str, observed: &str) -> Result<(), CaptureError> {
    if expected == observed {
        Ok(())
    } else {
        Err(CaptureError::FieldMismatch {
            field,
            expected: expected.to_owned(),
            observed: observed.to_owned(),
        })
    }
}

fn compare_u64(field: &'static str, expected: u64, observed: u64) -> Result<(), CaptureError> {
    compare_text(field, &expected.to_string(), &observed.to_string())
}

fn invalid_v2<T>(field: &'static str, reason: &'static str) -> Result<T, CaptureError> {
    Err(CaptureError::InvalidFormatV2Field { field, reason })
}

fn checked_add(left: u64, right: u64, reason: &'static str) -> Result<u64, CaptureError> {
    left.checked_add(right)
        .ok_or(CaptureError::MalformedLength { reason })
}

fn checked_mul(left: u64, right: u64, reason: &'static str) -> Result<u64, CaptureError> {
    left.checked_mul(right)
        .ok_or(CaptureError::MalformedLength { reason })
}

fn ceil_div_u64(value: u64, divisor: u64) -> u64 {
    value.div_ceil(divisor)
}

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16, CaptureError> {
    let raw: [u8; 2] = bytes
        .get(offset..offset.saturating_add(2))
        .ok_or(CaptureError::MalformedLength {
            reason: "format-2 input is missing a u16 field",
        })?
        .try_into()
        .map_err(|_| CaptureError::MalformedLength {
            reason: "format-2 u16 field has an invalid width",
        })?;
    Ok(u16::from_be_bytes(raw))
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, CaptureError> {
    let raw: [u8; 4] = bytes
        .get(offset..offset.saturating_add(4))
        .ok_or(CaptureError::MalformedLength {
            reason: "format-2 input is missing a u32 field",
        })?
        .try_into()
        .map_err(|_| CaptureError::MalformedLength {
            reason: "format-2 u32 field has an invalid width",
        })?;
    Ok(u32::from_be_bytes(raw))
}

fn read_u64(bytes: &[u8], offset: usize) -> Result<u64, CaptureError> {
    let raw: [u8; 8] = bytes
        .get(offset..offset.saturating_add(8))
        .ok_or(CaptureError::MalformedLength {
            reason: "format-2 input is missing a u64 field",
        })?
        .try_into()
        .map_err(|_| CaptureError::MalformedLength {
            reason: "format-2 u64 field has an invalid width",
        })?;
    Ok(u64::from_be_bytes(raw))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use eew_domain::{
        EndpointId, EvidenceClass, MonotonicTimestamp, ProviderId, RawRecordMetadata,
        RawTransportRecord, RecordIdentity, RecordSequence, ServerReceiptTimestamp, SourceIdentity,
        TransportSessionId, UtcTimestamp,
    };
    use tempfile::TempDir;

    use crate::{
        CaptureError, CaptureRunExecutionContext, CaptureStorage, CaptureWriter,
        FilesystemCaptureStorage, verify_manifest_bytes,
    };

    use super::{
        CAPTURE_FORMAT_V2_CHUNK_PREFIX_BYTES, CaptureClockObservationV2, CaptureClockStateV2,
        CaptureConnectionObservationV2, CaptureExposureReferenceV2, CaptureFormatV2Record,
        CaptureFormatV2Registration, CaptureFormatV2RunStorageBudget, CaptureFormatV2Writer,
        CaptureGapLossDispositionV2, CaptureParserDispositionV2, CaptureResumeDispositionV2,
        CaptureResumeObservationV2, CaptureSequenceDispositionV2, CaptureTransportObservationV2,
        VerifiedCaptureVersioned, decode_capture_chunk_v2, prepare_capture_chunk_v2,
        verify_capture_directory_versioned_bounded, verify_capture_manifest_bytes_versioned,
        verify_capture_manifest_v2_bytes,
    };

    const HASH_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const HASH_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn registration() -> Result<CaptureFormatV2Registration, Box<dyn std::error::Error>> {
        Ok(CaptureFormatV2Registration::new(
            "format2-fixture-run",
            CaptureRunExecutionContext::injected_local_fixture(
                EvidenceClass::SyntheticFaultInjection,
            )?,
            ProviderId::new("fixture-provider")?,
            EndpointId::new("fixture://local")?,
            HASH_A,
            HASH_B,
        )?)
    }

    fn record(
        ingress_ordinal: u64,
        payload: Vec<u8>,
    ) -> Result<CaptureFormatV2Record, Box<dyn std::error::Error>> {
        let identity = RecordIdentity::new(
            ProviderId::new("fixture-provider")?,
            EndpointId::new("fixture://local")?,
            TransportSessionId::new("fixture-session-1")?,
            SourceIdentity::new("FDSN:XX_TEST_00_BHZ", "FDSN:XX_TEST_00_BHZ")?,
            RecordSequence::new(ingress_ordinal)?,
        );
        let metadata = RawRecordMetadata::new(
            identity,
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
                1_800_000_000_000_000_000_i64 + i64::try_from(ingress_ordinal)?,
            )?),
            MonotonicTimestamp::from_nanos(40 + ingress_ordinal),
            EvidenceClass::SyntheticFaultInjection,
        );
        let clock = CaptureClockObservationV2::new(CaptureClockStateV2::Valid, Some(15), Some(25))?;
        let resume =
            CaptureResumeObservationV2::new(CaptureResumeDispositionV2::NotRequested, None, None)?;
        let sequence = if ingress_ordinal == 1 {
            CaptureSequenceDispositionV2::First
        } else {
            CaptureSequenceDispositionV2::Contiguous
        };
        let transport = CaptureTransportObservationV2::new(
            CaptureConnectionObservationV2::new(1, 0)?,
            resume,
            sequence,
            CaptureGapLossDispositionV2::NoneObserved,
            CaptureParserDispositionV2::TransportFrameAcceptedOpaque,
            1,
            CaptureExposureReferenceV2::new(ingress_ordinal, HASH_A)?,
        )?;
        Ok(CaptureFormatV2Record::new(
            ingress_ordinal,
            RawTransportRecord::new(metadata, payload)?,
            clock,
            transport,
        )?)
    }

    #[test]
    fn multi_record_chunk_round_trips_exact_payload_and_context()
    -> Result<(), Box<dyn std::error::Error>> {
        let registration = registration()?;
        let records = vec![
            record(1, vec![0, 1, 2, 0, 255])?,
            record(2, b"second opaque frame".to_vec())?,
        ];
        let prepared = prepare_capture_chunk_v2(&registration, 1, &records)?;
        assert_eq!(
            prepared.plan().chunk_id(),
            "22c4dc018756d0927f6fac1bd1c26b9a127cb9db7c1611a426717a9124175e00"
        );
        assert_eq!(
            prepared.plan().manifest_sha256(),
            "ab5a69f8c3278d33f78fc39afe05ab463cafddf836659f849cf6005311702d5b"
        );
        let verified = verify_capture_manifest_v2_bytes(
            prepared.plan().manifest_file(),
            prepared.manifest_bytes(),
            prepared.chunk_bytes(),
        )?;
        assert_eq!(verified.receipt().record_count, 2);
        assert_eq!(verified.receipt().original_payload_bytes, 24);
        assert_eq!(verified.decoded().records(), records);
        assert!(prepared.plan().matches_receipt(verified.receipt()));
        Ok(())
    }

    #[test]
    fn writer_is_no_clobber_and_versioned_directory_reads_v1_and_v2()
    -> Result<(), Box<dyn std::error::Error>> {
        let temporary = TempDir::new()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(temporary.path())?);
        let registration = registration()?;
        let v2_record = record(1, b"format two".to_vec())?;
        let writer = CaptureFormatV2Writer::new(storage.clone());
        let receipt = writer.capture_chunk(&registration, 1, &[v2_record])?;
        assert!(matches!(
            writer.capture_chunk(&registration, 1, &[record(1, b"format two".to_vec())?]),
            Err(CaptureError::ImmutableObjectExists { .. })
        ));
        let v1 = record(3, b"format one".to_vec())?.record().clone();
        CaptureWriter::new(storage.clone()).capture(&v1)?;
        let verified = verify_capture_directory_versioned_bounded(storage.as_ref(), 2)?;
        assert_eq!(verified.len(), 2);
        assert!(
            verified
                .iter()
                .any(|value| matches!(value, VerifiedCaptureVersioned::Format1(_)))
        );
        assert!(
            verified
                .iter()
                .any(|value| matches!(value, VerifiedCaptureVersioned::Format2(_)))
        );
        assert!(!storage.read(&receipt.chunk_file)?.is_empty());
        Ok(())
    }

    #[test]
    fn compatibility_reader_accepts_v1_and_v1_reader_rejects_v2()
    -> Result<(), Box<dyn std::error::Error>> {
        let temporary = TempDir::new()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(temporary.path())?);
        let v1 = record(1, b"legacy".to_vec())?.record().clone();
        let receipt = CaptureWriter::new(storage.clone()).capture(&v1)?;
        let manifest = storage.read(&receipt.manifest_file)?;
        let chunk = storage.read(&receipt.chunk_file)?;
        assert!(matches!(
            verify_capture_manifest_bytes_versioned(&receipt.manifest_file, &manifest, &chunk)?,
            VerifiedCaptureVersioned::Format1(_)
        ));

        let prepared =
            prepare_capture_chunk_v2(&registration()?, 1, &[record(1, b"new".to_vec())?])?;
        assert!(matches!(
            verify_manifest_bytes(
                prepared.plan().manifest_file(),
                prepared.manifest_bytes(),
                prepared.chunk_bytes(),
            ),
            Err(CaptureError::UnsupportedVersion { .. })
        ));
        Ok(())
    }

    #[test]
    fn canonicality_hash_and_trailing_stream_fail_closed() -> Result<(), Box<dyn std::error::Error>>
    {
        let prepared =
            prepare_capture_chunk_v2(&registration()?, 1, &[record(1, b"opaque bytes".to_vec())?])?;
        let mut noncanonical = Vec::with_capacity(prepared.manifest_bytes().len() + 1);
        noncanonical.push(b' ');
        noncanonical.extend_from_slice(prepared.manifest_bytes());
        assert!(matches!(
            verify_capture_manifest_v2_bytes(
                prepared.plan().manifest_file(),
                &noncanonical,
                prepared.chunk_bytes(),
            ),
            Err(CaptureError::NonCanonicalJson { .. }) | Err(CaptureError::FieldMismatch { .. })
        ));

        let mut trailing = prepared.chunk_bytes().to_vec();
        trailing.push(0);
        let length = u64::from_be_bytes(trailing[14..22].try_into()?);
        trailing[14..22].copy_from_slice(&(length + 1).to_be_bytes());
        assert!(decode_capture_chunk_v2(&trailing).is_err());

        let mut corrupted = prepared.chunk_bytes().to_vec();
        let last = corrupted.len() - 1;
        corrupted[last] ^= 0x40;
        assert!(decode_capture_chunk_v2(&corrupted).is_err());
        Ok(())
    }

    #[test]
    fn concatenated_zlib_member_and_overexpansion_fail_closed()
    -> Result<(), Box<dyn std::error::Error>> {
        let first = super::compress_body(b"a")?;
        let second = super::compress_body(b"b")?;
        let mut concatenated = first.clone();
        concatenated.extend_from_slice(&second);
        assert!(matches!(
            super::decompress_body(&concatenated, 1),
            Err(CaptureError::MalformedLength { .. })
        ));
        assert!(matches!(
            super::decompress_body(&first, 0),
            Err(CaptureError::MalformedLength { .. })
        ));
        Ok(())
    }

    #[test]
    fn maximum_record_count_fits_manifest_and_round_trips() -> Result<(), Box<dyn std::error::Error>>
    {
        let records = (1..=super::MAX_CAPTURE_FORMAT_V2_RECORDS_PER_CHUNK)
            .map(|ordinal| record(u64::try_from(ordinal).unwrap_or(u64::MAX), vec![0x5a]))
            .collect::<Result<Vec<_>, _>>()?;
        let prepared = prepare_capture_chunk_v2(&registration()?, 1, &records)?;
        assert!(prepared.manifest_bytes().len() <= super::MAX_CAPTURE_FORMAT_V2_MANIFEST_BYTES);
        let verified = verify_capture_manifest_v2_bytes(
            prepared.plan().manifest_file(),
            prepared.manifest_bytes(),
            prepared.chunk_bytes(),
        )?;
        assert_eq!(verified.receipt().record_count, 256);
        assert_eq!(verified.receipt().original_payload_bytes, 256);
        assert_eq!(verified.decoded().records(), records);
        Ok(())
    }

    #[test]
    fn deterministic_incompressible_payload_remains_within_bound_and_exact()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut payload = vec![0_u8; 1024 * 1024];
        for byte in &mut payload {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            *byte = state.to_le_bytes()[0];
        }
        let value = record(1, payload.clone())?;
        let prepared = prepare_capture_chunk_v2(&registration()?, 1, &[value])?;
        assert!(prepared.chunk_bytes().len() <= super::MAX_CAPTURE_FORMAT_V2_CHUNK_BYTES);
        let decoded = decode_capture_chunk_v2(prepared.chunk_bytes())?;
        assert_eq!(decoded.records()[0].record().payload(), payload);
        Ok(())
    }

    #[test]
    fn duplicate_and_conflicting_record_identities_are_rejected()
    -> Result<(), Box<dyn std::error::Error>> {
        let first = record(1, b"same".to_vec())?;
        let duplicate = CaptureFormatV2Record::new(
            2,
            first.record().clone(),
            first.clock().clone(),
            first.transport().clone(),
        )?;
        assert!(matches!(
            prepare_capture_chunk_v2(&registration()?, 1, &[first.clone(), duplicate]),
            Err(CaptureError::DuplicateRecord { .. })
        ));

        let conflicting_raw =
            RawTransportRecord::new(first.record().metadata().clone(), b"different".to_vec())?;
        let conflicting = CaptureFormatV2Record::new(
            2,
            conflicting_raw,
            first.clock().clone(),
            first.transport().clone(),
        )?;
        assert!(matches!(
            prepare_capture_chunk_v2(&registration()?, 1, &[first, conflicting]),
            Err(CaptureError::IdentityConflict { .. })
        ));
        Ok(())
    }

    #[test]
    fn prefix_and_declared_output_bounds_precede_decompression()
    -> Result<(), Box<dyn std::error::Error>> {
        let prepared =
            prepare_capture_chunk_v2(&registration()?, 1, &[record(1, b"bounded".to_vec())?])?;
        let mut oversized = prepared.chunk_bytes().to_vec();
        oversized[22..30].copy_from_slice(&u64::MAX.to_be_bytes());
        assert!(matches!(
            decode_capture_chunk_v2(&oversized),
            Err(CaptureError::MalformedLength { .. })
        ));
        assert!(matches!(
            decode_capture_chunk_v2(
                &prepared.chunk_bytes()[..CAPTURE_FORMAT_V2_CHUNK_PREFIX_BYTES - 1]
            ),
            Err(CaptureError::MalformedLength { .. })
        ));
        Ok(())
    }

    #[test]
    fn adr0065_maximum_budget_is_exact_and_within_policy() -> Result<(), CaptureError> {
        let budget = CaptureFormatV2RunStorageBudget::for_limits(4_096, 64 * 1024 * 1024)?;
        assert_eq!(budget.maximum_chunks(), 20);
        assert_eq!(budget.worst_case_uncompressed_body_bytes(), 83_935_232);
        assert_eq!(budget.worst_case_finalized_bytes(), 98_687_576);
        assert_eq!(budget.worst_case_temporary_bytes(), 20_139_422);
        assert_eq!(budget.finalized_file_count(), 40);
        assert!(budget.worst_case_finalized_bytes() < 96 * 1024 * 1024);
        assert!(budget.worst_case_temporary_bytes() < 32 * 1024 * 1024);
        assert!(budget.finalized_file_count() < 64);
        Ok(())
    }

    #[test]
    fn structure_invariants_reject_inconsistent_observations()
    -> Result<(), Box<dyn std::error::Error>> {
        assert!(CaptureClockObservationV2::new(CaptureClockStateV2::Valid, None, None).is_err());
        assert!(
            CaptureClockObservationV2::new(CaptureClockStateV2::MonitorLostStop, Some(1), Some(1),)
                .is_err()
        );
        assert!(
            CaptureResumeObservationV2::new(
                CaptureResumeDispositionV2::RequestedAccepted,
                Some(1),
                None,
            )
            .is_err()
        );
        assert!(CaptureConnectionObservationV2::new(2, 0).is_err());
        let transport = CaptureTransportObservationV2::new(
            CaptureConnectionObservationV2::new(1, 0)?,
            CaptureResumeObservationV2::new(CaptureResumeDispositionV2::NotRequested, None, None)?,
            CaptureSequenceDispositionV2::Contiguous,
            CaptureGapLossDispositionV2::NumericalDiscontinuityNotProvenLoss,
            CaptureParserDispositionV2::TransportFrameAcceptedOpaque,
            1,
            CaptureExposureReferenceV2::new(1, HASH_A)?,
        );
        assert!(transport.is_err());
        Ok(())
    }
}
