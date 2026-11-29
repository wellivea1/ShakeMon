use std::{
    collections::BTreeSet,
    io::{self, Write},
    panic::{AssertUnwindSafe, catch_unwind},
};

use eew_domain::{
    ContentHash, EndpointId, MetadataEpochTimestamp, ProviderId, ServerReceiptTimestamp,
    SourceIdentity, TransportSessionId, UtcTimestamp,
};
use quick_xml::{
    Reader,
    events::{BytesStart, Event},
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use stationxml_rs::UtcDateTime;
use stationxml_rs::{
    Channel, Fdsn, Inventory, Response, ResponseStage, Station, StationXmlFormat, Units,
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::StationXmlError;

const STATIONXML_NAMESPACE: &str = "http://www.fdsn.org/xml/station/1";
/// FDSN StationXML schema versions this project admits.
///
/// 1.2 is the current schema, but 1.1 remains the version most operators
/// publish: every SCEDC `FDSNstationXML/CI` document observed on 2026-08-17
/// declares `schemaVersion="1.1"`. Accepting only 1.2 rejected the real
/// metadata for every station in the corpus, which made response correction,
/// units, and orientation unreachable on real records.
///
/// The two schemas share the Network/Station/Channel/Response structure this
/// project reads. Fields 1.2 adds are not required here, and every field that
/// is required is validated on the parsed document rather than assumed from the
/// declared version.
const SUPPORTED_STATIONXML_SCHEMA_VERSIONS: [&str; 2] = ["1.1", "1.2"];
const PARSER_IDENTITY: &str = "stationxml-rs/0.2.4+eew-preflight/2";
const PROVIDER_PARSER_IDENTITY: &str = "stationxml-rs/0.2.4+eew-preflight/3";
const COUNT_UNIT_PARSER_IDENTITY: &str = "stationxml-rs/0.2.4+eew-preflight/4";
const EARTHSCOPE_PARSER_IDENTITY: &str = "stationxml-rs/0.2.4+eew-preflight/5";
const ASCII_LATIN1_PARSER_IDENTITY: &str = "stationxml-rs/0.2.4+eew-preflight/6";
const ASCII_LATIN1_REQUIRED: &str = "non-ASCII bytes in ISO-8859-1 XML";
const IRIS_NAMESPACE: &str = "http://www.fdsn.org/xml/station/1/iris";

/// Versioned admission semantics; released v2 parsing remains available.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum StationXmlAdmissionProfile {
    #[default]
    LegacyV2,
    /// ASCII-compatible bytes, FDSN UTC for zone-free date-times, exact wide epochs.
    ProviderV3,
    /// Provider v3 conventions plus explicit count/COUNTS spelling normalization.
    ProviderV4,
    /// Provider v4 conventions plus the EarthScope station network annotation.
    ProviderV5,
    /// Provider v5 conventions plus ISO-8859-1 declarations on 7-bit originals.
    ProviderAsciiLatin1V6,
}

impl StationXmlAdmissionProfile {
    #[must_use]
    pub const fn parser_identity(self) -> &'static str {
        match self {
            Self::LegacyV2 => PARSER_IDENTITY,
            Self::ProviderV3 => PROVIDER_PARSER_IDENTITY,
            Self::ProviderV4 => COUNT_UNIT_PARSER_IDENTITY,
            Self::ProviderV5 => EARTHSCOPE_PARSER_IDENTITY,
            Self::ProviderAsciiLatin1V6 => ASCII_LATIN1_PARSER_IDENTITY,
        }
    }
    pub fn from_parser_identity(value: &str) -> Result<Self, StationXmlError> {
        match value {
            PARSER_IDENTITY => Ok(Self::LegacyV2),
            PROVIDER_PARSER_IDENTITY => Ok(Self::ProviderV3),
            COUNT_UNIT_PARSER_IDENTITY => Ok(Self::ProviderV4),
            EARTHSCOPE_PARSER_IDENTITY => Ok(Self::ProviderV5),
            ASCII_LATIN1_PARSER_IDENTITY => Ok(Self::ProviderAsciiLatin1V6),
            _ => Err(StationXmlError::InvalidMetadata {
                field: "parser_identity",
                reason: "unsupported StationXML admission identity",
            }),
        }
    }

    const fn supports_iris_annotation(self) -> bool {
        matches!(self, Self::ProviderV5 | Self::ProviderAsciiLatin1V6)
    }
}

/// Observed conventions carried with new admission results; no bytes are rewritten.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub struct StationXmlAdmissionConventions {
    pub ascii_declaration: bool,
    pub timezone_free_utc_values: usize,
    /// The original ISO-8859-1 declaration was accepted on entirely ASCII bytes.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub ascii_latin1_declaration: bool,
}
/// Stable schema for the project-owned response model retained after parsing.
pub const ADMITTED_INSTRUMENT_RESPONSE_SCHEMA: &str = "eew.stationxml.instrument-response/1";
const MAX_SOURCE_URL_BYTES: usize = 2048;
const MAX_ATTRIBUTE_COUNT: usize = 64;
const MAX_ATTRIBUTE_VALUE_BYTES: usize = 4096;
const MAX_ELEMENT_NAME_BYTES: usize = 128;
const MAX_TEXT_NODE_BYTES: usize = 65_536;

/// Largest StationXML document ceiling accepted by [`StationXmlLimits::new`].
///
/// Repository application paths currently select the smaller
/// [`StationXmlLimitConfig::default`] ceiling. This constant exposes the
/// separately configurable compiled maximum so policy and evidence tooling can
/// prevent a smaller-limit verdict from being inherited by it.
pub const HARD_MAX_STATIONXML_DOCUMENT_BYTES: usize = 64 * 1024 * 1024;
const HARD_MAX_NETWORKS: usize = 65_536;
const HARD_MAX_STATIONS: usize = 1_000_000;
const HARD_MAX_CHANNELS: usize = 4_000_000;
const HARD_MAX_RESPONSE_STAGES: usize = 16_000_000;
const HARD_MAX_RESPONSE_VALUES: usize = 32_000_000;
const HARD_MAX_ELEMENTS: usize = 64_000_000;
const HARD_MAX_DEPTH: usize = 256;

/// Public limit input; conversion rejects zero, incoherent, or excessively
/// broad configurations before parsing.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct StationXmlLimitConfig {
    pub max_document_bytes: usize,
    pub max_networks: usize,
    pub max_stations: usize,
    pub max_channels: usize,
    pub max_response_stages: usize,
    pub max_response_values: usize,
    pub max_elements: usize,
    pub max_depth: usize,
}

impl Default for StationXmlLimitConfig {
    fn default() -> Self {
        Self {
            max_document_bytes: 16 * 1024 * 1024,
            max_networks: 4096,
            max_stations: 100_000,
            max_channels: 250_000,
            max_response_stages: 1_000_000,
            max_response_values: 4_000_000,
            max_elements: 8_000_000,
            max_depth: 128,
        }
    }
}

/// Validated XML and scientific-object bounds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StationXmlLimits(StationXmlLimitConfig);

impl StationXmlLimits {
    pub fn new(config: StationXmlLimitConfig) -> Result<Self, StationXmlError> {
        let values = [
            (
                config.max_document_bytes,
                HARD_MAX_STATIONXML_DOCUMENT_BYTES,
            ),
            (config.max_networks, HARD_MAX_NETWORKS),
            (config.max_stations, HARD_MAX_STATIONS),
            (config.max_channels, HARD_MAX_CHANNELS),
            (config.max_response_stages, HARD_MAX_RESPONSE_STAGES),
            (config.max_response_values, HARD_MAX_RESPONSE_VALUES),
            (config.max_elements, HARD_MAX_ELEMENTS),
            (config.max_depth, HARD_MAX_DEPTH),
        ];
        if values
            .iter()
            .any(|(actual, maximum)| *actual == 0 || actual > maximum)
        {
            return Err(StationXmlError::InvalidLimits {
                reason: "every bound must be non-zero and within the compiled hard maximum",
            });
        }
        let structural_minimum = config
            .max_networks
            .checked_add(config.max_stations)
            .and_then(|value| value.checked_add(config.max_channels))
            .ok_or(StationXmlError::InvalidLimits {
                reason: "structural limit arithmetic overflowed",
            })?;
        if config.max_elements < structural_minimum {
            return Err(StationXmlError::InvalidLimits {
                reason: "element bound is smaller than network, station, and channel bounds",
            });
        }
        Ok(Self(config))
    }

    #[must_use]
    pub fn conservative() -> Self {
        Self(StationXmlLimitConfig::default())
    }

    #[must_use]
    pub const fn config(self) -> StationXmlLimitConfig {
        self.0
    }
}

impl Default for StationXmlLimits {
    fn default() -> Self {
        Self::conservative()
    }
}

/// Retrieval and trust provenance retained separately from document content.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct StationXmlSnapshotProvenance {
    provider: ProviderId,
    endpoint: EndpointId,
    session: TransportSessionId,
    retrieved_at: ServerReceiptTimestamp,
    source_url: String,
    parser_identity: &'static str,
}

impl StationXmlSnapshotProvenance {
    #[must_use]
    pub fn with_admission_profile(mut self, profile: StationXmlAdmissionProfile) -> Self {
        self.parser_identity = profile.parser_identity();
        self
    }

    pub fn new(
        provider: ProviderId,
        endpoint: EndpointId,
        session: TransportSessionId,
        retrieved_at: ServerReceiptTimestamp,
        source_url: impl Into<String>,
    ) -> Result<Self, StationXmlError> {
        let source_url = source_url.into();
        validate_source_url(&source_url)?;
        Ok(Self {
            provider,
            endpoint,
            session,
            retrieved_at,
            source_url,
            parser_identity: PARSER_IDENTITY,
        })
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

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub struct StationXmlCounts {
    pub networks: usize,
    pub stations: usize,
    pub channels: usize,
    pub response_stages: usize,
    pub response_values: usize,
    pub elements: usize,
}

/// Why a channel present in the document is not admitted to the
/// detector-input epoch catalog.
///
/// A channel that fails eligibility is still counted in the document totals.
/// Dropping it from the counts as well would make a document look smaller than
/// it is and hide how much of a network is unusable.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelExclusionReason {
    /// The declared types contain no waveform type.
    ExcludedNonWaveformType,
    /// Azimuth or dip is absent, so the channel cannot be oriented.
    ExcludedMissingOrientation,
    /// The sample rate is absent.
    ExcludedMissingSampleRate,
    /// The channel epoch bounds are absent or unusable.
    ExcludedMissingEpoch,
    /// The response is present but invalid.
    ExcludedInvalidResponse,
    /// The response units are outside the supported family.
    ExcludedUnsupportedUnits,
    /// The channel identity is ambiguous or malformed.
    ExcludedAmbiguousIdentity,
}

/// One channel retained in the document counts but kept out of the catalog.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ExcludedChannel {
    /// Provider-visible channel label.
    pub label: String,
    /// Why the channel was excluded.
    pub reason: ChannelExclusionReason,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StationXmlSupportIssue {
    MissingResponse,
    MissingSensitivity,
    UnsupportedInputUnits,
    OutputUnitsAreNotCounts,
    MissingStageUnits,
    ResponseUnitChainMismatch,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "level", content = "issues", rename_all = "snake_case")]
pub enum CalibrationSupport {
    CompleteResponse,
    SensitivityOnly,
    Unsupported(Vec<StationXmlSupportIssue>),
}

/// Transfer-function family retained for one validated response stage.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResponseTransferFunctionKind {
    GainOnly,
    PolesZeros,
    Coefficients,
    Fir,
}

/// Project-owned representation of the StationXML poles-and-zeros convention.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResponsePoleZeroTransferFunction {
    LaplaceRadiansPerSecond,
    LaplaceHertz,
    DigitalZTransform,
}

/// Project-owned representation of the StationXML coefficients convention.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResponseCoefficientTransferFunction {
    AnalogRadiansPerSecond,
    AnalogHertz,
    Digital,
}

/// Project-owned representation of the StationXML FIR symmetry declaration.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResponseFirSymmetry {
    None,
    Even,
    Odd,
}

/// One retained complex pole or zero with its stage-local source identifier.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct AdmittedPoleZero {
    number: u32,
    real: f64,
    imaginary: f64,
}

impl AdmittedPoleZero {
    #[must_use]
    pub const fn number(self) -> u32 {
        self.number
    }

    #[must_use]
    pub const fn real(self) -> f64 {
        self.real
    }

    #[must_use]
    pub const fn imaginary(self) -> f64 {
        self.imaginary
    }
}

/// Validated transfer-function parameters retained without parser-owned types.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AdmittedResponseTransferFunction {
    GainOnly,
    PolesZeros {
        transfer_function_type: ResponsePoleZeroTransferFunction,
        normalization_factor: f64,
        normalization_frequency_hz: f64,
        zeros: Vec<AdmittedPoleZero>,
        poles: Vec<AdmittedPoleZero>,
    },
    Coefficients {
        transfer_function_type: ResponseCoefficientTransferFunction,
        numerators: Vec<f64>,
        denominators: Vec<f64>,
    },
    Fir {
        symmetry: ResponseFirSymmetry,
        numerator_coefficients: Vec<f64>,
    },
}

impl AdmittedResponseTransferFunction {
    #[must_use]
    pub const fn kind(&self) -> ResponseTransferFunctionKind {
        match self {
            Self::GainOnly => ResponseTransferFunctionKind::GainOnly,
            Self::PolesZeros { .. } => ResponseTransferFunctionKind::PolesZeros,
            Self::Coefficients { .. } => ResponseTransferFunctionKind::Coefficients,
            Self::Fir { .. } => ResponseTransferFunctionKind::Fir,
        }
    }
}

/// Optional gain declared for one response stage.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct AdmittedResponseStageGain {
    value: f64,
    frequency_hz: f64,
}

impl AdmittedResponseStageGain {
    #[must_use]
    pub const fn value(self) -> f64 {
        self.value
    }

    #[must_use]
    pub const fn frequency_hz(self) -> f64 {
        self.frequency_hz
    }
}

/// Optional decimation declaration retained for one response stage.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct AdmittedResponseDecimation {
    input_sample_rate_hz: f64,
    factor: u32,
    offset: u32,
    delay_seconds: f64,
    correction_seconds: f64,
}

impl AdmittedResponseDecimation {
    #[must_use]
    pub const fn input_sample_rate_hz(self) -> f64 {
        self.input_sample_rate_hz
    }

    #[must_use]
    pub const fn factor(self) -> u32 {
        self.factor
    }

    #[must_use]
    pub const fn offset(self) -> u32 {
        self.offset
    }

    #[must_use]
    pub const fn delay_seconds(self) -> f64 {
        self.delay_seconds
    }

    #[must_use]
    pub const fn correction_seconds(self) -> f64 {
        self.correction_seconds
    }
}

/// One validated response stage in exact stage-number order.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AdmittedResponseStage {
    number: u32,
    decoded_stage_sha256: ContentHash,
    input_units: Option<String>,
    output_units: Option<String>,
    stage_gain: Option<AdmittedResponseStageGain>,
    transfer_function: AdmittedResponseTransferFunction,
    decimation: Option<AdmittedResponseDecimation>,
}

impl AdmittedResponseStage {
    #[must_use]
    pub const fn number(&self) -> u32 {
        self.number
    }

    #[must_use]
    pub const fn decoded_stage_sha256(&self) -> ContentHash {
        self.decoded_stage_sha256
    }

    #[must_use]
    pub fn input_units(&self) -> Option<&str> {
        self.input_units.as_deref()
    }

    #[must_use]
    pub fn output_units(&self) -> Option<&str> {
        self.output_units.as_deref()
    }

    #[must_use]
    pub const fn stage_gain(&self) -> Option<AdmittedResponseStageGain> {
        self.stage_gain
    }

    #[must_use]
    pub const fn transfer_function(&self) -> &AdmittedResponseTransferFunction {
        &self.transfer_function
    }

    #[must_use]
    pub const fn decimation(&self) -> Option<AdmittedResponseDecimation> {
        self.decimation
    }
}

/// Instrument sensitivity retained as part of the response model.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AdmittedInstrumentSensitivity {
    value: f64,
    frequency_hz: f64,
    input_units: Option<String>,
    output_units: Option<String>,
}

impl AdmittedInstrumentSensitivity {
    #[must_use]
    pub const fn value(&self) -> f64 {
        self.value
    }

    #[must_use]
    pub const fn frequency_hz(&self) -> f64 {
        self.frequency_hz
    }

    #[must_use]
    pub fn input_units(&self) -> Option<&str> {
        self.input_units.as_deref()
    }

    #[must_use]
    pub fn output_units(&self) -> Option<&str> {
        self.output_units.as_deref()
    }
}

/// Bounded project-owned response model tied to exact source and parser lineage.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AdmittedInstrumentResponse {
    schema_version: &'static str,
    parser_identity: &'static str,
    snapshot_sha256: ContentHash,
    decoded_response_sha256: ContentHash,
    retained_model_sha256: ContentHash,
    sensitivity: Option<AdmittedInstrumentSensitivity>,
    stages: Vec<AdmittedResponseStage>,
}

impl AdmittedInstrumentResponse {
    #[must_use]
    pub const fn schema_version(&self) -> &'static str {
        self.schema_version
    }

    #[must_use]
    pub const fn parser_identity(&self) -> &'static str {
        self.parser_identity
    }

    #[must_use]
    pub const fn snapshot_sha256(&self) -> ContentHash {
        self.snapshot_sha256
    }

    #[must_use]
    pub const fn decoded_response_sha256(&self) -> ContentHash {
        self.decoded_response_sha256
    }

    #[must_use]
    pub const fn retained_model_sha256(&self) -> ContentHash {
        self.retained_model_sha256
    }

    #[must_use]
    pub const fn sensitivity(&self) -> Option<&AdmittedInstrumentSensitivity> {
        self.sensitivity.as_ref()
    }

    #[must_use]
    pub fn stages(&self) -> &[AdmittedResponseStage] {
        &self.stages
    }
}

/// One non-overlapping channel metadata epoch tied to an exact snapshot hash.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AdmittedChannelEpoch {
    source: SourceIdentity,
    start_utc: MetadataEpochTimestamp,
    end_utc: Option<MetadataEpochTimestamp>,
    snapshot_sha256: ContentHash,
    epoch_sha256: ContentHash,
    response_sha256: Option<ContentHash>,
    instrument_response: Option<AdmittedInstrumentResponse>,
    latitude_degrees: f64,
    longitude_degrees: f64,
    elevation_meters: f64,
    depth_meters: f64,
    azimuth_degrees: f64,
    dip_degrees: f64,
    sample_rate_hz: f64,
    sensitivity_value: Option<f64>,
    sensitivity_frequency_hz: Option<f64>,
    input_units: Option<String>,
    output_units: Option<String>,
    response_stage_count: usize,
    calibration_support: CalibrationSupport,
    sensor_model: Option<String>,
    sensor_serial_number: Option<String>,
    data_logger_model: Option<String>,
    data_logger_serial_number: Option<String>,
}

impl AdmittedChannelEpoch {
    #[must_use]
    pub const fn source(&self) -> &SourceIdentity {
        &self.source
    }

    #[must_use]
    pub const fn start_utc(&self) -> MetadataEpochTimestamp {
        self.start_utc
    }

    #[must_use]
    pub const fn end_utc(&self) -> Option<MetadataEpochTimestamp> {
        self.end_utc
    }

    #[must_use]
    pub const fn snapshot_sha256(&self) -> ContentHash {
        self.snapshot_sha256
    }

    #[must_use]
    pub const fn epoch_sha256(&self) -> ContentHash {
        self.epoch_sha256
    }

    #[must_use]
    pub const fn response_sha256(&self) -> Option<ContentHash> {
        self.response_sha256
    }

    #[must_use]
    pub const fn instrument_response(&self) -> Option<&AdmittedInstrumentResponse> {
        self.instrument_response.as_ref()
    }

    #[must_use]
    pub const fn sample_rate_hz(&self) -> f64 {
        self.sample_rate_hz
    }

    #[must_use]
    pub const fn latitude_degrees(&self) -> f64 {
        self.latitude_degrees
    }

    #[must_use]
    pub const fn longitude_degrees(&self) -> f64 {
        self.longitude_degrees
    }

    #[must_use]
    pub const fn elevation_meters(&self) -> f64 {
        self.elevation_meters
    }

    #[must_use]
    pub const fn depth_meters(&self) -> f64 {
        self.depth_meters
    }

    #[must_use]
    pub const fn azimuth_degrees(&self) -> f64 {
        self.azimuth_degrees
    }

    #[must_use]
    pub const fn dip_degrees(&self) -> f64 {
        self.dip_degrees
    }

    #[must_use]
    pub const fn sensitivity_value(&self) -> Option<f64> {
        self.sensitivity_value
    }

    #[must_use]
    pub const fn sensitivity_frequency_hz(&self) -> Option<f64> {
        self.sensitivity_frequency_hz
    }

    #[must_use]
    pub fn input_units(&self) -> Option<&str> {
        self.input_units.as_deref()
    }

    #[must_use]
    pub fn output_units(&self) -> Option<&str> {
        self.output_units.as_deref()
    }

    #[must_use]
    pub const fn response_stage_count(&self) -> usize {
        self.response_stage_count
    }

    #[must_use]
    pub const fn calibration_support(&self) -> &CalibrationSupport {
        &self.calibration_support
    }

    #[must_use]
    pub fn sensor_model(&self) -> Option<&str> {
        self.sensor_model.as_deref()
    }

    #[must_use]
    pub fn sensor_serial_number(&self) -> Option<&str> {
        self.sensor_serial_number.as_deref()
    }

    #[must_use]
    pub fn data_logger_model(&self) -> Option<&str> {
        self.data_logger_model.as_deref()
    }

    #[must_use]
    pub fn data_logger_serial_number(&self) -> Option<&str> {
        self.data_logger_serial_number.as_deref()
    }
}

/// Sorted non-overlapping epoch index with start-inclusive/end-exclusive lookup.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct ChannelEpochCatalog {
    epochs: Vec<AdmittedChannelEpoch>,
}

impl ChannelEpochCatalog {
    #[must_use]
    pub fn epochs(&self) -> &[AdmittedChannelEpoch] {
        &self.epochs
    }

    /// Returns the exact sorted epoch slice for one canonical source identity.
    ///
    /// The slice can be empty. Epochs within it are already validated as
    /// non-overlapping and start-time ordered.
    #[must_use]
    pub fn epochs_for_source(&self, canonical_source: &str) -> &[AdmittedChannelEpoch] {
        let start = self
            .epochs
            .partition_point(|epoch| epoch.source.canonical() < canonical_source);
        let length = self.epochs[start..]
            .partition_point(|epoch| epoch.source.canonical() == canonical_source);
        &self.epochs[start..start + length]
    }

    #[must_use]
    pub fn resolve(
        &self,
        canonical_source: &str,
        at: UtcTimestamp,
    ) -> Option<&AdmittedChannelEpoch> {
        self.epochs_for_source(canonical_source)
            .iter()
            .find(|epoch| epoch.start_utc <= at && epoch.end_utc.is_none_or(|end| at < end))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AdmittedStationXmlSnapshot {
    raw_document: Box<[u8]>,
    raw_sha256: ContentHash,
    provenance: StationXmlSnapshotProvenance,
    namespace: &'static str,
    schema_version: &'static str,
    document_source: String,
    document_sender: Option<String>,
    document_created_utc: UtcTimestamp,
    admission_conventions: Option<StationXmlAdmissionConventions>,
    counts: StationXmlCounts,
    catalog: ChannelEpochCatalog,
    excluded_channels: Vec<ExcludedChannel>,
}

impl AdmittedStationXmlSnapshot {
    #[must_use]
    pub const fn admission_conventions(&self) -> Option<StationXmlAdmissionConventions> {
        self.admission_conventions
    }
    #[must_use]
    pub fn raw_document(&self) -> &[u8] {
        &self.raw_document
    }

    #[must_use]
    pub const fn raw_sha256(&self) -> ContentHash {
        self.raw_sha256
    }

    #[must_use]
    pub const fn provenance(&self) -> &StationXmlSnapshotProvenance {
        &self.provenance
    }

    #[must_use]
    pub const fn namespace(&self) -> &'static str {
        self.namespace
    }

    #[must_use]
    pub const fn schema_version(&self) -> &'static str {
        self.schema_version
    }

    #[must_use]
    pub fn document_source(&self) -> &str {
        &self.document_source
    }

    #[must_use]
    pub fn document_sender(&self) -> Option<&str> {
        self.document_sender.as_deref()
    }

    #[must_use]
    pub const fn document_created_utc(&self) -> UtcTimestamp {
        self.document_created_utc
    }

    /// Channels present in the document but kept out of the epoch catalog.
    ///
    /// These remain in [`Self::counts`], so the document totals still describe
    /// the provider document rather than the admitted subset.
    #[must_use]
    pub fn excluded_channels(&self) -> &[ExcludedChannel] {
        &self.excluded_channels
    }

    #[must_use]
    pub const fn counts(&self) -> StationXmlCounts {
        self.counts
    }

    #[must_use]
    pub const fn catalog(&self) -> &ChannelEpochCatalog {
        &self.catalog
    }
}

#[derive(Debug)]
struct Preflight {
    counts: StationXmlCounts,
    /// The schema version the document actually declared.
    schema_version: &'static str,
    conventions: StationXmlAdmissionConventions,
}

#[derive(Debug)]
struct TimestampCapture {
    field: &'static str,
    depth: usize,
    value: String,
}

#[derive(Debug, Default)]
struct RootChildSequence {
    last_rank: Option<u8>,
    seen_once: [bool; 5],
    networks: usize,
}

impl RootChildSequence {
    fn observe(&mut self, name: &[u8]) -> Result<(), StationXmlError> {
        let (rank, repeatable) = match name {
            b"Source" => (0_u8, false),
            b"Sender" => (1, false),
            b"Module" => (2, false),
            b"ModuleURI" => (3, false),
            b"Created" => (4, false),
            b"Network" => (5, true),
            _ => {
                return Err(StationXmlError::InvalidRoot {
                    reason: "root contains an unsupported FDSN-namespace child",
                });
            }
        };
        if (rank != 0 && !self.seen_once[0])
            || self.last_rank.is_some_and(|last| rank < last)
            || (!repeatable && self.seen_once[usize::from(rank)])
            || (rank == 5 && !self.seen_once[4])
        {
            return Err(StationXmlError::InvalidRoot {
                reason: "root child elements must follow the StationXML schema sequence",
            });
        }
        if repeatable {
            self.networks = self.networks.saturating_add(1);
        } else {
            self.seen_once[usize::from(rank)] = true;
        }
        self.last_rank = Some(rank);
        Ok(())
    }

    fn finish(&self) -> Result<(), StationXmlError> {
        if !self.seen_once[0] || !self.seen_once[4] || self.networks == 0 {
            return Err(StationXmlError::InvalidRoot {
                reason: "root requires Source, Created, and at least one Network",
            });
        }
        Ok(())
    }
}

/// Admits one exact FDSN StationXML 1.1 or 1.2 document after bounded XML preflight,
/// reviewed dependency decoding, count cross-checks, and project semantic checks.
pub fn admit_stationxml(
    document: &[u8],
    provenance: StationXmlSnapshotProvenance,
    limits: StationXmlLimits,
) -> Result<AdmittedStationXmlSnapshot, StationXmlError> {
    let profile = StationXmlAdmissionProfile::from_parser_identity(provenance.parser_identity())?;
    let preflight = preflight_document(document, limits, profile)?;
    let inventory = guarded_decode(|| Fdsn::read_from_bytes(document))?;
    crosscheck_counts(&inventory, preflight.counts)?;
    build_snapshot(
        document,
        provenance,
        inventory,
        preflight.counts,
        preflight.schema_version,
        profile,
        preflight.conventions,
    )
}

fn preflight_document(
    document: &[u8],
    limits: StationXmlLimits,
    profile: StationXmlAdmissionProfile,
) -> Result<Preflight, StationXmlError> {
    if document.is_empty() {
        return Err(StationXmlError::Empty);
    }
    let config = limits.config();
    if document.len() > config.max_document_bytes {
        return Err(StationXmlError::DocumentTooLarge {
            actual: document.len(),
            maximum: config.max_document_bytes,
        });
    }
    let text = std::str::from_utf8(document).map_err(|_| {
        if profile == StationXmlAdmissionProfile::ProviderAsciiLatin1V6
            && matches!(Reader::from_reader(document).read_event(), Ok(Event::Decl(declaration))
                if declaration.encoding().is_some_and(|encoding|
                    encoding.is_ok_and(|name| name.eq_ignore_ascii_case(b"ISO-8859-1"))))
        {
            StationXmlError::ProhibitedConstruct {
                construct: ASCII_LATIN1_REQUIRED,
            }
        } else {
            StationXmlError::InvalidUtf8
        }
    })?;
    if text.starts_with('\u{feff}') {
        return Err(StationXmlError::ProhibitedConstruct {
            construct: "UTF-8 byte-order mark",
        });
    }

    let mut reader = Reader::from_reader(document);
    {
        let reader_config = reader.config_mut();
        reader_config.allow_dangling_amp = false;
        reader_config.allow_unmatched_ends = false;
        reader_config.enable_all_checks(true);
        reader_config.expand_empty_elements = false;
        reader_config.trim_markup_names_in_closing_tags = false;
        reader_config.trim_text(false);
    }

    let mut counts = StationXmlCounts::default();
    let mut buffer = Vec::new();
    let mut depth = 0_usize;
    let mut root_seen = false;
    let mut schema_version: Option<&'static str> = None;
    let mut iris_namespace_declared = false;
    let mut root_closed = false;
    let mut declaration_seen = false;
    let mut timestamp = None::<TimestampCapture>;
    let mut root_children = RootChildSequence::default();
    let mut conventions = StationXmlAdmissionConventions::default();

    loop {
        let event = reader.read_event_into(&mut buffer).map_err(|error| {
            StationXmlError::InvalidXmlSyntax {
                reason: error.to_string(),
            }
        })?;
        match event {
            Event::Start(start) => {
                if root_closed {
                    return Err(invalid_xml("element appears after the root element"));
                }
                validate_element(&start, &reader, depth, root_seen)?;
                validate_attributes(&start, &reader)?;
                if !root_seen {
                    let (version, declared) = validate_root(&start, &reader, profile)?;
                    schema_version = Some(version);
                    iris_namespace_declared = declared;
                    root_seen = true;
                } else {
                    validate_nested_namespace_use(&start, depth, profile, iris_namespace_declared)?;
                    if depth == 1 {
                        root_children.observe(start.name().as_ref())?;
                    }
                }
                count_element(start.name().as_ref(), &mut counts, config)?;
                depth = depth
                    .checked_add(1)
                    .ok_or_else(|| limit_error("nesting depth", usize::MAX, config.max_depth))?;
                if depth > config.max_depth {
                    return Err(limit_error("nesting depth", depth, config.max_depth));
                }
                conventions.timezone_free_utc_values +=
                    validate_timestamp_attributes(&start, &reader, profile)?;
                if let Some(field) = timestamp_element(start.name().as_ref()) {
                    if timestamp.is_some() {
                        return Err(invalid_xml("timestamp elements cannot be nested"));
                    }
                    timestamp = Some(TimestampCapture {
                        field,
                        depth,
                        value: String::new(),
                    });
                }
            }
            Event::Empty(start) => {
                if root_closed {
                    return Err(invalid_xml("element appears after the root element"));
                }
                validate_element(&start, &reader, depth, root_seen)?;
                validate_attributes(&start, &reader)?;
                if !root_seen {
                    let (version, declared) = validate_root(&start, &reader, profile)?;
                    schema_version = Some(version);
                    iris_namespace_declared = declared;
                    root_seen = true;
                    root_closed = true;
                } else {
                    validate_nested_namespace_use(&start, depth, profile, iris_namespace_declared)?;
                    if depth == 1 {
                        root_children.observe(start.name().as_ref())?;
                    }
                }
                count_element(start.name().as_ref(), &mut counts, config)?;
                if depth.saturating_add(1) > config.max_depth {
                    return Err(limit_error(
                        "nesting depth",
                        depth.saturating_add(1),
                        config.max_depth,
                    ));
                }
                conventions.timezone_free_utc_values +=
                    validate_timestamp_attributes(&start, &reader, profile)?;
                if let Some(field) = timestamp_element(start.name().as_ref()) {
                    return Err(StationXmlError::InvalidTimestamp { field });
                }
            }
            Event::End(_) => {
                if depth == 0 {
                    return Err(invalid_xml("closing element appears outside the root"));
                }
                if let Some(capture) = timestamp.take_if(|capture| capture.depth == depth) {
                    conventions.timezone_free_utc_values += usize::from(
                        validate_explicit_timestamp(capture.field, capture.value.trim(), profile)?,
                    );
                }
                depth -= 1;
                if depth == 0 {
                    root_closed = true;
                }
            }
            Event::Text(value) => {
                if value.len() > MAX_TEXT_NODE_BYTES {
                    return Err(limit_error(
                        "text-node byte",
                        value.len(),
                        MAX_TEXT_NODE_BYTES,
                    ));
                }
                let decoded = value
                    .decode()
                    .map_err(|error| invalid_xml(error.to_string()))?;
                if depth == 0 && !decoded.trim().is_empty() {
                    return Err(invalid_xml("non-whitespace text appears outside the root"));
                }
                append_timestamp_text(&mut timestamp, depth, &decoded)?;
            }
            Event::CData(value) => {
                if value.len() > MAX_TEXT_NODE_BYTES {
                    return Err(limit_error("CDATA byte", value.len(), MAX_TEXT_NODE_BYTES));
                }
                let decoded = value
                    .decode()
                    .map_err(|error| invalid_xml(error.to_string()))?;
                if depth == 0 {
                    return Err(invalid_xml("CDATA appears outside the root"));
                }
                append_timestamp_text(&mut timestamp, depth, &decoded)?;
            }
            Event::GeneralRef(reference) => {
                validate_general_reference(&reference)?;
                if depth == 0 {
                    return Err(invalid_xml("entity reference appears outside the root"));
                }
                if let Some(capture) = timestamp.as_ref().filter(|capture| capture.depth == depth) {
                    return Err(StationXmlError::InvalidTimestamp {
                        field: capture.field,
                    });
                }
            }
            Event::Comment(comment) => {
                if comment.len() > MAX_TEXT_NODE_BYTES {
                    return Err(limit_error(
                        "comment byte",
                        comment.len(),
                        MAX_TEXT_NODE_BYTES,
                    ));
                }
            }
            Event::Decl(declaration) => {
                if declaration_seen || root_seen {
                    return Err(invalid_xml("XML declaration is repeated or misplaced"));
                }
                declaration_seen = true;
                if declaration.len() > MAX_ATTRIBUTE_VALUE_BYTES {
                    return Err(limit_error(
                        "XML declaration byte",
                        declaration.len(),
                        MAX_ATTRIBUTE_VALUE_BYTES,
                    ));
                }
                let version = declaration
                    .version()
                    .map_err(|error| invalid_xml(error.to_string()))?;
                if version.as_ref() != b"1.0" {
                    return Err(StationXmlError::ProhibitedConstruct {
                        construct: "non-XML-1.0 declaration",
                    });
                }
                if profile == StationXmlAdmissionProfile::ProviderAsciiLatin1V6 {
                    if !document.starts_with(b"<?xml") {
                        return Err(invalid_xml("XML declaration must begin the document"));
                    }
                    let declaration_text = std::str::from_utf8(&declaration)
                        .map_err(|_| StationXmlError::InvalidUtf8)?;
                    let attributes = BytesStart::from_content(declaration_text, "xml".len());
                    let mut quote = None;
                    let mut bytes = attributes.attributes_raw().iter().copied().peekable();
                    // The attribute reader accepts adjacent quoted attributes.
                    // XML declarations require whitespace between them.
                    while let Some(byte) = bytes.next() {
                        match quote {
                            Some(delimiter) if byte == delimiter => {
                                if bytes.peek().is_some_and(|next| {
                                    !matches!(*next, b' ' | b'\t' | b'\r' | b'\n')
                                }) {
                                    return Err(invalid_xml(
                                        "XML declaration attributes must be separated by whitespace",
                                    ));
                                }
                                quote = None;
                            }
                            None if matches!(byte, b'\'' | b'"') => quote = Some(byte),
                            _ => {}
                        }
                    }
                    let mut standalone_seen = false;
                    for attribute in attributes.attributes() {
                        let attribute =
                            attribute.map_err(|error| invalid_xml(error.to_string()))?;
                        match attribute.key.as_ref() {
                            b"version" => {}
                            b"encoding" if !standalone_seen => {}
                            b"standalone" if matches!(attribute.value.as_ref(), b"yes" | b"no") => {
                                standalone_seen = true;
                            }
                            _ => return Err(invalid_xml("invalid XML declaration attribute")),
                        }
                    }
                }
                if let Some(encoding) = declaration.encoding() {
                    let encoding = encoding.map_err(|error| invalid_xml(error.to_string()))?;
                    let ascii = encoding.as_ref().eq_ignore_ascii_case(b"ascii")
                        || encoding.as_ref().eq_ignore_ascii_case(b"us-ascii");
                    if profile != StationXmlAdmissionProfile::LegacyV2
                        && ascii
                        && document.is_ascii()
                    {
                        conventions.ascii_declaration = true;
                    } else if profile == StationXmlAdmissionProfile::ProviderAsciiLatin1V6
                        && encoding.as_ref().eq_ignore_ascii_case(b"ISO-8859-1")
                    {
                        if !document.is_ascii() {
                            return Err(StationXmlError::ProhibitedConstruct {
                                construct: ASCII_LATIN1_REQUIRED,
                            });
                        }
                        conventions.ascii_latin1_declaration = true;
                    } else if !encoding.as_ref().eq_ignore_ascii_case(b"utf-8") {
                        return Err(StationXmlError::ProhibitedConstruct {
                            construct: "non-UTF-8 XML encoding",
                        });
                    }
                }
            }
            Event::PI(_) => {
                return Err(StationXmlError::ProhibitedConstruct {
                    construct: "processing instruction",
                });
            }
            Event::DocType(_) => {
                return Err(StationXmlError::ProhibitedConstruct {
                    construct: "document type definition",
                });
            }
            Event::Eof => break,
        }
        buffer.clear();
    }

    if !root_seen || !root_closed || depth != 0 {
        return Err(StationXmlError::InvalidRoot {
            reason: "one complete FDSNStationXML root is required",
        });
    }
    if timestamp.is_some() {
        return Err(invalid_xml("timestamp element was not closed"));
    }
    root_children.finish()?;
    let schema_version = schema_version.ok_or(StationXmlError::InvalidRoot {
        reason: "one complete FDSNStationXML root is required",
    })?;
    Ok(Preflight {
        counts,
        schema_version,
        conventions,
    })
}

fn validate_element(
    element: &BytesStart<'_>,
    _reader: &Reader<&[u8]>,
    depth: usize,
    root_seen: bool,
) -> Result<(), StationXmlError> {
    let name = element.name();
    let name = name.as_ref();
    if name.is_empty()
        || name.len() > MAX_ELEMENT_NAME_BYTES
        || !name.iter().all(u8::is_ascii)
        || name.contains(&b':')
    {
        return Err(invalid_xml(
            "only bounded unprefixed ASCII StationXML element names are supported",
        ));
    }
    if !root_seen && depth != 0 {
        return Err(StationXmlError::InvalidRoot {
            reason: "the root must be the first element",
        });
    }
    Ok(())
}

fn validate_root(
    root: &BytesStart<'_>,
    reader: &Reader<&[u8]>,
    profile: StationXmlAdmissionProfile,
) -> Result<(&'static str, bool), StationXmlError> {
    if root.name().as_ref() != b"FDSNStationXML" {
        return Err(StationXmlError::InvalidRoot {
            reason: "root name must be exactly FDSNStationXML",
        });
    }
    let mut namespace = None::<String>;
    let mut schema_version = None::<String>;
    let mut xsi_namespace = None::<String>;
    let mut schema_location = None::<String>;
    let mut iris_namespace_declared = false;
    let mut attributes = root.attributes();
    attributes.with_checks(true);
    for attribute in attributes {
        let attribute = attribute.map_err(|error| invalid_xml(error.to_string()))?;
        let value = attribute
            .decoded_and_normalized_value(quick_xml::XmlVersion::Explicit1_0, reader.decoder())
            .map_err(|error| invalid_xml(error.to_string()))?
            .into_owned();
        match attribute.key.as_ref() {
            b"xmlns" => namespace = Some(value),
            b"schemaVersion" => schema_version = Some(value),
            b"xmlns:xsi" => xsi_namespace = Some(value),
            b"xsi:schemaLocation" => schema_location = Some(value),
            b"xmlns:iris" if profile.supports_iris_annotation() && value == IRIS_NAMESPACE => {
                iris_namespace_declared = true;
            }
            _ => {
                return Err(StationXmlError::InvalidRoot {
                    reason: "root contains an unsupported attribute",
                });
            }
        }
    }
    if namespace.as_deref() != Some(STATIONXML_NAMESPACE) {
        return Err(StationXmlError::InvalidRoot {
            reason: "default namespace must be the FDSN StationXML namespace",
        });
    }
    let Some(admitted_schema_version) =
        schema_version.as_deref().and_then(supported_schema_version)
    else {
        return Err(StationXmlError::InvalidRoot {
            reason: "schemaVersion must be exactly 1.1 or 1.2",
        });
    };
    if xsi_namespace
        .as_deref()
        .is_some_and(|value| value != "http://www.w3.org/2001/XMLSchema-instance")
    {
        return Err(StationXmlError::InvalidRoot {
            reason: "xsi namespace is not the XML Schema instance namespace",
        });
    }
    if schema_location.is_some() && xsi_namespace.is_none() {
        return Err(StationXmlError::InvalidRoot {
            reason: "xsi:schemaLocation requires the standard xsi namespace",
        });
    }
    if let Some(schema_location) = schema_location.as_deref() {
        let mut fields = schema_location.split_ascii_whitespace();
        if fields.next() != Some(STATIONXML_NAMESPACE)
            || fields.next().is_none()
            || fields.next().is_some()
        {
            return Err(StationXmlError::InvalidRoot {
                reason: "xsi:schemaLocation must contain one FDSN namespace/location pair",
            });
        }
    }
    Ok((admitted_schema_version, iris_namespace_declared))
}

fn validate_nested_namespace_use(
    element: &BytesStart<'_>,
    depth: usize,
    profile: StationXmlAdmissionProfile,
    iris_namespace_declared: bool,
) -> Result<(), StationXmlError> {
    for attribute in element.attributes() {
        let attribute = attribute.map_err(|error| invalid_xml(error.to_string()))?;
        let key = attribute.key.as_ref();
        if key == b"xmlns" || key.starts_with(b"xmlns:") {
            return Err(StationXmlError::ProhibitedConstruct {
                construct: "nested namespace redeclaration",
            });
        }
        if profile.supports_iris_annotation()
            && key.contains(&b':')
            // The decoder does not use this catalogue annotation as a source ID.
            && !(iris_namespace_declared
                && depth == 2
                && element.name().as_ref() == b"Station"
                && key == b"iris:alternateNetworkCodes")
        {
            return Err(StationXmlError::ProhibitedConstruct {
                construct: "unsupported namespaced StationXML attribute",
            });
        }
    }
    Ok(())
}

fn validate_attributes(
    element: &BytesStart<'_>,
    reader: &Reader<&[u8]>,
) -> Result<(), StationXmlError> {
    let mut count = 0_usize;
    let mut attributes = element.attributes();
    attributes.with_checks(true);
    for attribute in attributes {
        count = count.saturating_add(1);
        if count > MAX_ATTRIBUTE_COUNT {
            return Err(limit_error(
                "per-element attribute",
                count,
                MAX_ATTRIBUTE_COUNT,
            ));
        }
        let attribute = attribute.map_err(|error| invalid_xml(error.to_string()))?;
        if attribute.key.as_ref().len() > MAX_ELEMENT_NAME_BYTES
            || !attribute.key.as_ref().iter().all(u8::is_ascii)
        {
            return Err(invalid_xml(
                "only bounded ASCII StationXML attribute names are supported",
            ));
        }
        if attribute.value.len() > MAX_ATTRIBUTE_VALUE_BYTES {
            return Err(limit_error(
                "attribute-value byte",
                attribute.value.len(),
                MAX_ATTRIBUTE_VALUE_BYTES,
            ));
        }
        let value = attribute
            .decoded_and_normalized_value(quick_xml::XmlVersion::Explicit1_0, reader.decoder())
            .map_err(|error| invalid_xml(error.to_string()))?;
        if value.len() > MAX_ATTRIBUTE_VALUE_BYTES {
            return Err(limit_error(
                "decoded attribute-value byte",
                value.len(),
                MAX_ATTRIBUTE_VALUE_BYTES,
            ));
        }
    }
    Ok(())
}

fn validate_timestamp_attributes(
    element: &BytesStart<'_>,
    reader: &Reader<&[u8]>,
    profile: StationXmlAdmissionProfile,
) -> Result<usize, StationXmlError> {
    let mut timezone_free = 0;
    for attribute in element.attributes() {
        let attribute = attribute.map_err(|error| invalid_xml(error.to_string()))?;
        let field = match attribute.key.as_ref() {
            b"startDate" => Some("startDate"),
            b"endDate" => Some("endDate"),
            _ => None,
        };
        if let Some(field) = field {
            let value = attribute
                .decoded_and_normalized_value(quick_xml::XmlVersion::Explicit1_0, reader.decoder())
                .map_err(|_| StationXmlError::InvalidTimestamp { field })?;
            timezone_free += usize::from(validate_explicit_timestamp(field, &value, profile)?);
        }
    }
    Ok(timezone_free)
}

const fn timestamp_element(name: &[u8]) -> Option<&'static str> {
    match name {
        b"Created" => Some("Created"),
        b"CreationDate" => Some("CreationDate"),
        b"TerminationDate" => Some("TerminationDate"),
        b"InstallationDate" => Some("InstallationDate"),
        b"RemovalDate" => Some("RemovalDate"),
        _ => None,
    }
}

fn append_timestamp_text(
    capture: &mut Option<TimestampCapture>,
    depth: usize,
    value: &str,
) -> Result<(), StationXmlError> {
    let Some(capture) = capture.as_mut().filter(|capture| capture.depth == depth) else {
        return Ok(());
    };
    if capture.value.len().saturating_add(value.len()) > MAX_ATTRIBUTE_VALUE_BYTES {
        return Err(StationXmlError::InvalidTimestamp {
            field: capture.field,
        });
    }
    capture.value.push_str(value);
    Ok(())
}

fn validate_explicit_timestamp(
    field: &'static str,
    value: &str,
    profile: StationXmlAdmissionProfile,
) -> Result<bool, StationXmlError> {
    if profile != StationXmlAdmissionProfile::LegacyV2 {
        // No precision truncation or ambiguous leap-second folding.
        if value.as_bytes().get(17..19) == Some(b"60")
            || (value.as_bytes().get(19) == Some(&b'.')
                && value[20..].bytes().take_while(u8::is_ascii_digit).count() > 9)
        {
            return Err(StationXmlError::InvalidTimestamp { field });
        }
    }
    if OffsetDateTime::parse(value, &Rfc3339).is_ok() {
        return Ok(false);
    }
    if profile != StationXmlAdmissionProfile::LegacyV2
        && OffsetDateTime::parse(&format!("{value}Z"), &Rfc3339).is_ok()
    {
        return Ok(true);
    }
    Err(StationXmlError::InvalidTimestamp { field })
}

fn validate_general_reference(
    reference: &quick_xml::events::BytesRef<'_>,
) -> Result<(), StationXmlError> {
    if matches!(
        reference.as_ref(),
        b"lt" | b"gt" | b"amp" | b"apos" | b"quot"
    ) {
        return Ok(());
    }
    if reference.is_char_ref()
        && reference
            .resolve_char_ref()
            .map_err(|error| invalid_xml(error.to_string()))?
            .is_some()
    {
        return Ok(());
    }
    Err(StationXmlError::ProhibitedConstruct {
        construct: "custom entity reference",
    })
}

fn count_element(
    name: &[u8],
    counts: &mut StationXmlCounts,
    limits: StationXmlLimitConfig,
) -> Result<(), StationXmlError> {
    increment_count(&mut counts.elements, "element", limits.max_elements)?;
    match name {
        b"Network" => increment_count(&mut counts.networks, "network", limits.max_networks),
        b"Station" => increment_count(&mut counts.stations, "station", limits.max_stations),
        b"Channel" => increment_count(&mut counts.channels, "channel", limits.max_channels),
        b"Stage" => increment_count(
            &mut counts.response_stages,
            "response stage",
            limits.max_response_stages,
        ),
        b"Zero" | b"Pole" | b"Numerator" | b"Denominator" | b"NumeratorCoefficient" => {
            increment_count(
                &mut counts.response_values,
                "response value",
                limits.max_response_values,
            )
        }
        _ => Ok(()),
    }
}

fn increment_count(
    count: &mut usize,
    kind: &'static str,
    maximum: usize,
) -> Result<(), StationXmlError> {
    *count = count
        .checked_add(1)
        .ok_or_else(|| limit_error(kind, usize::MAX, maximum))?;
    if *count > maximum {
        return Err(limit_error(kind, *count, maximum));
    }
    Ok(())
}

fn limit_error(kind: &'static str, actual: usize, maximum: usize) -> StationXmlError {
    StationXmlError::LimitExceeded {
        kind,
        actual,
        maximum,
    }
}

fn invalid_xml(reason: impl Into<String>) -> StationXmlError {
    StationXmlError::InvalidXmlSyntax {
        reason: reason.into(),
    }
}

fn guarded_decode<F, E>(decode: F) -> Result<Inventory, StationXmlError>
where
    F: FnOnce() -> Result<Inventory, E>,
    E: std::fmt::Display,
{
    catch_unwind(AssertUnwindSafe(decode))
        .map_err(|_| StationXmlError::DecoderPanicked)?
        .map_err(|error| StationXmlError::DecoderRejected {
            reason: error.to_string(),
        })
}

fn crosscheck_counts(
    inventory: &Inventory,
    preflight: StationXmlCounts,
) -> Result<(), StationXmlError> {
    let mut decoded = StationXmlCounts {
        networks: inventory.networks.len(),
        ..StationXmlCounts::default()
    };
    for network in &inventory.networks {
        decoded.stations = decoded.stations.checked_add(network.stations.len()).ok_or(
            StationXmlError::DecoderMismatch {
                field: "station count",
            },
        )?;
        for station in &network.stations {
            decoded.channels = decoded.channels.checked_add(station.channels.len()).ok_or(
                StationXmlError::DecoderMismatch {
                    field: "channel count",
                },
            )?;
            for channel in &station.channels {
                let Some(response) = &channel.response else {
                    continue;
                };
                decoded.response_stages = decoded
                    .response_stages
                    .checked_add(response.stages.len())
                    .ok_or(StationXmlError::DecoderMismatch {
                        field: "response-stage count",
                    })?;
                decoded.response_values = decoded
                    .response_values
                    .checked_add(decoded_response_value_count(response)?)
                    .ok_or(StationXmlError::DecoderMismatch {
                        field: "response-value count",
                    })?;
            }
        }
    }
    for (field, actual, expected) in [
        ("network count", decoded.networks, preflight.networks),
        ("station count", decoded.stations, preflight.stations),
        ("channel count", decoded.channels, preflight.channels),
        (
            "response-stage count",
            decoded.response_stages,
            preflight.response_stages,
        ),
        (
            "response-value count",
            decoded.response_values,
            preflight.response_values,
        ),
    ] {
        if actual != expected {
            return Err(StationXmlError::DecoderMismatch { field });
        }
    }
    Ok(())
}

fn decoded_response_value_count(response: &Response) -> Result<usize, StationXmlError> {
    let mut count = 0_usize;
    for stage in &response.stages {
        if let Some(poles_zeros) = &stage.poles_zeros {
            count = count
                .checked_add(poles_zeros.zeros.len())
                .and_then(|value| value.checked_add(poles_zeros.poles.len()))
                .ok_or(StationXmlError::DecoderMismatch {
                    field: "response-value count",
                })?;
        }
        if let Some(coefficients) = &stage.coefficients {
            count = count
                .checked_add(coefficients.numerators.len())
                .and_then(|value| value.checked_add(coefficients.denominators.len()))
                .ok_or(StationXmlError::DecoderMismatch {
                    field: "response-value count",
                })?;
        }
        if let Some(fir) = &stage.fir {
            count = count.checked_add(fir.numerator_coefficients.len()).ok_or(
                StationXmlError::DecoderMismatch {
                    field: "response-value count",
                },
            )?;
        }
    }
    Ok(count)
}

fn build_snapshot(
    document: &[u8],
    provenance: StationXmlSnapshotProvenance,
    inventory: Inventory,
    counts: StationXmlCounts,
    schema_version: &'static str,
    profile: StationXmlAdmissionProfile,
    conventions: StationXmlAdmissionConventions,
) -> Result<AdmittedStationXmlSnapshot, StationXmlError> {
    validate_document_label("Source", &inventory.source)?;
    if let Some(sender) = &inventory.sender {
        validate_document_label("Sender", sender)?;
    }
    // `Created` is when the provider generated the document, not instrument
    // history, so it keeps the strict modern range.
    let created = required_document_timestamp(inventory.created.as_ref(), "Created")?;
    let raw_sha256 = content_hash(document);
    let mut epochs = Vec::with_capacity(counts.channels);
    let mut excluded: Vec<ExcludedChannel> = Vec::new();

    for network in &inventory.networks {
        validate_code("network code", &network.code, 1, 8)?;
        let network_start =
            optional_decoded_timestamp(network.start_date.as_ref(), "network startDate", profile)?;
        let network_end =
            optional_decoded_timestamp(network.end_date.as_ref(), "network endDate", profile)?;
        validate_interval(network_start, network_end, "network epoch")?;
        for station in &network.stations {
            validate_code("station code", &station.code, 1, 8)?;
            validate_station_coordinates(station)?;
            let station_start = optional_decoded_timestamp(
                station.start_date.as_ref(),
                "station startDate",
                profile,
            )?;
            let station_end =
                optional_decoded_timestamp(station.end_date.as_ref(), "station endDate", profile)?;
            validate_interval(station_start, station_end, "station epoch")?;
            validate_containment(
                station_start,
                station_end,
                network_start,
                network_end,
                "station epoch",
            )?;
            for channel in &station.channels {
                validate_channel_coordinates(channel)?;
                if let Some(reason) = channel_eligibility(channel) {
                    excluded.push(ExcludedChannel {
                        label: format!(
                            "{}.{}.{}.{}",
                            network.code, station.code, channel.location_code, channel.code
                        ),
                        reason,
                    });
                    continue;
                }
                epochs.push(build_channel_epoch(
                    &network.code,
                    &station.code,
                    channel,
                    ParentEpochBounds {
                        station_start,
                        station_end,
                        network_start,
                        network_end,
                    },
                    raw_sha256,
                    profile,
                )?);
            }
        }
    }

    epochs.sort_by(|left, right| {
        left.source
            .canonical()
            .cmp(right.source.canonical())
            .then(left.start_utc.cmp(&right.start_utc))
    });
    validate_non_overlapping_epochs(&epochs)?;

    Ok(AdmittedStationXmlSnapshot {
        raw_document: document.to_vec().into_boxed_slice(),
        raw_sha256,
        provenance,
        namespace: STATIONXML_NAMESPACE,
        schema_version,
        document_source: inventory.source,
        document_sender: inventory.sender,
        document_created_utc: created,
        admission_conventions: (profile != StationXmlAdmissionProfile::LegacyV2)
            .then_some(conventions),
        counts,
        catalog: ChannelEpochCatalog { epochs },
        excluded_channels: excluded,
    })
}

fn validate_document_label(field: &'static str, value: &str) -> Result<(), StationXmlError> {
    if value.trim().is_empty()
        || value.len() > 1024
        || value.trim() != value
        || value.chars().any(char::is_control)
    {
        return Err(StationXmlError::InvalidMetadata {
            field,
            reason: "must be bounded, trimmed, non-control text",
        });
    }
    Ok(())
}

/// Decodes a document-level timestamp under the strict modern range.
fn required_document_timestamp(
    value: Option<&UtcDateTime>,
    field: &'static str,
) -> Result<UtcTimestamp, StationXmlError> {
    let decoded = required_decoded_timestamp(value, field, StationXmlAdmissionProfile::LegacyV2)?;
    UtcTimestamp::from_unix_nanos(
        decoded
            .legacy_utc()
            .map_err(|_| StationXmlError::InvalidTimestamp { field })?
            .unix_nanos(),
    )
    .map_err(|_| StationXmlError::InvalidMetadata {
        field,
        reason: "document timestamp is outside the supported 1970 through 2100 UTC range",
    })
}

fn required_decoded_timestamp(
    value: Option<&UtcDateTime>,
    field: &'static str,
    profile: StationXmlAdmissionProfile,
) -> Result<MetadataEpochTimestamp, StationXmlError> {
    let value = value.ok_or(StationXmlError::InvalidMetadata {
        field,
        reason: "required timestamp is missing",
    })?;
    decoded_timestamp(value, field, profile)
}

fn optional_decoded_timestamp(
    value: Option<&UtcDateTime>,
    field: &'static str,
    profile: StationXmlAdmissionProfile,
) -> Result<Option<MetadataEpochTimestamp>, StationXmlError> {
    value
        .map(|value| decoded_timestamp(value, field, profile))
        .transpose()
}

fn decoded_timestamp(
    value: &UtcDateTime,
    field: &'static str,
    profile: StationXmlAdmissionProfile,
) -> Result<MetadataEpochTimestamp, StationXmlError> {
    let nanos = value.unix_timestamp_nanos();
    let timestamp = MetadataEpochTimestamp::from_unix_nanos(nanos).map_err(|_| {
        StationXmlError::InvalidMetadata {
            field,
            reason: "metadata timestamp is outside 1900 through 9999 UTC",
        }
    })?;
    if profile == StationXmlAdmissionProfile::LegacyV2 {
        timestamp
            .legacy_utc()
            .map_err(|_| StationXmlError::InvalidMetadata {
                field,
                reason: "timestamp is outside the supported 1900 through 2100 UTC range",
            })?;
    }
    Ok(timestamp)
}

#[derive(Clone, Copy, Debug)]
struct ParentEpochBounds {
    station_start: Option<MetadataEpochTimestamp>,
    station_end: Option<MetadataEpochTimestamp>,
    network_start: Option<MetadataEpochTimestamp>,
    network_end: Option<MetadataEpochTimestamp>,
}

fn build_channel_epoch(
    network_code: &str,
    station_code: &str,
    channel: &Channel,
    parent: ParentEpochBounds,
    snapshot_sha256: ContentHash,
    profile: StationXmlAdmissionProfile,
) -> Result<AdmittedChannelEpoch, StationXmlError> {
    validate_code("channel code", &channel.code, 3, 3)?;
    validate_code("location code", &channel.location_code, 0, 8)?;
    validate_channel_coordinates(channel)?;
    let start_utc =
        required_decoded_timestamp(channel.start_date.as_ref(), "channel startDate", profile)?;
    let end_utc =
        optional_decoded_timestamp(channel.end_date.as_ref(), "channel endDate", profile)?;
    validate_interval(Some(start_utc), end_utc, "channel epoch")?;
    validate_containment(
        Some(start_utc),
        end_utc,
        parent.station_start,
        parent.station_end,
        "channel epoch within station",
    )?;
    validate_containment(
        Some(start_utc),
        end_utc,
        parent.network_start,
        parent.network_end,
        "channel epoch within network",
    )?;

    let original = format!(
        "{network_code}.{station_code}.{}.{}",
        channel.location_code, channel.code
    );
    let channel_bytes = channel.code.as_bytes();
    let canonical = format!(
        "FDSN:{network_code}_{station_code}_{}_{}_{}_{}",
        channel.location_code,
        char::from(channel_bytes[0]),
        char::from(channel_bytes[1]),
        char::from(channel_bytes[2]),
    );
    let source =
        SourceIdentity::new(original, canonical).map_err(|_| StationXmlError::InvalidMetadata {
            field: "channel source identity",
            reason: "could not construct a canonical FDSN source identifier",
        })?;
    let response = analyze_response(channel.response.as_ref(), snapshot_sha256, profile)?;
    let epoch_sha256 = epoch_hash(snapshot_sha256, &source, start_utc, end_utc, profile)?;

    Ok(AdmittedChannelEpoch {
        source,
        start_utc,
        end_utc,
        snapshot_sha256,
        epoch_sha256,
        response_sha256: response.sha256,
        instrument_response: response.instrument_response,
        latitude_degrees: channel.latitude,
        longitude_degrees: channel.longitude,
        elevation_meters: channel.elevation,
        depth_meters: channel.depth,
        // Eligibility has already established that these are present; a
        // channel missing any of them never reaches this function.
        azimuth_degrees: channel.azimuth.ok_or(StationXmlError::InvalidMetadata {
            field: "channel azimuth",
            reason: "ineligible channel reached epoch construction",
        })?,
        dip_degrees: channel.dip.ok_or(StationXmlError::InvalidMetadata {
            field: "channel dip",
            reason: "ineligible channel reached epoch construction",
        })?,
        sample_rate_hz: channel
            .sample_rate
            .ok_or(StationXmlError::InvalidMetadata {
                field: "channel sample rate",
                reason: "ineligible channel reached epoch construction",
            })?,
        sensitivity_value: response.sensitivity_value,
        sensitivity_frequency_hz: response.sensitivity_frequency_hz,
        input_units: response.input_units,
        output_units: response.output_units,
        response_stage_count: response.stage_count,
        calibration_support: response.support,
        sensor_model: channel
            .sensor
            .as_ref()
            .and_then(|value| value.model.clone()),
        sensor_serial_number: channel
            .sensor
            .as_ref()
            .and_then(|value| value.serial_number.clone()),
        data_logger_model: channel
            .data_logger
            .as_ref()
            .and_then(|value| value.model.clone()),
        data_logger_serial_number: channel
            .data_logger
            .as_ref()
            .and_then(|value| value.serial_number.clone()),
    })
}

fn validate_code(
    field: &'static str,
    value: &str,
    minimum: usize,
    maximum: usize,
) -> Result<(), StationXmlError> {
    if value.len() < minimum
        || value.len() > maximum
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
    {
        return Err(StationXmlError::InvalidMetadata {
            field,
            reason: "must be bounded uppercase ASCII alphanumeric text",
        });
    }
    Ok(())
}

fn validate_station_coordinates(station: &Station) -> Result<(), StationXmlError> {
    validate_range("station latitude", station.latitude, -90.0, 90.0)?;
    validate_range("station longitude", station.longitude, -180.0, 180.0)?;
    validate_finite("station elevation", station.elevation)
}

fn validate_channel_coordinates(channel: &Channel) -> Result<(), StationXmlError> {
    validate_range("channel latitude", channel.latitude, -90.0, 90.0)?;
    validate_range("channel longitude", channel.longitude, -180.0, 180.0)?;
    validate_finite("channel elevation", channel.elevation)?;
    validate_range("channel depth", channel.depth, 0.0, 100_000.0)?;
    // Orientation and sample rate are deliberately not required here. FDSN
    // permits their absence, so a channel lacking them is a valid document
    // element that is ineligible for waveform processing, not a malformed
    // document. Eligibility is decided by `channel_eligibility`.
    if let Some(azimuth) = channel.azimuth {
        validate_range("channel azimuth", azimuth, 0.0, 360.0)?;
    }
    if let Some(dip) = channel.dip {
        validate_range("channel dip", dip, -90.0, 90.0)?;
    }
    if let Some(rate) = channel.sample_rate {
        // Zero is a legitimate declared rate for a state-of-health channel, so
        // it is validated as in-range here and excluded by eligibility rather
        // than rejecting the whole provider document.
        validate_range("channel sample rate", rate, 0.0, 1_000_000.0)?;
    }
    Ok(())
}

/// Decides whether a channel may enter the detector-input epoch catalog.
///
/// Returning a reason rather than a boolean keeps the exclusion inspectable:
/// a network that is 20% state-of-health channels should look that way in the
/// evidence, not simply produce a smaller catalog.
fn channel_eligibility(channel: &Channel) -> Option<ChannelExclusionReason> {
    if channel.azimuth.is_none() || channel.dip.is_none() {
        return Some(ChannelExclusionReason::ExcludedMissingOrientation);
    }
    if channel.sample_rate.is_none_or(|rate| rate <= 0.0) {
        return Some(ChannelExclusionReason::ExcludedMissingSampleRate);
    }
    if !channel.channel_types.is_empty()
        && !channel
            .channel_types
            .iter()
            .any(|value| is_waveform_channel_type(value))
    {
        return Some(ChannelExclusionReason::ExcludedNonWaveformType);
    }
    None
}

/// FDSN channel types that denote recorded ground motion.
///
/// `HEALTH`, `WEATHER`, `FLAG`, `SYNTHESIZED`, `INPUT`, `EXPERIMENTAL`,
/// `MAINTENANCE`, and `BEAM` are deliberately absent: none of them is a record
/// of ground motion at the station.
///
/// A document that declares no type at all is not excluded on that basis: the
/// element is optional, and absence is not evidence of a non-waveform channel.
fn is_waveform_channel_type(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_uppercase().as_str(),
        "CONTINUOUS" | "TRIGGERED" | "GEOPHYSICAL"
    )
}

fn validate_finite(field: &'static str, value: f64) -> Result<(), StationXmlError> {
    if !value.is_finite() {
        return Err(StationXmlError::InvalidMetadata {
            field,
            reason: "value must be finite",
        });
    }
    Ok(())
}

fn validate_range(
    field: &'static str,
    value: f64,
    minimum: f64,
    maximum: f64,
) -> Result<(), StationXmlError> {
    if !value.is_finite() || !(minimum..=maximum).contains(&value) {
        return Err(StationXmlError::InvalidMetadata {
            field,
            reason: "value is non-finite or outside the supported range",
        });
    }
    Ok(())
}

fn validate_interval(
    start: Option<MetadataEpochTimestamp>,
    end: Option<MetadataEpochTimestamp>,
    field: &'static str,
) -> Result<(), StationXmlError> {
    if let (Some(start), Some(end)) = (start, end)
        && start >= end
    {
        return Err(StationXmlError::InvalidMetadata {
            field,
            reason: "epoch start must precede epoch end",
        });
    }
    Ok(())
}

fn validate_containment(
    child_start: Option<MetadataEpochTimestamp>,
    child_end: Option<MetadataEpochTimestamp>,
    parent_start: Option<MetadataEpochTimestamp>,
    parent_end: Option<MetadataEpochTimestamp>,
    field: &'static str,
) -> Result<(), StationXmlError> {
    if let (Some(child), Some(parent)) = (child_start, parent_start)
        && child < parent
    {
        return Err(StationXmlError::InvalidMetadata {
            field,
            reason: "child epoch starts before its parent epoch",
        });
    }
    if let Some(parent) = parent_end
        && child_end.is_none_or(|child| child > parent)
    {
        return Err(StationXmlError::InvalidMetadata {
            field,
            reason: "child epoch extends beyond its parent epoch",
        });
    }
    Ok(())
}

fn validate_non_overlapping_epochs(epochs: &[AdmittedChannelEpoch]) -> Result<(), StationXmlError> {
    for pair in epochs.windows(2) {
        let previous = &pair[0];
        let current = &pair[1];
        if previous.source.canonical() == current.source.canonical()
            && previous
                .end_utc
                .is_none_or(|previous_end| current.start_utc < previous_end)
        {
            return Err(StationXmlError::OverlappingEpoch {
                canonical_source: current.source.canonical().to_owned(),
            });
        }
    }
    Ok(())
}

#[derive(Debug)]
struct ResponseSummary {
    sha256: Option<ContentHash>,
    instrument_response: Option<AdmittedInstrumentResponse>,
    sensitivity_value: Option<f64>,
    sensitivity_frequency_hz: Option<f64>,
    input_units: Option<String>,
    output_units: Option<String>,
    stage_count: usize,
    support: CalibrationSupport,
}

fn analyze_response(
    response: Option<&Response>,
    snapshot_sha256: ContentHash,
    profile: StationXmlAdmissionProfile,
) -> Result<ResponseSummary, StationXmlError> {
    let Some(response) = response else {
        return Ok(ResponseSummary {
            sha256: None,
            instrument_response: None,
            sensitivity_value: None,
            sensitivity_frequency_hz: None,
            input_units: None,
            output_units: None,
            stage_count: 0,
            support: CalibrationSupport::Unsupported(vec![StationXmlSupportIssue::MissingResponse]),
        });
    };
    validate_response_structure(response)?;
    let serialized =
        serde_json::to_vec(response).map_err(|_| StationXmlError::InvalidMetadata {
            field: "response",
            reason: "validated response could not be deterministically serialized",
        })?;
    let decoded_response_sha256 = content_hash(&serialized);
    let instrument_response =
        retain_instrument_response(response, snapshot_sha256, decoded_response_sha256, profile)?;
    let mut issues = BTreeSet::new();
    let sensitivity = response.instrument_sensitivity.as_ref();
    if sensitivity.is_none() {
        issues.insert(StationXmlSupportIssue::MissingSensitivity);
    }
    let input_units = sensitivity
        .map(|value| normalized_unit(&value.input_units, "sensitivity input units", profile))
        .transpose()?
        .flatten();
    let output_units = sensitivity
        .map(|value| normalized_unit(&value.output_units, "sensitivity output units", profile))
        .transpose()?
        .flatten();
    if sensitivity.is_some()
        && input_units
            .as_deref()
            .is_none_or(|value| !matches!(value, "M/S" | "M/S**2" | "M" | "PA"))
    {
        issues.insert(StationXmlSupportIssue::UnsupportedInputUnits);
    }
    if sensitivity.is_some() && output_units.as_deref() != Some("COUNTS") {
        issues.insert(StationXmlSupportIssue::OutputUnitsAreNotCounts);
    }

    let mut stages: Vec<&ResponseStage> = response.stages.iter().collect();
    stages.sort_by_key(|stage| stage.number);
    let stage_count = stages.len();
    let mut stage_units = Vec::with_capacity(stage_count);
    for stage in stages {
        match stage.resolved_units() {
            Some((input, output)) => {
                let input = normalized_unit(input, "response-stage input units", profile)?;
                let output = normalized_unit(output, "response-stage output units", profile)?;
                if input.is_none() || output.is_none() {
                    issues.insert(StationXmlSupportIssue::MissingStageUnits);
                    stage_units.push(None);
                } else {
                    stage_units.push(input.zip(output));
                }
            }
            // A stage that transforms the signal owes a unit declaration,
            // because the transformation is what changes the units.
            None if transforms_signal(stage) => {
                issues.insert(StationXmlSupportIssue::MissingStageUnits);
                stage_units.push(None);
            }
            // A stage with no transfer function and no declared units is a pure
            // gain. It scales the signal without changing what the signal is
            // measured in, so it has nothing to declare and nothing to break:
            // it drops out of the chain rather than interrupting it. SCEDC
            // writes exactly this for the digitizer gain of every CI channel,
            // and treating it as an omission refused every real response.
            None => {}
        }
    }
    // A response made only of gain stages declares no units anywhere, so the
    // chain cannot be checked against the reported sensitivity at all. That is
    // a genuine omission, and it stays one.
    if stage_count > 0 && stage_units.is_empty() {
        issues.insert(StationXmlSupportIssue::MissingStageUnits);
    }
    if !stage_units.is_empty() && stage_units.iter().all(Option::is_some) {
        let pairs: Vec<(&str, &str)> = stage_units
            .iter()
            .filter_map(|pair| pair.as_ref())
            .map(|(input, output)| (input.as_str(), output.as_str()))
            .collect();
        let first_mismatch = input_units
            .as_deref()
            .zip(pairs.first().map(|pair| pair.0))
            .is_some_and(|(sensitivity_input, stage_input)| sensitivity_input != stage_input);
        let last_mismatch = output_units
            .as_deref()
            .zip(pairs.last().map(|pair| pair.1))
            .is_some_and(|(sensitivity_output, stage_output)| sensitivity_output != stage_output);
        let internal_mismatch = pairs.windows(2).any(|pair| pair[0].1 != pair[1].0);
        if first_mismatch || last_mismatch || internal_mismatch {
            issues.insert(StationXmlSupportIssue::ResponseUnitChainMismatch);
        }
    }

    let support = if !issues.is_empty() {
        CalibrationSupport::Unsupported(issues.into_iter().collect())
    } else if response.stages.is_empty() {
        CalibrationSupport::SensitivityOnly
    } else {
        CalibrationSupport::CompleteResponse
    };
    Ok(ResponseSummary {
        sha256: Some(decoded_response_sha256),
        instrument_response: Some(instrument_response),
        sensitivity_value: sensitivity.map(|value| value.value),
        sensitivity_frequency_hz: sensitivity.map(|value| value.frequency),
        input_units,
        output_units,
        stage_count: response.stages.len(),
        support,
    })
}

fn retain_instrument_response(
    response: &Response,
    snapshot_sha256: ContentHash,
    decoded_response_sha256: ContentHash,
    profile: StationXmlAdmissionProfile,
) -> Result<AdmittedInstrumentResponse, StationXmlError> {
    let sensitivity = response
        .instrument_sensitivity
        .as_ref()
        .map(|value| {
            Ok(AdmittedInstrumentSensitivity {
                value: value.value,
                frequency_hz: value.frequency,
                input_units: normalized_unit(
                    &value.input_units,
                    "sensitivity input units",
                    profile,
                )?,
                output_units: normalized_unit(
                    &value.output_units,
                    "sensitivity output units",
                    profile,
                )?,
            })
        })
        .transpose()?;
    let mut source_stages: Vec<&ResponseStage> = response.stages.iter().collect();
    source_stages.sort_by_key(|stage| stage.number);
    let stages = source_stages
        .into_iter()
        .map(|stage| retain_response_stage(stage, profile))
        .collect::<Result<Vec<_>, _>>()?;
    let retained_model_sha256 = retained_response_model_hash(
        snapshot_sha256,
        decoded_response_sha256,
        &sensitivity,
        &stages,
        profile.parser_identity(),
    )?;
    Ok(AdmittedInstrumentResponse {
        schema_version: ADMITTED_INSTRUMENT_RESPONSE_SCHEMA,
        parser_identity: profile.parser_identity(),
        snapshot_sha256,
        decoded_response_sha256,
        retained_model_sha256,
        sensitivity,
        stages,
    })
}

/// Does this stage transform the signal, and so owe a unit declaration?
///
/// StationXML puts a stage's units inside its transfer-function element, so a
/// stage carrying poles and zeros, coefficients or an FIR filter declares what
/// it converts between. A stage with none of those carries only a gain.
fn transforms_signal(stage: &ResponseStage) -> bool {
    stage.poles_zeros.is_some() || stage.coefficients.is_some() || stage.fir.is_some()
}

fn retain_response_stage(
    stage: &ResponseStage,
    profile: StationXmlAdmissionProfile,
) -> Result<AdmittedResponseStage, StationXmlError> {
    let serialized = serde_json::to_vec(stage).map_err(|_| StationXmlError::InvalidMetadata {
        field: "response stage",
        reason: "validated response stage could not be deterministically serialized",
    })?;
    let (input_units, output_units) = if let Some((input, output)) = stage.resolved_units() {
        (
            normalized_unit(input, "response-stage input units", profile)?,
            normalized_unit(output, "response-stage output units", profile)?,
        )
    } else {
        (None, None)
    };
    let stage_gain = stage
        .stage_gain
        .as_ref()
        .map(|gain| AdmittedResponseStageGain {
            value: gain.value,
            frequency_hz: gain.frequency,
        });
    let transfer_function = if let Some(poles_zeros) = &stage.poles_zeros {
        let transfer_function_type = match &poles_zeros.pz_transfer_function_type {
            stationxml_rs::PzTransferFunction::LaplaceRadians => {
                ResponsePoleZeroTransferFunction::LaplaceRadiansPerSecond
            }
            stationxml_rs::PzTransferFunction::LaplaceHertz => {
                ResponsePoleZeroTransferFunction::LaplaceHertz
            }
            stationxml_rs::PzTransferFunction::DigitalZTransform => {
                ResponsePoleZeroTransferFunction::DigitalZTransform
            }
        };
        AdmittedResponseTransferFunction::PolesZeros {
            transfer_function_type,
            normalization_factor: poles_zeros.normalization_factor,
            normalization_frequency_hz: poles_zeros.normalization_frequency,
            zeros: poles_zeros
                .zeros
                .iter()
                .map(|value| AdmittedPoleZero {
                    number: value.number,
                    real: value.real,
                    imaginary: value.imaginary,
                })
                .collect(),
            poles: poles_zeros
                .poles
                .iter()
                .map(|value| AdmittedPoleZero {
                    number: value.number,
                    real: value.real,
                    imaginary: value.imaginary,
                })
                .collect(),
        }
    } else if let Some(coefficients) = &stage.coefficients {
        let transfer_function_type = match &coefficients.cf_transfer_function_type {
            stationxml_rs::CfTransferFunction::AnalogRadians => {
                ResponseCoefficientTransferFunction::AnalogRadiansPerSecond
            }
            stationxml_rs::CfTransferFunction::AnalogHertz => {
                ResponseCoefficientTransferFunction::AnalogHertz
            }
            stationxml_rs::CfTransferFunction::Digital => {
                ResponseCoefficientTransferFunction::Digital
            }
        };
        AdmittedResponseTransferFunction::Coefficients {
            transfer_function_type,
            numerators: coefficients.numerators.clone(),
            denominators: coefficients.denominators.clone(),
        }
    } else if let Some(fir) = &stage.fir {
        let symmetry = match &fir.symmetry {
            stationxml_rs::Symmetry::None => ResponseFirSymmetry::None,
            stationxml_rs::Symmetry::Even => ResponseFirSymmetry::Even,
            stationxml_rs::Symmetry::Odd => ResponseFirSymmetry::Odd,
        };
        AdmittedResponseTransferFunction::Fir {
            symmetry,
            numerator_coefficients: fir.numerator_coefficients.clone(),
        }
    } else {
        AdmittedResponseTransferFunction::GainOnly
    };
    let decimation = stage
        .decimation
        .as_ref()
        .map(|value| AdmittedResponseDecimation {
            input_sample_rate_hz: value.input_sample_rate,
            factor: value.factor,
            offset: value.offset,
            delay_seconds: value.delay,
            correction_seconds: value.correction,
        });
    Ok(AdmittedResponseStage {
        number: stage.number,
        decoded_stage_sha256: content_hash(&serialized),
        input_units,
        output_units,
        stage_gain,
        transfer_function,
        decimation,
    })
}

fn retained_response_model_hash(
    snapshot_sha256: ContentHash,
    decoded_response_sha256: ContentHash,
    sensitivity: &Option<AdmittedInstrumentSensitivity>,
    stages: &[AdmittedResponseStage],
    parser_identity: &'static str,
) -> Result<ContentHash, StationXmlError> {
    #[derive(Serialize)]
    struct HashMaterial<'a> {
        schema_version: &'static str,
        parser_identity: &'static str,
        snapshot_sha256: ContentHash,
        decoded_response_sha256: ContentHash,
        sensitivity: &'a Option<AdmittedInstrumentSensitivity>,
        stages: &'a [AdmittedResponseStage],
    }

    let mut hasher = Sha256::new();
    hasher.update(b"eew-stationxml-instrument-response-v1\0");
    serde_json::to_writer(
        Sha256Writer(&mut hasher),
        &HashMaterial {
            schema_version: ADMITTED_INSTRUMENT_RESPONSE_SCHEMA,
            parser_identity,
            snapshot_sha256,
            decoded_response_sha256,
            sensitivity,
            stages,
        },
    )
    .map_err(|_| StationXmlError::InvalidMetadata {
        field: "retained instrument response",
        reason: "validated response model could not be deterministically hashed",
    })?;
    Ok(ContentHash::from_bytes(hasher.finalize().into()))
}

struct Sha256Writer<'a>(&'a mut Sha256);

impl Write for Sha256Writer<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn validate_response_structure(response: &Response) -> Result<(), StationXmlError> {
    if let Some(sensitivity) = &response.instrument_sensitivity {
        validate_range(
            "sensitivity value",
            sensitivity.value,
            f64::MIN_POSITIVE,
            f64::MAX,
        )?;
        validate_range(
            "sensitivity frequency",
            sensitivity.frequency,
            0.0,
            1_000_000.0,
        )?;
    }
    let mut stage_numbers = BTreeSet::new();
    for stage in &response.stages {
        if stage.number == 0 || !stage_numbers.insert(stage.number) {
            return Err(StationXmlError::InvalidMetadata {
                field: "response-stage number",
                reason: "stage numbers must be unique, contiguous, and one-based",
            });
        }
        validate_response_stage(stage)?;
    }
    let expected_last =
        u32::try_from(response.stages.len()).map_err(|_| StationXmlError::InvalidMetadata {
            field: "response-stage count",
            reason: "stage count cannot be represented by the StationXML model",
        })?;
    if stage_numbers.iter().copied().ne(1..=expected_last) {
        return Err(StationXmlError::InvalidMetadata {
            field: "response-stage number",
            reason: "stage numbers must be unique, contiguous, and one-based",
        });
    }
    Ok(())
}

fn validate_response_stage(stage: &ResponseStage) -> Result<(), StationXmlError> {
    let transfer_functions = usize::from(stage.poles_zeros.is_some())
        + usize::from(stage.coefficients.is_some())
        + usize::from(stage.fir.is_some());
    if transfer_functions > 1 {
        return Err(StationXmlError::InvalidMetadata {
            field: "response stage",
            reason: "a stage may contain at most one transfer function",
        });
    }
    if let Some(gain) = &stage.stage_gain {
        validate_finite("response-stage gain", gain.value)?;
        validate_range(
            "response-stage gain frequency",
            gain.frequency,
            0.0,
            1_000_000.0,
        )?;
    }
    if let Some(poles_zeros) = &stage.poles_zeros {
        validate_finite(
            "response normalization factor",
            poles_zeros.normalization_factor,
        )?;
        validate_range(
            "response normalization frequency",
            poles_zeros.normalization_frequency,
            0.0,
            1_000_000.0,
        )?;
        // FDSN numbers Zero and Pole elements in separate sequences, so a
        // stage with zeros 0..2 and poles 0..4 is valid and common. Pooling
        // both into one identifier set rejected real provider documents.
        for (field, values) in [
            ("zero number", &poles_zeros.zeros),
            ("pole number", &poles_zeros.poles),
        ] {
            let mut identifiers = BTreeSet::new();
            for value in values {
                if !identifiers.insert(value.number) {
                    return Err(StationXmlError::InvalidMetadata {
                        field,
                        reason: "identifiers must be unique within their own sequence",
                    });
                }
                validate_finite("pole/zero real component", value.real)?;
                validate_finite("pole/zero imaginary component", value.imaginary)?;
            }
        }
    }
    if let Some(coefficients) = &stage.coefficients {
        for value in coefficients
            .numerators
            .iter()
            .chain(&coefficients.denominators)
        {
            validate_finite("response coefficient", *value)?;
        }
    }
    if let Some(fir) = &stage.fir {
        for value in &fir.numerator_coefficients {
            validate_finite("FIR coefficient", *value)?;
        }
    }
    if let Some(decimation) = &stage.decimation {
        validate_range(
            "decimation input sample rate",
            decimation.input_sample_rate,
            f64::MIN_POSITIVE,
            1_000_000.0,
        )?;
        if decimation.factor == 0 {
            return Err(StationXmlError::InvalidMetadata {
                field: "decimation factor",
                reason: "factor must be non-zero",
            });
        }
        validate_finite("decimation delay", decimation.delay)?;
        validate_finite("decimation correction", decimation.correction)?;
    }
    Ok(())
}

fn normalized_unit(
    units: &Units,
    field: &'static str,
    profile: StationXmlAdmissionProfile,
) -> Result<Option<String>, StationXmlError> {
    if units.name.is_empty() {
        return Ok(None);
    }
    if units.name.len() > 64
        || units.name.trim() != units.name
        || !units.name.bytes().all(|byte| byte.is_ascii_graphic())
    {
        return Err(StationXmlError::InvalidMetadata {
            field,
            reason: "unit name must be bounded trimmed printable ASCII",
        });
    }
    // FDSN recommends singular `count` for digital counts. Existing profiles
    // retain their original uppercase spelling and calibration verdicts. The
    // new identity maps only the explicitly declared singular spelling to our
    // existing canonical COUNTS unit; no missing or scaled unit is inferred.
    let mut unit = units.name.to_ascii_uppercase();
    if matches!(
        profile,
        StationXmlAdmissionProfile::ProviderV4
            | StationXmlAdmissionProfile::ProviderV5
            | StationXmlAdmissionProfile::ProviderAsciiLatin1V6
    ) && unit == "COUNT"
    {
        unit = "COUNTS".to_owned();
    }
    Ok(Some(unit))
}

fn content_hash(bytes: &[u8]) -> ContentHash {
    let digest: [u8; 32] = Sha256::digest(bytes).into();
    ContentHash::from_bytes(digest)
}

fn epoch_hash(
    snapshot: ContentHash,
    source: &SourceIdentity,
    start: MetadataEpochTimestamp,
    end: Option<MetadataEpochTimestamp>,
    profile: StationXmlAdmissionProfile,
) -> Result<ContentHash, StationXmlError> {
    let mut hasher = Sha256::new();
    hasher.update(match profile {
        StationXmlAdmissionProfile::LegacyV2 => b"stationxml-channel-epoch-v1\0",
        StationXmlAdmissionProfile::ProviderV3 => b"stationxml-channel-epoch-v2\0",
        StationXmlAdmissionProfile::ProviderV4 => b"stationxml-channel-epoch-v3\0",
        StationXmlAdmissionProfile::ProviderV5 => b"stationxml-channel-epoch-v4\0",
        StationXmlAdmissionProfile::ProviderAsciiLatin1V6 => b"stationxml-channel-epoch-v5\0",
    });
    hasher.update(snapshot.as_bytes());
    hasher.update(source.canonical().as_bytes());
    hasher.update([0]);
    hash_epoch_time(&mut hasher, start, profile)?;
    if let Some(end) = end {
        hasher.update([1]);
        hash_epoch_time(&mut hasher, end, profile)?;
    } else {
        hasher.update([0]);
    }
    Ok(ContentHash::from_bytes(hasher.finalize().into()))
}

fn hash_epoch_time(
    hasher: &mut Sha256,
    value: MetadataEpochTimestamp,
    profile: StationXmlAdmissionProfile,
) -> Result<(), StationXmlError> {
    if profile == StationXmlAdmissionProfile::LegacyV2 {
        let legacy = value
            .legacy_utc()
            .map_err(|_| StationXmlError::InvalidMetadata {
                field: "epoch hash",
                reason: "legacy epoch is outside its supported range",
            })?;
        hasher.update(legacy.unix_nanos().to_be_bytes());
    } else {
        hasher.update(value.unix_nanos().to_be_bytes());
    }
    Ok(())
}

fn validate_source_url(value: &str) -> Result<(), StationXmlError> {
    if value.len() > MAX_SOURCE_URL_BYTES
        || !value.bytes().all(|byte| byte.is_ascii_graphic())
        || !value.starts_with("https://")
    {
        return Err(StationXmlError::InvalidProvenance {
            reason: "source URL must be bounded printable ASCII HTTPS",
        });
    }
    let remainder = &value["https://".len()..];
    let authority = remainder.split('/').next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return Err(StationXmlError::InvalidProvenance {
            reason: "source URL must have a non-userinfo HTTPS authority",
        });
    }
    Ok(())
}

/// Maps a declared schema version onto the exact supported constant.
fn supported_schema_version(declared: &str) -> Option<&'static str> {
    SUPPORTED_STATIONXML_SCHEMA_VERSIONS
        .into_iter()
        .find(|supported| *supported == declared)
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use eew_domain::{
        EndpointId, ProviderId, ServerReceiptTimestamp, TransportSessionId, UtcTimestamp,
    };

    use super::*;

    const SENSITIVITY: &str = r#"
<Response>
  <InstrumentSensitivity>
    <Value>2000</Value>
    <Frequency>1</Frequency>
    <InputUnits><Name>M/S</Name></InputUnits>
    <OutputUnits><Name>COUNTS</Name></OutputUnits>
  </InstrumentSensitivity>
</Response>"#;

    const COMPLETE_RESPONSE: &str = r#"
<Response>
  <InstrumentSensitivity>
    <Value>2000</Value>
    <Frequency>1</Frequency>
    <InputUnits><Name>M/S</Name></InputUnits>
    <OutputUnits><Name>COUNTS</Name></OutputUnits>
  </InstrumentSensitivity>
  <Stage number="1">
    <PolesZeros>
      <InputUnits><Name>M/S</Name></InputUnits>
      <OutputUnits><Name>COUNTS</Name></OutputUnits>
      <PzTransferFunctionType>LAPLACE (RADIANS/SECOND)</PzTransferFunctionType>
      <NormalizationFactor>1</NormalizationFactor>
      <NormalizationFrequency>1</NormalizationFrequency>
      <Zero number="0"><Real>0</Real><Imaginary>0</Imaginary></Zero>
      <Pole number="1"><Real>-1</Real><Imaginary>0</Imaginary></Pole>
    </PolesZeros>
    <StageGain><Value>1</Value><Frequency>1</Frequency></StageGain>
  </Stage>
</Response>"#;

    /// The shape SCEDC publishes for every CI channel.
    ///
    /// Sensor poles and zeros declare M/S to V, a gain-only stage declares
    /// nothing at all, and the digitizer stage declares V to COUNTS. The
    /// middle stage is a pure gain: it has no transfer function, so it has no
    /// units to declare, and StationXML puts units inside the transfer
    /// function element rather than on the stage.
    const GAIN_ONLY_MIDDLE_STAGE_RESPONSE: &str = r#"
<Response>
  <InstrumentSensitivity>
    <Value>2000</Value>
    <Frequency>1</Frequency>
    <InputUnits><Name>M/S</Name></InputUnits>
    <OutputUnits><Name>COUNTS</Name></OutputUnits>
  </InstrumentSensitivity>
  <Stage number="1">
    <PolesZeros>
      <InputUnits><Name>M/S</Name></InputUnits>
      <OutputUnits><Name>V</Name></OutputUnits>
      <PzTransferFunctionType>LAPLACE (RADIANS/SECOND)</PzTransferFunctionType>
      <NormalizationFactor>1</NormalizationFactor>
      <NormalizationFrequency>1</NormalizationFrequency>
      <Zero number="0"><Real>0</Real><Imaginary>0</Imaginary></Zero>
      <Pole number="1"><Real>-1</Real><Imaginary>0</Imaginary></Pole>
    </PolesZeros>
    <StageGain><Value>1</Value><Frequency>1</Frequency></StageGain>
  </Stage>
  <Stage number="2">
    <StageGain><Value>1</Value><Frequency>1</Frequency></StageGain>
  </Stage>
  <Stage number="3">
    <Coefficients>
      <InputUnits><Name>V</Name></InputUnits>
      <OutputUnits><Name>COUNTS</Name></OutputUnits>
      <CfTransferFunctionType>DIGITAL</CfTransferFunctionType>
    </Coefficients>
    <StageGain><Value>2000</Value><Frequency>1</Frequency></StageGain>
  </Stage>
</Response>"#;

    /// A gain-only stage declares no units because it changes none.
    ///
    /// StationXML carries a stage's units inside its transfer-function
    /// element, so a stage that only scales has nothing to declare. Reading
    /// that absence as an omission refused every response SCEDC publishes for
    /// CI, which is how it was found: the archive replay reported
    /// `MissingStageUnits` for all three components of both target stations,
    /// and the metadata was correct all along.
    #[test]
    fn a_gain_only_stage_declares_no_units_because_it_changes_none() -> Result<(), Box<dyn Error>> {
        let admitted = admit(&document(&channel(
            "2024-01-01T00:00:00Z",
            None,
            GAIN_ONLY_MIDDLE_STAGE_RESPONSE,
        )))?;
        assert_eq!(
            admitted.catalog().epochs()[0].calibration_support(),
            &CalibrationSupport::CompleteResponse
        );

        // The chain is still checked, across the stages that do declare units:
        // breaking it is still refused, and the gain stage does not paper over
        // the break.
        let broken = GAIN_ONLY_MIDDLE_STAGE_RESPONSE.replace(
            "<Coefficients>\n      <InputUnits><Name>V</Name></InputUnits>",
            "<Coefficients>\n      <InputUnits><Name>PA</Name></InputUnits>",
        );
        let broken = admit(&document(&channel("2024-01-01T00:00:00Z", None, &broken)))?;
        assert!(matches!(
            broken.catalog().epochs()[0].calibration_support(),
            CalibrationSupport::Unsupported(issues)
                if issues.contains(&StationXmlSupportIssue::ResponseUnitChainMismatch)
        ));
        Ok(())
    }

    #[test]
    fn provider_v4_normalizes_declared_count_units_without_reinterpreting_old_profiles()
    -> Result<(), Box<dyn Error>> {
        let response = GAIN_ONLY_MIDDLE_STAGE_RESPONSE.replace(
            "<OutputUnits><Name>COUNTS</Name></OutputUnits>\n      <CfTransferFunctionType>",
            "<OutputUnits><Name>count</Name></OutputUnits>\n      <CfTransferFunctionType>",
        );
        let bytes = document(&channel("2024-01-01T00:00:00Z", None, &response));
        let metadata_provenance = provenance()?;
        let read = |profile| {
            admit_stationxml(
                &bytes,
                metadata_provenance.clone().with_admission_profile(profile),
                StationXmlLimits::default(),
            )
        };
        let current = read(StationXmlAdmissionProfile::ProviderV4)?;
        assert_eq!(current.raw_document(), bytes);
        assert_eq!(current.raw_sha256(), content_hash(&bytes));
        let epoch = &current.catalog().epochs()[0];
        assert_eq!(
            epoch.calibration_support(),
            &CalibrationSupport::CompleteResponse
        );
        let model = epoch.instrument_response().ok_or("missing model")?;
        assert_eq!(model.parser_identity(), COUNT_UNIT_PARSER_IDENTITY);
        assert_eq!(model.stages()[2].output_units(), Some("COUNTS"));
        for profile in [
            StationXmlAdmissionProfile::LegacyV2,
            StationXmlAdmissionProfile::ProviderV3,
        ] {
            let old = read(profile)?;
            let old_epoch = &old.catalog().epochs()[0];
            assert!(
                matches!(old_epoch.calibration_support(), CalibrationSupport::Unsupported(issues)
                if issues.contains(&StationXmlSupportIssue::ResponseUnitChainMismatch))
            );
            let old_model = old_epoch.instrument_response().ok_or("missing old model")?;
            assert_eq!(old_model.stages()[2].output_units(), Some("COUNT"));
            assert_eq!(
                old_model.decoded_response_sha256(),
                model.decoded_response_sha256()
            );
            assert_ne!(
                old_model.retained_model_sha256(),
                model.retained_model_sha256()
            );
            assert_ne!(old_epoch.epoch_sha256(), epoch.epoch_sha256());
            assert_eq!(old.raw_sha256(), current.raw_sha256());
            assert_eq!(
                StationXmlAdmissionProfile::from_parser_identity(profile.parser_identity())?,
                profile
            );
        }
        assert_eq!(
            StationXmlAdmissionProfile::from_parser_identity(model.parser_identity())?,
            StationXmlAdmissionProfile::ProviderV4
        );
        Ok(())
    }

    #[test]
    fn provider_v4_count_alias_does_not_infer_missing_scaled_or_different_units()
    -> Result<(), Box<dyn Error>> {
        let metadata_provenance = provenance()?;
        let read = |response: &str| {
            admit_stationxml(
                &document(&channel("2024-01-01T00:00:00Z", None, response)),
                metadata_provenance
                    .clone()
                    .with_admission_profile(StationXmlAdmissionProfile::ProviderV4),
                StationXmlLimits::default(),
            )
        };
        for unit in ["count", "Count", "COUNT", "counts", "COUNTS"] {
            let snapshot = read(&GAIN_ONLY_MIDDLE_STAGE_RESPONSE.replace("COUNTS", unit))?;
            let epoch = &snapshot.catalog().epochs()[0];
            assert_eq!(epoch.output_units(), Some("COUNTS"));
            assert_eq!(
                epoch.calibration_support(),
                &CalibrationSupport::CompleteResponse
            );
        }
        for unit in ["", "MCOUNT", "COUNT/S", "COUNTS/S", "COUNTER", "V"] {
            let snapshot = read(&GAIN_ONLY_MIDDLE_STAGE_RESPONSE.replace("COUNTS", unit))?;
            assert!(
                matches!(snapshot.catalog().epochs()[0].calibration_support(), CalibrationSupport::Unsupported(issues)
                if issues.contains(&StationXmlSupportIssue::OutputUnitsAreNotCounts))
            );
        }
        let mismatched = GAIN_ONLY_MIDDLE_STAGE_RESPONSE
            .replace(
                "<Coefficients>\n      <InputUnits><Name>V</Name></InputUnits>",
                "<Coefficients>\n      <InputUnits><Name>PA</Name></InputUnits>",
            )
            .replace("COUNTS", "count");
        assert!(
            matches!(read(&mismatched)?.catalog().epochs()[0].calibration_support(), CalibrationSupport::Unsupported(issues)
            if issues.contains(&StationXmlSupportIssue::ResponseUnitChainMismatch))
        );
        Ok(())
    }

    const MULTI_STAGE_RESPONSE: &str = r#"
<Response>
  <InstrumentSensitivity>
    <Value>3200000</Value>
    <Frequency>5</Frequency>
    <InputUnits><Name>M/S</Name></InputUnits>
    <OutputUnits><Name>COUNTS</Name></OutputUnits>
  </InstrumentSensitivity>
  <Stage number="1">
    <PolesZeros>
      <InputUnits><Name>M/S</Name></InputUnits>
      <OutputUnits><Name>V</Name></OutputUnits>
      <PzTransferFunctionType>LAPLACE (RADIANS/SECOND)</PzTransferFunctionType>
      <NormalizationFactor>2</NormalizationFactor>
      <NormalizationFrequency>5</NormalizationFrequency>
      <Zero number="0"><Real>0</Real><Imaginary>0</Imaginary></Zero>
      <Pole number="1"><Real>-3</Real><Imaginary>4</Imaginary></Pole>
    </PolesZeros>
    <StageGain><Value>32</Value><Frequency>5</Frequency></StageGain>
  </Stage>
  <Stage number="2">
    <Coefficients>
      <InputUnits><Name>V</Name></InputUnits>
      <OutputUnits><Name>V</Name></OutputUnits>
      <CfTransferFunctionType>DIGITAL</CfTransferFunctionType>
      <Numerator number="0">0.25</Numerator>
      <Numerator number="1">0.5</Numerator>
      <Denominator number="0">1</Denominator>
      <Denominator number="1">-0.1</Denominator>
    </Coefficients>
    <Decimation>
      <InputSampleRate>200</InputSampleRate>
      <Factor>2</Factor>
      <Offset>1</Offset>
      <Delay>0.015</Delay>
      <Correction>0.005</Correction>
    </Decimation>
    <StageGain><Value>2</Value><Frequency>5</Frequency></StageGain>
  </Stage>
  <Stage number="3">
    <FIR>
      <InputUnits><Name>V</Name></InputUnits>
      <OutputUnits><Name>V</Name></OutputUnits>
      <Symmetry>EVEN</Symmetry>
      <NumeratorCoefficient number="0">0.2</NumeratorCoefficient>
      <NumeratorCoefficient number="1">0.6</NumeratorCoefficient>
      <NumeratorCoefficient number="2">0.2</NumeratorCoefficient>
    </FIR>
    <StageGain><Value>1</Value><Frequency>5</Frequency></StageGain>
  </Stage>
  <Stage number="4">
    <PolesZeros>
      <InputUnits><Name>V</Name></InputUnits>
      <OutputUnits><Name>COUNTS</Name></OutputUnits>
      <PzTransferFunctionType>LAPLACE (RADIANS/SECOND)</PzTransferFunctionType>
      <NormalizationFactor>1</NormalizationFactor>
      <NormalizationFrequency>5</NormalizationFrequency>
    </PolesZeros>
    <StageGain><Value>50000</Value><Frequency>5</Frequency></StageGain>
  </Stage>
</Response>"#;

    fn channel(start: &str, end: Option<&str>, response: &str) -> String {
        let end = end.map_or_else(String::new, |value| format!(r#" endDate="{value}""#));
        format!(
            r#"<Channel code="HHZ" locationCode="00" startDate="{start}"{end}>
  <Latitude>48.0</Latitude>
  <Longitude>2.0</Longitude>
  <Elevation>100.0</Elevation>
  <Depth>1.0</Depth>
  <Azimuth>0.0</Azimuth>
  <Dip>-90.0</Dip>
  <SampleRate>100.0</SampleRate>
  <Sensor><Model>Trillium</Model><SerialNumber>S-1</SerialNumber></Sensor>
  <DataLogger><Model>Centaur</Model><SerialNumber>D-1</SerialNumber></DataLogger>
  {response}
</Channel>"#
        )
    }

    fn document(channels: &str) -> Vec<u8> {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Source>fixture-authority</Source>
  <Sender>fixture-sender</Sender>
  <Created>2026-08-14T00:00:00Z</Created>
  <Network code="FR" startDate="2020-01-01T00:00:00Z">
    <Station code="TEST" startDate="2020-01-01T00:00:00Z">
      <Latitude>48.0</Latitude>
      <Longitude>2.0</Longitude>
      <Elevation>100.0</Elevation>
      <Site><Name>Fixture site</Name></Site>
      {channels}
    </Station>
  </Network>
</FDSNStationXML>"#
        )
        .into_bytes()
    }

    fn provenance() -> Result<StationXmlSnapshotProvenance, Box<dyn Error>> {
        Ok(StationXmlSnapshotProvenance::new(
            ProviderId::new("epos-france")?,
            EndpointId::new("station-service")?,
            TransportSessionId::new("fixture-session")?,
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_776_297_600_000_000_000)?),
            "https://fixture.invalid/fdsnws/station/1/query",
        )?)
    }

    fn admit(document: &[u8]) -> Result<AdmittedStationXmlSnapshot, StationXmlError> {
        let provenance = provenance().map_err(|_| StationXmlError::InvalidProvenance {
            reason: "test provenance construction failed",
        })?;
        admit_stationxml(document, provenance, StationXmlLimits::default())
    }

    #[test]
    fn exact_snapshot_and_sensitivity_only_epoch_are_admitted() -> Result<(), Box<dyn Error>> {
        let bytes = document(&channel(
            "2024-01-01T00:00:00Z",
            Some("2025-01-01T00:00:00Z"),
            SENSITIVITY,
        ));
        let snapshot = admit(&bytes)?;
        assert_eq!(snapshot.raw_document(), bytes);
        assert_eq!(snapshot.namespace(), STATIONXML_NAMESPACE);
        assert_eq!(snapshot.schema_version(), "1.2");
        assert_eq!(snapshot.document_source(), "fixture-authority");
        assert_eq!(snapshot.document_sender(), Some("fixture-sender"));
        assert_eq!(snapshot.counts().networks, 1);
        assert_eq!(snapshot.counts().stations, 1);
        assert_eq!(snapshot.counts().channels, 1);
        assert_eq!(snapshot.catalog().epochs().len(), 1);

        let epoch = &snapshot.catalog().epochs()[0];
        assert_eq!(epoch.source().original(), "FR.TEST.00.HHZ");
        assert_eq!(epoch.source().canonical(), "FDSN:FR_TEST_00_H_H_Z");
        assert_eq!(epoch.snapshot_sha256(), snapshot.raw_sha256());
        assert_eq!(epoch.sample_rate_hz(), 100.0);
        assert_eq!(epoch.input_units(), Some("M/S"));
        assert_eq!(epoch.output_units(), Some("COUNTS"));
        assert_eq!(epoch.sensor_model(), Some("Trillium"));
        assert_eq!(epoch.data_logger_serial_number(), Some("D-1"));
        assert_eq!(
            epoch.calibration_support(),
            &CalibrationSupport::SensitivityOnly
        );
        Ok(())
    }

    #[test]
    fn provider_profile_preserves_ascii_bytes_utc_convention_and_wide_epoch_bounds()
    -> Result<(), Box<dyn Error>> {
        let text = String::from_utf8(document(&channel(
            "2024-01-01T00:00:00Z",
            Some("2500-12-31T23:59:59Z"),
            SENSITIVITY,
        )))?
        .replace("encoding=\"UTF-8\"", "encoding=\"ASCII\"")
        .replace("00:00:00Z", "00:00:00")
        .replace("23:59:59Z", "23:59:59");
        assert!(admit(text.as_bytes()).is_err());
        let snapshot = admit_stationxml(
            text.as_bytes(),
            provenance()?.with_admission_profile(StationXmlAdmissionProfile::ProviderV3),
            StationXmlLimits::default(),
        )?;
        assert_eq!(snapshot.raw_document(), text.as_bytes());
        assert_eq!(snapshot.raw_sha256(), content_hash(text.as_bytes()));
        let conventions = snapshot
            .admission_conventions()
            .ok_or("missing conventions")?;
        assert!(conventions.ascii_declaration);
        assert_eq!(conventions.timezone_free_utc_values, 5);
        let epoch = &snapshot.catalog().epochs()[0];
        assert_eq!(epoch.start_utc().unix_nanos(), 1_704_067_200_000_000_000);
        assert_eq!(
            epoch.end_utc().ok_or("missing declared end")?.unix_nanos(),
            16_756_761_599_000_000_000
        );
        assert_eq!(
            epoch
                .instrument_response()
                .ok_or("missing response")?
                .parser_identity(),
            PROVIDER_PARSER_IDENTITY
        );
        assert_eq!(
            serde_json::to_value(epoch)?["end_utc"],
            "16756761599000000000"
        );
        for invalid in [
            text.replace("fixture-authority", "non-ASCII-\u{e9}"),
            text.replace("encoding=\"ASCII\"", "encoding=\"ISO-8859-1\""),
            text.replace("2024-01-01T00:00:00", "2024-01-01T00:00:00.1234567891"),
            text.replace("2024-01-01T00:00:00", "2024-01-01T00:00:60"),
            text.replace("2500-12-31T23:59:59", "2023-12-31T23:59:59"),
            text.replace("2500-12-31T23:59:59", "10000-12-31T23:59:59"),
        ] {
            assert!(
                admit_stationxml(
                    invalid.as_bytes(),
                    provenance()?.with_admission_profile(StationXmlAdmissionProfile::ProviderV3),
                    StationXmlLimits::default()
                )
                .is_err()
            );
        }
        Ok(())
    }

    #[test]
    fn ascii_latin1_profile_preserves_original_bytes_and_response_lineage()
    -> Result<(), Box<dyn Error>> {
        let utf8 = String::from_utf8(document(&channel(
            "2024-01-01T00:00:00Z",
            Some("2026-01-01T00:00:00Z"),
            SENSITIVITY,
        )))?;
        let original = utf8.replace("encoding=\"UTF-8\"", "encoding='iso-8859-1'");
        let read = |bytes: &[u8], profile| {
            admit_stationxml(
                bytes,
                provenance()?.with_admission_profile(profile),
                StationXmlLimits::default(),
            )
            .map_err(Into::<Box<dyn Error>>::into)
        };
        for profile in [
            StationXmlAdmissionProfile::LegacyV2,
            StationXmlAdmissionProfile::ProviderV3,
            StationXmlAdmissionProfile::ProviderV4,
            StationXmlAdmissionProfile::ProviderV5,
        ] {
            assert!(read(original.as_bytes(), profile).is_err());
        }
        let profile = StationXmlAdmissionProfile::ProviderAsciiLatin1V6;
        let snapshot = read(original.as_bytes(), profile)?;
        let reference = read(utf8.as_bytes(), StationXmlAdmissionProfile::ProviderV5)?;
        assert_eq!(
            StationXmlAdmissionProfile::from_parser_identity(
                snapshot.provenance().parser_identity()
            )?,
            profile
        );
        assert_eq!(snapshot.raw_document(), original.as_bytes());
        assert_eq!(snapshot.raw_sha256(), content_hash(original.as_bytes()));
        let conventions = snapshot
            .admission_conventions()
            .ok_or("missing conventions")?;
        assert!(conventions.ascii_latin1_declaration);
        assert!(!conventions.ascii_declaration);
        let epoch = &snapshot.catalog().epochs()[0];
        let reference = &reference.catalog().epochs()[0];
        assert_eq!(epoch.source(), reference.source());
        assert_eq!(epoch.start_utc(), reference.start_utc());
        assert_eq!(epoch.end_utc(), reference.end_utc());
        assert_eq!(epoch.input_units(), reference.input_units());
        assert_eq!(epoch.output_units(), reference.output_units());
        assert_eq!(epoch.response_sha256(), reference.response_sha256());
        assert_ne!(epoch.epoch_sha256(), reference.epoch_sha256());
        let response = epoch
            .instrument_response()
            .ok_or("missing admitted response")?;
        assert_eq!(response.parser_identity(), ASCII_LATIN1_PARSER_IDENTITY);
        assert_eq!(response.snapshot_sha256(), snapshot.raw_sha256());
        Ok(())
    }

    #[test]
    fn ascii_latin1_profile_refuses_high_bits_conflicting_declarations_and_xml_faults()
    -> Result<(), Box<dyn Error>> {
        let original = String::from_utf8(document(&channel(
            "2024-01-01T00:00:00Z",
            None,
            SENSITIVITY,
        )))?
        .replace("encoding=\"UTF-8\"", "encoding=\"ISO-8859-1\"");
        let read = |bytes: &[u8], limits| -> Result<_, Box<dyn Error>> {
            Ok(admit_stationxml(
                bytes,
                provenance()?
                    .with_admission_profile(StationXmlAdmissionProfile::ProviderAsciiLatin1V6),
                limits,
            )?)
        };
        let limits = StationXmlLimits::default();
        let utf8_high_bit = original.replace("fixture-authority", "fixture-\u{e9}");
        let latin1_high_bit = utf8_high_bit.replace("\u{e9}", "@");
        let latin1_high_bit = latin1_high_bit
            .bytes()
            .map(|byte| if byte == b'@' { 0xe9 } else { byte })
            .collect::<Vec<_>>();
        for bytes in [utf8_high_bit.as_bytes(), &latin1_high_bit] {
            let Err(error) = read(bytes, limits) else {
                return Err("high bits under ISO declaration were accepted".into());
            };
            assert!(matches!(
                error.downcast_ref::<StationXmlError>(),
                Some(StationXmlError::ProhibitedConstruct {
                    construct: ASCII_LATIN1_REQUIRED
                })
            ));
        }
        for invalid in [
            original.replace(
                "encoding=\"ISO-8859-1\"",
                "encoding=\"UTF-8\" encoding=\"ISO-8859-1\"",
            ),
            original.replace("ISO-8859-1", "windows-1252"),
            original.replace("?>", "?>\n<!DOCTYPE FDSNStationXML []>"),
            original.replace("fixture-authority", "&unknown;"),
            format!("\u{feff}{original}"),
        ] {
            assert!(
                read(invalid.as_bytes(), limits).is_err(),
                "incompatible document admitted"
            );
        }
        let smaller = StationXmlLimits::new(StationXmlLimitConfig {
            max_document_bytes: original.len() - 1,
            ..StationXmlLimitConfig::default()
        })?;
        let Err(error) = read(original.as_bytes(), smaller) else {
            return Err("ignored original size limit".into());
        };
        assert!(matches!(
            error.downcast_ref::<StationXmlError>(),
            Some(StationXmlError::DocumentTooLarge { .. })
        ));
        Ok(())
    }

    #[test]
    fn ascii_latin1_profile_requires_a_well_formed_xml_declaration() -> Result<(), Box<dyn Error>> {
        let original = String::from_utf8(document(&channel(
            "2024-01-01T00:00:00Z",
            None,
            SENSITIVITY,
        )))?;
        let read = |source: &str| {
            admit_stationxml(
                source.as_bytes(),
                provenance()?
                    .with_admission_profile(StationXmlAdmissionProfile::ProviderAsciiLatin1V6),
                StationXmlLimits::default(),
            )
            .map_err(Into::<Box<dyn Error>>::into)
        };
        let valid = original.replace(
            r#"encoding="UTF-8""#,
            r#"encoding="ISO-8859-1" standalone="yes""#,
        );
        assert!(
            read(&valid)?
                .admission_conventions()
                .is_some_and(|conventions| { conventions.ascii_latin1_declaration })
        );
        let malformed = [
            (
                "standalone value",
                valid.replace(r#"standalone="yes""#, r#"standalone="true""#),
            ),
            (
                "attribute order",
                valid.replace(
                    r#"encoding="ISO-8859-1" standalone="yes""#,
                    r#"standalone="yes" encoding="ISO-8859-1""#,
                ),
            ),
            (
                "adjacent declaration attributes",
                valid.replace(r#"1.0" encoding"#, r#"1.0"encoding"#),
            ),
            ("declaration placement", format!("<!-- prefix -->{valid}")),
        ];
        for (case, input) in malformed {
            assert!(read(&input).is_err(), "admitted malformed {case}");
        }
        Ok(())
    }

    #[test]
    fn provider_profile_checks_parent_containment_overlap_and_exact_future_boundaries()
    -> Result<(), Box<dyn Error>> {
        let first = channel(
            "2024-01-01T00:00:00Z",
            Some("2500-01-01T00:00:00Z"),
            SENSITIVITY,
        );
        let second = channel(
            "2500-01-01T00:00:00Z",
            Some("2501-01-01T00:00:00Z"),
            SENSITIVITY,
        );
        let bytes = document(&format!("{first}{second}"));
        let read = |bytes: &[u8]| {
            admit_stationxml(
                bytes,
                provenance()
                    .map_err(|_| StationXmlError::InvalidTimestamp { field: "fixture" })?
                    .with_admission_profile(StationXmlAdmissionProfile::ProviderV3),
                StationXmlLimits::default(),
            )
        };
        let snapshot = read(&bytes)?;
        assert_eq!(snapshot.catalog().epochs().len(), 2);
        assert_eq!(
            snapshot.catalog().epochs()[0].end_utc(),
            Some(snapshot.catalog().epochs()[1].start_utc())
        );
        let overlap = document(&format!(
            "{first}{}",
            second.replace("startDate=\"2500", "startDate=\"2499")
        ));
        assert!(matches!(
            read(&overlap),
            Err(StationXmlError::OverlappingEpoch { .. })
        ));
        let wrong_parent = String::from_utf8(bytes)?.replace(
            "<Station code=\"TEST\"",
            "<Station endDate=\"2499-01-01T00:00:00Z\" code=\"TEST\"",
        );
        assert!(read(wrong_parent.as_bytes()).is_err());
        Ok(())
    }

    #[test]
    fn catalog_lookup_is_start_inclusive_and_end_exclusive() -> Result<(), Box<dyn Error>> {
        let first = channel(
            "2024-01-01T00:00:00Z",
            Some("2024-06-01T00:00:00Z"),
            SENSITIVITY,
        );
        let second = channel(
            "2024-06-01T00:00:00Z",
            Some("2025-01-01T00:00:00Z"),
            SENSITIVITY,
        );
        let snapshot = admit(&document(&format!("{first}\n{second}")))?;
        let boundary = UtcTimestamp::from_unix_nanos(1_717_200_000_000_000_000)?;
        let resolved = snapshot
            .catalog()
            .resolve("FDSN:FR_TEST_00_H_H_Z", boundary)
            .ok_or("boundary epoch was not resolved")?;
        assert_eq!(resolved.start_utc(), boundary);
        let before = UtcTimestamp::from_unix_nanos(boundary.unix_nanos() - 1)?;
        assert_ne!(
            snapshot
                .catalog()
                .resolve("FDSN:FR_TEST_00_H_H_Z", before)
                .ok_or("first epoch was not resolved")?
                .start_utc(),
            boundary
        );
        let end = UtcTimestamp::from_unix_nanos(1_735_689_600_000_000_000)?;
        assert!(
            snapshot
                .catalog()
                .resolve("FDSN:FR_TEST_00_H_H_Z", end)
                .is_none()
        );
        Ok(())
    }

    #[test]
    fn overlapping_channel_epochs_are_rejected() {
        let first = channel(
            "2024-01-01T00:00:00Z",
            Some("2024-07-01T00:00:00Z"),
            SENSITIVITY,
        );
        let second = channel(
            "2024-06-01T00:00:00Z",
            Some("2025-01-01T00:00:00Z"),
            SENSITIVITY,
        );
        let error = admit(&document(&format!("{first}\n{second}")));
        assert!(matches!(
            error,
            Err(StationXmlError::OverlappingEpoch { .. })
        ));
    }

    #[test]
    fn complete_response_is_distinct_from_sensitivity_only() -> Result<(), Box<dyn Error>> {
        let snapshot = admit(&document(&channel(
            "2024-01-01T00:00:00Z",
            None,
            COMPLETE_RESPONSE,
        )))?;
        let epoch = &snapshot.catalog().epochs()[0];
        assert_eq!(epoch.response_stage_count(), 1);
        assert!(epoch.response_sha256().is_some());
        assert_eq!(
            epoch.calibration_support(),
            &CalibrationSupport::CompleteResponse
        );
        assert_eq!(snapshot.counts().response_stages, 1);
        assert_eq!(snapshot.counts().response_values, 2);
        Ok(())
    }

    #[test]
    fn project_owned_response_model_retains_every_supported_stage_family()
    -> Result<(), Box<dyn Error>> {
        let bytes = document(&channel("2024-01-01T00:00:00Z", None, MULTI_STAGE_RESPONSE));
        let snapshot = admit(&bytes)?;
        let epoch = &snapshot.catalog().epochs()[0];
        let response = epoch
            .instrument_response()
            .ok_or("instrument response was not retained")?;
        assert_eq!(
            response.schema_version(),
            ADMITTED_INSTRUMENT_RESPONSE_SCHEMA
        );
        assert_eq!(response.parser_identity(), PARSER_IDENTITY);
        assert_eq!(response.snapshot_sha256(), snapshot.raw_sha256());
        assert_eq!(
            Some(response.decoded_response_sha256()),
            epoch.response_sha256()
        );
        assert_ne!(
            response.retained_model_sha256(),
            response.decoded_response_sha256()
        );
        let sensitivity = response
            .sensitivity()
            .ok_or("instrument sensitivity was not retained")?;
        assert_eq!(sensitivity.value(), 3_200_000.0);
        assert_eq!(sensitivity.frequency_hz(), 5.0);
        assert_eq!(sensitivity.input_units(), Some("M/S"));
        assert_eq!(sensitivity.output_units(), Some("COUNTS"));

        let stages = response.stages();
        assert_eq!(stages.len(), 4);
        assert_eq!(
            stages
                .iter()
                .map(|stage| stage.number())
                .collect::<Vec<_>>(),
            vec![1, 2, 3, 4]
        );
        assert_eq!(
            stages
                .iter()
                .map(|stage| stage.transfer_function().kind())
                .collect::<Vec<_>>(),
            vec![
                ResponseTransferFunctionKind::PolesZeros,
                ResponseTransferFunctionKind::Coefficients,
                ResponseTransferFunctionKind::Fir,
                ResponseTransferFunctionKind::GainOnly,
            ]
        );
        assert_eq!(stages[0].input_units(), Some("M/S"));
        assert_eq!(stages[0].output_units(), Some("V"));
        assert_eq!(stages[0].stage_gain().map(|gain| gain.value()), Some(32.0));
        assert!(matches!(
            stages[0].transfer_function(),
            AdmittedResponseTransferFunction::PolesZeros {
                transfer_function_type:
                    ResponsePoleZeroTransferFunction::LaplaceRadiansPerSecond,
                normalization_factor: 2.0,
                normalization_frequency_hz: 5.0,
                zeros,
                poles,
            } if zeros == &[AdmittedPoleZero { number: 0, real: 0.0, imaginary: 0.0 }]
                && poles == &[AdmittedPoleZero { number: 1, real: -3.0, imaginary: 4.0 }]
        ));
        assert!(matches!(
            stages[1].transfer_function(),
            AdmittedResponseTransferFunction::Coefficients {
                transfer_function_type: ResponseCoefficientTransferFunction::Digital,
                numerators,
                denominators,
            } if numerators == &[0.25, 0.5] && denominators == &[1.0, -0.1]
        ));
        let decimation = stages[1]
            .decimation()
            .ok_or("stage decimation was not retained")?;
        assert_eq!(decimation.input_sample_rate_hz(), 200.0);
        assert_eq!(decimation.factor(), 2);
        assert_eq!(decimation.offset(), 1);
        assert_eq!(decimation.delay_seconds(), 0.015);
        assert_eq!(decimation.correction_seconds(), 0.005);
        assert!(matches!(
            stages[2].transfer_function(),
            AdmittedResponseTransferFunction::Fir {
                symmetry: ResponseFirSymmetry::Even,
                numerator_coefficients,
            } if numerator_coefficients == &[0.2, 0.6, 0.2]
        ));
        assert_eq!(stages[3].input_units(), Some("V"));
        assert_eq!(stages[3].output_units(), Some("COUNTS"));
        assert_eq!(
            stages[3]
                .stage_gain()
                .map(|gain| (gain.value(), gain.frequency_hz())),
            Some((50_000.0, 5.0))
        );
        assert_eq!(
            epoch.calibration_support(),
            &CalibrationSupport::CompleteResponse
        );
        assert_eq!(snapshot.counts().response_stages, 4);
        assert_eq!(snapshot.counts().response_values, 9);
        Ok(())
    }

    #[test]
    fn retained_response_identity_is_deterministic_and_content_sensitive()
    -> Result<(), Box<dyn Error>> {
        let bytes = document(&channel("2024-01-01T00:00:00Z", None, MULTI_STAGE_RESPONSE));
        let first = admit(&bytes)?;
        let second = admit(&bytes)?;
        let first_response = first.catalog().epochs()[0]
            .instrument_response()
            .ok_or("first response was not retained")?;
        let second_response = second.catalog().epochs()[0]
            .instrument_response()
            .ok_or("second response was not retained")?;
        assert_eq!(first_response, second_response);
        assert_eq!(
            first_response.retained_model_sha256(),
            second_response.retained_model_sha256()
        );
        assert!(
            first_response
                .stages()
                .windows(2)
                .all(|pair| pair[0].decoded_stage_sha256() != pair[1].decoded_stage_sha256())
        );

        let changed = String::from_utf8_lossy(&bytes).replace(
            "<Numerator number=\"0\">0.25</Numerator>",
            "<Numerator number=\"0\">0.3</Numerator>",
        );
        let changed = admit(changed.as_bytes())?;
        let changed_response = changed.catalog().epochs()[0]
            .instrument_response()
            .ok_or("changed response was not retained")?;
        assert_ne!(
            first_response.decoded_response_sha256(),
            changed_response.decoded_response_sha256()
        );
        assert_ne!(
            first_response.retained_model_sha256(),
            changed_response.retained_model_sha256()
        );
        Ok(())
    }

    #[test]
    fn sensitivity_only_and_unsupported_responses_remain_auditable() -> Result<(), Box<dyn Error>> {
        let sensitivity_only = admit(&document(&channel(
            "2024-01-01T00:00:00Z",
            None,
            SENSITIVITY,
        )))?;
        let response = sensitivity_only.catalog().epochs()[0]
            .instrument_response()
            .ok_or("sensitivity-only response was not retained")?;
        assert!(response.stages().is_empty());
        assert!(response.sensitivity().is_some());

        let mismatched = COMPLETE_RESPONSE.replace(
            "<PolesZeros>\n      <InputUnits><Name>M/S</Name>",
            "<PolesZeros>\n      <InputUnits><Name>M/S**2</Name>",
        );
        let mismatched = admit(&document(&channel(
            "2024-01-01T00:00:00Z",
            None,
            &mismatched,
        )))?;
        let epoch = &mismatched.catalog().epochs()[0];
        assert!(epoch.instrument_response().is_some());
        assert!(matches!(
            epoch.calibration_support(),
            CalibrationSupport::Unsupported(issues)
                if issues.contains(&StationXmlSupportIssue::ResponseUnitChainMismatch)
        ));

        let missing = admit(&document(&channel("2024-01-01T00:00:00Z", None, "")))?;
        assert!(
            missing.catalog().epochs()[0]
                .instrument_response()
                .is_none()
        );
        Ok(())
    }

    #[test]
    fn dtd_and_custom_entities_are_rejected_before_decoding() {
        let valid = document(&channel("2024-01-01T00:00:00Z", None, SENSITIVITY));
        let dtd =
            String::from_utf8_lossy(&valid).replace("?>\n", "?>\n<!DOCTYPE FDSNStationXML>\n");
        assert!(matches!(
            admit(dtd.as_bytes()),
            Err(StationXmlError::ProhibitedConstruct {
                construct: "document type definition"
            })
        ));

        let custom = String::from_utf8_lossy(&valid).replace(
            "<Source>fixture-authority</Source>",
            "<Source>&custom;</Source>",
        );
        assert!(matches!(
            admit(custom.as_bytes()),
            Err(StationXmlError::ProhibitedConstruct {
                construct: "custom entity reference"
            })
        ));
    }

    #[test]
    fn namespace_schema_and_root_attributes_are_exact() {
        let valid = document(&channel("2024-01-01T00:00:00Z", None, SENSITIVITY));
        let with_schema_location = String::from_utf8_lossy(&valid).replace(
            r#"<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">"#,
            r#"<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xsi:schemaLocation="http://www.fdsn.org/xml/station/1 https://www.fdsn.org/xml/station/fdsn-station-1.2.xsd" schemaVersion="1.2">"#,
        );
        assert!(admit(with_schema_location.as_bytes()).is_ok());
        let incomplete_schema_location = with_schema_location.replace(
            r#"xsi:schemaLocation="http://www.fdsn.org/xml/station/1 https://www.fdsn.org/xml/station/fdsn-station-1.2.xsd""#,
            r#"xsi:schemaLocation="http://www.fdsn.org/xml/station/1""#,
        );
        assert!(matches!(
            admit(incomplete_schema_location.as_bytes()),
            Err(StationXmlError::InvalidRoot { .. })
        ));
        for invalid in [
            String::from_utf8_lossy(&valid).replace(
                "http://www.fdsn.org/xml/station/1",
                "https://example.invalid/station",
            ),
            String::from_utf8_lossy(&valid)
                .replace("schemaVersion=\"1.2\"", "schemaVersion=\"1.0\""),
            String::from_utf8_lossy(&valid)
                .replace("schemaVersion=\"1.2\"", "schemaVersion=\"2.0\""),
            String::from_utf8_lossy(&valid).replace("schemaVersion=\"1.2\"", "schemaVersion=\"\""),
            String::from_utf8_lossy(&valid).replace(
                "schemaVersion=\"1.2\"",
                "schemaVersion=\"1.2\" surprise=\"true\"",
            ),
        ] {
            assert!(matches!(
                admit(invalid.as_bytes()),
                Err(StationXmlError::InvalidRoot { .. })
            ));
        }
    }

    #[test]
    fn earthscope_station_annotation_keeps_exact_source_and_calibration()
    -> Result<(), Box<dyn Error>> {
        let base = String::from_utf8(document(&channel(
            "2024-01-01T00:00:00",
            None,
            COMPLETE_RESPONSE,
        )))?;
        let base = base.replace("2026-08-14T00:00:00Z", "2026-08-14T00:00:00");
        let earthscope = base
            .replace(
                r#"schemaVersion="1.2""#,
                r#"schemaVersion="1.2" xmlns:iris="http://www.fdsn.org/xml/station/1/iris""#,
            )
            .replace(
                r#"<Station code="TEST""#,
                r#"<Station code="TEST" iris:alternateNetworkCodes="_FDSN,IU""#,
            );
        for old in [
            StationXmlAdmissionProfile::LegacyV2,
            StationXmlAdmissionProfile::ProviderV3,
            StationXmlAdmissionProfile::ProviderV4,
        ] {
            assert!(matches!(
                admit_stationxml(
                    earthscope.as_bytes(),
                    provenance()?.with_admission_profile(old),
                    StationXmlLimits::default()
                ),
                Err(StationXmlError::InvalidRoot { .. })
            ));
        }
        let profile = StationXmlAdmissionProfile::ProviderV5;
        let provider = provenance()?.with_admission_profile(profile);
        let parse = |xml: &str| {
            admit_stationxml(
                xml.as_bytes(),
                provider.clone(),
                StationXmlLimits::default(),
            )
        };
        let plain = parse(&base)?;
        let annotated = parse(&earthscope)?;
        assert_eq!(
            annotated.provenance().parser_identity(),
            profile.parser_identity()
        );
        assert_eq!(annotated.counts(), plain.counts());
        let [plain_epoch] = plain.catalog().epochs() else {
            return Err("one authored channel expected".into());
        };
        let [annotated_epoch] = annotated.catalog().epochs() else {
            return Err("annotation altered the admitted channel population".into());
        };
        assert_eq!(
            annotated_epoch.source().canonical(),
            "FDSN:FR_TEST_00_H_H_Z"
        );
        assert_eq!(annotated_epoch.source(), plain_epoch.source());
        assert_eq!(
            annotated_epoch.calibration_support(),
            &CalibrationSupport::CompleteResponse
        );
        assert_eq!(
            annotated_epoch.response_sha256(),
            plain_epoch.response_sha256()
        );
        assert_eq!(
            annotated_epoch.snapshot_sha256(),
            content_hash(earthscope.as_bytes())
        );
        assert_ne!(annotated_epoch.epoch_sha256(), plain_epoch.epoch_sha256());
        Ok(())
    }

    #[test]
    fn earthscope_namespace_refuses_unknown_processing_and_bindings() -> Result<(), Box<dyn Error>>
    {
        let base = String::from_utf8(document(&channel(
            "2024-01-01T00:00:00Z",
            None,
            COMPLETE_RESPONSE,
        )))?;
        let bound = base.replace(
            r#"schemaVersion="1.2""#,
            r#"schemaVersion="1.2" xmlns:iris="http://www.fdsn.org/xml/station/1/iris""#,
        );
        let provider = provenance()?.with_admission_profile(StationXmlAdmissionProfile::ProviderV5);
        let read = |xml: &str| {
            admit_stationxml(
                xml.as_bytes(),
                provider.clone(),
                StationXmlLimits::default(),
            )
        };
        assert!(read(&bound).is_ok());
        for invalid in [
            bound.replace(IRIS_NAMESPACE, "https://example.invalid/iris"),
            bound.replace("xmlns:iris=", "xmlns:other="),
            base.replace(
                r#"<Station code="TEST""#,
                r#"<Station code="TEST" iris:alternateNetworkCodes="NEW""#,
            ),
            bound.replace(
                "<Response>",
                r#"<Response iris:alternateNetworkCodes="NEW">"#,
            ),
            bound.replace("<Response>", r#"<Response iris:scale="2">"#),
            bound.replace("<Response>", r#"<Response xsi:type="Unreviewed">"#),
            bound.replace(
                "<Response>",
                r#"<Response xmlns:iris="https://example.invalid/iris">"#,
            ),
            bound.replace("<Response>", "<Response><iris:Delay/>"),
        ] {
            assert!(read(&invalid).is_err());
        }
        Ok(())
    }

    #[test]
    fn required_root_children_follow_the_stationxml_schema_sequence() {
        let valid = document(&channel("2024-01-01T00:00:00Z", None, SENSITIVITY));
        let valid = String::from_utf8_lossy(&valid);
        let invalid = [
            valid.replace("  <Source>fixture-authority</Source>\n", ""),
            valid.replace(
                "  <Source>fixture-authority</Source>\n  <Sender>fixture-sender</Sender>\n  <Created>2026-08-14T00:00:00Z</Created>",
                "  <Created>2026-08-14T00:00:00Z</Created>\n  <Source>fixture-authority</Source>\n  <Sender>fixture-sender</Sender>",
            ),
            valid.replace(
                "  <Source>fixture-authority</Source>",
                "  <Source>fixture-authority</Source>\n  <Source>duplicate</Source>",
            ),
            valid.replace(
                "  <Created>2026-08-14T00:00:00Z</Created>",
                "  <Created>2026-08-14T00:00:00Z</Created>\n  <Unexpected/>",
            ),
            valid.replace("  <Created>2026-08-14T00:00:00Z</Created>\n", ""),
            concat!(
                "<FDSNStationXML xmlns=\"http://www.fdsn.org/xml/station/1\" ",
                "schemaVersion=\"1.2\"><Source>fixture</Source>",
                "<Created>2026-08-14T00:00:00Z</Created></FDSNStationXML>"
            )
            .to_owned(),
        ];
        for document in invalid {
            assert!(matches!(
                admit(document.as_bytes()),
                Err(StationXmlError::InvalidRoot { .. })
            ));
        }
    }

    /// 1.1 is the version operators actually publish. Every SCEDC
    /// `FDSNstationXML/CI` document observed on 2026-08-17 declared 1.1, so
    /// admitting only 1.2 rejected the real metadata for every station in the
    /// corpus and left response correction, units, and orientation unreachable
    /// on real records.
    #[test]
    fn both_supported_schema_versions_are_admitted_and_recorded() -> Result<(), Box<dyn Error>> {
        let valid = document(&channel("2024-01-01T00:00:00Z", None, SENSITIVITY));
        let admitted_1_2 = admit(&valid)?;
        assert_eq!(admitted_1_2.schema_version(), "1.2");

        let as_1_1 = String::from_utf8_lossy(&valid)
            .replace("schemaVersion=\"1.2\"", "schemaVersion=\"1.1\"");
        let admitted_1_1 = admit(as_1_1.as_bytes())?;
        // The snapshot must report what the document declared, not a constant.
        assert_eq!(admitted_1_1.schema_version(), "1.1");
        assert_eq!(
            admitted_1_1.catalog().epochs().len(),
            admitted_1_2.catalog().epochs().len()
        );
        Ok(())
    }

    #[test]
    fn timezone_free_document_and_epoch_dates_are_rejected() {
        let valid = document(&channel("2024-01-01T00:00:00Z", None, SENSITIVITY));
        let created = String::from_utf8_lossy(&valid).replace(
            "<Created>2026-08-14T00:00:00Z</Created>",
            "<Created>2026-08-14T00:00:00</Created>",
        );
        assert_eq!(
            admit(created.as_bytes()),
            Err(StationXmlError::InvalidTimestamp { field: "Created" })
        );
        let channel_date = String::from_utf8_lossy(&valid).replace(
            "startDate=\"2024-01-01T00:00:00Z\"",
            "startDate=\"2024-01-01T00:00:00\"",
        );
        assert_eq!(
            admit(channel_date.as_bytes()),
            Err(StationXmlError::InvalidTimestamp { field: "startDate" })
        );
    }

    #[test]
    fn missing_channel_start_and_parent_escape_are_rejected() {
        let missing_start = document(&channel("2024-01-01T00:00:00Z", None, SENSITIVITY));
        let missing_start = String::from_utf8_lossy(&missing_start)
            .replace(" startDate=\"2024-01-01T00:00:00Z\"", "");
        assert!(matches!(
            admit(missing_start.as_bytes()),
            Err(StationXmlError::InvalidMetadata {
                field: "channel startDate",
                ..
            })
        ));

        let before_parent = document(&channel("2019-01-01T00:00:00Z", None, SENSITIVITY));
        assert!(matches!(
            admit(&before_parent),
            Err(StationXmlError::InvalidMetadata {
                field: "channel epoch within station",
                ..
            })
        ));
    }

    #[test]
    fn unsupported_calibration_states_remain_explicit() -> Result<(), Box<dyn Error>> {
        let missing = admit(&document(&channel("2024-01-01T00:00:00Z", None, "")))?;
        assert_eq!(
            missing.catalog().epochs()[0].calibration_support(),
            &CalibrationSupport::Unsupported(vec![StationXmlSupportIssue::MissingResponse])
        );

        let mismatched = COMPLETE_RESPONSE.replace(
            "<PolesZeros>\n      <InputUnits><Name>M/S</Name>",
            "<PolesZeros>\n      <InputUnits><Name>M/S**2</Name>",
        );
        let mismatched = admit(&document(&channel(
            "2024-01-01T00:00:00Z",
            None,
            &mismatched,
        )))?;
        assert!(matches!(
            mismatched.catalog().epochs()[0].calibration_support(),
            CalibrationSupport::Unsupported(issues)
                if issues.contains(&StationXmlSupportIssue::ResponseUnitChainMismatch)
        ));

        let gain_without_units = SENSITIVITY.replace(
            "</Response>",
            "<Stage number=\"1\"><StageGain><Value>2</Value><Frequency>1</Frequency></StageGain></Stage></Response>",
        );
        let gain_without_units = admit(&document(&channel(
            "2024-01-01T00:00:00Z",
            None,
            &gain_without_units,
        )))?;
        assert!(matches!(
            gain_without_units.catalog().epochs()[0].calibration_support(),
            CalibrationSupport::Unsupported(issues)
                if issues.contains(&StationXmlSupportIssue::MissingStageUnits)
        ));
        Ok(())
    }

    #[test]
    fn malformed_response_structures_fail_closed() {
        let non_contiguous =
            COMPLETE_RESPONSE.replace("<Stage number=\"1\">", "<Stage number=\"2\">");
        assert!(matches!(
            admit(&document(&channel(
                "2024-01-01T00:00:00Z",
                None,
                &non_contiguous,
            ))),
            Err(StationXmlError::InvalidMetadata {
                field: "response-stage number",
                ..
            })
        ));

        // Duplicates within one sequence remain invalid. A pole numbered the
        // same as a zero is NOT a duplicate: FDSN numbers the two sequences
        // independently, so the fixture must repeat a pole number instead.
        let duplicate_pole_zero = COMPLETE_RESPONSE.replace(
            "<Pole number=\"1\"><Real>-1</Real><Imaginary>0</Imaginary></Pole>",
            "<Pole number=\"1\"><Real>-1</Real><Imaginary>0</Imaginary></Pole>
                   <Pole number=\"1\"><Real>-2</Real><Imaginary>0</Imaginary></Pole>",
        );
        assert!(matches!(
            admit(&document(&channel(
                "2024-01-01T00:00:00Z",
                None,
                &duplicate_pole_zero,
            ))),
            Err(StationXmlError::InvalidMetadata {
                field: "pole number",
                ..
            })
        ));

        let non_finite = SENSITIVITY.replacen("<Value>2000</Value>", "<Value>NaN</Value>", 1);
        assert!(matches!(
            admit(&document(&channel(
                "2024-01-01T00:00:00Z",
                None,
                &non_finite,
            ))),
            Err(StationXmlError::InvalidMetadata {
                field: "sensitivity value",
                ..
            })
        ));

        let zero_sensitivity = SENSITIVITY.replacen("<Value>2000</Value>", "<Value>0</Value>", 1);
        assert!(matches!(
            admit(&document(&channel(
                "2024-01-01T00:00:00Z",
                None,
                &zero_sensitivity,
            ))),
            Err(StationXmlError::InvalidMetadata {
                field: "sensitivity value",
                ..
            })
        ));
    }

    #[test]
    fn independent_document_count_depth_and_value_limits_fail_closed() -> Result<(), Box<dyn Error>>
    {
        let one = document(&channel("2024-01-01T00:00:00Z", None, COMPLETE_RESPONSE));
        let config = StationXmlLimitConfig {
            max_document_bytes: one.len() - 1,
            ..StationXmlLimitConfig::default()
        };
        let error = admit_stationxml(&one, provenance()?, StationXmlLimits::new(config)?);
        assert_eq!(
            error,
            Err(StationXmlError::DocumentTooLarge {
                actual: one.len(),
                maximum: one.len() - 1,
            })
        );

        let two_channels = format!(
            "{}\n{}",
            channel("2024-01-01T00:00:00Z", None, SENSITIVITY),
            channel("2025-01-01T00:00:00Z", None, SENSITIVITY),
        );
        let two = document(&two_channels);
        let config = StationXmlLimitConfig {
            max_channels: 1,
            ..StationXmlLimitConfig::default()
        };
        assert_eq!(
            admit_stationxml(&two, provenance()?, StationXmlLimits::new(config)?),
            Err(StationXmlError::LimitExceeded {
                kind: "channel",
                actual: 2,
                maximum: 1,
            })
        );

        let config = StationXmlLimitConfig {
            max_depth: 5,
            ..StationXmlLimitConfig::default()
        };
        assert!(matches!(
            admit_stationxml(&one, provenance()?, StationXmlLimits::new(config)?),
            Err(StationXmlError::LimitExceeded {
                kind: "nesting depth",
                ..
            })
        ));

        let config = StationXmlLimitConfig {
            max_response_values: 1,
            ..StationXmlLimitConfig::default()
        };
        assert_eq!(
            admit_stationxml(&one, provenance()?, StationXmlLimits::new(config)?),
            Err(StationXmlError::LimitExceeded {
                kind: "response value",
                actual: 2,
                maximum: 1,
            })
        );
        Ok(())
    }

    #[test]
    fn oversized_text_and_attribute_nodes_fail_before_object_allocation() {
        let valid = document(&channel("2024-01-01T00:00:00Z", None, SENSITIVITY));
        let long_source = "A".repeat(MAX_TEXT_NODE_BYTES + 1);
        let long_text = String::from_utf8_lossy(&valid).replace(
            "<Source>fixture-authority</Source>",
            &format!("<Source>{long_source}</Source>"),
        );
        assert!(matches!(
            admit(long_text.as_bytes()),
            Err(StationXmlError::LimitExceeded {
                kind: "text-node byte",
                ..
            })
        ));

        let long_location = "A".repeat(MAX_ATTRIBUTE_VALUE_BYTES + 1);
        let long_attribute = String::from_utf8_lossy(&valid).replace(
            "locationCode=\"00\"",
            &format!("locationCode=\"{long_location}\""),
        );
        assert!(matches!(
            admit(long_attribute.as_bytes()),
            Err(StationXmlError::LimitExceeded {
                kind: "attribute-value byte",
                ..
            })
        ));

        let long_schema = "A".repeat(MAX_ATTRIBUTE_VALUE_BYTES + 1);
        let long_root_attribute = String::from_utf8_lossy(&valid).replace(
            r#"schemaVersion="1.2""#,
            &format!(r#"schemaVersion="{long_schema}""#),
        );
        assert!(matches!(
            admit(long_root_attribute.as_bytes()),
            Err(StationXmlError::LimitExceeded {
                kind: "attribute-value byte",
                ..
            })
        ));
    }

    #[test]
    fn invalid_channel_geometry_and_sample_rates_are_rejected() {
        let cases = [
            (
                channel("2024-01-01T00:00:00Z", None, SENSITIVITY)
                    .replace("<Latitude>48.0</Latitude>", "<Latitude>91.0</Latitude>"),
                "channel latitude",
            ),
            (
                channel("2024-01-01T00:00:00Z", None, SENSITIVITY)
                    .replace("<Azimuth>0.0</Azimuth>", "<Azimuth>361.0</Azimuth>"),
                "channel azimuth",
            ),
            (
                channel("2024-01-01T00:00:00Z", None, SENSITIVITY).replace(
                    "<SampleRate>100.0</SampleRate>",
                    "<SampleRate>2000000</SampleRate>",
                ),
                "channel sample rate",
            ),
        ];
        for (channel, field) in cases {
            assert!(matches!(
                admit(&document(&channel)),
                Err(StationXmlError::InvalidMetadata {
                    field: actual,
                    ..
                }) if actual == field
            ));
        }
    }

    /// A zero sample rate is a valid FDSN declaration for a state-of-health
    /// channel. It must exclude the channel from the detector-input catalog
    /// without rejecting the provider document, and the channel must remain in
    /// the document counts.
    #[test]
    fn a_zero_sample_rate_excludes_the_channel_without_rejecting_the_document() {
        let channel = channel("2024-01-01T00:00:00Z", None, SENSITIVITY).replace(
            "<SampleRate>100.0</SampleRate>",
            "<SampleRate>0</SampleRate>",
        );
        let snapshot = admit(&document(&channel)).expect("document must still admit");
        assert_eq!(snapshot.catalog().epochs().len(), 0);
        assert_eq!(snapshot.counts().channels, 1);
        assert_eq!(
            snapshot.excluded_channels()[0].reason,
            ChannelExclusionReason::ExcludedMissingSampleRate
        );
    }

    /// FDSN permits an absent azimuth. The channel is ineligible, not invalid.
    #[test]
    fn an_absent_azimuth_excludes_the_channel_without_rejecting_the_document() {
        let channel = channel("2024-01-01T00:00:00Z", None, SENSITIVITY)
            .replace("<Azimuth>0.0</Azimuth>", "");
        let snapshot = admit(&document(&channel)).expect("document must still admit");
        assert_eq!(snapshot.catalog().epochs().len(), 0);
        assert_eq!(snapshot.counts().channels, 1);
        assert_eq!(
            snapshot.excluded_channels()[0].reason,
            ChannelExclusionReason::ExcludedMissingOrientation
        );
    }

    #[test]
    fn domain_clock_range_is_enforced_after_explicit_offset_parsing() {
        let valid = document(&channel("2024-01-01T00:00:00Z", None, SENSITIVITY));
        let old = String::from_utf8_lossy(&valid).replace(
            "<Created>2026-08-14T00:00:00Z</Created>",
            "<Created>1900-01-01T00:00:00Z</Created>",
        );
        assert!(matches!(
            admit(old.as_bytes()),
            Err(StationXmlError::InvalidMetadata {
                field: "Created",
                ..
            })
        ));
    }

    #[test]
    fn provenance_requires_bounded_https_without_userinfo() -> Result<(), Box<dyn Error>> {
        let provider = ProviderId::new("provider")?;
        let endpoint = EndpointId::new("endpoint")?;
        let session = TransportSessionId::new("session")?;
        let retrieved = ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1)?);
        for url in [
            "http://fixture.invalid/station.xml",
            "https://user@fixture.invalid/station.xml",
            "https://",
        ] {
            assert!(matches!(
                StationXmlSnapshotProvenance::new(
                    provider.clone(),
                    endpoint.clone(),
                    session.clone(),
                    retrieved,
                    url,
                ),
                Err(StationXmlError::InvalidProvenance { .. })
            ));
        }
        Ok(())
    }

    #[test]
    fn invalid_limit_configuration_is_rejected() {
        let config = StationXmlLimitConfig {
            max_document_bytes: 0,
            ..StationXmlLimitConfig::default()
        };
        assert!(matches!(
            StationXmlLimits::new(config),
            Err(StationXmlError::InvalidLimits { .. })
        ));
    }

    #[test]
    fn reviewed_decoder_panics_are_contained() {
        let caught = guarded_decode(|| -> Result<Inventory, &'static str> {
            std::panic::resume_unwind(Box::new("injected StationXML decoder panic"));
        });
        assert!(matches!(caught, Err(StationXmlError::DecoderPanicked)));
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(512))]

        #[test]
        fn arbitrary_bounded_bytes_never_escape_as_a_panic(
            bytes in proptest::collection::vec(proptest::num::u8::ANY, 0..4096)
        ) {
            let outcome = std::panic::catch_unwind(|| {
                if let Ok(provenance) = provenance() {
                    for profile in [StationXmlAdmissionProfile::LegacyV2, StationXmlAdmissionProfile::ProviderV3, StationXmlAdmissionProfile::ProviderV4, StationXmlAdmissionProfile::ProviderV5, StationXmlAdmissionProfile::ProviderAsciiLatin1V6] {
                        let _admission = admit_stationxml(&bytes, provenance.clone().with_admission_profile(profile), StationXmlLimits::default());
                    }
                }
            });
            proptest::prop_assert!(outcome.is_ok());
        }
    }
}
