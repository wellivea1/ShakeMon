//! Exact waveform-to-metadata joining and typed sensitivity scaling.
//!
//! This boundary never replaces the admitted digital samples. Physical values
//! are an additional representation and are emitted only when one exact
//! StationXML epoch and its admitted unit/calibration contract support them.

use std::sync::Arc;

use eew_capture::{CaptureError, CaptureFormatV1ObjectPlan, CaptureReceipt, VerifiedCapture};
use eew_domain::{
    ContentHash, EndpointId, EvidenceClass, MetadataEpochTimestamp, MonotonicTimestamp, ProviderId,
    RawRecordMetadata, RawTransportRecord, ServerReceiptTimestamp, TransportSessionId,
    UtcTimestamp,
};
use eew_ingest::{
    AdmittedChannelEpoch, AdmittedMiniSeedRecord, AdmittedStationXmlSnapshot, CalibrationSupport,
    FrameError, FrameLimits, MiniSeedByteOrder, MiniSeedEncoding, MiniSeedError, MiniSeedSamples,
    MiniSeedTimingQuality, MiniSeedVersion, ResponseTransferFunctionKind, SeedLinkProtocol,
    StationXmlSupportIssue, admit_seedlink_waveform, parse_exact_frame,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::{CaptureHandoffRefusal, VerifiedCaptureHandoff};

/// Relative numerical tolerance used only to compare two independently parsed
/// representations of the same declared sample rate.
pub const MAX_SAMPLE_RATE_RELATIVE_ERROR: f64 = 1.0e-9;

const NORMALIZER_IDENTITY: &str = "eew-core/instrument-sensitivity-normalization/1";

/// SI physical dimension carried by an available sample series.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PhysicalUnit {
    MetresPerSecondSquared,
    MetresPerSecond,
    Metres,
}

impl PhysicalUnit {
    /// Canonical StationXML symbol admitted for this SI unit.
    #[must_use]
    pub const fn stationxml_symbol(self) -> &'static str {
        match self {
            Self::MetresPerSecondSquared => "M/S**2",
            Self::MetresPerSecond => "M/S",
            Self::Metres => "M",
        }
    }
}

/// Exact basis for a scalar counts-to-SI conversion.
///
/// This is not response deconvolution. It divides each admitted digital value
/// by the StationXML instrument sensitivity and retains whether a complete
/// response was present for later passband-limited processing.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct InstrumentSensitivityBasis {
    method_identity: &'static str,
    sensitivity_counts_per_unit: f64,
    sensitivity_frequency_hz: f64,
    calibration_support: CalibrationSupport,
    response_removed: bool,
}

impl InstrumentSensitivityBasis {
    #[must_use]
    pub const fn method_identity(&self) -> &'static str {
        self.method_identity
    }

    #[must_use]
    pub const fn sensitivity_counts_per_unit(&self) -> f64 {
        self.sensitivity_counts_per_unit
    }

    #[must_use]
    pub const fn sensitivity_frequency_hz(&self) -> f64 {
        self.sensitivity_frequency_hz
    }

    #[must_use]
    pub const fn calibration_support(&self) -> &CalibrationSupport {
        &self.calibration_support
    }

    /// Always false for this first bounded normalization seam.
    #[must_use]
    pub const fn response_removed(&self) -> bool {
        self.response_removed
    }
}

/// SI-typed values derived alongside, never in place of, admitted digital samples.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PhysicalSamples {
    unit: PhysicalUnit,
    values: Vec<f64>,
    basis: InstrumentSensitivityBasis,
}

impl PhysicalSamples {
    #[must_use]
    pub const fn unit(&self) -> PhysicalUnit {
        self.unit
    }

    #[must_use]
    pub fn values(&self) -> &[f64] {
        &self.values
    }

    #[must_use]
    pub const fn basis(&self) -> &InstrumentSensitivityBasis {
        &self.basis
    }
}

/// Why exact digital samples could not acquire a physical representation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum NonPhysicalReason {
    UnsupportedCalibration { issues: Vec<StationXmlSupportIssue> },
    UnsupportedInputUnit { observed: Option<String> },
    OutputUnitIsNotCounts { observed: Option<String> },
    MissingSensitivity,
    InvalidSensitivity,
    MissingSensitivityFrequency,
    NonFiniteConvertedSample { sample_index: usize },
}

/// Physical availability is explicit and cannot be confused with raw counts.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PhysicalSampleState {
    Available(PhysicalSamples),
    Unavailable { reason: NonPhysicalReason },
}

/// Immutable StationXML snapshot reference retained by a joined observation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct StationXmlSnapshotReference {
    raw_sha256: ContentHash,
    provider: ProviderId,
    endpoint: EndpointId,
    session: TransportSessionId,
    retrieved_at: ServerReceiptTimestamp,
    source_url: String,
    parser_identity: &'static str,
    namespace: &'static str,
    schema_version: &'static str,
    document_source: String,
    document_sender: Option<String>,
    document_created_utc: UtcTimestamp,
    #[serde(skip_serializing_if = "Option::is_none")]
    admission_conventions: Option<eew_ingest::StationXmlAdmissionConventions>,
}

impl StationXmlSnapshotReference {
    fn from_snapshot(snapshot: &AdmittedStationXmlSnapshot) -> Self {
        let provenance = snapshot.provenance();
        Self {
            raw_sha256: snapshot.raw_sha256(),
            provider: provenance.provider().clone(),
            endpoint: provenance.endpoint().clone(),
            session: provenance.session().clone(),
            retrieved_at: provenance.retrieved_at(),
            source_url: provenance.source_url().to_owned(),
            parser_identity: provenance.parser_identity(),
            namespace: snapshot.namespace(),
            schema_version: snapshot.schema_version(),
            document_source: snapshot.document_source().to_owned(),
            document_sender: snapshot.document_sender().map(str::to_owned),
            document_created_utc: snapshot.document_created_utc(),
            admission_conventions: snapshot.admission_conventions(),
        }
    }

    #[must_use]
    pub const fn raw_sha256(&self) -> ContentHash {
        self.raw_sha256
    }

    #[must_use]
    pub const fn provider(&self) -> &ProviderId {
        &self.provider
    }

    #[must_use]
    pub const fn endpoint(&self) -> &EndpointId {
        &self.endpoint
    }

    #[must_use]
    pub const fn session(&self) -> &TransportSessionId {
        &self.session
    }

    #[must_use]
    pub const fn retrieved_at(&self) -> ServerReceiptTimestamp {
        self.retrieved_at
    }

    #[must_use]
    pub fn source_url(&self) -> &str {
        &self.source_url
    }

    #[must_use]
    pub const fn parser_identity(&self) -> &'static str {
        self.parser_identity
    }
}

/// Exact snapshot and channel epoch chosen for one complete waveform record.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct JoinedChannelMetadata {
    snapshot: StationXmlSnapshotReference,
    epoch: AdmittedChannelEpoch,
}

impl JoinedChannelMetadata {
    #[must_use]
    pub const fn snapshot(&self) -> &StationXmlSnapshotReference {
        &self.snapshot
    }

    #[must_use]
    pub const fn epoch(&self) -> &AdmittedChannelEpoch {
        &self.epoch
    }
}

/// One product-reachable normalized record with exact raw and metadata lineage.
#[derive(Clone, Debug, PartialEq)]
pub struct NormalizedWaveformRecord {
    normalizer_identity: &'static str,
    raw_transport: RawRecordMetadata,
    capture: CaptureBinding,
    admitted_miniseed: AdmittedMiniSeedRecord,
    metadata: JoinedChannelMetadata,
    physical: PhysicalSampleState,
    verified_capture_handoff: Option<Arc<VerifiedCaptureHandoff>>,
}

/// One immutable, once-stamped input shared by science and capture admission.
/// The exact object plan is not a capture receipt or a durability acknowledgement.
#[derive(Clone, Debug)]
pub struct PreparedRawInput {
    record: Arc<RawTransportRecord>,
    plan: Arc<CaptureFormatV1ObjectPlan>,
}

impl PreparedRawInput {
    pub fn new(record: Arc<RawTransportRecord>) -> Result<Self, CaptureError> {
        let plan = Arc::new(CaptureFormatV1ObjectPlan::for_record(&record)?);
        Ok(Self { record, plan })
    }

    #[must_use]
    pub fn record(&self) -> &Arc<RawTransportRecord> {
        &self.record
    }

    #[must_use]
    pub fn plan(&self) -> &Arc<CaptureFormatV1ObjectPlan> {
        &self.plan
    }
}

#[derive(Clone, Debug, PartialEq)]
enum CaptureBinding {
    Verified {
        receipt: Arc<CaptureReceipt>,
        seedlink_verified: bool,
    },
    Uncommitted(Arc<CaptureFormatV1ObjectPlan>),
}

/// Persistence truth at normalization time; a later acknowledgement is separate.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureStateAtNormalization {
    VerifiedCapture,
    UncommittedInputPlan,
}

impl NormalizedWaveformRecord {
    /// Marks the first verified successor record of one channel after the
    /// caller has checked authority, queue drain and the planned grant boundary.
    /// The record keeps its original transport identity and capture binding.
    pub fn verify_capture_handoff(
        &mut self,
        previous: &Self,
    ) -> Result<&VerifiedCaptureHandoff, CaptureHandoffRefusal> {
        let proof = VerifiedCaptureHandoff::between(previous, self)?;
        Ok(self.verified_capture_handoff.insert(Arc::new(proof)))
    }

    /// Evidence for the exact pair of captures examined at a planned handoff.
    #[must_use]
    pub fn verified_capture_handoff(&self) -> Option<&VerifiedCaptureHandoff> {
        self.verified_capture_handoff.as_deref()
    }

    #[must_use]
    pub const fn normalizer_identity(&self) -> &'static str {
        self.normalizer_identity
    }

    #[must_use]
    pub const fn raw_transport(&self) -> &RawRecordMetadata {
        &self.raw_transport
    }

    #[must_use]
    pub fn capture(&self) -> Option<&CaptureReceipt> {
        match &self.capture {
            CaptureBinding::Verified { receipt, .. } => Some(receipt),
            CaptureBinding::Uncommitted(_) => None,
        }
    }

    pub(crate) fn verified_seedlink_capture(&self) -> Option<&Arc<CaptureReceipt>> {
        match &self.capture {
            CaptureBinding::Verified {
                receipt,
                seedlink_verified: true,
            } => Some(receipt),
            _ => None,
        }
    }

    #[must_use]
    pub const fn capture_state(&self) -> CaptureStateAtNormalization {
        match &self.capture {
            CaptureBinding::Verified { .. } => CaptureStateAtNormalization::VerifiedCapture,
            CaptureBinding::Uncommitted(_) => CaptureStateAtNormalization::UncommittedInputPlan,
        }
    }

    /// Format-1 identity of the provider, endpoint, session, source and sequence.
    /// Exact-byte deduplication also checks [`Self::input_payload_sha256`].
    /// The envelope/manifest additionally binds arrival stamps and evidence class.
    #[must_use]
    pub fn input_record_id(&self) -> &str {
        match &self.capture {
            CaptureBinding::Verified { receipt, .. } => &receipt.record_id,
            CaptureBinding::Uncommitted(plan) => plan.record_id(),
        }
    }

    /// Exact original transport-payload hash, independent of sample decoding.
    #[must_use]
    pub fn input_payload_sha256(&self) -> &str {
        match &self.capture {
            CaptureBinding::Verified { receipt, .. } => &receipt.payload_sha256,
            CaptureBinding::Uncommitted(plan) => plan.payload_sha256(),
        }
    }

    #[must_use]
    pub const fn admitted_miniseed(&self) -> &AdmittedMiniSeedRecord {
        &self.admitted_miniseed
    }

    /// Original decoded digital samples, unchanged by physical conversion.
    #[must_use]
    pub const fn original_samples(&self) -> &MiniSeedSamples {
        self.admitted_miniseed.samples()
    }

    #[must_use]
    pub const fn metadata(&self) -> &JoinedChannelMetadata {
        &self.metadata
    }

    #[must_use]
    pub const fn physical(&self) -> &PhysicalSampleState {
        &self.physical
    }

    /// Bounded provenance summary that deliberately omits raw bytes and values.
    #[must_use]
    pub fn summary(&self) -> WaveformNormalizationSummary {
        let identity = self.raw_transport.identity();
        let epoch = self.metadata.epoch();
        let physical = match &self.physical {
            PhysicalSampleState::Available(samples) => PhysicalSummary::Available {
                unit: samples.unit(),
                sample_count: samples.values().len(),
                value_bits_sha256: physical_value_hash(samples).to_hex(),
                method_identity: samples.basis().method_identity(),
                sensitivity_counts_per_unit: samples.basis().sensitivity_counts_per_unit(),
                sensitivity_frequency_hz: samples.basis().sensitivity_frequency_hz(),
                response_removed: samples.basis().response_removed(),
            },
            PhysicalSampleState::Unavailable { reason } => PhysicalSummary::Unavailable {
                reason: reason.clone(),
            },
        };
        WaveformNormalizationSummary {
            schema_version: if self.capture().is_none() {
                "eew.waveform-normalization.summary/4"
            } else if self.metadata.snapshot.admission_conventions.is_some() {
                "eew.waveform-normalization.summary/3"
            } else {
                "eew.waveform-normalization.summary/2"
            },
            normalizer_identity: self.normalizer_identity,
            evidence_class: self.raw_transport.evidence_class(),
            provider_id: identity.provider().as_str().to_owned(),
            endpoint_id: identity.endpoint().as_str().to_owned(),
            session_id: identity.session().as_str().to_owned(),
            transport_source_original: identity.source().original().to_owned(),
            transport_source_canonical: identity.source().canonical().to_owned(),
            transport_sequence: identity.sequence().get(),
            transport_arrival_utc: self.raw_transport.arrival_utc(),
            transport_arrival_monotonic: self.raw_transport.arrival_monotonic(),
            capture_record_id: self.input_record_id().to_owned(),
            capture_chunk_id: match &self.capture {
                CaptureBinding::Verified { receipt, .. } => receipt.chunk_id.clone(),
                CaptureBinding::Uncommitted(plan) => plan.chunk_id().to_owned(),
            },
            capture_payload_sha256: self.input_payload_sha256().to_owned(),
            capture_manifest_sha256: match &self.capture {
                CaptureBinding::Verified { receipt, .. } => receipt.manifest_sha256.clone(),
                CaptureBinding::Uncommitted(plan) => plan.manifest_sha256().to_owned(),
            },
            capture_payload_size_bytes: match &self.capture {
                CaptureBinding::Verified { receipt, .. } => receipt.payload_size_bytes,
                CaptureBinding::Uncommitted(plan) => plan.payload_size_bytes(),
            },
            miniseed_payload_sha256: self.admitted_miniseed.raw_sha256().to_hex(),
            miniseed_payload_size_bytes: self.admitted_miniseed.raw_record().len(),
            miniseed_parser_identity: self.admitted_miniseed.parser_identity(),
            miniseed_version: self.admitted_miniseed.version(),
            miniseed_encoding: self.admitted_miniseed.encoding(),
            miniseed_byte_order: self.admitted_miniseed.byte_order(),
            miniseed_wire_sample_rate: self.admitted_miniseed.wire_sample_rate(),
            miniseed_applied_time_correction_nanos: self
                .admitted_miniseed
                .applied_time_correction_nanos(),
            miniseed_sequence_number: self.admitted_miniseed.sequence_number().map(str::to_owned),
            miniseed_data_quality_indicator: self.admitted_miniseed.data_quality_indicator(),
            miniseed_publication_version: self.admitted_miniseed.publication_version(),
            miniseed_extra_headers_sha256: text_hash(
                b"eew-miniseed-extra-headers-v1\0",
                self.admitted_miniseed.extra_headers(),
            ),
            canonical_source: self
                .admitted_miniseed
                .source()
                .source()
                .canonical()
                .to_owned(),
            record_start_utc: self.admitted_miniseed.start_time_utc(),
            record_end_exclusive_utc: self.admitted_miniseed.expected_next_sample_time_utc(),
            effective_sample_rate_hz: self.admitted_miniseed.effective_sample_rate_hz(),
            timing_quality: self.admitted_miniseed.timing_quality(),
            original_sample_type: sample_type(self.original_samples()),
            original_sample_count: self.original_samples().len(),
            original_sample_bits_sha256: digital_sample_hash(self.original_samples()).to_hex(),
            metadata_snapshot_sha256: self.metadata.snapshot().raw_sha256().to_hex(),
            metadata_provider_id: self.metadata.snapshot().provider().as_str().to_owned(),
            metadata_endpoint_id: self.metadata.snapshot().endpoint().as_str().to_owned(),
            metadata_session_id: self.metadata.snapshot().session().as_str().to_owned(),
            metadata_retrieved_utc: self.metadata.snapshot().retrieved_at(),
            metadata_source_url_sha256: hash_text(
                b"eew-stationxml-source-url-v1\0",
                self.metadata.snapshot().source_url(),
            ),
            metadata_epoch_sha256: epoch.epoch_sha256().to_hex(),
            response_sha256: epoch.response_sha256().map(ContentHash::to_hex),
            response_model: response_model_summary(epoch),
            metadata_parser_identity: self.metadata.snapshot().parser_identity(),
            metadata_epoch_start_utc: epoch.start_utc(),
            metadata_epoch_end_utc: epoch.end_utc(),
            metadata_admission_conventions: self.metadata.snapshot.admission_conventions,
            metadata_sample_rate_hz: epoch.sample_rate_hz(),
            input_units: epoch.input_units().map(str::to_owned),
            output_units: epoch.output_units().map(str::to_owned),
            calibration_support: epoch.calibration_support().clone(),
            physical,
            experimental: true,
            warning_capability: false,
            qualification: "typed component boundary only; not response removal, scientific accuracy, or operational qualification",
            capture_state_at_normalization: self
                .capture()
                .is_none()
                .then_some(self.capture_state()),
        }
    }
}

/// Machine-readable, non-payload summary for CLI and evidence output.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct WaveformNormalizationSummary {
    pub schema_version: &'static str,
    pub normalizer_identity: &'static str,
    pub evidence_class: EvidenceClass,
    pub provider_id: String,
    pub endpoint_id: String,
    pub session_id: String,
    pub transport_source_original: String,
    pub transport_source_canonical: String,
    pub transport_sequence: u64,
    pub transport_arrival_utc: ServerReceiptTimestamp,
    pub transport_arrival_monotonic: MonotonicTimestamp,
    pub capture_record_id: String,
    pub capture_chunk_id: String,
    pub capture_payload_sha256: String,
    pub capture_manifest_sha256: String,
    pub capture_payload_size_bytes: u64,
    pub miniseed_payload_sha256: String,
    pub miniseed_payload_size_bytes: usize,
    pub miniseed_parser_identity: &'static str,
    pub miniseed_version: MiniSeedVersion,
    pub miniseed_encoding: MiniSeedEncoding,
    pub miniseed_byte_order: MiniSeedByteOrder,
    pub miniseed_wire_sample_rate: f64,
    pub miniseed_applied_time_correction_nanos: i64,
    pub miniseed_sequence_number: Option<String>,
    pub miniseed_data_quality_indicator: Option<char>,
    pub miniseed_publication_version: Option<u8>,
    pub miniseed_extra_headers_sha256: Option<String>,
    pub canonical_source: String,
    pub record_start_utc: UtcTimestamp,
    pub record_end_exclusive_utc: UtcTimestamp,
    pub effective_sample_rate_hz: f64,
    pub timing_quality: MiniSeedTimingQuality,
    pub original_sample_type: &'static str,
    pub original_sample_count: usize,
    pub original_sample_bits_sha256: String,
    pub metadata_snapshot_sha256: String,
    pub metadata_provider_id: String,
    pub metadata_endpoint_id: String,
    pub metadata_session_id: String,
    pub metadata_retrieved_utc: ServerReceiptTimestamp,
    pub metadata_source_url_sha256: String,
    pub metadata_epoch_sha256: String,
    pub response_sha256: Option<String>,
    pub response_model: Option<ResponseModelSummary>,
    pub metadata_parser_identity: &'static str,
    pub metadata_epoch_start_utc: MetadataEpochTimestamp,
    pub metadata_epoch_end_utc: Option<MetadataEpochTimestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata_admission_conventions: Option<eew_ingest::StationXmlAdmissionConventions>,
    pub metadata_sample_rate_hz: f64,
    pub input_units: Option<String>,
    pub output_units: Option<String>,
    pub calibration_support: CalibrationSupport,
    pub physical: PhysicalSummary,
    pub experimental: bool,
    pub warning_capability: bool,
    pub qualification: &'static str,
    /// Present in /4. Its capture identities describe planned immutable objects;
    /// their existence and durability have not been acknowledged at this boundary.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capture_state_at_normalization: Option<CaptureStateAtNormalization>,
}

/// Fixed-size transfer-function counts for a retained response model.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub struct ResponseStageKindCounts {
    pub gain_only: usize,
    pub poles_zeros: usize,
    pub coefficients: usize,
    pub fir: usize,
}

/// Value-free response provenance exposed by normalized products.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ResponseModelSummary {
    pub schema_version: &'static str,
    pub parser_identity: &'static str,
    pub snapshot_sha256: String,
    pub decoded_response_sha256: String,
    pub retained_model_sha256: String,
    pub stage_count: usize,
    pub stage_kinds: ResponseStageKindCounts,
    pub stages_with_gain: usize,
    pub stages_with_decimation: usize,
}

fn response_model_summary(epoch: &AdmittedChannelEpoch) -> Option<ResponseModelSummary> {
    let response = epoch.instrument_response()?;
    let mut stage_kinds = ResponseStageKindCounts::default();
    let mut stages_with_gain = 0_usize;
    let mut stages_with_decimation = 0_usize;
    for stage in response.stages() {
        match stage.transfer_function().kind() {
            ResponseTransferFunctionKind::GainOnly => {
                stage_kinds.gain_only = stage_kinds.gain_only.saturating_add(1);
            }
            ResponseTransferFunctionKind::PolesZeros => {
                stage_kinds.poles_zeros = stage_kinds.poles_zeros.saturating_add(1);
            }
            ResponseTransferFunctionKind::Coefficients => {
                stage_kinds.coefficients = stage_kinds.coefficients.saturating_add(1);
            }
            ResponseTransferFunctionKind::Fir => {
                stage_kinds.fir = stage_kinds.fir.saturating_add(1);
            }
        }
        stages_with_gain =
            stages_with_gain.saturating_add(usize::from(stage.stage_gain().is_some()));
        stages_with_decimation =
            stages_with_decimation.saturating_add(usize::from(stage.decimation().is_some()));
    }
    Some(ResponseModelSummary {
        schema_version: response.schema_version(),
        parser_identity: response.parser_identity(),
        snapshot_sha256: response.snapshot_sha256().to_hex(),
        decoded_response_sha256: response.decoded_response_sha256().to_hex(),
        retained_model_sha256: response.retained_model_sha256().to_hex(),
        stage_count: response.stages().len(),
        stage_kinds,
        stages_with_gain,
        stages_with_decimation,
    })
}

/// Value-free physical result summary.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PhysicalSummary {
    Available {
        unit: PhysicalUnit,
        sample_count: usize,
        value_bits_sha256: String,
        method_identity: &'static str,
        sensitivity_counts_per_unit: f64,
        sensitivity_frequency_hz: f64,
        response_removed: bool,
    },
    Unavailable {
        reason: NonPhysicalReason,
    },
}

/// Exact join or parser failure. Missing/ambiguous/crossing metadata never
/// falls back to another channel or epoch.
#[derive(Debug, Error)]
pub enum NormalizationError {
    #[error(transparent)]
    Frame(#[from] FrameError),
    #[error(transparent)]
    MiniSeed(#[from] MiniSeedError),
    #[error(
        "raw transport sequence {captured_sequence} disagrees with SeedLink frame sequence {frame_sequence}"
    )]
    TransportSequenceMismatch {
        captured_sequence: u64,
        frame_sequence: u64,
    },
    #[error("raw transport source is not a canonical configured SeedLink subscription: {original}")]
    InvalidTransportSource { original: String },
    #[error(
        "configured SeedLink station {configured_station} disagrees with waveform station {waveform_station}"
    )]
    TransportSubscriptionMismatch {
        configured_station: String,
        waveform_station: String,
    },
    #[error(
        "SeedLink wire station {wire_station} disagrees with waveform station {waveform_station}"
    )]
    TransportStationMismatch {
        wire_station: String,
        waveform_station: String,
    },
    #[error("waveform record interval is reversed for {canonical_source}")]
    ReversedRecordInterval { canonical_source: String },
    #[error(
        "no StationXML epoch covers waveform {canonical_source} interval [{start_unix_nanos}, {end_unix_nanos})"
    )]
    MissingEpoch {
        canonical_source: String,
        start_unix_nanos: i64,
        end_unix_nanos: i64,
    },
    #[error(
        "waveform {canonical_source} interval [{start_unix_nanos}, {end_unix_nanos}) crosses a StationXML epoch boundary"
    )]
    EpochBoundaryCrossing {
        canonical_source: String,
        start_unix_nanos: i64,
        end_unix_nanos: i64,
    },
    #[error(
        "waveform {canonical_source} interval matches {matching_epochs} StationXML epochs instead of exactly one"
    )]
    AmbiguousEpoch {
        canonical_source: String,
        matching_epochs: usize,
    },
    #[error(
        "waveform sample rate {waveform_hz} Hz differs from StationXML epoch rate {metadata_hz} Hz beyond relative tolerance {maximum_relative_error}"
    )]
    SampleRateMismatch {
        waveform_hz: f64,
        metadata_hz: f64,
        maximum_relative_error: f64,
    },
    #[error("internal exact-epoch resolution invariant failed")]
    ResolutionInvariant,
}

/// Parses one already verified exact capture and applies the normalization
/// boundary. Raw-capture verification therefore precedes every parser trust.
pub fn normalize_verified_seedlink_capture(
    capture: &VerifiedCapture,
    protocol: SeedLinkProtocol,
    snapshots: &[&AdmittedStationXmlSnapshot],
) -> Result<NormalizedWaveformRecord, NormalizationError> {
    let admitted = admit_seedlink_input(capture.record(), protocol)?;
    normalize_admitted_seedlink_capture(capture, admitted, snapshots)
}

/// The admitted miniSEED must come from decoding this exact verified capture.
pub(crate) fn normalize_admitted_seedlink_capture(
    capture: &VerifiedCapture,
    admitted: AdmittedMiniSeedRecord,
    snapshots: &[&AdmittedStationXmlSnapshot],
) -> Result<NormalizedWaveformRecord, NormalizationError> {
    normalize_with_capture_binding(
        admitted,
        capture.record().metadata().clone(),
        CaptureBinding::Verified {
            receipt: Arc::new(capture.receipt().clone()),
            seedlink_verified: true,
        },
        snapshots,
    )
}

/// Decode and join an immutable prepared input before capture acknowledgement.
/// The shadow composition owns this boundary so other consumers cannot feed an
/// unacknowledged record to an ordinary counts, motion or station processor.
pub(crate) fn normalize_uncommitted_seedlink_input(
    input: &PreparedRawInput,
    protocol: SeedLinkProtocol,
    snapshots: &[&AdmittedStationXmlSnapshot],
) -> Result<NormalizedWaveformRecord, NormalizationError> {
    let admitted = admit_seedlink_input(&input.record, protocol)?;
    normalize_with_capture_binding(
        admitted,
        input.record.metadata().clone(),
        CaptureBinding::Uncommitted(input.plan.clone()),
        snapshots,
    )
}

pub(crate) fn admit_seedlink_input(
    record: &RawTransportRecord,
    protocol: SeedLinkProtocol,
) -> Result<AdmittedMiniSeedRecord, NormalizationError> {
    let frame = parse_exact_frame(protocol, record.payload(), FrameLimits::default())?;
    let captured_sequence = record.metadata().identity().sequence().get();
    if frame.sequence() != captured_sequence {
        return Err(NormalizationError::TransportSequenceMismatch {
            captured_sequence,
            frame_sequence: frame.sequence(),
        });
    }
    let admitted = admit_seedlink_waveform(&frame, Default::default())?;
    let transport_source = record.metadata().identity().source().original();
    let configured_station = configured_seedlink_station(transport_source).ok_or_else(|| {
        NormalizationError::InvalidTransportSource {
            original: transport_source.to_owned(),
        }
    })?;
    let waveform_station = format!(
        "{}_{}",
        admitted.source().network(),
        admitted.source().station()
    );
    if configured_station != waveform_station {
        return Err(NormalizationError::TransportSubscriptionMismatch {
            configured_station: configured_station.to_owned(),
            waveform_station,
        });
    }
    if let Some(wire_station) = frame.station_id() {
        let waveform_station = format!(
            "{}_{}",
            admitted.source().network(),
            admitted.source().station()
        );
        if wire_station != waveform_station {
            return Err(NormalizationError::TransportStationMismatch {
                wire_station: wire_station.to_owned(),
                waveform_station,
            });
        }
    }
    Ok(admitted)
}

/// Normalizes one verified live capture against exactly one already pinned
/// immutable StationXML snapshot.
///
/// Unlike the historical multi-snapshot boundary, this function has no other
/// version to search or fall back to when the pinned content lacks or crosses
/// an epoch.
pub fn normalize_verified_seedlink_capture_with_snapshot(
    capture: &VerifiedCapture,
    protocol: SeedLinkProtocol,
    snapshot: &AdmittedStationXmlSnapshot,
) -> Result<NormalizedWaveformRecord, NormalizationError> {
    normalize_verified_seedlink_capture(capture, protocol, &[snapshot])
}

fn configured_seedlink_station(original: &str) -> Option<&str> {
    let remainder = original.strip_prefix("SEEDLINK:")?;
    let (station, selectors) = remainder.split_once(':')?;
    let (network, station_code) = station.split_once('_')?;
    if network.is_empty()
        || station_code.is_empty()
        || station_code.contains('_')
        || selectors.is_empty()
        || !network
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
        || !station_code
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
    {
        return None;
    }
    Some(station)
}

pub(crate) fn normalize_admitted_waveform(
    admitted: AdmittedMiniSeedRecord,
    raw_transport: RawRecordMetadata,
    capture: CaptureReceipt,
    snapshots: &[&AdmittedStationXmlSnapshot],
) -> Result<NormalizedWaveformRecord, NormalizationError> {
    normalize_with_capture_binding(
        admitted,
        raw_transport,
        CaptureBinding::Verified {
            receipt: Arc::new(capture),
            seedlink_verified: false,
        },
        snapshots,
    )
}

fn normalize_with_capture_binding(
    admitted: AdmittedMiniSeedRecord,
    raw_transport: RawRecordMetadata,
    capture: CaptureBinding,
    snapshots: &[&AdmittedStationXmlSnapshot],
) -> Result<NormalizedWaveformRecord, NormalizationError> {
    let (snapshot, epoch) = resolve_exact_epoch(&admitted, snapshots)?;
    let waveform_hz = admitted.effective_sample_rate_hz();
    let metadata_hz = epoch.sample_rate_hz();
    if !sample_rates_match(waveform_hz, metadata_hz) {
        return Err(NormalizationError::SampleRateMismatch {
            waveform_hz,
            metadata_hz,
            maximum_relative_error: MAX_SAMPLE_RATE_RELATIVE_ERROR,
        });
    }
    let physical = physical_samples(&admitted, epoch);
    Ok(NormalizedWaveformRecord {
        normalizer_identity: NORMALIZER_IDENTITY,
        raw_transport,
        capture,
        admitted_miniseed: admitted,
        metadata: JoinedChannelMetadata {
            snapshot: StationXmlSnapshotReference::from_snapshot(snapshot),
            epoch: epoch.clone(),
        },
        physical,
        verified_capture_handoff: None,
    })
}

fn resolve_exact_epoch<'a>(
    admitted: &AdmittedMiniSeedRecord,
    snapshots: &'a [&AdmittedStationXmlSnapshot],
) -> Result<(&'a AdmittedStationXmlSnapshot, &'a AdmittedChannelEpoch), NormalizationError> {
    let canonical_source = admitted.source().source().canonical();
    let start = admitted.start_time_utc();
    let end = admitted.expected_next_sample_time_utc();
    if end < start {
        return Err(NormalizationError::ReversedRecordInterval {
            canonical_source: canonical_source.to_owned(),
        });
    }
    let mut first_covering = None;
    let mut covering_count = 0_usize;
    let mut relevant_count = 0_usize;
    for snapshot in snapshots {
        for epoch in snapshot.catalog().epochs_for_source(canonical_source) {
            if interval_relevant(start, end, epoch) {
                relevant_count = relevant_count.saturating_add(1);
            }
            if interval_covered(start, end, epoch) {
                covering_count = covering_count.saturating_add(1);
                first_covering.get_or_insert((*snapshot, epoch));
            }
        }
    }
    match (covering_count, relevant_count) {
        (1, 1) => first_covering.ok_or(NormalizationError::ResolutionInvariant),
        (1.., 2..) | (2.., _) => Err(NormalizationError::AmbiguousEpoch {
            canonical_source: canonical_source.to_owned(),
            matching_epochs: relevant_count.max(covering_count),
        }),
        (0, 1..) => Err(NormalizationError::EpochBoundaryCrossing {
            canonical_source: canonical_source.to_owned(),
            start_unix_nanos: start.unix_nanos(),
            end_unix_nanos: end.unix_nanos(),
        }),
        (0, 0) => Err(NormalizationError::MissingEpoch {
            canonical_source: canonical_source.to_owned(),
            start_unix_nanos: start.unix_nanos(),
            end_unix_nanos: end.unix_nanos(),
        }),
        _ => unreachable!("covering epochs are always relevant"),
    }
}

fn interval_covered(start: UtcTimestamp, end: UtcTimestamp, epoch: &AdmittedChannelEpoch) -> bool {
    epoch.start_utc() <= start
        && epoch.end_utc().is_none_or(|epoch_end| {
            if start == end {
                start < epoch_end
            } else {
                end <= epoch_end
            }
        })
}

fn interval_relevant(start: UtcTimestamp, end: UtcTimestamp, epoch: &AdmittedChannelEpoch) -> bool {
    if start == end {
        return epoch.start_utc() <= start
            && epoch.end_utc().is_none_or(|epoch_end| start < epoch_end);
    }
    let starts_before_record_end = epoch.start_utc() < end;
    let record_starts_before_epoch_end = epoch.end_utc().is_none_or(|epoch_end| start < epoch_end);
    starts_before_record_end && record_starts_before_epoch_end
}

pub(crate) fn sample_rates_match(waveform_hz: f64, metadata_hz: f64) -> bool {
    let scale = waveform_hz.abs().max(metadata_hz.abs());
    scale.is_finite()
        && scale > 0.0
        && (waveform_hz - metadata_hz).abs() <= scale * MAX_SAMPLE_RATE_RELATIVE_ERROR
}

fn physical_samples(
    admitted: &AdmittedMiniSeedRecord,
    epoch: &AdmittedChannelEpoch,
) -> PhysicalSampleState {
    let (unit, basis) = match physical_sensitivity_basis(epoch) {
        Ok(basis) => basis,
        Err(reason) => return unavailable(reason),
    };
    let mut values = Vec::with_capacity(admitted.samples().len());
    for (sample_index, digital) in digital_values(admitted.samples()).enumerate() {
        let value = digital / basis.sensitivity_counts_per_unit();
        if !value.is_finite() {
            return unavailable(NonPhysicalReason::NonFiniteConvertedSample { sample_index });
        }
        values.push(value);
    }
    PhysicalSampleState::Available(PhysicalSamples {
        unit,
        values,
        basis,
    })
}

pub(crate) fn physical_sensitivity_basis(
    epoch: &AdmittedChannelEpoch,
) -> Result<(PhysicalUnit, InstrumentSensitivityBasis), NonPhysicalReason> {
    if let CalibrationSupport::Unsupported(issues) = epoch.calibration_support() {
        return Err(NonPhysicalReason::UnsupportedCalibration {
            issues: issues.clone(),
        });
    }
    if epoch.output_units() != Some("COUNTS") {
        return Err(NonPhysicalReason::OutputUnitIsNotCounts {
            observed: epoch.output_units().map(str::to_owned),
        });
    }
    let unit = match epoch.input_units() {
        Some("M/S**2") => PhysicalUnit::MetresPerSecondSquared,
        Some("M/S") => PhysicalUnit::MetresPerSecond,
        Some("M") => PhysicalUnit::Metres,
        observed => {
            return Err(NonPhysicalReason::UnsupportedInputUnit {
                observed: observed.map(str::to_owned),
            });
        }
    };
    let Some(sensitivity) = epoch.sensitivity_value() else {
        return Err(NonPhysicalReason::MissingSensitivity);
    };
    if !sensitivity.is_finite() || sensitivity <= 0.0 {
        return Err(NonPhysicalReason::InvalidSensitivity);
    }
    let Some(frequency) = epoch.sensitivity_frequency_hz() else {
        return Err(NonPhysicalReason::MissingSensitivityFrequency);
    };
    Ok((
        unit,
        InstrumentSensitivityBasis {
            method_identity: NORMALIZER_IDENTITY,
            sensitivity_counts_per_unit: sensitivity,
            sensitivity_frequency_hz: frequency,
            calibration_support: epoch.calibration_support().clone(),
            response_removed: false,
        },
    ))
}

fn unavailable(reason: NonPhysicalReason) -> PhysicalSampleState {
    PhysicalSampleState::Unavailable { reason }
}

fn digital_values(samples: &MiniSeedSamples) -> Box<dyn Iterator<Item = f64> + '_> {
    match samples {
        MiniSeedSamples::Integer(values) => Box::new(values.iter().map(|value| f64::from(*value))),
        MiniSeedSamples::Float32(values) => Box::new(values.iter().map(|value| f64::from(*value))),
        MiniSeedSamples::Float64(values) => Box::new(values.iter().copied()),
    }
}

const fn sample_type(samples: &MiniSeedSamples) -> &'static str {
    match samples {
        MiniSeedSamples::Integer(_) => "integer",
        MiniSeedSamples::Float32(_) => "float32",
        MiniSeedSamples::Float64(_) => "float64",
    }
}

fn physical_value_hash(samples: &PhysicalSamples) -> ContentHash {
    let mut hasher = Sha256::new();
    hasher.update(b"eew-physical-sample-bits-v1\0");
    hasher.update(samples.unit().stationxml_symbol().as_bytes());
    hasher.update([0]);
    for value in samples.values() {
        hasher.update(value.to_bits().to_be_bytes());
    }
    ContentHash::from_bytes(hasher.finalize().into())
}

fn digital_sample_hash(samples: &MiniSeedSamples) -> ContentHash {
    let mut hasher = Sha256::new();
    hasher.update(b"eew-digital-sample-bits-v1\0");
    hasher.update(sample_type(samples).as_bytes());
    hasher.update([0]);
    match samples {
        MiniSeedSamples::Integer(values) => {
            for value in values {
                hasher.update(value.to_be_bytes());
            }
        }
        MiniSeedSamples::Float32(values) => {
            for value in values {
                hasher.update(value.to_bits().to_be_bytes());
            }
        }
        MiniSeedSamples::Float64(values) => {
            for value in values {
                hasher.update(value.to_bits().to_be_bytes());
            }
        }
    }
    ContentHash::from_bytes(hasher.finalize().into())
}

fn text_hash(domain: &[u8], value: Option<&str>) -> Option<String> {
    value.map(|value| hash_text(domain, value))
}

fn hash_text(domain: &[u8], value: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update(value.as_bytes());
    ContentHash::from_bytes(hasher.finalize().into()).to_hex()
}

#[cfg(test)]
mod tests {
    use std::{error::Error, sync::Arc};

    use eew_capture::{CaptureWriter, FilesystemCaptureStorage, verify_capture_directory};
    use eew_domain::{
        DurationNanos, MonotonicTimestamp, RawTransportRecord, RecordIdentity, RecordSequence,
        SourceIdentity,
    };
    use eew_ingest::{
        MiniSeedLimits, StationXmlError, StationXmlLimits, StationXmlSnapshotProvenance,
        admit_miniseed, admit_stationxml,
    };
    use miniseed_rs::{EncodingFormat, MseedRecord, NanoTime, Samples, encode};
    use tempfile::TempDir;

    use super::*;

    const RECORD_START_NANOS: i64 = 1_786_669_323_400_000_000;
    const RECORD_END_NANOS: i64 = 1_786_669_323_440_000_000;

    fn miniseed(
        network: &str,
        samples: Vec<i32>,
        sample_rate_hz: f64,
    ) -> Result<AdmittedMiniSeedRecord, Box<dyn Error>> {
        miniseed_at(network, "00", 400_000_000, samples, sample_rate_hz)
    }

    fn miniseed_at(
        network: &str,
        location: &str,
        nanosecond: u32,
        samples: Vec<i32>,
        sample_rate_hz: f64,
    ) -> Result<AdmittedMiniSeedRecord, Box<dyn Error>> {
        let bytes = encode(
            &MseedRecord::new_v3()
                .with_nslc(network, "DIF01", location, "HHZ")
                .with_start_time(NanoTime {
                    year: 2026,
                    day: 226,
                    hour: 1,
                    minute: 2,
                    second: 3,
                    nanosecond,
                })
                .with_sample_rate(sample_rate_hz)
                .with_encoding(EncodingFormat::Int32)
                .with_samples(Samples::Int(samples)),
        )?;
        Ok(admit_miniseed(&bytes, MiniSeedLimits::default())?)
    }

    fn response(
        sensitivity: &str,
        input_units: &str,
        output_units: &str,
        complete: bool,
    ) -> String {
        let stage = if complete {
            format!(
                r#"<Stage number="1">
  <PolesZeros>
    <InputUnits><Name>{input_units}</Name></InputUnits>
    <OutputUnits><Name>{output_units}</Name></OutputUnits>
    <PzTransferFunctionType>LAPLACE (RADIANS/SECOND)</PzTransferFunctionType>
    <NormalizationFactor>1</NormalizationFactor>
    <NormalizationFrequency>1</NormalizationFrequency>
    <Zero number="0"><Real>0</Real><Imaginary>0</Imaginary></Zero>
    <Pole number="1"><Real>-1</Real><Imaginary>0</Imaginary></Pole>
  </PolesZeros>
  <StageGain><Value>1</Value><Frequency>1</Frequency></StageGain>
</Stage>"#
            )
        } else {
            String::new()
        };
        format!(
            r#"<Response>
  <InstrumentSensitivity>
    <Value>{sensitivity}</Value>
    <Frequency>1</Frequency>
    <InputUnits><Name>{input_units}</Name></InputUnits>
    <OutputUnits><Name>{output_units}</Name></OutputUnits>
  </InstrumentSensitivity>
  {stage}
</Response>"#
        )
    }

    fn stationxml_document(
        network: &str,
        start: &str,
        end: Option<&str>,
        sample_rate_hz: &str,
        response: &str,
    ) -> Vec<u8> {
        let end = end.map_or_else(String::new, |value| format!(r#" endDate="{value}""#));
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Source>normalization-fixture</Source>
  <Sender>normalization-tests</Sender>
  <Created>2026-08-14T02:00:00Z</Created>
  <Network code="{network}" startDate="2020-01-01T00:00:00Z">
    <Station code="DIF01" startDate="2020-01-01T00:00:00Z">
      <Latitude>48.0</Latitude>
      <Longitude>2.0</Longitude>
      <Elevation>100.0</Elevation>
      <Site><Name>Fixture site</Name></Site>
      <Channel code="HHZ" locationCode="00" startDate="{start}"{end}>
        <Latitude>48.0</Latitude>
        <Longitude>2.0</Longitude>
        <Elevation>100.0</Elevation>
        <Depth>1.0</Depth>
        <Azimuth>0.0</Azimuth>
        <Dip>-90.0</Dip>
        <SampleRate>{sample_rate_hz}</SampleRate>
        {response}
      </Channel>
    </Station>
  </Network>
</FDSNStationXML>"#
        )
        .into_bytes()
    }

    fn snapshot(
        network: &str,
        start: &str,
        end: Option<&str>,
        sample_rate_hz: &str,
        response: &str,
    ) -> Result<AdmittedStationXmlSnapshot, Box<dyn Error>> {
        admit_test_snapshot(&stationxml_document(
            network,
            start,
            end,
            sample_rate_hz,
            response,
        ))
    }

    fn admit_test_snapshot(bytes: &[u8]) -> Result<AdmittedStationXmlSnapshot, Box<dyn Error>> {
        let provenance = StationXmlSnapshotProvenance::new(
            ProviderId::new("metadata-provider")?,
            EndpointId::new("https://metadata.invalid/fdsnws/station/1")?,
            TransportSessionId::new("metadata-session-1")?,
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_786_672_800_000_000_000)?),
            "https://metadata.invalid/fdsnws/station/1/query",
        )?;
        Ok(admit_stationxml(
            bytes,
            provenance,
            StationXmlLimits::default(),
        )?)
    }

    fn raw_metadata_with_sequence(sequence: u64) -> Result<RawRecordMetadata, Box<dyn Error>> {
        raw_metadata_with_subscription(sequence, "SEEDLINK:XF_DIF01:00HH?.D")
    }

    fn raw_metadata_with_subscription(
        sequence: u64,
        subscription: &str,
    ) -> Result<RawRecordMetadata, Box<dyn Error>> {
        Ok(RawRecordMetadata::new(
            RecordIdentity::new(
                ProviderId::new("waveform-provider")?,
                EndpointId::new("seedlink4+tls://waveform.invalid:18000")?,
                TransportSessionId::new("waveform-session-1")?,
                SourceIdentity::new(subscription, subscription)?,
                RecordSequence::new(sequence)?,
            ),
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_786_669_324_000_000_000)?),
            MonotonicTimestamp::from_nanos(500),
            EvidenceClass::SyntheticFaultInjection,
        ))
    }

    fn raw_metadata() -> Result<RawRecordMetadata, Box<dyn Error>> {
        raw_metadata_with_sequence(42)
    }

    fn capture_receipt() -> CaptureReceipt {
        CaptureReceipt {
            result_schema_version: "eew.capture.result/1",
            evidence_class: "synthetic_fault_injection",
            record_id: "11".repeat(32),
            chunk_id: "22".repeat(32),
            payload_sha256: "33".repeat(32),
            manifest_sha256: "44".repeat(32),
            chunk_file: "fixture.eewc".to_owned(),
            manifest_file: "fixture.eewm.json".to_owned(),
            payload_size_bytes: 100,
        }
    }

    fn normalize(
        record: AdmittedMiniSeedRecord,
        snapshots: &[&AdmittedStationXmlSnapshot],
    ) -> Result<NormalizedWaveformRecord, NormalizationError> {
        normalize_admitted_waveform(
            record,
            raw_metadata().expect("valid provenance"),
            capture_receipt(),
            snapshots,
        )
    }

    fn matching_snapshot(
        input_units: &str,
        output_units: &str,
        sensitivity: &str,
        complete: bool,
    ) -> Result<AdmittedStationXmlSnapshot, Box<dyn Error>> {
        snapshot(
            "XF",
            "2026-08-14T01:02:03.4Z",
            Some("2026-08-14T01:02:03.44Z"),
            "100",
            &response(sensitivity, input_units, output_units, complete),
        )
    }

    #[test]
    fn exact_epoch_boundaries_and_original_counts_are_preserved() -> Result<(), Box<dyn Error>> {
        let record = miniseed("XF", vec![2_000, -4_000, 0, 1_000], 100.0)?;
        assert_eq!(record.start_time_utc().unix_nanos(), RECORD_START_NANOS);
        assert_eq!(
            record.expected_next_sample_time_utc().unix_nanos(),
            RECORD_END_NANOS
        );
        let original = record.samples().clone();
        let metadata = matching_snapshot("M/S", "COUNTS", "2000", true)?;

        let normalized = normalize(record, &[&metadata])?;
        assert_eq!(normalized.original_samples(), &original);
        assert_eq!(
            normalized.admitted_miniseed().parser_identity(),
            "miniseed-rs/0.2.1+eew-preflight/2+eew-steim/1"
        );
        assert_eq!(
            normalized.metadata().epoch().start_utc().unix_nanos(),
            i128::from(RECORD_START_NANOS)
        );
        assert_eq!(
            normalized
                .metadata()
                .epoch()
                .end_utc()
                .map(eew_domain::MetadataEpochTimestamp::unix_nanos),
            Some(i128::from(RECORD_END_NANOS))
        );
        let PhysicalSampleState::Available(physical) = normalized.physical() else {
            return Err("supported velocity metadata did not produce physical values".into());
        };
        assert_eq!(physical.unit(), PhysicalUnit::MetresPerSecond);
        assert_eq!(physical.values(), &[1.0, -2.0, 0.0, 0.5]);
        assert!(!physical.basis().response_removed());
        assert!(matches!(
            physical.basis().calibration_support(),
            CalibrationSupport::CompleteResponse
        ));
        let summary = normalized.summary();
        assert_eq!(
            summary.schema_version,
            "eew.waveform-normalization.summary/2"
        );
        assert_eq!(summary.original_sample_count, 4);
        let response_model = summary
            .response_model
            .ok_or("response model summary was not emitted")?;
        assert_eq!(
            response_model.snapshot_sha256,
            summary.metadata_snapshot_sha256
        );
        assert_eq!(
            response_model.decoded_response_sha256,
            summary
                .response_sha256
                .ok_or("response hash was not emitted")?
        );
        assert_eq!(response_model.stage_count, 1);
        assert_eq!(
            response_model.stage_kinds,
            ResponseStageKindCounts {
                poles_zeros: 1,
                ..ResponseStageKindCounts::default()
            }
        );
        assert_eq!(response_model.stages_with_gain, 1);
        assert_eq!(response_model.stages_with_decimation, 0);
        Ok(())
    }

    #[test]
    fn all_three_authorized_si_dimensions_are_typed() -> Result<(), Box<dyn Error>> {
        for (input, expected) in [
            ("M/S**2", PhysicalUnit::MetresPerSecondSquared),
            ("M/S", PhysicalUnit::MetresPerSecond),
            ("M", PhysicalUnit::Metres),
        ] {
            let metadata = matching_snapshot(input, "COUNTS", "2", false)?;
            let normalized = normalize(miniseed("XF", vec![2, -4, 6, 8], 100.0)?, &[&metadata])?;
            let PhysicalSampleState::Available(physical) = normalized.physical() else {
                return Err(format!("{input} was not physically available").into());
            };
            assert_eq!(physical.unit(), expected);
            assert_eq!(physical.values(), &[1.0, -2.0, 3.0, 4.0]);
            assert!(matches!(
                physical.basis().calibration_support(),
                CalibrationSupport::SensitivityOnly
            ));
        }
        Ok(())
    }

    #[test]
    fn crossing_missing_and_ambiguous_epochs_fail_closed() -> Result<(), Box<dyn Error>> {
        let crossing = snapshot(
            "XF",
            "2026-08-14T01:02:03Z",
            Some("2026-08-14T01:02:03.43Z"),
            "100",
            &response("2000", "M/S", "COUNTS", false),
        )?;
        assert!(matches!(
            normalize(miniseed("XF", vec![1, 2, 3, 4], 100.0)?, &[&crossing]),
            Err(NormalizationError::EpochBoundaryCrossing { .. })
        ));

        let other_source = matching_snapshot("M/S", "COUNTS", "2000", false)?;
        assert!(matches!(
            normalize(miniseed("ZZ", vec![1, 2, 3, 4], 100.0)?, &[&other_source]),
            Err(NormalizationError::MissingEpoch { .. })
        ));

        let matching = matching_snapshot("M/S", "COUNTS", "2000", false)?;
        assert!(matches!(
            normalize(
                miniseed("XF", vec![1, 2, 3, 4], 100.0)?,
                &[&matching, &matching]
            ),
            Err(NormalizationError::AmbiguousEpoch {
                matching_epochs: 2,
                ..
            })
        ));
        Ok(())
    }

    #[test]
    fn sample_rate_mismatch_is_rejected_with_a_bounded_tolerance() -> Result<(), Box<dyn Error>> {
        let mismatched = snapshot(
            "XF",
            "2026-08-14T01:02:03Z",
            None,
            "99",
            &response("2000", "M/S", "COUNTS", false),
        )?;
        assert!(matches!(
            normalize(miniseed("XF", vec![1, 2, 3, 4], 100.0)?, &[&mismatched]),
            Err(NormalizationError::SampleRateMismatch { .. })
        ));

        let within_tolerance = snapshot(
            "XF",
            "2026-08-14T01:02:03Z",
            None,
            "100.00000005",
            &response("2000", "M/S", "COUNTS", false),
        )?;
        assert!(
            normalize(
                miniseed("XF", vec![1, 2, 3, 4], 100.0)?,
                &[&within_tolerance]
            )
            .is_ok()
        );
        Ok(())
    }

    #[test]
    fn unsupported_calibration_and_units_remain_explicitly_non_physical()
    -> Result<(), Box<dyn Error>> {
        let cases = [
            (
                "BANANAS",
                "COUNTS",
                StationXmlSupportIssue::UnsupportedInputUnits,
            ),
            (
                "M/S",
                "VOLTS",
                StationXmlSupportIssue::OutputUnitsAreNotCounts,
            ),
        ];
        for (input, output, expected_issue) in cases {
            let metadata = matching_snapshot(input, output, "2000", false)?;
            let normalized = normalize(miniseed("XF", vec![1, 2, 3, 4], 100.0)?, &[&metadata])?;
            assert!(matches!(
                normalized.physical(),
                PhysicalSampleState::Unavailable {
                    reason: NonPhysicalReason::UnsupportedCalibration { issues }
                } if issues.contains(&expected_issue)
            ));
        }

        let pressure = matching_snapshot("PA", "COUNTS", "2000", false)?;
        let normalized = normalize(miniseed("XF", vec![1, 2, 3, 4], 100.0)?, &[&pressure])?;
        assert!(matches!(
            normalized.physical(),
            PhysicalSampleState::Unavailable {
                reason: NonPhysicalReason::UnsupportedInputUnit { observed: Some(unit) }
            } if unit == "PA"
        ));

        let missing = snapshot("XF", "2026-08-14T01:02:03Z", None, "100", "")?;
        let normalized = normalize(miniseed("XF", vec![1, 2, 3, 4], 100.0)?, &[&missing])?;
        assert!(matches!(
            normalized.physical(),
            PhysicalSampleState::Unavailable {
                reason: NonPhysicalReason::UnsupportedCalibration { issues }
            } if issues == &vec![StationXmlSupportIssue::MissingResponse]
        ));
        Ok(())
    }

    #[test]
    fn invalid_sensitivity_is_rejected_and_overflow_downgrades_without_losing_counts()
    -> Result<(), Box<dyn Error>> {
        let invalid_document = stationxml_document(
            "XF",
            "2026-08-14T01:02:03Z",
            None,
            "100",
            &response("0", "M/S", "COUNTS", false),
        );
        let provenance = StationXmlSnapshotProvenance::new(
            ProviderId::new("metadata-provider")?,
            EndpointId::new("metadata-endpoint")?,
            TransportSessionId::new("metadata-invalid")?,
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_786_672_800_000_000_000)?),
            "https://metadata.invalid/fdsnws/station/1/query",
        )?;
        assert!(matches!(
            admit_stationxml(&invalid_document, provenance, StationXmlLimits::default()),
            Err(StationXmlError::InvalidMetadata {
                field: "sensitivity value",
                ..
            })
        ));

        let overflow = matching_snapshot("M/S", "COUNTS", "2.2250738585072014e-308", false)?;
        let record = miniseed("XF", vec![i32::MAX, 2, 3, 4], 100.0)?;
        let original = record.samples().clone();
        let normalized = normalize(record, &[&overflow])?;
        assert_eq!(normalized.original_samples(), &original);
        assert!(matches!(
            normalized.physical(),
            PhysicalSampleState::Unavailable {
                reason: NonPhysicalReason::NonFiniteConvertedSample { sample_index: 0 }
            }
        ));
        Ok(())
    }

    #[test]
    fn repeated_normalization_has_identical_canonical_summary_bytes() -> Result<(), Box<dyn Error>>
    {
        let metadata = matching_snapshot("M/S**2", "COUNTS", "2000", true)?;
        let record = miniseed("XF", vec![10, -20, 30, -40], 100.0)?;
        let first = normalize(record.clone(), &[&metadata])?;
        let second = normalize(record, &[&metadata])?;
        assert_eq!(first, second);
        let first_summary = first.summary();
        let first_bytes = serde_json::to_vec(&first_summary)?;
        assert_eq!(first_bytes, serde_json::to_vec(&second.summary())?);
        assert_eq!(first_summary.original_sample_bits_sha256.len(), 64);
        assert_eq!(first_summary.metadata_source_url_sha256.len(), 64);
        let summary_text = std::str::from_utf8(&first_bytes)?;
        assert!(!summary_text.contains("\"values\""));
        assert!(!summary_text.contains("normalization_factor"));
        assert!(!summary_text.contains("numerators"));
        assert!(!summary_text.contains("\"zeros\":"));
        assert!(!summary_text.contains("\"poles\":"));
        assert!(!summary_text.contains("https://metadata.invalid/fdsnws/station/1/query"));
        Ok(())
    }

    fn v4_frame(sequence: u64, payload: &[u8]) -> Result<Vec<u8>, Box<dyn Error>> {
        v4_frame_with_station(sequence, b"XF_DIF01", payload)
    }

    fn v4_frame_with_station(
        sequence: u64,
        station: &[u8],
        payload: &[u8],
    ) -> Result<Vec<u8>, Box<dyn Error>> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"SE");
        bytes.push(b'3');
        bytes.push(b'D');
        bytes.extend_from_slice(&u32::try_from(payload.len())?.to_le_bytes());
        bytes.extend_from_slice(&sequence.to_le_bytes());
        bytes.push(u8::try_from(station.len())?);
        bytes.extend_from_slice(station);
        bytes.extend_from_slice(payload);
        Ok(bytes)
    }

    fn verify_raw(raw: RawTransportRecord) -> Result<Vec<VerifiedCapture>, Box<dyn Error>> {
        let temporary = TempDir::new()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(temporary.path())?);
        CaptureWriter::new(storage.clone()).capture(&raw)?;
        Ok(verify_capture_directory(storage.as_ref())?)
    }

    #[test]
    fn verified_capture_reaches_the_public_normalization_path() -> Result<(), Box<dyn Error>> {
        let admitted = miniseed("XF", vec![2_000, -4_000, 0, 1_000], 100.0)?;
        let frame = v4_frame(42, admitted.raw_record())?;
        let raw = RawTransportRecord::new(raw_metadata()?, frame)?;
        let verified = verify_raw(raw)?;
        let metadata = matching_snapshot("M/S", "COUNTS", "2000", true)?;

        let normalized = normalize_verified_seedlink_capture(
            verified.first().ok_or("missing verified capture")?,
            SeedLinkProtocol::V4,
            &[&metadata],
        )?;
        let pinned = normalize_verified_seedlink_capture_with_snapshot(
            verified.first().ok_or("missing verified capture")?,
            SeedLinkProtocol::V4,
            &metadata,
        )?;
        assert_eq!(pinned.summary(), normalized.summary());

        let metadata_provenance = metadata.provenance();
        let metadata_retrieved_at = metadata_provenance.retrieved_at();
        let mut registry =
            crate::LiveStationXmlRegistry::new(crate::LiveStationXmlRegistryConfig::new(
                metadata_provenance.provider().clone(),
                metadata_provenance.endpoint().clone(),
                metadata_provenance.source_url(),
                vec![
                    metadata
                        .catalog()
                        .epochs()
                        .first()
                        .ok_or("metadata catalog is empty")?
                        .source()
                        .clone(),
                ],
                DurationNanos::from_nanos(10),
                DurationNanos::from_nanos(100),
                2,
                metadata.raw_document().len(),
            )?);
        registry.apply_candidate(
            metadata,
            crate::ClockReading {
                utc: metadata_retrieved_at,
                monotonic: MonotonicTimestamp::from_nanos(500),
            },
            crate::ClockReading {
                utc: metadata_retrieved_at,
                monotonic: MonotonicTimestamp::from_nanos(501),
            },
        )?;
        let crate::LiveStationXmlPinOutcome::Available(live_pin) =
            registry.pin(crate::ClockReading {
                utc: metadata_retrieved_at,
                monotonic: MonotonicTimestamp::from_nanos(502),
            })?
        else {
            return Err("live metadata pin is unavailable".into());
        };
        let pinned_live = live_pin.normalize_verified_capture(
            verified.first().ok_or("missing verified capture")?,
            SeedLinkProtocol::V4,
        )?;
        assert_eq!(pinned_live.summary(), normalized.summary());
        assert_eq!(
            normalized.input_payload_sha256(),
            verified[0].receipt().payload_sha256
        );
        assert_eq!(normalized.original_samples(), admitted.samples());
        assert!(matches!(
            normalized.physical(),
            PhysicalSampleState::Available(_)
        ));
        Ok(())
    }

    #[test]
    fn authored_surface_and_borehole_locations_keep_pinned_placement_and_response_epochs()
    -> Result<(), Box<dyn Error>> {
        use eew_ingest::{
            FrameLimits, SeedLinkEndpoint, SeedLinkSessionConfig, SeedLinkStationKey,
            SeedLinkStationSubscription, SeedLinkTransportSecurity,
        };
        use std::time::Duration;

        let response_xml = response("2000", "M/S", "COUNTS", true);
        let surface_xml = String::from_utf8(stationxml_document(
            "XF",
            "2026-08-14T01:02:03.4Z",
            None,
            "100",
            &response_xml,
        ))?
        .replace("<Depth>1.0</Depth>", "<Depth>0.0</Depth>");
        let borehole_epoch = |times: &str, response_xml: &str| {
            format!(
                r#"<Channel code="HHZ" locationCode="10" {times}>
                <Latitude>48.0</Latitude><Longitude>2.0</Longitude>
                <Elevation>100.0</Elevation><Depth>133.5</Depth>
                <Azimuth>27.5</Azimuth><Dip>-85.0</Dip><SampleRate>100</SampleRate>
                {response_xml}
               </Channel>"#
            )
        };
        let first_borehole = borehole_epoch(
            r#"startDate="2026-08-14T01:02:03.4Z" endDate="2026-08-14T01:02:03.44Z""#,
            &response("1200", "M/S", "COUNTS", true),
        );
        let second_borehole = borehole_epoch(r#"startDate="2026-08-14T01:02:03.44Z""#, "");
        let xml = surface_xml.replace(
            "</Station>",
            &format!("{first_borehole}{second_borehole}</Station>"),
        );
        let snapshot = admit_test_snapshot(xml.as_bytes())?;
        assert_eq!(snapshot.raw_document(), xml.as_bytes());
        assert_eq!(
            snapshot.raw_sha256(),
            ContentHash::from_bytes(Sha256::digest(xml.as_bytes()).into())
        );

        let key = SeedLinkStationKey::new("XF", "DIF01")?;
        let session = SeedLinkSessionConfig::new(
            SeedLinkEndpoint::new("waveform.invalid", 18000, SeedLinkTransportSecurity::Tls)?,
            SeedLinkProtocol::V4,
            vec![SeedLinkStationSubscription::new(
                key.clone(),
                vec!["00_H_H_Z.3D".to_owned(), "10_H_H_Z.3D".to_owned()],
            )?],
            Some("authored-borehole-control/1".to_owned()),
            Duration::from_secs(1),
            Duration::from_secs(1),
            FrameLimits::default(),
        )?;
        let mut ingress = crate::SeedLinkIngressConnection::new(
            ProviderId::new("waveform-provider")?,
            EndpointId::new("seedlink4+tls://waveform.invalid:18000")?,
            session,
        )?;
        let counts = vec![1_200, -2_400, 0, 600];
        let mut results = Vec::new();
        for (sequence, location, nanos) in [
            (42, "00", 400_000_000),
            (43, "10", 400_000_000),
            (44, "10", 440_000_000),
        ] {
            let admitted = miniseed_at("XF", location, nanos, counts.clone(), 100.0)?;
            let source = format!("SEEDLINK:XF_DIF01:{location}_H_H_Z.3D");
            let wire = v4_frame(sequence, admitted.raw_record())?;
            let raw = RawTransportRecord::new(
                raw_metadata_with_subscription(sequence, &source)?,
                wire.clone(),
            )?;
            let captures = verify_raw(raw)?;
            let capture = captures.first().ok_or("verified authored capture")?;
            assert_eq!(capture.record().payload(), wire);
            let admitted_record = ingress.admit_verified(capture, &[&snapshot])?;
            assert_eq!(admitted_record.station, key);
            assert_eq!(ingress.resume().cursor(&key), Some(sequence));
            let record = admitted_record.record;
            assert_eq!(record.capture(), Some(capture.receipt()));
            assert_eq!(
                record.admitted_miniseed().raw_record(),
                admitted.raw_record()
            );
            assert_eq!(record.original_samples(), admitted.samples());
            assert_eq!(
                record.metadata().snapshot().raw_sha256(),
                snapshot.raw_sha256()
            );
            assert_eq!(
                record.metadata().epoch().source().canonical(),
                format!("FDSN:XF_DIF01_{location}_H_H_Z")
            );
            assert!(!record.summary().warning_capability);
            results.push(record);
        }

        let surface = results[0].metadata().epoch();
        let borehole = results[1].metadata().epoch();
        let successor = results[2].metadata().epoch();
        assert_eq!(surface.depth_meters().to_bits(), 0.0_f64.to_bits());
        assert_eq!(surface.azimuth_degrees().to_bits(), 0.0_f64.to_bits());
        assert_eq!(surface.dip_degrees().to_bits(), (-90.0_f64).to_bits());
        for epoch in [borehole, successor] {
            assert_eq!(epoch.depth_meters().to_bits(), 133.5_f64.to_bits());
            assert_eq!(epoch.elevation_meters().to_bits(), 100.0_f64.to_bits());
            assert_eq!(epoch.azimuth_degrees().to_bits(), 27.5_f64.to_bits());
            assert_eq!(epoch.dip_degrees().to_bits(), (-85.0_f64).to_bits());
        }
        assert_ne!(surface.epoch_sha256(), borehole.epoch_sha256());
        assert_ne!(borehole.epoch_sha256(), successor.epoch_sha256());
        assert_eq!(borehole.end_utc(), Some(successor.start_utc()));
        assert_eq!(
            results[1]
                .admitted_miniseed()
                .expected_next_sample_time_utc(),
            results[2].admitted_miniseed().start_time_utc()
        );
        assert!(borehole.response_sha256().is_some());
        assert_ne!(surface.response_sha256(), borehole.response_sha256());
        assert!(matches!(
            results[1].physical(),
            PhysicalSampleState::Available(_)
        ));
        assert!(successor.response_sha256().is_none());
        assert!(results[2].summary().response_sha256.is_none());
        assert!(successor.sensor_model().is_none());
        assert!(matches!(
            results[2].physical(),
            PhysicalSampleState::Unavailable {
                reason: NonPhysicalReason::UnsupportedCalibration { issues },
            } if issues == &[StationXmlSupportIssue::MissingResponse]
        ));
        Ok(())
    }

    #[test]
    fn authored_ocean_bottom_declaration_stays_with_the_pinned_stationxml_source()
    -> Result<(), Box<dyn Error>> {
        let response_xml = response("2000", "M/S", "COUNTS", true);
        let unmarked = String::from_utf8(stationxml_document(
            "XF",
            "2026-08-14T01:02:03.4Z",
            None,
            "100",
            &response_xml,
        ))?
        .replace(
            "<Elevation>100.0</Elevation>",
            "<Elevation>-2840.0</Elevation>",
        )
        .replace("<Depth>1.0</Depth>", "<Depth>0.4</Depth>");
        // The description is an authored declaration, separate from coordinates
        // and equipment. The typed epoch has no installation class.
        let declaration = "<Description>Authored ocean-bottom installation</Description>";
        let declared = unmarked.replace(
            "startDate=\"2026-08-14T01:02:03.4Z\">",
            &format!("startDate=\"2026-08-14T01:02:03.4Z\">{declaration}"),
        );
        assert_ne!(unmarked, declared);
        let uncalibrated = declared.replace(&response_xml, "");
        let directory = TempDir::new()?;
        let store = crate::FilesystemStationXmlStore::new(
            directory.path(),
            crate::StationXmlStoreLimits::new(StationXmlLimits::default(), 3, 1)?,
        )?;
        let admitted = miniseed("XF", vec![2_000, -4_000, 0, 1_000], 100.0)?;
        let raw = RawTransportRecord::new(raw_metadata()?, v4_frame(42, admitted.raw_record())?)?;
        let captures = verify_raw(raw)?;
        let capture = captures.first().ok_or("missing verified capture")?;
        let [without_placement, with_placement, without_response] = [
            (unmarked.as_str(), false, true),
            (declared.as_str(), true, true),
            (uncalibrated.as_str(), true, false),
        ]
        .map(|(xml, placement, calibrated)| {
            let snapshot = admit_test_snapshot(xml.as_bytes())?;
            store.persist_snapshot(&snapshot)?;
            let pinned = store.load_snapshot(snapshot.raw_sha256())?;
            let record = normalize_verified_seedlink_capture_with_snapshot(
                capture,
                SeedLinkProtocol::V4,
                pinned.snapshot(),
            )?;
            let verified = store.load_snapshot(record.metadata().snapshot().raw_sha256())?;
            assert_eq!(verified.snapshot().raw_document(), xml.as_bytes());
            assert_eq!(
                verified
                    .snapshot()
                    .raw_document()
                    .windows(declaration.len())
                    .any(|window| window == declaration.as_bytes()),
                placement
            );
            let epoch = record.metadata().epoch();
            assert_eq!(epoch.source().canonical(), "FDSN:XF_DIF01_00_H_H_Z");
            assert_eq!(epoch.elevation_meters().to_bits(), (-2840.0_f64).to_bits());
            assert_eq!(epoch.depth_meters().to_bits(), 0.4_f64.to_bits());
            assert!(epoch.sensor_model().is_none());
            assert_eq!(epoch.response_sha256().is_some(), calibrated);
            assert_eq!(record.capture(), Some(capture.receipt()));
            assert_eq!(
                record.admitted_miniseed().raw_record(),
                admitted.raw_record()
            );
            assert_eq!(record.original_samples(), admitted.samples());
            assert!(!record.summary().warning_capability);
            Ok::<_, Box<dyn Error>>(record)
        });
        let without_placement = without_placement?;
        let with_placement = with_placement?;
        let without_response = without_response?;
        assert_ne!(
            without_placement.metadata().epoch().epoch_sha256(),
            with_placement.metadata().epoch().epoch_sha256()
        );
        for record in [&without_placement, &with_placement] {
            let PhysicalSampleState::Available(physical) = record.physical() else {
                return Err("authored response was not available".into());
            };
            assert_eq!(physical.unit(), PhysicalUnit::MetresPerSecond);
            assert_eq!(physical.values(), &[1.0, -2.0, 0.0, 0.5]);
        }
        assert!(matches!(
            without_response.physical(),
            PhysicalSampleState::Unavailable {
                reason: NonPhysicalReason::UnsupportedCalibration { issues },
            } if issues == &[StationXmlSupportIssue::MissingResponse]
        ));
        Ok(())
    }

    #[test]
    fn verified_capture_identity_disagreements_fail_before_metadata_join()
    -> Result<(), Box<dyn Error>> {
        let admitted = miniseed("XF", vec![2_000, -4_000, 0, 1_000], 100.0)?;
        let metadata = matching_snapshot("M/S", "COUNTS", "2000", true)?;

        let sequence_mismatch = verify_raw(RawTransportRecord::new(
            raw_metadata_with_sequence(41)?,
            v4_frame(42, admitted.raw_record())?,
        )?)?;
        assert!(matches!(
            normalize_verified_seedlink_capture(
                &sequence_mismatch[0],
                SeedLinkProtocol::V4,
                &[&metadata]
            ),
            Err(NormalizationError::TransportSequenceMismatch { .. })
        ));

        let subscription_mismatch = verify_raw(RawTransportRecord::new(
            raw_metadata_with_subscription(42, "SEEDLINK:ZZ_OTHER:00HH?.D")?,
            v4_frame(42, admitted.raw_record())?,
        )?)?;
        assert!(matches!(
            normalize_verified_seedlink_capture(
                &subscription_mismatch[0],
                SeedLinkProtocol::V4,
                &[&metadata]
            ),
            Err(NormalizationError::TransportSubscriptionMismatch { .. })
        ));

        let station_mismatch = verify_raw(RawTransportRecord::new(
            raw_metadata()?,
            v4_frame_with_station(42, b"ZZ_OTHER", admitted.raw_record())?,
        )?)?;
        assert!(matches!(
            normalize_verified_seedlink_capture(
                &station_mismatch[0],
                SeedLinkProtocol::V4,
                &[&metadata]
            ),
            Err(NormalizationError::TransportStationMismatch { .. })
        ));
        Ok(())
    }
}
