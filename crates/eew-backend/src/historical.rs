//! The historical session: what a user opens, and what is checked before it opens.
//!
//! A session descriptor names files the caller supplies and states what they
//! should be. Nothing here embeds waveform bytes or station metadata, and the
//! descriptor is the only thing that travels: private data stays where the user
//! put it, and the repository never learns its contents.
//!
//! Everything referenced is verified before a single sample is read. A file
//! that is missing, has changed, or is not what the descriptor said is refused
//! with a typed reason rather than opened and discovered halfway through. That
//! ordering matters: a replay that fails partway has already shown a user
//! something, and they have no way to know which part was real.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
};

use eew_domain::UtcTimestamp;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The legacy descriptor schema, retained for waveform-only H1 sessions.
pub const HISTORICAL_SESSION_SCHEMA_V1: &str = "eew.historical-session/1";
/// Default waveform descriptor, with an optional ADR-0041 stream registry.
pub const HISTORICAL_SESSION_SCHEMA: &str = "eew.historical-session/2";
/// Descriptor extension permitting hash-bound external STP phases.
pub const HISTORICAL_SESSION_SCHEMA_V3: &str = "eew.historical-session/3";
/// Explicit optional development source fitting and modeled availability.
pub const HISTORICAL_SESSION_SCHEMA_V4: &str = "eew.historical-session/4";
/// Explicit selection of the compensated development station-processing path.
pub const HISTORICAL_SESSION_SCHEMA_V5: &str = "eew.historical-session/5";
/// Optional source fitting from the actual unselected station-pick producer.
pub const HISTORICAL_SESSION_SCHEMA_V6: &str = "eew.historical-session/6";
/// The independently versioned stream-registry contract carried by schema 2.
pub const HISTORICAL_EXPECTED_STREAM_REGISTRY_SCHEMA: &str =
    "eew.historical-session.expected-stream-registry/1";

/// The largest file this will hash and open.
///
/// A bound on work the caller can ask for. A day of 100 Hz data for one channel
/// is a few megabytes; this allows two orders of magnitude more.
pub const MAX_REFERENCED_FILE_BYTES: u64 = 1_073_741_824;
/// Maximum descriptor size before JSON parsing.
pub const MAX_SESSION_DESCRIPTOR_BYTES: u64 = 1_048_576;
/// Maximum references retained by one session.
pub const MAX_REFERENCED_FILES: usize = 256;
/// Maximum verified bytes retained between verification and admission.
pub const MAX_TOTAL_REFERENCED_BYTES: u64 = 536_870_912;
/// Maximum channels named by one descriptor.
pub const MAX_SESSION_CHANNELS: usize = 1_024;
pub(crate) const DEFAULT_HISTORICAL_RECORD_WINDOWS: usize = 64;
const MAX_HISTORICAL_RECORD_WINDOWS: usize = 256;

/// What a referenced file is.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceKind {
    /// A miniSEED object as the provider published it.
    WaveformObject,
    /// A StationXML document.
    StationMetadata,
    /// A capture receipt or ledger from this project's own acquisition.
    CaptureReceipt,
    /// Retrospective SCEDC STP phase references, not system picks or arrival clocks.
    ExternalStpPhases,
    /// Post-event JMA station observations, bound to the reviewed catalogue event.
    ReviewedJmaIntensities,
    /// Original little-endian second-order section coefficients for the fixed PDR response.
    PdrResponseSos,
    /// Original little-endian residual FIR coefficients for the fixed PDR response.
    PdrResponseFir,
}

/// One file the session depends on.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileReference {
    /// Schema-6 StationXML retrieval URL, overriding the legacy session fallback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata_source_url: Option<String>,
    pub kind: ReferenceKind,
    /// Where the file is, on the machine opening the session.
    pub path: PathBuf,
    /// What its contents must hash to.
    ///
    /// Required, not optional. A session that named a file without saying what
    /// it should be would replay whatever happened to be at that path, and a
    /// replay whose inputs can change silently is not a replay.
    pub sha256: String,
    /// The channel this file carries, when it carries exactly one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_source: Option<String>,
}

/// A bounded, explicitly versioned registry for the scientific replay path.
///
/// It is optional at the session level so a legacy or raw-only H1 session can
/// still open. Absence has an explicit consequence: viewports remain
/// available, but the backend publishes no scientific products and records why.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoricalExpectedStreamRegistry {
    pub schema_version: String,
    /// Optional schema-6 bound for slicing one original record into station windows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maximum_windows_per_record: Option<usize>,
    pub streams: Vec<HistoricalExpectedStream>,
}

/// One provider/session-independent stream declaration.
///
/// Every field is stated rather than inferred from arrival order or a channel
/// suffix. The metadata epoch is its admitted content hash, because the
/// StationXML model has no weaker human label that uniquely identifies one
/// exact epoch.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoricalExpectedStream {
    pub network: String,
    pub station: String,
    #[serde(default)]
    pub location: String,
    pub channel: String,
    pub component_group: String,
    pub component_role: HistoricalComponentRole,
    pub metadata_snapshot_sha256: String,
    pub metadata_epoch_sha256: String,
    pub sample_rate_hz: u32,
    pub phase_nanos: i64,
    pub timing_basis: HistoricalTimingBasis,
    pub requirement: HistoricalStreamRequirement,
}

/// The declared physical role of a stream inside its component group.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoricalComponentRole {
    Vertical,
    NorthHorizontal,
    EastHorizontal,
}

impl HistoricalComponentRole {
    const fn core(self) -> eew_core::ComponentRole {
        match self {
            Self::Vertical => eew_core::ComponentRole::Vertical,
            Self::NorthHorizontal => eew_core::ComponentRole::NorthHorizontal,
            Self::EastHorizontal => eew_core::ComponentRole::EastHorizontal,
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Vertical => "vertical",
            Self::NorthHorizontal => "north_horizontal",
            Self::EastHorizontal => "east_horizontal",
        }
    }
}

/// The timestamp representation the declared stream must use.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoricalTimingBasis {
    MiniSeed2FixedHeader,
    MiniSeed2Blockette1001,
    MiniSeed3Nanosecond,
}

impl HistoricalTimingBasis {
    const fn core(self) -> eew_ingest::TimingPrecisionBasis {
        match self {
            Self::MiniSeed2FixedHeader => eew_ingest::TimingPrecisionBasis::MiniSeed2FixedHeader,
            Self::MiniSeed2Blockette1001 => {
                eew_ingest::TimingPrecisionBasis::MiniSeed2Blockette1001
            }
            Self::MiniSeed3Nanosecond => eew_ingest::TimingPrecisionBasis::MiniSeed3Nanosecond,
        }
    }
}

/// Whether a declared stream participates in the scientific watermark.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoricalStreamRequirement {
    Required,
    Optional,
}

/// A user-supplied historical session.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoricalSession {
    /// Optional independent band-limited PGA/PGV, with explicit /5 processing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub station_motion_development: Option<crate::station_motion::HistoricalMotionConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_source_development: Option<crate::source::SystemSourceConfig>,
    /// Absent descriptors preserve the released legacy processing path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub station_processing: Option<HistoricalStationProcessing>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_development: Option<crate::source::HistoricalSourceConfig>,
    pub schema_version: String,
    /// Stable identity for this session.
    pub session_id: String,
    /// What kind of evidence a replay of it produces.
    ///
    /// Stated by the descriptor and carried onto every product, so a report can
    /// never be stronger than the material it came from.
    pub evidence_class: String,
    /// Who published the material, and from where.
    pub provider: String,
    pub endpoint: String,
    /// The span the session covers.
    pub start_unix_nanos: i64,
    pub end_exclusive_unix_nanos: i64,
    /// The channels the session offers, by canonical source.
    pub channels: Vec<String>,
    pub files: Vec<FileReference>,
    /// The streams whose declared coverage may drive scientific products.
    ///
    /// Optional entries are declared and hash-bound, but they do not become
    /// dependencies of the ADR-0041 watermark. They remain raw viewport input
    /// until a separately registered representation consumes them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_stream_registry: Option<HistoricalExpectedStreamRegistry>,
    /// An external reviewed event this session is centred on, when there is one.
    ///
    /// A reference, never a detection. What it is called and where it came from
    /// travel together so a console can say whose answer it is showing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_reference: Option<ExternalReference>,
    /// Where the session's station metadata was retrieved from.
    ///
    /// Optional, and its absence has a consequence rather than a default: the
    /// StationXML cannot be admitted without provenance, so a session that does
    /// not declare this produces viewports but no detections, and the detection
    /// summary says why.
    ///
    /// It is not synthesized from the file path. A path is where a copy of a
    /// document sits on one machine, not where the document came from, and a
    /// provenance record that confused the two would make every session look
    /// like its own source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata_source_url: Option<String>,
    /// Explicit schema-6 StationXML admission identity. Omission uses legacy v2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata_parser_identity: Option<String>,
}

/// Input processing selection, independent of detector threshold selection.
/// Development admission is limited to the declared epochs, units and rates;
/// selecting this path does not qualify another instrument or any warning.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoricalStationProcessing {
    CompensatedAnchorV5Development,
    NyquistRegularizedV6Development,
    RpvPhaseSlopeDevelopment,
    PdrFixedDevelopment,
    LafPdrJointDevelopment,
}

/// A validated descriptor registry and the exact core registry it authorizes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PreparedExpectedStreamRegistry {
    pub registry: eew_core::ExpectedStreamRegistry,
    pub declared_streams: BTreeMap<eew_core::ExpectedStreamIdentity, eew_core::ExpectedStream>,
    pub optional_identities: BTreeSet<eew_core::ExpectedStreamIdentity>,
    pub required_streams: usize,
    pub optional_streams: usize,
    pub descriptor_registry_sha256: String,
}

/// Why the descriptor cannot authorize the scientific replay path.
///
/// These errors deliberately contain no file path, provider payload, or sample
/// value. They are safe to retain in the value-free backend run summary.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ScientificRegistryError {
    #[error("legacy historical-session schema 1 declares no scientific stream registry")]
    LegacySchema,
    #[error("the session declares no expected-stream registry")]
    Missing,
    #[error("expected-stream registry schema {observed} is not supported")]
    UnsupportedSchema { observed: String },
    #[error("the expected-stream registry declares no streams")]
    Empty,
    #[error("the expected-stream registry declares {observed} streams, over the {maximum} limit")]
    TooManyStreams { observed: usize, maximum: usize },
    #[error("expected stream {index} has an invalid identity: {reason}")]
    InvalidIdentity { index: usize, reason: String },
    #[error("expected stream {fdsn} repeats an earlier stream declaration")]
    DuplicateStream { fdsn: String },
    #[error("component group {group} declares role {role} more than once")]
    DuplicateRole { group: String, role: &'static str },
    #[error("expected stream {fdsn} declares component group {declared}, not {expected}")]
    ComponentGroupMismatch {
        fdsn: String,
        declared: String,
        expected: String,
    },
    #[error("expected stream {fdsn} maps to {canonical_source}, which the session does not list")]
    ChannelNotDeclared {
        fdsn: String,
        canonical_source: String,
    },
    #[error("expected stream {fdsn} has an invalid {field}: {reason}")]
    InvalidHash {
        fdsn: String,
        field: &'static str,
        reason: String,
    },
    #[error("required component group {group} does not declare role {role}")]
    MissingRequiredRole { group: String, role: &'static str },
    #[error("the expected-stream registry is invalid: {reason}")]
    InvalidRegistry { reason: String },
    #[error("the expected-stream registry could not be serialized: {reason}")]
    Serialization { reason: String },
}

impl HistoricalSession {
    pub(crate) fn component_windows_per_record(&self) -> Result<usize, SessionError> {
        let Some(limit) = self
            .expected_stream_registry
            .as_ref()
            .and_then(|registry| registry.maximum_windows_per_record)
        else {
            return Ok(DEFAULT_HISTORICAL_RECORD_WINDOWS);
        };
        if self.schema_version != HISTORICAL_SESSION_SCHEMA_V6
            || !(1..=MAX_HISTORICAL_RECORD_WINDOWS).contains(&limit)
        {
            return Err(SessionError::InvalidMaximumWindowsPerRecord);
        }
        Ok(limit)
    }

    /// Validates and freezes the registry that may drive ADR-0041.
    ///
    /// A failure here does not invalidate raw waveform playback. The caller
    /// retains the error in its scientific-run summary and publishes no
    /// detections or picks.
    pub(crate) fn prepare_expected_stream_registry(
        &self,
    ) -> Result<PreparedExpectedStreamRegistry, ScientificRegistryError> {
        if self.schema_version == HISTORICAL_SESSION_SCHEMA_V1 {
            return Err(ScientificRegistryError::LegacySchema);
        }
        let declared = self
            .expected_stream_registry
            .as_ref()
            .ok_or(ScientificRegistryError::Missing)?;
        if declared.schema_version != HISTORICAL_EXPECTED_STREAM_REGISTRY_SCHEMA {
            return Err(ScientificRegistryError::UnsupportedSchema {
                observed: declared.schema_version.clone(),
            });
        }
        if declared.streams.is_empty() {
            return Err(ScientificRegistryError::Empty);
        }
        if declared.streams.len() > eew_core::MAX_EXPECTED_STREAMS {
            return Err(ScientificRegistryError::TooManyStreams {
                observed: declared.streams.len(),
                maximum: eew_core::MAX_EXPECTED_STREAMS,
            });
        }

        let listed_channels: BTreeSet<&str> = self.channels.iter().map(String::as_str).collect();
        let mut identities = BTreeSet::new();
        let mut roles: BTreeMap<String, BTreeSet<HistoricalComponentRole>> = BTreeMap::new();
        let mut required_groups = BTreeSet::new();
        let mut required = Vec::new();
        let mut declared_streams = BTreeMap::new();
        let mut optional_identities = BTreeSet::new();
        let mut optional_streams = 0_usize;

        for (index, stream) in declared.streams.iter().enumerate() {
            validate_uppercase_codes(index, stream)?;
            let identity = eew_core::ExpectedStreamIdentity::new(
                &stream.network,
                &stream.station,
                &stream.location,
                &stream.channel,
            )
            .map_err(|error| ScientificRegistryError::InvalidIdentity {
                index,
                reason: error.to_string(),
            })?;
            let fdsn = identity.fdsn();
            if !identities.insert(identity.clone()) {
                return Err(ScientificRegistryError::DuplicateStream { fdsn });
            }
            let expected_group = identity.group().label();
            if stream.component_group != expected_group {
                return Err(ScientificRegistryError::ComponentGroupMismatch {
                    fdsn,
                    declared: stream.component_group.clone(),
                    expected: expected_group,
                });
            }
            if !roles
                .entry(stream.component_group.clone())
                .or_default()
                .insert(stream.component_role)
            {
                return Err(ScientificRegistryError::DuplicateRole {
                    group: stream.component_group.clone(),
                    role: stream.component_role.as_str(),
                });
            }

            let canonical_source = canonical_source(&identity);
            if !listed_channels.contains(canonical_source.as_str()) {
                return Err(ScientificRegistryError::ChannelNotDeclared {
                    fdsn: identity.fdsn(),
                    canonical_source,
                });
            }
            let snapshot = eew_domain::ContentHash::from_hex(&stream.metadata_snapshot_sha256)
                .map_err(|error| ScientificRegistryError::InvalidHash {
                    fdsn: identity.fdsn(),
                    field: "metadata_snapshot_sha256",
                    reason: error.to_string(),
                })?;
            let epoch = eew_domain::ContentHash::from_hex(&stream.metadata_epoch_sha256).map_err(
                |error| ScientificRegistryError::InvalidHash {
                    fdsn: identity.fdsn(),
                    field: "metadata_epoch_sha256",
                    reason: error.to_string(),
                },
            )?;
            let expected = eew_core::ExpectedStream {
                identity,
                role: stream.component_role.core(),
                metadata_snapshot_sha256: snapshot,
                metadata_epoch_id: epoch.to_hex(),
                sample_rate_hz: stream.sample_rate_hz,
                phase_nanos: stream.phase_nanos,
                timing_basis: stream.timing_basis.core(),
            };
            declared_streams.insert(expected.identity.clone(), expected.clone());
            match stream.requirement {
                HistoricalStreamRequirement::Required => {
                    required_groups.insert(stream.component_group.clone());
                    required.push(expected);
                }
                HistoricalStreamRequirement::Optional => {
                    optional_streams = optional_streams.saturating_add(1);
                    optional_identities.insert(expected.identity);
                }
            }
        }

        for group in required_groups {
            let declared_roles = roles.get(&group).cloned().unwrap_or_default();
            for role in [
                HistoricalComponentRole::Vertical,
                HistoricalComponentRole::NorthHorizontal,
                HistoricalComponentRole::EastHorizontal,
            ] {
                let required_role = declared.streams.iter().any(|stream| {
                    stream.component_group == group
                        && stream.component_role == role
                        && stream.requirement == HistoricalStreamRequirement::Required
                });
                if !required_role || !declared_roles.contains(&role) {
                    return Err(ScientificRegistryError::MissingRequiredRole {
                        group,
                        role: role.as_str(),
                    });
                }
            }
        }

        let required_streams = required.len();
        let registry = eew_core::ExpectedStreamRegistry::new(required).map_err(|error| {
            ScientificRegistryError::InvalidRegistry {
                reason: error.to_string(),
            }
        })?;
        let descriptor_registry_sha256 = hash_descriptor_registry(declared)?;
        Ok(PreparedExpectedStreamRegistry {
            registry,
            declared_streams,
            optional_identities,
            required_streams,
            optional_streams,
            descriptor_registry_sha256,
        })
    }
}

fn validate_uppercase_codes(
    index: usize,
    stream: &HistoricalExpectedStream,
) -> Result<(), ScientificRegistryError> {
    for (field, value, allow_empty) in [
        ("network", stream.network.as_str(), false),
        ("station", stream.station.as_str(), false),
        ("location", stream.location.as_str(), true),
        ("channel", stream.channel.as_str(), false),
    ] {
        if (value.is_empty() && !allow_empty)
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
        {
            return Err(ScientificRegistryError::InvalidIdentity {
                index,
                reason: format!("{field} must use the uppercase-alphanumeric waveform profile"),
            });
        }
    }
    Ok(())
}

fn canonical_source(identity: &eew_core::ExpectedStreamIdentity) -> String {
    let mut channel = identity.channel().chars();
    let band = channel.next().unwrap_or_default();
    let source = channel.next().unwrap_or_default();
    let subsource = channel.next().unwrap_or_default();
    format!(
        "FDSN:{}_{}_{}_{}_{}_{}",
        identity.network(),
        identity.station(),
        identity.location(),
        band,
        source,
        subsource
    )
}

fn hash_descriptor_registry(
    registry: &HistoricalExpectedStreamRegistry,
) -> Result<String, ScientificRegistryError> {
    let mut streams: Vec<&HistoricalExpectedStream> = registry.streams.iter().collect();
    streams.sort_by(|left, right| {
        left.network
            .cmp(&right.network)
            .then_with(|| left.station.cmp(&right.station))
            .then_with(|| left.location.cmp(&right.location))
            .then_with(|| left.channel.cmp(&right.channel))
    });
    let bytes =
        serde_json::to_vec(&(registry.schema_version.as_str(), streams)).map_err(|error| {
            ScientificRegistryError::Serialization {
                reason: error.to_string(),
            }
        })?;
    let mut hasher = Sha256::new();
    hasher.update(b"eew-historical-session-expected-stream-registry-v1\0");
    hasher.update(bytes);
    Ok(hex(&hasher.finalize()))
}

/// A reviewed catalogue entry supplied by the user.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalReference {
    /// The authority that reviewed it.
    pub authority: String,
    /// That authority's identifier for the event.
    pub event_id: String,
    pub origin_unix_nanos: i64,
    pub latitude_degrees: f64,
    pub longitude_degrees: f64,
    pub depth_km: f64,
    /// Magnitude and its scale, when the authority published one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub magnitude: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub magnitude_scale: Option<String>,
}

/// Why a session was refused.
///
/// Every variant names the thing that was wrong and, where it applies, what was
/// expected against what was found. A refusal a user cannot act on is a refusal
/// that will be worked around.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum SessionError {
    #[error("one reviewed JMA bulletin requires a schema-6 session with a catalogue event")]
    InvalidJmaBulletin,
    #[error("historical session preparation cancelled")]
    PreparationCancelled,
    #[error(
        "metadata source URL at file reference {index} requires StationMetadata and session schema 6"
    )]
    InvalidFileMetadataSourceUrl { index: usize },
    #[error(
        "metadata parser identity requires session schema 6 and a supported StationXML identity"
    )]
    InvalidMetadataParserIdentity,
    #[error("maximum_windows_per_record requires session schema 6 and a value from 1 through 256")]
    InvalidMaximumWindowsPerRecord,
    #[error("development source configuration requires historical-session schema 4, 5 or 6")]
    SourceRequiresSchema4,
    #[error("explicit station processing requires historical-session schema 5 or 6")]
    StationProcessingRequiresSchema5,
    #[error("Nyquist-regularized station processing requires historical-session schema 6")]
    NyquistStationProcessingRequiresSchema6,
    #[error(
        "RPV phase-slope development requires a schema-6 historical-scientific replay of the three registered CI.RPV. channels"
    )]
    InvalidRpvPhaseSlopeSession,
    #[error("RPV phase-slope development does not support source fitting")]
    InvalidRpvPhaseSlopeSourceMode,
    #[error(
        "PDR fixed development requires a schema-6 historical-scientific replay of the registered CI.PDR. triplet with the original StationXML admission profile and without source fitting"
    )]
    InvalidPdrFixedSession,
    #[error(
        "joint LAF/PDR processing requires a schema-6 historical-scientific replay with the exact six registered channels, shared original SCEDC metadata and finite-window station motion"
    )]
    InvalidLafPdrJointSession,
    #[error(
        "PDR fixed development requires the original registered SOS and FIR files exactly once"
    )]
    InvalidPdrFixedCoefficients,
    #[error(
        "system source configuration requires historical-session schema 6 and explicit compensated development processing"
    )]
    InvalidSystemSourceMode,
    #[error(
        "station motion requires historical-session schema 6 and explicit development station processing"
    )]
    InvalidMotionMode,
    #[error("invalid historical station motion configuration: {reason}")]
    InvalidMotionConfig { reason: String },
    #[error("invalid development source configuration: {reason}")]
    InvalidSourceConfig { reason: String },
    #[error("session schema {observed} is not supported")]
    UnsupportedSchema { observed: String },
    #[error("external STP phase references require historical-session schema 3, 4, 5 or 6")]
    ExternalPhasesRequireSchema3,
    #[error("external STP reference {path} is invalid: {reason}")]
    InvalidExternalPhases {
        path: PathBuf,
        reason: eew_ingest::stp_phase::StpPhaseError,
    },
    #[error("the session has {observed} external phase observations, over {maximum}")]
    TooManyExternalPhases { observed: usize, maximum: usize },
    #[error("the session names no channels")]
    NoChannels,
    #[error("the session names no files")]
    NoFiles,
    #[error("the session names {observed} files, over the {maximum} file limit")]
    TooManyFiles { observed: usize, maximum: usize },
    #[error("the session names {observed} channels, over the {maximum} channel limit")]
    TooManyChannels { observed: usize, maximum: usize },
    #[error("evidence class {observed} is not supported by this archive descriptor")]
    UnsupportedEvidenceClass { observed: String },
    #[error("the session span ends at or before it starts")]
    EmptySpan,
    #[error("the session span is outside the supported instant range")]
    SpanOutOfRange,
    #[error("{path} is missing")]
    MissingFile { path: PathBuf },
    #[error("{path} is {observed} bytes, over the {maximum} byte limit")]
    FileTooLarge {
        path: PathBuf,
        observed: u64,
        maximum: u64,
    },
    #[error("verified references total {observed} bytes, over the {maximum} byte limit")]
    TotalFilesTooLarge { observed: u64, maximum: u64 },
    #[error("the session repeats referenced path {path}")]
    DuplicateFile { path: PathBuf },
    #[error("the session repeats channel {canonical_source}")]
    DuplicateChannel { canonical_source: String },
    #[error("{path} has an invalid SHA-256 digest: {reason}")]
    InvalidDigest { path: PathBuf, reason: &'static str },
    #[error("waveform reference {path} must name exactly one canonical source")]
    WaveformWithoutSource { path: PathBuf },
    #[error("non-waveform reference {path} must not claim a canonical source")]
    UnexpectedFileSource { path: PathBuf },
    #[error("{path} could not be read: {reason}")]
    UnreadableFile { path: PathBuf, reason: String },
    #[error("{path} hashes to {observed}, not the {expected} the session names")]
    ContentChanged {
        path: PathBuf,
        expected: String,
        observed: String,
    },
    #[error("the session names {kind:?} for {canonical_source} but no file carries it")]
    ChannelWithoutFile {
        kind: ReferenceKind,
        canonical_source: String,
    },
    #[error("the session names no station metadata")]
    NoMetadata,
    #[error("replay descriptor SHA-256 differs from the expected digest")]
    DescriptorDigestMismatch,
    #[error("the session descriptor {path} is {observed} bytes, over the {maximum} byte limit")]
    DescriptorTooLarge {
        path: PathBuf,
        observed: u64,
        maximum: u64,
    },
}

/// A session whose every reference has been checked.
///
/// Only obtainable from [`verify`], so a value of this type is a session that
/// was verified rather than one that claims to have been.
#[derive(Clone, Debug, PartialEq)]
pub struct VerifiedSession {
    descriptor: HistoricalSession,
    descriptor_origin: Option<(PathBuf, eew_protocol::Sha256Hex)>,
    /// The verified files, with the bytes their digests were taken over.
    verified: Vec<VerifiedFile>,
    pdr_response: Option<eew_core::PdrResponseCoefficients>,
}

/// One file that was read and matched its digest.
#[derive(Clone, Debug, PartialEq)]
pub struct VerifiedFile {
    pub reference: FileReference,
    pub size_bytes: u64,
    verified_bytes: Option<Vec<u8>>,
    external_phases: Option<eew_ingest::stp_phase::StpPhaseFile>,
}

impl VerifiedSession {
    #[must_use]
    pub fn descriptor_origin(&self) -> Option<(&Path, eew_protocol::Sha256Hex)> {
        self.descriptor_origin
            .as_ref()
            .map(|(path, hash)| (path.as_path(), *hash))
    }

    #[must_use]
    pub const fn descriptor(&self) -> &HistoricalSession {
        &self.descriptor
    }

    #[must_use]
    pub fn files(&self) -> &[VerifiedFile] {
        &self.verified
    }

    pub(crate) fn pdr_response(&self) -> Option<&eew_core::PdrResponseCoefficients> {
        self.pdr_response.as_ref()
    }

    pub(crate) fn files_mut(&mut self) -> &mut [VerifiedFile] {
        &mut self.verified
    }

    /// The session span as validated timestamps.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::SpanOutOfRange`] when the span is not a pair of
    /// supported instants.
    pub fn span(&self) -> Result<(UtcTimestamp, UtcTimestamp), SessionError> {
        let start = UtcTimestamp::from_unix_nanos(self.descriptor.start_unix_nanos)
            .map_err(|_| SessionError::SpanOutOfRange)?;
        let end = UtcTimestamp::from_unix_nanos(self.descriptor.end_exclusive_unix_nanos)
            .map_err(|_| SessionError::SpanOutOfRange)?;
        Ok((start, end))
    }

    /// The waveform files carrying one channel.
    #[must_use]
    pub fn waveform_files_for(&self, canonical_source: &str) -> Vec<&VerifiedFile> {
        self.verified
            .iter()
            .filter(|file| {
                file.reference.kind == ReferenceKind::WaveformObject
                    && file.reference.canonical_source.as_deref() == Some(canonical_source)
            })
            .collect()
    }
}

impl VerifiedFile {
    /// Complete parsed references over these exact verified bytes.
    /// No availability clock or scientific selection is inferred.
    #[must_use]
    pub const fn external_phases(&self) -> Option<&eew_ingest::stp_phase::StpPhaseFile> {
        self.external_phases.as_ref()
    }

    pub(crate) fn take_verified_bytes(&mut self) -> Option<Vec<u8>> {
        self.verified_bytes.take()
    }
}

fn valid_laf_pdr_joint_scope(descriptor: &HistoricalSession) -> bool {
    const CHANNELS: [&str; 6] = [
        "FDSN:CI_LAF__H_H_E",
        "FDSN:CI_LAF__H_H_N",
        "FDSN:CI_LAF__H_H_Z",
        "FDSN:CI_PDR__H_H_E",
        "FDSN:CI_PDR__H_H_N",
        "FDSN:CI_PDR__H_H_Z",
    ];
    let mut snapshots = descriptor
        .files
        .iter()
        .filter(|file| file.kind == ReferenceKind::StationMetadata);
    descriptor.schema_version == HISTORICAL_SESSION_SCHEMA_V6
        && descriptor.evidence_class == "historical_scientific_replay"
        && descriptor.metadata_parser_identity.as_deref()
            == Some(eew_ingest::StationXmlAdmissionProfile::ProviderAsciiLatin1V6.parser_identity())
        && descriptor.channels.len() == CHANNELS.len()
        && CHANNELS.iter().all(|channel| {
            descriptor
                .channels
                .iter()
                .any(|declared| declared.as_str() == *channel)
        })
        && snapshots
            .next()
            .is_some_and(|file| file.sha256 == eew_core::PDR_FIXED_SNAPSHOT_SHA256)
        && snapshots.next().is_none()
        && descriptor
            .expected_stream_registry
            .as_ref()
            .is_some_and(|registry| {
                registry.streams.len() == CHANNELS.len()
                    && registry.streams.iter().all(|stream| {
                        stream.requirement == HistoricalStreamRequirement::Required
                            && stream.metadata_snapshot_sha256
                                == eew_core::PDR_FIXED_SNAPSHOT_SHA256
                    })
            })
        && descriptor.station_motion_development.is_some()
        && descriptor.source_development.is_none()
        && descriptor.system_source_development.is_none()
}

/// Reads and verifies a session descriptor.
///
/// # Errors
///
/// Returns [`SessionError`] naming the first thing that was wrong. Checks run
/// in order of cost: the descriptor's own consistency before any file is
/// touched, existence and size before anything is read, and digests last.
pub fn verify(descriptor: HistoricalSession) -> Result<VerifiedSession, SessionError> {
    verify_cancellable(descriptor, &|| false)
}

fn verify_cancellable(
    descriptor: HistoricalSession,
    cancelled: &dyn Fn() -> bool,
) -> Result<VerifiedSession, SessionError> {
    stop_if_cancelled(cancelled)?;
    if !matches!(
        descriptor.schema_version.as_str(),
        HISTORICAL_SESSION_SCHEMA_V1
            | HISTORICAL_SESSION_SCHEMA
            | HISTORICAL_SESSION_SCHEMA_V3
            | HISTORICAL_SESSION_SCHEMA_V4
            | HISTORICAL_SESSION_SCHEMA_V5
            | HISTORICAL_SESSION_SCHEMA_V6
    ) {
        return Err(SessionError::UnsupportedSchema {
            observed: descriptor.schema_version.clone(),
        });
    }
    if let Some(identity) = &descriptor.metadata_parser_identity
        && (descriptor.schema_version != HISTORICAL_SESSION_SCHEMA_V6
            || eew_ingest::StationXmlAdmissionProfile::from_parser_identity(identity).is_err())
    {
        return Err(SessionError::InvalidMetadataParserIdentity);
    }
    descriptor.component_windows_per_record()?;
    for (index, file) in descriptor.files.iter().enumerate() {
        if file.metadata_source_url.is_some()
            && (descriptor.schema_version != HISTORICAL_SESSION_SCHEMA_V6
                || file.kind != ReferenceKind::StationMetadata)
        {
            return Err(SessionError::InvalidFileMetadataSourceUrl { index });
        }
    }
    if descriptor.station_processing.is_some()
        && !matches!(
            descriptor.schema_version.as_str(),
            HISTORICAL_SESSION_SCHEMA_V5 | HISTORICAL_SESSION_SCHEMA_V6
        )
    {
        return Err(SessionError::StationProcessingRequiresSchema5);
    }
    let nyquist = descriptor.station_processing
        == Some(HistoricalStationProcessing::NyquistRegularizedV6Development);
    if nyquist && descriptor.schema_version != HISTORICAL_SESSION_SCHEMA_V6 {
        return Err(SessionError::NyquistStationProcessingRequiresSchema6);
    }
    let rpv_phase_slope = descriptor.station_processing
        == Some(HistoricalStationProcessing::RpvPhaseSlopeDevelopment);
    if rpv_phase_slope {
        if descriptor.schema_version != HISTORICAL_SESSION_SCHEMA_V6
            || descriptor.evidence_class != "historical_scientific_replay"
            || descriptor.channels.len() != 3
            || !descriptor.channels.iter().all(|source| {
                eew_core::ResponseCorrectionProfile::is_registered_rpv_phase_slope_source(source)
            })
        {
            return Err(SessionError::InvalidRpvPhaseSlopeSession);
        }
        if descriptor.source_development.is_some() {
            return Err(SessionError::InvalidRpvPhaseSlopeSourceMode);
        }
    }
    let pdr_fixed =
        descriptor.station_processing == Some(HistoricalStationProcessing::PdrFixedDevelopment);
    if pdr_fixed
        && (descriptor.schema_version != HISTORICAL_SESSION_SCHEMA_V6
            || descriptor.evidence_class != "historical_scientific_replay"
            || descriptor.channels.len() != 3
            || !descriptor.channels.iter().all(|source| {
                eew_core::ResponseCorrectionProfile::is_registered_pdr_fixed_source(source)
            })
            || descriptor.metadata_parser_identity.as_deref()
                != Some(
                    eew_ingest::StationXmlAdmissionProfile::ProviderAsciiLatin1V6.parser_identity(),
                )
            || descriptor.source_development.is_some()
            || descriptor.system_source_development.is_some())
    {
        return Err(SessionError::InvalidPdrFixedSession);
    }
    let laf_pdr_joint =
        descriptor.station_processing == Some(HistoricalStationProcessing::LafPdrJointDevelopment);
    if laf_pdr_joint && !valid_laf_pdr_joint_scope(&descriptor) {
        return Err(SessionError::InvalidLafPdrJointSession);
    }
    let needs_pdr_response = pdr_fixed || laf_pdr_joint;
    let pdr_parts = [ReferenceKind::PdrResponseSos, ReferenceKind::PdrResponseFir];
    if pdr_parts.map(|kind| {
        descriptor
            .files
            .iter()
            .filter(|file| file.kind == kind)
            .count()
    }) != [usize::from(needs_pdr_response); 2]
    {
        return Err(SessionError::InvalidPdrFixedCoefficients);
    }
    if let Some(config) = &descriptor.station_motion_development {
        if descriptor.schema_version != HISTORICAL_SESSION_SCHEMA_V6
            || descriptor.station_processing.is_none()
        {
            return Err(SessionError::InvalidMotionMode);
        }
        config
            .validate()
            .map_err(|reason| SessionError::InvalidMotionConfig { reason })?;
        let derived_motion = config.local_magnitude_development
            || config.mmi_development
            || config.direct_nowcast.is_some()
            || config.motion_envelope_development.is_some()
            || config.site_policy_development.is_some();
        if nyquist && derived_motion {
            return Err(SessionError::InvalidMotionConfig {
                reason: "Nyquist-regularized historical processing enables station motion and post-event review only".to_owned(),
            });
        }
        if rpv_phase_slope && (derived_motion || config.post_event_review_development) {
            return Err(SessionError::InvalidMotionConfig {
                reason: "RPV phase-slope development enables finite-window station motion only"
                    .to_owned(),
            });
        }
        if pdr_fixed && (derived_motion || config.post_event_review_development) {
            return Err(SessionError::InvalidMotionConfig {
                reason: "PDR fixed development enables finite-window station motion only"
                    .to_owned(),
            });
        }
        if laf_pdr_joint
            && (derived_motion || config.post_event_review_development || config.maximum_groups < 2)
        {
            return Err(SessionError::InvalidMotionConfig {
                reason: "joint LAF/PDR development enables finite-window station motion for both groups only".to_owned(),
            });
        }
        if config.site_policy_development.is_some()
            && !matches!(
                descriptor.evidence_class.as_str(),
                "historical_scientific_replay" | "synthetic_fault_injection"
            )
        {
            return Err(SessionError::InvalidMotionConfig {
                reason:"site policy preview requires the declared historical-scientific or synthetic development evidence class".to_owned(),
            });
        }
    }
    if let Some(config) = &descriptor.system_source_development {
        if descriptor.schema_version != HISTORICAL_SESSION_SCHEMA_V6
            || descriptor.station_processing
                != Some(HistoricalStationProcessing::CompensatedAnchorV5Development)
        {
            return Err(SessionError::InvalidSystemSourceMode);
        }
        config
            .validate()
            .map_err(|reason| SessionError::InvalidSourceConfig {
                reason: reason.to_string(),
            })?;
    }
    if let Some(config) = &descriptor.source_development {
        if !matches!(
            descriptor.schema_version.as_str(),
            HISTORICAL_SESSION_SCHEMA_V4
                | HISTORICAL_SESSION_SCHEMA_V5
                | HISTORICAL_SESSION_SCHEMA_V6
        ) {
            return Err(SessionError::SourceRequiresSchema4);
        }
        config
            .validate()
            .map_err(|reason| SessionError::InvalidSourceConfig {
                reason: reason.to_string(),
            })?;
    }
    if descriptor.channels.is_empty() {
        return Err(SessionError::NoChannels);
    }
    if descriptor.files.is_empty() {
        return Err(SessionError::NoFiles);
    }
    if descriptor.files.len() > MAX_REFERENCED_FILES {
        return Err(SessionError::TooManyFiles {
            observed: descriptor.files.len(),
            maximum: MAX_REFERENCED_FILES,
        });
    }
    if descriptor.channels.len() > MAX_SESSION_CHANNELS {
        return Err(SessionError::TooManyChannels {
            observed: descriptor.channels.len(),
            maximum: MAX_SESSION_CHANNELS,
        });
    }
    if !matches!(
        descriptor.evidence_class.as_str(),
        "historical_scientific_replay" | "synthetic_fault_injection"
    ) {
        return Err(SessionError::UnsupportedEvidenceClass {
            observed: descriptor.evidence_class.clone(),
        });
    }
    if descriptor.end_exclusive_unix_nanos <= descriptor.start_unix_nanos {
        return Err(SessionError::EmptySpan);
    }
    UtcTimestamp::from_unix_nanos(descriptor.start_unix_nanos)
        .map_err(|_| SessionError::SpanOutOfRange)?;
    UtcTimestamp::from_unix_nanos(descriptor.end_exclusive_unix_nanos)
        .map_err(|_| SessionError::SpanOutOfRange)?;

    let mut channel_set = BTreeSet::new();
    for source in &descriptor.channels {
        if !channel_set.insert(source.clone()) {
            return Err(SessionError::DuplicateChannel {
                canonical_source: source.clone(),
            });
        }
    }
    let mut path_set = BTreeSet::new();
    let mut has_bulletin = false;
    for reference in &descriptor.files {
        if reference.kind == ReferenceKind::ReviewedJmaIntensities {
            if has_bulletin
                || descriptor.schema_version != HISTORICAL_SESSION_SCHEMA_V6
                || descriptor.external_reference.is_none()
            {
                return Err(SessionError::InvalidJmaBulletin);
            }
            has_bulletin = true;
        }
        if reference.kind == ReferenceKind::ExternalStpPhases
            && !matches!(
                descriptor.schema_version.as_str(),
                HISTORICAL_SESSION_SCHEMA_V3
                    | HISTORICAL_SESSION_SCHEMA_V4
                    | HISTORICAL_SESSION_SCHEMA_V5
                    | HISTORICAL_SESSION_SCHEMA_V6
            )
        {
            return Err(SessionError::ExternalPhasesRequireSchema3);
        }
        if !path_set.insert(reference.path.clone()) {
            return Err(SessionError::DuplicateFile {
                path: reference.path.clone(),
            });
        }
        eew_protocol::Sha256Hex::parse(&reference.sha256).map_err(|reason| {
            SessionError::InvalidDigest {
                path: reference.path.clone(),
                reason,
            }
        })?;
        match (reference.kind, reference.canonical_source.as_ref()) {
            (ReferenceKind::WaveformObject, None) => {
                return Err(SessionError::WaveformWithoutSource {
                    path: reference.path.clone(),
                });
            }
            (
                ReferenceKind::StationMetadata
                | ReferenceKind::CaptureReceipt
                | ReferenceKind::ExternalStpPhases
                | ReferenceKind::ReviewedJmaIntensities
                | ReferenceKind::PdrResponseSos
                | ReferenceKind::PdrResponseFir,
                Some(_),
            ) => {
                return Err(SessionError::UnexpectedFileSource {
                    path: reference.path.clone(),
                });
            }
            _ => {}
        }
    }

    // Metadata is required. Waveforms without the instrument response that
    // produced them are counts of an unknown thing.
    if !descriptor
        .files
        .iter()
        .any(|file| file.kind == ReferenceKind::StationMetadata)
    {
        return Err(SessionError::NoMetadata);
    }
    // Every channel the session offers must have material behind it, or the
    // console would list a channel that produces nothing when selected.
    for source in &descriptor.channels {
        let covered = descriptor.files.iter().any(|file| {
            file.kind == ReferenceKind::WaveformObject
                && file.canonical_source.as_deref() == Some(source.as_str())
        });
        if !covered {
            return Err(SessionError::ChannelWithoutFile {
                kind: ReferenceKind::WaveformObject,
                canonical_source: source.clone(),
            });
        }
    }

    let mut verified = Vec::with_capacity(descriptor.files.len());
    let mut total_bytes = 0_u64;
    let mut phase_observations = 0_usize;
    for reference in &descriptor.files {
        stop_if_cancelled(cancelled)?;
        let file = verify_file(reference, cancelled)?;
        phase_observations = phase_observations.saturating_add(
            file.external_phases()
                .map_or(0, |phases| phases.observations.len()),
        );
        if phase_observations > eew_ingest::stp_phase::MAX_STP_PHASE_OBSERVATIONS {
            return Err(SessionError::TooManyExternalPhases {
                observed: phase_observations,
                maximum: eew_ingest::stp_phase::MAX_STP_PHASE_OBSERVATIONS,
            });
        }
        total_bytes = total_bytes.saturating_add(file.size_bytes);
        if total_bytes > MAX_TOTAL_REFERENCED_BYTES {
            return Err(SessionError::TotalFilesTooLarge {
                observed: total_bytes,
                maximum: MAX_TOTAL_REFERENCED_BYTES,
            });
        }
        verified.push(file);
    }
    let pdr_response = if needs_pdr_response {
        let original_bytes = |kind| {
            verified
                .iter()
                .find(|file| file.reference.kind == kind)
                .and_then(|file| file.verified_bytes.as_deref())
                .ok_or(SessionError::InvalidPdrFixedCoefficients)
        };
        Some(
            eew_core::PdrResponseCoefficients::from_original_bytes(
                original_bytes(ReferenceKind::PdrResponseSos)?,
                original_bytes(ReferenceKind::PdrResponseFir)?,
            )
            .map_err(|_| SessionError::InvalidPdrFixedCoefficients)?,
        )
    } else {
        None
    };
    Ok(VerifiedSession {
        descriptor,
        verified,
        descriptor_origin: None,
        pdr_response,
    })
}

/// Reads a descriptor from a file and verifies it.
///
/// # Errors
///
/// Returns [`SessionError`] when the descriptor cannot be read, is not the
/// expected schema, or fails verification.
pub fn verify_file_path(path: &Path) -> Result<VerifiedSession, SessionError> {
    verify_file_path_cancellable(path, None, &|| false)
}

pub(crate) fn verify_file_path_cancellable(
    path: &Path,
    expected_digest: Option<eew_protocol::Sha256Hex>,
    cancelled: &dyn Fn() -> bool,
) -> Result<VerifiedSession, SessionError> {
    stop_if_cancelled(cancelled)?;
    let metadata = fs::metadata(path).map_err(|_| SessionError::MissingFile {
        path: path.to_path_buf(),
    })?;
    if metadata.len() > MAX_SESSION_DESCRIPTOR_BYTES {
        return Err(SessionError::DescriptorTooLarge {
            path: path.to_path_buf(),
            observed: metadata.len(),
            maximum: MAX_SESSION_DESCRIPTOR_BYTES,
        });
    }
    let bytes = read_bounded(path, MAX_SESSION_DESCRIPTOR_BYTES, cancelled)?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_SESSION_DESCRIPTOR_BYTES {
        return Err(SessionError::DescriptorTooLarge {
            path: path.to_path_buf(),
            observed: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
            maximum: MAX_SESSION_DESCRIPTOR_BYTES,
        });
    }
    let digest = eew_protocol::Sha256Hex::from_content_hash(eew_domain::ContentHash::from_bytes(
        Sha256::digest(&bytes).into(),
    ));
    if expected_digest.is_some_and(|expected| expected != digest) {
        return Err(SessionError::DescriptorDigestMismatch);
    }
    let mut descriptor: HistoricalSession =
        serde_json::from_slice(&bytes).map_err(|error| SessionError::UnreadableFile {
            path: path.to_path_buf(),
            reason: error.to_string(),
        })?;
    let base = path.parent().unwrap_or_else(|| Path::new("."));
    for reference in &mut descriptor.files {
        if reference.path.is_relative() {
            reference.path = base.join(&reference.path);
        }
    }
    let mut verified = verify_cancellable(descriptor, cancelled)?;
    verified.descriptor_origin = Some((
        // Keep the spelling used to resolve relative file references. A
        // canonicalized descriptor path could change their recorded identities.
        path.to_path_buf(),
        digest,
    ));
    Ok(verified)
}

fn verify_file(
    reference: &FileReference,
    cancelled: &dyn Fn() -> bool,
) -> Result<VerifiedFile, SessionError> {
    let metadata = fs::metadata(&reference.path).map_err(|_| SessionError::MissingFile {
        path: reference.path.clone(),
    })?;
    let size_bytes = metadata.len();
    let maximum = match reference.kind {
        ReferenceKind::ReviewedJmaIntensities => 4 * 1024 * 1024,
        ReferenceKind::ExternalStpPhases => {
            u64::try_from(eew_ingest::stp_phase::MAX_STP_PHASE_BYTES).unwrap_or(u64::MAX)
        }
        ReferenceKind::PdrResponseSos => 192,
        ReferenceKind::PdrResponseFir => 520,
        _ => MAX_REFERENCED_FILE_BYTES,
    };
    if size_bytes > maximum {
        return Err(SessionError::FileTooLarge {
            path: reference.path.clone(),
            observed: size_bytes,
            maximum,
        });
    }
    let bytes = read_bounded(&reference.path, maximum, cancelled)?;
    let observed_size = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    if observed_size > maximum {
        return Err(SessionError::FileTooLarge {
            path: reference.path.clone(),
            observed: observed_size,
            maximum,
        });
    }
    let mut digest = Sha256::new();
    for chunk in bytes.chunks(64 * 1024) {
        stop_if_cancelled(cancelled)?;
        digest.update(chunk);
    }
    let observed = hex(&digest.finalize());
    if observed != reference.sha256 {
        return Err(SessionError::ContentChanged {
            path: reference.path.clone(),
            expected: reference.sha256.clone(),
            observed,
        });
    }
    let external_phases = if reference.kind == ReferenceKind::ExternalStpPhases {
        Some(
            eew_ingest::stp_phase::parse_stp_phase(&bytes).map_err(|reason| {
                SessionError::InvalidExternalPhases {
                    path: reference.path.clone(),
                    reason,
                }
            })?,
        )
    } else {
        None
    };
    Ok(VerifiedFile {
        reference: reference.clone(),
        size_bytes: observed_size,
        verified_bytes: Some(bytes),
        external_phases,
    })
}

fn read_bounded(
    path: &Path,
    maximum: u64,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<u8>, SessionError> {
    let file = fs::File::open(path).map_err(|error| SessionError::UnreadableFile {
        path: path.to_path_buf(),
        reason: error.to_string(),
    })?;
    let mut bytes = Vec::new();
    let mut bounded = file.take(maximum.saturating_add(1));
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        stop_if_cancelled(cancelled)?;
        let read = bounded
            .read(&mut buffer)
            .map_err(|error| SessionError::UnreadableFile {
                path: path.to_path_buf(),
                reason: error.to_string(),
            })?;
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&buffer[..read]);
    }
    Ok(bytes)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn stop_if_cancelled(cancelled: &dyn Fn() -> bool) -> Result<(), SessionError> {
    if cancelled() {
        Err(SessionError::PreparationCancelled)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        FileReference, HISTORICAL_EXPECTED_STREAM_REGISTRY_SCHEMA, HISTORICAL_SESSION_SCHEMA,
        HISTORICAL_SESSION_SCHEMA_V1, HISTORICAL_SESSION_SCHEMA_V5, HISTORICAL_SESSION_SCHEMA_V6,
        HistoricalComponentRole, HistoricalExpectedStream, HistoricalExpectedStreamRegistry,
        HistoricalSession, HistoricalStationProcessing, HistoricalStreamRequirement,
        HistoricalTimingBasis, ReferenceKind, ScientificRegistryError, SessionError, hex, verify,
    };
    use sha2::{Digest, Sha256};
    use std::{fs, path::PathBuf};

    struct Scratch {
        directory: PathBuf,
    }

    impl Scratch {
        fn new(name: &str) -> Self {
            let directory = std::env::temp_dir().join(format!("eew-session-{name}"));
            // A leftover from an interrupted run; nothing to do if it is not
            // there, which is the usual case.
            drop(fs::remove_dir_all(&directory));
            fs::create_dir_all(&directory).expect("a scratch directory");
            Self { directory }
        }

        fn write(&self, name: &str, contents: &[u8]) -> (PathBuf, String) {
            let path = self.directory.join(name);
            fs::write(&path, contents).expect("a written fixture");
            (path, hex(&Sha256::digest(contents)))
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            // Best effort: failing to clean a scratch directory is not worth
            // failing a test for.
            drop(fs::remove_dir_all(&self.directory));
        }
    }

    #[test]
    fn joint_station_processing_requires_the_exact_archive_scope_before_reference_read() {
        let snapshot = eew_core::PDR_FIXED_SNAPSHOT_SHA256;
        let channels = ["LAF", "PDR"]
            .into_iter()
            .flat_map(|station| {
                ["E", "N", "Z"].map(move |component| format!("FDSN:CI_{station}__H_H_{component}"))
            })
            .collect();
        let mut descriptor = session(
            vec![FileReference {
                kind: ReferenceKind::StationMetadata,
                path: PathBuf::from("unused-original-scedc.xml"),
                sha256: snapshot.to_owned(),
                canonical_source: None,
                metadata_source_url: None,
            }],
            channels,
        );
        descriptor.schema_version = HISTORICAL_SESSION_SCHEMA_V6.to_owned();
        descriptor.station_processing = Some(HistoricalStationProcessing::LafPdrJointDevelopment);
        descriptor.station_motion_development =
            Some(crate::station_motion::HistoricalMotionConfig::default());
        descriptor.metadata_parser_identity = Some(
            eew_ingest::StationXmlAdmissionProfile::ProviderAsciiLatin1V6
                .parser_identity()
                .to_owned(),
        );
        descriptor.expected_stream_registry = Some(HistoricalExpectedStreamRegistry {
            schema_version: HISTORICAL_EXPECTED_STREAM_REGISTRY_SCHEMA.to_owned(),
            maximum_windows_per_record: None,
            streams: ["LAF", "PDR"]
                .into_iter()
                .flat_map(|station| {
                    [
                        ("HHE", HistoricalComponentRole::EastHorizontal),
                        ("HHN", HistoricalComponentRole::NorthHorizontal),
                        ("HHZ", HistoricalComponentRole::Vertical),
                    ]
                    .map(move |(channel, component_role)| {
                        HistoricalExpectedStream {
                            network: "CI".to_owned(),
                            station: station.to_owned(),
                            location: String::new(),
                            channel: channel.to_owned(),
                            component_group: format!("CI.{station}.--.HH"),
                            component_role,
                            metadata_snapshot_sha256: snapshot.to_owned(),
                            metadata_epoch_sha256: "ab".repeat(32),
                            sample_rate_hz: 100,
                            phase_nanos: 0,
                            timing_basis: HistoricalTimingBasis::MiniSeed2Blockette1001,
                            requirement: HistoricalStreamRequirement::Required,
                        }
                    })
                })
                .collect(),
        });
        assert_eq!(
            verify(descriptor.clone()).unwrap_err(),
            SessionError::InvalidPdrFixedCoefficients
        );
        let mut old_single_station = descriptor.clone();
        old_single_station.station_processing =
            Some(HistoricalStationProcessing::PdrFixedDevelopment);
        assert_eq!(
            verify(old_single_station).unwrap_err(),
            SessionError::InvalidPdrFixedSession
        );
        let mut wrong_snapshot = descriptor.clone();
        wrong_snapshot.files[0].sha256 = "aa".repeat(32);
        assert_eq!(
            verify(wrong_snapshot).unwrap_err(),
            SessionError::InvalidLafPdrJointSession
        );
        descriptor.channels[0] = "FDSN:CI_RPV__H_H_E".to_owned();
        assert_eq!(
            verify(descriptor).unwrap_err(),
            SessionError::InvalidLafPdrJointSession
        );
    }

    fn session(files: Vec<FileReference>, channels: Vec<String>) -> HistoricalSession {
        HistoricalSession {
            metadata_parser_identity: None,
            station_motion_development: None,
            system_source_development: None,
            station_processing: None,
            source_development: None,
            schema_version: HISTORICAL_SESSION_SCHEMA.to_owned(),
            session_id: "session.test".to_owned(),
            evidence_class: "historical_scientific_replay".to_owned(),
            provider: "test-provider".to_owned(),
            endpoint: "test-endpoint".to_owned(),
            start_unix_nanos: 1_484_006_400_000_000_000,
            end_exclusive_unix_nanos: 1_484_006_460_000_000_000,
            channels,
            files,
            expected_stream_registry: None,
            external_reference: None,
            metadata_source_url: None,
        }
    }

    #[test]
    fn rpv_phase_slope_descriptor_rejects_other_channels_and_derived_modes() {
        let channels = [
            "FDSN:CI_RPV__H_H_E",
            "FDSN:CI_RPV__H_H_N",
            "FDSN:CI_RPV__H_H_Z",
        ]
        .map(str::to_owned);
        let mut descriptor = session(Vec::new(), channels.to_vec());
        descriptor.schema_version = HISTORICAL_SESSION_SCHEMA_V6.to_owned();
        let selector = serde_json::json!("rpv_phase_slope_development");
        descriptor.station_processing = Some(serde_json::from_value(selector.clone()).unwrap());
        assert_eq!(
            descriptor.station_processing,
            Some(HistoricalStationProcessing::RpvPhaseSlopeDevelopment)
        );
        assert!(
            serde_json::from_value::<crate::live_station::RecordedTripletResponse>(selector)
                .is_err()
        );
        // No authored files are needed to verify the early profile gate.
        assert_eq!(
            verify(descriptor.clone()).unwrap_err(),
            SessionError::NoFiles
        );
        descriptor.schema_version = HISTORICAL_SESSION_SCHEMA_V5.to_owned();
        assert_eq!(
            verify(descriptor.clone()).unwrap_err(),
            SessionError::InvalidRpvPhaseSlopeSession
        );
        descriptor.schema_version = HISTORICAL_SESSION_SCHEMA_V6.to_owned();
        descriptor.channels[2] = "FDSN:CI_PDR__H_H_Z".to_owned();
        assert_eq!(
            verify(descriptor.clone()).unwrap_err(),
            SessionError::InvalidRpvPhaseSlopeSession
        );
        descriptor.channels = channels.to_vec();
        descriptor.station_motion_development =
            Some(crate::station_motion::HistoricalMotionConfig {
                post_event_review_development: true,
                ..Default::default()
            });
        assert!(matches!(
            verify(descriptor),
            Err(SessionError::InvalidMotionConfig { .. })
        ));
    }

    #[test]
    fn pdr_fixed_descriptor_refuses_unregistered_assets_and_other_modes() {
        let scratch = Scratch::new("pdr-fixed-assets");
        let channels = [
            "FDSN:CI_PDR__H_H_E",
            "FDSN:CI_PDR__H_H_N",
            "FDSN:CI_PDR__H_H_Z",
        ]
        .map(str::to_owned);
        let write = |name, kind, source, bytes: &[u8]| {
            let (path, sha256) = scratch.write(name, bytes);
            FileReference {
                metadata_source_url: None,
                kind,
                path,
                sha256,
                canonical_source: source,
            }
        };
        let mut files = vec![write(
            "station.xml",
            ReferenceKind::StationMetadata,
            None,
            b"fixture",
        )];
        files.extend(channels.iter().enumerate().map(|(index, source)| {
            write(
                ["east.ms", "north.ms", "vertical.ms"][index],
                ReferenceKind::WaveformObject,
                Some(source.clone()),
                b"fixture",
            )
        }));
        let mut descriptor = session(files, channels.to_vec());
        descriptor.schema_version = HISTORICAL_SESSION_SCHEMA_V6.to_owned();
        descriptor.metadata_parser_identity = Some(
            eew_ingest::StationXmlAdmissionProfile::ProviderAsciiLatin1V6
                .parser_identity()
                .to_owned(),
        );
        let selector = serde_json::json!("pdr_fixed_development");
        assert!(
            serde_json::from_value::<crate::live_station::RecordedTripletResponse>(
                selector.clone()
            )
            .is_err()
        );
        descriptor.station_processing = Some(serde_json::from_value(selector).unwrap());
        assert_eq!(
            descriptor.station_processing,
            Some(HistoricalStationProcessing::PdrFixedDevelopment)
        );
        assert_eq!(
            verify(descriptor.clone()).unwrap_err(),
            SessionError::InvalidPdrFixedCoefficients
        );
        let mut other = descriptor.clone();
        other.channels[2] = "FDSN:CI_RPV__H_H_Z".to_owned();
        assert_eq!(
            verify(other).unwrap_err(),
            SessionError::InvalidPdrFixedSession
        );
        let mut other = descriptor.clone();
        other.metadata_parser_identity = None;
        assert_eq!(
            verify(other).unwrap_err(),
            SessionError::InvalidPdrFixedSession
        );

        descriptor.files.extend([
            write("sos.f64le", ReferenceKind::PdrResponseSos, None, &[0; 192]),
            write("fir.f64le", ReferenceKind::PdrResponseFir, None, &[0; 520]),
        ]);
        // Both files match the user's descriptor hashes, but the registered
        // inputs are different. The verifier refuses the pair before adoption.
        assert_eq!(
            verify(descriptor.clone()).unwrap_err(),
            SessionError::InvalidPdrFixedCoefficients
        );
        let mut other = descriptor.clone();
        other.station_processing =
            Some(HistoricalStationProcessing::CompensatedAnchorV5Development);
        assert_eq!(
            verify(other).unwrap_err(),
            SessionError::InvalidPdrFixedCoefficients
        );
        let mut other = descriptor.clone();
        other.station_motion_development = Some(crate::station_motion::HistoricalMotionConfig {
            mmi_development: true,
            ..Default::default()
        });
        assert!(matches!(
            verify(other),
            Err(SessionError::InvalidMotionConfig { .. })
        ));
        let path = &descriptor.files.last().expect("FIR fixture").path;
        fs::write(path, [0; 521]).expect("oversize FIR fixture");
        assert!(matches!(
            verify(descriptor),
            Err(SessionError::FileTooLarge {
                observed: 521,
                maximum: 520,
                ..
            })
        ));
    }

    #[test]
    fn a_session_whose_files_match_is_verified() {
        let scratch = Scratch::new("match");
        let (waveform, waveform_hash) = scratch.write("data.ms", b"synthetic waveform bytes");
        let (metadata, metadata_hash) = scratch.write("station.xml", b"<FDSNStationXML/>");
        let descriptor = session(
            vec![
                FileReference {
                    metadata_source_url: None,
                    kind: ReferenceKind::WaveformObject,
                    path: waveform,
                    sha256: waveform_hash,
                    canonical_source: Some("FDSN:XF_TEST_00_H_H_Z".to_owned()),
                },
                FileReference {
                    metadata_source_url: None,
                    kind: ReferenceKind::StationMetadata,
                    path: metadata,
                    sha256: metadata_hash,
                    canonical_source: None,
                },
            ],
            vec!["FDSN:XF_TEST_00_H_H_Z".to_owned()],
        );
        let mut legacy = descriptor.clone();
        legacy.schema_version = HISTORICAL_SESSION_SCHEMA_V1.to_owned();
        assert!(verify(legacy).is_ok(), "schema one must remain openable");
        let verified = verify(descriptor).expect("the session verifies");
        assert_eq!(verified.files().len(), 2);
        assert_eq!(
            verified.waveform_files_for("FDSN:XF_TEST_00_H_H_Z").len(),
            1
        );
        assert!(verified.span().is_ok());
        assert_eq!(
            verified
                .descriptor()
                .prepare_expected_stream_registry()
                .expect_err("a raw-only session has no scientific registry"),
            ScientificRegistryError::Missing
        );
    }

    #[test]
    fn a_file_that_changed_is_refused_with_both_digests() {
        let scratch = Scratch::new("changed");
        let (waveform, _) = scratch.write("data.ms", b"the bytes the session was built from");
        let (metadata, metadata_hash) = scratch.write("station.xml", b"<FDSNStationXML/>");
        let descriptor = session(
            vec![
                FileReference {
                    metadata_source_url: None,
                    kind: ReferenceKind::WaveformObject,
                    path: waveform,
                    // A digest of something else entirely.
                    sha256: "0".repeat(64),
                    canonical_source: Some("FDSN:XF_TEST_00_H_H_Z".to_owned()),
                },
                FileReference {
                    metadata_source_url: None,
                    kind: ReferenceKind::StationMetadata,
                    path: metadata,
                    sha256: metadata_hash,
                    canonical_source: None,
                },
            ],
            vec!["FDSN:XF_TEST_00_H_H_Z".to_owned()],
        );
        // Refused, and both digests are in the refusal: a user has to be able
        // to tell "wrong file" from "corrupted file" without guessing.
        let error = verify(descriptor).expect_err("a changed file is refused");
        assert!(matches!(error, SessionError::ContentChanged { .. }));
        let SessionError::ContentChanged {
            expected, observed, ..
        } = error
        else {
            unreachable!("matched above")
        };
        assert_ne!(expected, observed);
    }

    #[test]
    fn a_missing_file_names_itself() {
        let scratch = Scratch::new("missing");
        let (metadata, metadata_hash) = scratch.write("station.xml", b"<FDSNStationXML/>");
        let descriptor = session(
            vec![
                FileReference {
                    metadata_source_url: None,
                    kind: ReferenceKind::WaveformObject,
                    path: scratch.directory.join("never-written.ms"),
                    sha256: "0".repeat(64),
                    canonical_source: Some("FDSN:XF_TEST_00_H_H_Z".to_owned()),
                },
                FileReference {
                    metadata_source_url: None,
                    kind: ReferenceKind::StationMetadata,
                    path: metadata,
                    sha256: metadata_hash,
                    canonical_source: None,
                },
            ],
            vec!["FDSN:XF_TEST_00_H_H_Z".to_owned()],
        );
        assert!(matches!(
            verify(descriptor),
            Err(SessionError::MissingFile { .. })
        ));
    }

    #[test]
    fn a_session_is_checked_before_anything_is_read() {
        // Nothing on disk at all. These refusals come from the descriptor's own
        // consistency, which is why they are reachable without any fixture: a
        // session that contradicts itself should not cost a file read to find
        // out.
        let mut empty_channels = session(Vec::new(), Vec::new());
        empty_channels.files = vec![FileReference {
            metadata_source_url: None,
            kind: ReferenceKind::StationMetadata,
            path: PathBuf::from("nowhere"),
            sha256: "0".repeat(64),
            canonical_source: None,
        }];
        assert_eq!(verify(empty_channels), Err(SessionError::NoChannels));

        let no_files = session(Vec::new(), vec!["FDSN:XF_TEST_00_H_H_Z".to_owned()]);
        assert_eq!(verify(no_files), Err(SessionError::NoFiles));

        let mut backwards = session(
            vec![FileReference {
                metadata_source_url: None,
                kind: ReferenceKind::StationMetadata,
                path: PathBuf::from("nowhere"),
                sha256: "0".repeat(64),
                canonical_source: None,
            }],
            vec!["FDSN:XF_TEST_00_H_H_Z".to_owned()],
        );
        backwards.end_exclusive_unix_nanos = backwards.start_unix_nanos;
        assert_eq!(verify(backwards), Err(SessionError::EmptySpan));
    }

    #[test]
    fn waveforms_without_metadata_are_refused() {
        let descriptor = session(
            vec![FileReference {
                metadata_source_url: None,
                kind: ReferenceKind::WaveformObject,
                path: PathBuf::from("nowhere.ms"),
                sha256: "0".repeat(64),
                canonical_source: Some("FDSN:XF_TEST_00_H_H_Z".to_owned()),
            }],
            vec!["FDSN:XF_TEST_00_H_H_Z".to_owned()],
        );
        // Counts without the response that produced them are counts of an
        // unknown thing.
        assert_eq!(verify(descriptor), Err(SessionError::NoMetadata));
    }

    #[test]
    fn a_channel_with_no_material_behind_it_is_refused() {
        let descriptor = session(
            vec![FileReference {
                metadata_source_url: None,
                kind: ReferenceKind::StationMetadata,
                path: PathBuf::from("nowhere.xml"),
                sha256: "0".repeat(64),
                canonical_source: None,
            }],
            vec!["FDSN:XF_TEST_00_H_H_Z".to_owned()],
        );
        // Listing a channel that produces nothing when selected is worse than
        // not listing it: the user reads the empty result as a fault.
        assert!(matches!(
            verify(descriptor),
            Err(SessionError::ChannelWithoutFile { .. })
        ));
    }

    #[test]
    fn a_descriptor_round_trips_through_its_own_schema() {
        let descriptor = session(
            vec![FileReference {
                metadata_source_url: None,
                kind: ReferenceKind::WaveformObject,
                path: PathBuf::from("data.ms"),
                sha256: "a".repeat(64),
                canonical_source: Some("FDSN:XF_TEST_00_H_H_Z".to_owned()),
            }],
            vec!["FDSN:XF_TEST_00_H_H_Z".to_owned()],
        );
        let text = serde_json::to_string(&descriptor).expect("serializable");
        let parsed: HistoricalSession = serde_json::from_str(&text).expect("deserializable");
        assert_eq!(parsed, descriptor);
        // No waveform bytes anywhere in it: the descriptor names files, and
        // that is what keeps private data out of anything it is pasted into.
        assert!(!text.contains("synthetic waveform bytes"));
    }

    fn declared_stream(channel: &str, role: HistoricalComponentRole) -> HistoricalExpectedStream {
        HistoricalExpectedStream {
            network: "XF".to_owned(),
            station: "TEST".to_owned(),
            location: "00".to_owned(),
            channel: channel.to_owned(),
            component_group: "XF.TEST.00.HH".to_owned(),
            component_role: role,
            metadata_snapshot_sha256: eew_domain::ContentHash::from_bytes([7_u8; 32]).to_hex(),
            metadata_epoch_sha256: eew_domain::ContentHash::from_bytes([8_u8; 32]).to_hex(),
            sample_rate_hz: 100,
            phase_nanos: 0,
            timing_basis: HistoricalTimingBasis::MiniSeed3Nanosecond,
            requirement: HistoricalStreamRequirement::Required,
        }
    }

    fn declared_registry() -> HistoricalExpectedStreamRegistry {
        HistoricalExpectedStreamRegistry {
            schema_version: HISTORICAL_EXPECTED_STREAM_REGISTRY_SCHEMA.to_owned(),
            maximum_windows_per_record: None,
            streams: vec![
                declared_stream("HHZ", HistoricalComponentRole::Vertical),
                declared_stream("HHN", HistoricalComponentRole::NorthHorizontal),
                declared_stream("HHE", HistoricalComponentRole::EastHorizontal),
            ],
        }
    }

    #[test]
    fn legacy_schema_one_remains_readable_but_cannot_author_science() {
        let mut descriptor = session(
            vec![FileReference {
                metadata_source_url: None,
                kind: ReferenceKind::WaveformObject,
                path: PathBuf::from("data.ms"),
                sha256: "a".repeat(64),
                canonical_source: Some("FDSN:XF_TEST_00_H_H_Z".to_owned()),
            }],
            vec!["FDSN:XF_TEST_00_H_H_Z".to_owned()],
        );
        descriptor.schema_version = HISTORICAL_SESSION_SCHEMA_V1.to_owned();
        let text = serde_json::to_string(&descriptor).expect("legacy descriptor serializes");
        let parsed: HistoricalSession =
            serde_json::from_str(&text).expect("the new reader accepts schema one JSON");
        assert_eq!(parsed.schema_version, HISTORICAL_SESSION_SCHEMA_V1);
        assert_eq!(
            parsed
                .prepare_expected_stream_registry()
                .expect_err("schema one has no scientific registry"),
            ScientificRegistryError::LegacySchema
        );
    }

    #[test]
    fn a_valid_registry_has_permutation_independent_hashes() {
        let channels = vec![
            "FDSN:XF_TEST_00_H_H_Z".to_owned(),
            "FDSN:XF_TEST_00_H_H_N".to_owned(),
            "FDSN:XF_TEST_00_H_H_E".to_owned(),
        ];
        let mut first = session(Vec::new(), channels.clone());
        first.expected_stream_registry = Some(declared_registry());
        let mut second = session(Vec::new(), channels);
        let mut reversed = declared_registry();
        reversed.streams.reverse();
        second.expected_stream_registry = Some(reversed);

        let first = first
            .prepare_expected_stream_registry()
            .expect("the first declaration is valid");
        let second = second
            .prepare_expected_stream_registry()
            .expect("the permutation is valid");
        assert_eq!(first.required_streams, 3);
        assert_eq!(first.optional_streams, 0);
        assert_eq!(
            first.descriptor_registry_sha256,
            second.descriptor_registry_sha256
        );
        assert_eq!(
            first.registry.summary().registry_sha256,
            second.registry.summary().registry_sha256
        );
    }

    #[test]
    fn a_required_group_missing_a_declared_role_cannot_author_science() {
        let mut descriptor = session(
            Vec::new(),
            vec![
                "FDSN:XF_TEST_00_H_H_Z".to_owned(),
                "FDSN:XF_TEST_00_H_H_N".to_owned(),
            ],
        );
        let mut registry = declared_registry();
        registry.streams.pop();
        descriptor.expected_stream_registry = Some(registry);
        assert!(matches!(
            descriptor.prepare_expected_stream_registry(),
            Err(ScientificRegistryError::MissingRequiredRole {
                role: "east_horizontal",
                ..
            })
        ));
    }

    #[test]
    fn an_optional_stream_is_hash_bound_but_does_not_drive_the_watermark() {
        let mut descriptor = session(
            Vec::new(),
            vec![
                "FDSN:XF_TEST_00_H_H_Z".to_owned(),
                "FDSN:XF_TEST_00_H_H_N".to_owned(),
                "FDSN:XF_TEST_00_H_H_E".to_owned(),
                "FDSN:XF_AUX_00_B_H_Z".to_owned(),
            ],
        );
        let mut registry = declared_registry();
        let mut optional = declared_stream("BHZ", HistoricalComponentRole::Vertical);
        optional.station = "AUX".to_owned();
        optional.component_group = "XF.AUX.00.BH".to_owned();
        optional.requirement = HistoricalStreamRequirement::Optional;
        registry.streams.push(optional);
        descriptor.expected_stream_registry = Some(registry);

        let prepared = descriptor
            .prepare_expected_stream_registry()
            .expect("the optional stream is a valid declaration");
        assert_eq!(prepared.required_streams, 3);
        assert_eq!(prepared.optional_streams, 1);
        assert_eq!(prepared.registry.len(), 3);
    }
}
