use std::{
    env,
    fs::File,
    io::Read,
    path::{Component, Path, PathBuf},
    time::Duration,
};

use serde::Deserialize;
use thiserror::Error;

use eew_capture::{
    CaptureFormatV1StorageBudget, CaptureRunExecutionContext, CaptureRunLedgerBounds,
    MAX_ACQUISITION_EXPOSURE_EVENTS, MAX_ACQUISITION_EXPOSURE_OBJECT_BYTES,
    MAX_CAPTURE_PAYLOAD_BYTES, MIN_ACQUISITION_EXPOSURE_OBJECT_BYTES,
};
use eew_domain::{EndpointId, EvidenceClass, ProviderId, SourceIdentity};
use eew_ingest::{
    FrameLimits, ReconnectPolicy, SeedLinkEndpoint, SeedLinkProtocol, SeedLinkSessionConfig,
    SeedLinkStationKey, SeedLinkStationSubscription, SeedLinkTransportSecurity,
};

const CONFIG_SCHEMA_VERSION_V1: u16 = 1;
const CONFIG_SCHEMA_VERSION_V2: u16 = 2;
const CONFIG_SCHEMA_VERSION: u16 = 3;
const CONFIG_SCHEMA_VERSION_DEVELOPMENT: u16 = 4;
const MAX_CAPTURE_RUN_DURATION_MILLIS: u64 = 7 * 24 * 60 * 60 * 1_000;
const MAX_CAPACITY_CHECK_INTERVAL_MILLIS: u64 = 60_000;
const MAX_CAPTURE_RUN_RECORDS: u64 = 1_000_000;
const MAX_CAPTURE_RUN_BYTES: u64 = 1_u64 << 40;
const MAX_CAPTURE_RUN_FILES: u64 = 2_000_000;
/// Maximum bytes accepted by the strict application-configuration reader.
pub const MAX_CONFIGURATION_BYTES: usize = 64 * 1024;

/// Fixed ledger-parent child used for claim-aware capture-run-ledger objects.
pub const CAPTURE_RUN_LEDGER_CHILD_IDENTITY: &str = "capture-run-ledger-v2";
/// Fixed ledger-parent child used for acquisition-exposure objects.
pub const ACQUISITION_EXPOSURE_CHILD_IDENTITY: &str = "acquisition-exposure-v1";
/// Fixed ledger-parent child used for versioned application final diagnostics.
///
/// This Package-D child is derived rather than configured so released schema-3
/// configuration bytes remain compatible.
pub const APPLICATION_DIAGNOSTICS_CHILD_IDENTITY: &str = "application-diagnostics-v1";

/// Largest channel slot count accepted by configuration and direct construction.
pub const MAX_CHANNEL_CAPACITY: usize = 4_096;

/// Maximum payload bytes representable by every slot in the capture queue (256 MiB).
pub const MAX_QUEUED_PAYLOAD_BYTES: usize = 256 * 1024 * 1024;

/// Strict application configuration before validation and path resolution.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppConfig {
    schema_version: u16,
    runtime: RuntimeConfig,
    capture: CaptureConfig,
    provider: ProviderConfig,
    #[serde(default)]
    live_stationxml: LiveStationXmlActivationConfig,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RuntimeConfig {
    channel_capacity: usize,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CaptureConfig {
    max_payload_bytes: usize,
    data_directory: DataDirectoryConfig,
    #[serde(default)]
    run_safety: Option<CaptureRunSafetyConfig>,
    #[serde(default)]
    integration: Option<CaptureIntegrationConfig>,
    #[serde(default)]
    ledger_parent: Option<DataDirectoryConfig>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
enum CaptureIntegrationConfig {
    DevelopmentSerial {
        source_terms_id: String,
        rights_reference: String,
        retention_days: u16,
    },
    ReservedMultiInflight {
        maximum_in_flight_records: u64,
        priority_queue_capacity: u64,
        persistence_queue_capacity: u64,
        admission_timeout_millis: u64,
        shutdown_drain_timeout_millis: u64,
        maximum_exposure_events: u64,
        maximum_exposure_object_bytes: usize,
        capture_run_ledger_child_identity: String,
        acquisition_exposure_child_identity: String,
        execution_mode: CaptureExecutionModeConfig,
        evidence_class: CaptureEvidenceClassConfig,
        #[serde(default)]
        activation_registration_id: Option<String>,
        #[serde(default)]
        activation_registration_path: Option<PathBuf>,
        #[serde(default)]
        activation_registration_sha256: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum CaptureExecutionModeConfig {
    InjectedLocalFixture,
    RegisteredLive,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum CaptureEvidenceClassConfig {
    Prospective,
    SyntheticFaultInjection,
    ComponentOnly,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CaptureRunSafetyConfig {
    max_duration_millis: u64,
    capacity_check_interval_millis: u64,
    max_records: u64,
    max_original_payload_bytes: u64,
    max_finalized_bytes: u64,
    max_temporary_bytes: u64,
    max_file_count: u64,
    max_staging_bytes: u64,
    warning_free_bytes: u64,
    stop_free_bytes: u64,
    reserved_operator_bytes: u64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum DataDirectoryConfig {
    PlatformData { relative: PathBuf },
    Absolute { path: PathBuf },
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProviderConfig {
    enabled: bool,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    live_raw_retention_permitted: bool,
    #[serde(default)]
    retention_basis: Option<String>,
    #[serde(default)]
    seedlink: Option<SeedLinkProviderConfig>,
}

/// Fail-closed live StationXML activation switch.
///
/// Schema 4 may explicitly enable the bounded development metadata profile.
/// Older schemas remain disabled and injected fixtures keep their own seam.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct LiveStationXmlActivationConfig {
    enabled: bool,
    development: Option<crate::development_stationxml::DevelopmentStationXmlConfig>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SeedLinkProtocolConfig {
    V3,
    V4,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SeedLinkSecurityConfig {
    Tls,
    Plaintext,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SeedLinkProviderConfig {
    host: String,
    port: u16,
    protocol: SeedLinkProtocolConfig,
    security: SeedLinkSecurityConfig,
    network: String,
    station: String,
    selectors: Vec<String>,
    #[serde(default)]
    user_agent: Option<String>,
    connection_timeout_ms: u64,
    negotiation_timeout_ms: u64,
    frame_timeout_ms: u64,
    max_v4_payload_bytes: usize,
    max_frame_bytes: usize,
    reconnect_initial_ms: u64,
    reconnect_maximum_ms: u64,
    reconnect_maximum_attempts: u32,
}

/// Explicit environment needed to resolve and validate paths deterministically.
#[derive(Clone, Debug)]
pub struct ConfigValidationContext {
    repository_root: Option<PathBuf>,
    platform_data_root: PathBuf,
}

impl ConfigValidationContext {
    /// Constructs a validation context for tests or an application boundary.
    #[must_use]
    pub fn new(repository_root: Option<PathBuf>, platform_data_root: PathBuf) -> Self {
        Self {
            repository_root,
            platform_data_root,
        }
    }

    /// Uses the host's platform data location and an optional discovered repository.
    pub fn from_process(repository_root: Option<PathBuf>) -> Result<Self, ConfigError> {
        Ok(Self {
            repository_root,
            platform_data_root: platform_data_root()?,
        })
    }
}

/// Validated runtime values with a resolved absolute capture directory.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidatedConfig {
    schema_version: u16,
    channel_capacity: usize,
    max_payload_bytes: usize,
    queued_payload_capacity_bytes: usize,
    capture_directory: PathBuf,
    capture_run_policy: Option<ValidatedCaptureRunPolicy>,
    capture_integration: ValidatedCaptureIntegration,
    provider: ValidatedProvider,
    live_stationxml: ValidatedLiveStationXmlActivation,
}

/// Strict capture execution shape selected by a validated configuration.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ValidatedCaptureIntegration {
    /// Released schema-1/2 compatibility parsing with provider execution disabled.
    DisabledCompatibility,
    /// Explicit, finite provider debugging through the existing serial capture owner.
    DevelopmentSerial(Box<ValidatedDevelopmentCapture>),
    /// Schema-3 reserved multi-inflight contract used by the injected Package-B owner.
    ReservedMultiInflight(Box<ValidatedReservedMultiInflightCapture>),
}

/// Provider-use record for a development run; configuration is not a grant of rights.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidatedDevelopmentCapture {
    source_terms_id: String,
    rights_reference: String,
    retention_days: u16,
    run_directory: PathBuf,
}

impl ValidatedDevelopmentCapture {
    /// Recorded source-specific terms identity; not permission inferred by code.
    #[must_use]
    pub fn source_terms_id(&self) -> &str {
        &self.source_terms_id
    }
    /// Provider terms or existing local source/use record reviewed by the operator.
    #[must_use]
    pub fn rights_reference(&self) -> &str {
        &self.rights_reference
    }
    /// Operator-owned retention window; this mode performs no automatic deletion.
    #[must_use]
    pub const fn retention_days(&self) -> u16 {
        self.retention_days
    }
    /// Parent of the derived raw subdirectory and immutable run diagnostics.
    #[must_use]
    pub fn run_directory(&self) -> &Path {
        &self.run_directory
    }
}

/// Structurally selected execution mode; it is not evidence that contact occurred.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ValidatedCaptureExecutionMode {
    /// Project-authored local transport fixture.
    InjectedLocalFixture,
    /// Live-shaped configuration that still requires activation and application gates.
    RegisteredLive,
}

/// Resolved raw/ledger root plan whose filesystem identity is verified separately.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidatedCaptureStorageTopology {
    raw_capture_root: PathBuf,
    ledger_parent_root: PathBuf,
    capture_run_ledger_root: PathBuf,
    acquisition_exposure_root: PathBuf,
    application_diagnostics_root: PathBuf,
    repository_root: Option<PathBuf>,
}

/// Schema-3 finite reservation, exposure, execution-context, and root contract.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidatedReservedMultiInflightCapture {
    bounds: CaptureRunLedgerBounds,
    maximum_exposure_events: u64,
    maximum_exposure_object_bytes: usize,
    execution_mode: ValidatedCaptureExecutionMode,
    evidence_class: EvidenceClass,
    activation_registration_id: Option<String>,
    activation_registration_sha256: Option<String>,
    activation_registration_path: Option<PathBuf>,
    storage_topology: ValidatedCaptureStorageTopology,
}

/// Checked finite storage and duration envelope for one enabled capture run.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ValidatedCaptureRunPolicy {
    max_duration: Duration,
    capacity_check_interval: Duration,
    max_records: u64,
    max_original_payload_bytes: u64,
    max_finalized_bytes: u64,
    max_temporary_bytes: u64,
    max_file_count: u64,
    max_staging_bytes: u64,
    warning_free_bytes: u64,
    stop_free_bytes: u64,
    reserved_operator_bytes: u64,
    required_start_available_bytes: u64,
}

impl ValidatedCaptureRunPolicy {
    #[cfg(test)]
    pub(crate) fn with_test_free_thresholds(
        mut self,
        warning_free_bytes: u64,
        stop_free_bytes: u64,
    ) -> Self {
        self.warning_free_bytes = warning_free_bytes;
        self.stop_free_bytes = stop_free_bytes;
        self
    }

    /// Process-monotonic intake deadline.
    #[must_use]
    pub const fn max_duration(self) -> Duration {
        self.max_duration
    }

    /// Process-monotonic interval between capacity checks during quiet waits.
    #[must_use]
    pub const fn capacity_check_interval(self) -> Duration {
        self.capacity_check_interval
    }

    /// Maximum records durably accepted by this run.
    #[must_use]
    pub const fn max_records(self) -> u64 {
        self.max_records
    }

    /// Maximum original transport bytes durably accepted by this run.
    #[must_use]
    pub const fn max_original_payload_bytes(self) -> u64 {
        self.max_original_payload_bytes
    }

    /// Maximum logical bytes in finalized capture files.
    #[must_use]
    pub const fn max_finalized_bytes(self) -> u64 {
        self.max_finalized_bytes
    }

    /// Maximum logical bytes in recognized temporary objects.
    #[must_use]
    pub const fn max_temporary_bytes(self) -> u64 {
        self.max_temporary_bytes
    }

    /// Maximum finalized plus temporary file count.
    #[must_use]
    pub const fn max_file_count(self) -> u64 {
        self.max_file_count
    }

    /// Registered staging allocation including operator-selected overhead.
    #[must_use]
    pub const fn max_staging_bytes(self) -> u64 {
        self.max_staging_bytes
    }

    /// Free-space threshold below which structured health is degraded.
    #[must_use]
    pub const fn warning_free_bytes(self) -> u64 {
        self.warning_free_bytes
    }

    /// Free-space threshold at or below which no new chunk may start.
    #[must_use]
    pub const fn stop_free_bytes(self) -> u64 {
        self.stop_free_bytes
    }

    /// Free space never authorized for capture consumption.
    #[must_use]
    pub const fn reserved_operator_bytes(self) -> u64 {
        self.reserved_operator_bytes
    }

    /// Minimum caller-available bytes required before provider contact.
    #[must_use]
    pub const fn required_start_available_bytes(self) -> u64 {
        self.required_start_available_bytes
    }
}

impl ValidatedCaptureStorageTopology {
    /// Exact resolved raw-capture root.
    #[must_use]
    pub fn raw_capture_root(&self) -> &Path {
        &self.raw_capture_root
    }

    /// Exact resolved parent that may contain only the three fixed evidence children.
    #[must_use]
    pub fn ledger_parent_root(&self) -> &Path {
        &self.ledger_parent_root
    }

    /// Fixed capture-run-ledger-v2 child root.
    #[must_use]
    pub fn capture_run_ledger_root(&self) -> &Path {
        &self.capture_run_ledger_root
    }

    /// Fixed acquisition-exposure-v1 child root.
    #[must_use]
    pub fn acquisition_exposure_root(&self) -> &Path {
        &self.acquisition_exposure_root
    }

    /// Fixed application-diagnostics-v1 child root.
    #[must_use]
    pub fn application_diagnostics_root(&self) -> &Path {
        &self.application_diagnostics_root
    }

    pub(crate) fn repository_root(&self) -> Option<&Path> {
        self.repository_root.as_deref()
    }
}

impl ValidatedReservedMultiInflightCapture {
    /// Exact capture-run-ledger bounds shared with the reservation tee.
    #[must_use]
    pub const fn bounds(&self) -> CaptureRunLedgerBounds {
        self.bounds
    }

    /// Maximum acquisition-exposure event count.
    #[must_use]
    pub const fn maximum_exposure_events(&self) -> u64 {
        self.maximum_exposure_events
    }

    /// Maximum bytes in one acquisition-exposure object.
    #[must_use]
    pub const fn maximum_exposure_object_bytes(&self) -> usize {
        self.maximum_exposure_object_bytes
    }

    /// Structurally selected execution mode; this does not claim provider contact.
    #[must_use]
    pub const fn execution_mode(&self) -> ValidatedCaptureExecutionMode {
        self.execution_mode
    }

    /// Evidence class structurally compatible with the selected execution mode.
    #[must_use]
    pub const fn evidence_class(&self) -> EvidenceClass {
        self.evidence_class
    }

    /// Structurally validated activation-registration ID for registered-live mode only.
    #[must_use]
    pub fn activation_registration_id(&self) -> Option<&str> {
        self.activation_registration_id.as_deref()
    }

    /// Structurally bound activation-registration path for registered-live mode only.
    #[must_use]
    pub fn activation_registration_path(&self) -> Option<&Path> {
        self.activation_registration_path.as_deref()
    }

    /// Canonical activation-registration SHA-256 for registered-live mode only.
    #[must_use]
    pub fn activation_registration_sha256(&self) -> Option<&str> {
        self.activation_registration_sha256.as_deref()
    }

    /// Resolved filesystem topology plan; no filesystem mutation occurs during parsing.
    #[must_use]
    pub const fn storage_topology(&self) -> &ValidatedCaptureStorageTopology {
        &self.storage_topology
    }
}

/// Whether the daemon may own a live StationXML retrieval profile.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ValidatedLiveStationXmlActivation {
    /// No retrieval controller, provider contact, or live normalization is authorized.
    Disabled,
    /// Finite metadata retrieval for the schema-4 development daemon only.
    Development(Box<crate::ValidatedDevelopmentStationXml>),
}

impl ValidatedLiveStationXmlActivation {
    /// Returns whether provider-backed live StationXML execution is authorized.
    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        matches!(self, Self::Development(_))
    }
}

/// A disabled provider or one fully validated SeedLink capture profile.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ValidatedProvider {
    /// No external network connection is authorized.
    Disabled,
    /// A complete structurally selected SeedLink profile; activation remains a separate gate.
    SeedLink(Box<ValidatedSeedLinkProvider>),
}

impl ValidatedProvider {
    /// Returns whether the configuration structurally selects a provider profile.
    ///
    /// This is not provider-contact authority. Applications must separately
    /// require [`ValidatedConfig::provider_execution_ready`].
    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        matches!(self, Self::SeedLink(_))
    }

    /// Returns the SeedLink profile when enabled.
    #[must_use]
    pub fn seedlink(&self) -> Option<&ValidatedSeedLinkProvider> {
        match self {
            Self::Disabled => None,
            Self::SeedLink(profile) => Some(profile.as_ref()),
        }
    }
}

/// Validated identity, session, and retry policy for one live SeedLink source.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidatedSeedLinkProvider {
    provider_id: ProviderId,
    endpoint_id: EndpointId,
    source_identity: SourceIdentity,
    station_key: SeedLinkStationKey,
    session: SeedLinkSessionConfig,
    reconnect: ReconnectPolicy,
    multiplexed_development: bool,
}

/// Exact payload format selected by the regional development consumer.
/// It never requests both representations of the same physical stream.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DevelopmentSeedLinkFormat {
    MiniSeed2,
    MiniSeed3,
}

fn exact_selector_code(code: &str) -> bool {
    code.bytes()
        .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
}

fn development_v4_selector(selector: &str) -> Option<(&str, &str)> {
    let (location, channel) = selector.strip_suffix(".D")?.split_once('_')?;
    ((location.is_empty() || location.len() == 2)
        && channel.len() == 3
        && exact_selector_code(location)
        && exact_selector_code(channel))
    .then_some((location, channel))
}

impl ValidatedSeedLinkProvider {
    /// Pools already enabled finite station profiles into one real v4 session.
    /// Every original profile still needs its existing development readiness,
    /// terms, retention and finite policy. No provider contact occurs here.
    pub fn multiplexed_development(
        stations: &[ValidatedConfig],
        format: DevelopmentSeedLinkFormat,
    ) -> Result<Self, ConfigError> {
        if stations.is_empty()
            || stations.len() > 64
            || stations.iter().any(|s| !s.provider_execution_ready())
        {
            return Err(ConfigError::field(
                "regional.station_profiles",
                "requires 1..=64 enabled finite development profiles",
            ));
        }
        let first = stations[0]
            .provider()
            .seedlink()
            .ok_or_else(|| ConfigError::field("regional.station_profiles", "missing provider"))?;
        if first.session().protocol() != SeedLinkProtocol::V4 {
            return Err(ConfigError::field(
                "regional.station_profiles",
                "the new multiplexed development consumer requires v4; legacy v3 remains separate",
            ));
        }
        let mut subscriptions = Vec::new();
        for station in stations {
            let provider = station.provider().seedlink().ok_or_else(|| {
                ConfigError::field("regional.station_profiles", "missing provider")
            })?;
            if provider.provider_id() != first.provider_id()
                || provider.endpoint_id() != first.endpoint_id()
                || provider.session().protocol() != SeedLinkProtocol::V4
                || provider.reconnect() != first.reconnect()
                || provider.session().user_agent() != first.session().user_agent()
                || provider.session().connection_timeout() != first.session().connection_timeout()
                || provider.session().negotiation_timeout() != first.session().negotiation_timeout()
                || provider.session().frame_limits() != first.session().frame_limits()
                || station.capture_run_policy() != stations[0].capture_run_policy()
                || station.channel_capacity() != stations[0].channel_capacity()
                || station.max_payload_bytes() != stations[0].max_payload_bytes()
                || station
                    .development_capture()
                    .map(|d| (&d.source_terms_id, &d.rights_reference, d.retention_days))
                    != stations[0]
                        .development_capture()
                        .map(|d| (&d.source_terms_id, &d.rights_reference, d.retention_days))
            {
                return Err(ConfigError::field(
                    "regional.station_profiles",
                    "one connection requires identical provider, endpoint, transport, finite policy, queue and terms settings",
                ));
            }
            let mut selectors = Vec::new();
            for selector in provider.session().subscriptions()[0].selectors() {
                let (location, channel) = development_v4_selector(selector).ok_or_else(|| {
                    ConfigError::field(
                        "regional.station_profiles",
                        "requires the existing exact location/channel development selectors",
                    )
                })?;
                let letters: Vec<_> = channel.chars().map(|c| c.to_string()).collect();
                let suffix = match format {
                    DevelopmentSeedLinkFormat::MiniSeed2 => "2D",
                    DevelopmentSeedLinkFormat::MiniSeed3 => "3D",
                };
                selectors.push(format!("{location}_{}.{suffix}", letters.join("_")));
            }
            subscriptions.push(
                SeedLinkStationSubscription::new(provider.station_key().clone(), selectors)
                    .map_err(|e| ConfigError::field("regional.station_profiles", e.to_string()))?,
            );
        }
        let session = SeedLinkSessionConfig::new(
            first.session().endpoint().clone(),
            SeedLinkProtocol::V4,
            subscriptions,
            first.session().user_agent().map(str::to_owned),
            first.session().connection_timeout(),
            first.session().negotiation_timeout(),
            first.session().frame_limits(),
        )
        .map_err(|e| ConfigError::field("regional.station_profiles", e.to_string()))?;
        let mut result = first.clone();
        result.session = session;
        result.multiplexed_development = true;
        result.source_identity = result.subscription_identity(result.station_key())?;
        Ok(result)
    }

    pub const fn is_multiplexed_development(&self) -> bool {
        self.multiplexed_development
    }

    pub(crate) fn subscription_identity(
        &self,
        key: &SeedLinkStationKey,
    ) -> Result<SourceIdentity, ConfigError> {
        let subscription = self
            .session
            .subscriptions()
            .iter()
            .find(|s| s.key() == key)
            .ok_or_else(|| ConfigError::field("regional.station", "station not subscribed"))?;
        let source = format!(
            "SEEDLINK:{}_{}:{}",
            key.network(),
            key.station(),
            subscription.selectors().join(",")
        );
        SourceIdentity::new(&source, &source)
            .map_err(|e| ConfigError::field("regional.station", e.to_string()))
    }
    /// Stable configured provider identity.
    #[must_use]
    pub const fn provider_id(&self) -> &ProviderId {
        &self.provider_id
    }

    /// Exact protocol/security/host/port endpoint identity.
    #[must_use]
    pub const fn endpoint_id(&self) -> &EndpointId {
        &self.endpoint_id
    }

    /// Legacy first-subscription identity. Multiplexed capture binds each
    /// record to its own wire-station subscription, never this anchor alone.
    #[must_use]
    pub const fn source_identity(&self) -> &SourceIdentity {
        &self.source_identity
    }

    /// Legacy station anchor used for v3 sequence accounting. The complete
    /// station set is in `session().subscriptions()` for multiplexed profiles.
    #[must_use]
    pub const fn station_key(&self) -> &SeedLinkStationKey {
        &self.station_key
    }

    /// Fully bounded transport session configuration.
    #[must_use]
    pub const fn session(&self) -> &SeedLinkSessionConfig {
        &self.session
    }

    /// Finite reconnect policy.
    #[must_use]
    pub const fn reconnect(&self) -> ReconnectPolicy {
        self.reconnect
    }
}

impl ValidatedConfig {
    /// Loads strict TOML and validates every field relevant to this milestone.
    pub fn load(path: &Path, context: &ConfigValidationContext) -> Result<Self, ConfigError> {
        let bytes = Self::read_toml_bytes(path)?;
        Self::from_toml_bytes_at_path(&bytes, path, context, false)
    }

    /// Reads bounded configuration bytes for a caller that authenticates them before parsing.
    pub fn read_toml_bytes(path: &Path) -> Result<Vec<u8>, ConfigError> {
        let file = File::open(path).map_err(|source| ConfigError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        let metadata = file.metadata().map_err(|source| ConfigError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        let actual = usize::try_from(metadata.len()).unwrap_or(usize::MAX);
        if actual > MAX_CONFIGURATION_BYTES {
            return Err(ConfigError::Size {
                actual,
                maximum: MAX_CONFIGURATION_BYTES,
            });
        }
        let read_limit = u64::try_from(MAX_CONFIGURATION_BYTES)
            .map_err(|_| ConfigError::field("configuration", "byte bound does not fit u64"))?
            .checked_add(1)
            .ok_or_else(|| ConfigError::field("configuration", "read bound overflowed u64"))?;
        let mut bytes = Vec::with_capacity(actual.min(MAX_CONFIGURATION_BYTES));
        file.take(read_limit)
            .read_to_end(&mut bytes)
            .map_err(|source| ConfigError::Read {
                path: path.to_path_buf(),
                source,
            })?;
        if bytes.len() > MAX_CONFIGURATION_BYTES {
            return Err(ConfigError::Size {
                actual: bytes.len(),
                maximum: MAX_CONFIGURATION_BYTES,
            });
        }
        Ok(bytes)
    }

    /// Parses bounded strict TOML bytes without filesystem access.
    pub fn from_toml_bytes(
        bytes: &[u8],
        context: &ConfigValidationContext,
    ) -> Result<Self, ConfigError> {
        Self::from_toml_bytes_at_path(bytes, Path::new("<in-memory>"), context, false)
    }

    /// Parses an original profile for the regional consumer. The exact v4
    /// selector `_HHZ.D` expresses an empty location, which the pooled session
    /// translates to its selected miniSEED wire format.
    pub fn from_regional_station_profile(
        bytes: &[u8],
        context: &ConfigValidationContext,
    ) -> Result<Self, ConfigError> {
        Self::from_toml_bytes_at_path(bytes, Path::new("<in-memory>"), context, true)
    }

    fn from_toml_bytes_at_path(
        bytes: &[u8],
        path: &Path,
        context: &ConfigValidationContext,
        allow_blank_v4_location: bool,
    ) -> Result<Self, ConfigError> {
        if bytes.len() > MAX_CONFIGURATION_BYTES {
            return Err(ConfigError::Size {
                actual: bytes.len(),
                maximum: MAX_CONFIGURATION_BYTES,
            });
        }
        let text = std::str::from_utf8(bytes).map_err(|_| ConfigError::Encoding)?;
        let raw: AppConfig = toml::from_str(text).map_err(|source| ConfigError::Parse {
            path: path.to_path_buf(),
            source,
        })?;
        Self::validate_with_selectors(raw, context, allow_blank_v4_location)
    }

    /// Validates a parsed configuration using an explicit path context.
    pub fn validate(
        raw: AppConfig,
        context: &ConfigValidationContext,
    ) -> Result<Self, ConfigError> {
        Self::validate_with_selectors(raw, context, false)
    }

    fn validate_with_selectors(
        raw: AppConfig,
        context: &ConfigValidationContext,
        allow_blank_v4_location: bool,
    ) -> Result<Self, ConfigError> {
        let AppConfig {
            schema_version,
            runtime,
            capture,
            provider,
            live_stationxml,
        } = raw;
        let CaptureConfig {
            max_payload_bytes,
            data_directory,
            run_safety,
            integration,
            ledger_parent,
        } = capture;
        if !matches!(
            schema_version,
            CONFIG_SCHEMA_VERSION_V1
                | CONFIG_SCHEMA_VERSION_V2
                | CONFIG_SCHEMA_VERSION
                | CONFIG_SCHEMA_VERSION_DEVELOPMENT
        ) {
            return Err(ConfigError::field(
                "schema_version",
                format!(
                    "unsupported version {schema_version}; supported versions are 1, 2, 3 and 4",
                ),
            ));
        }
        if !matches!(
            schema_version,
            CONFIG_SCHEMA_VERSION | CONFIG_SCHEMA_VERSION_DEVELOPMENT
        ) && provider.enabled
        {
            return Err(ConfigError::field(
                "schema_version",
                "versions 1 and 2 remain readable only with provider.enabled = false; an enabled provider profile requires schema 3 reserved_multi_inflight configuration",
            ));
        }
        if schema_version == CONFIG_SCHEMA_VERSION_V1 && run_safety.is_some() {
            return Err(ConfigError::field(
                "capture.run_safety",
                "is a version 2 field and must be absent from version 1 configuration",
            ));
        }
        if !matches!(
            schema_version,
            CONFIG_SCHEMA_VERSION | CONFIG_SCHEMA_VERSION_DEVELOPMENT
        ) && (integration.is_some() || ledger_parent.is_some())
        {
            return Err(ConfigError::field(
                "capture.integration",
                "reserved_multi_inflight integration and ledger_parent require configuration schema version 3",
            ));
        }
        if !(1..=MAX_CHANNEL_CAPACITY).contains(&runtime.channel_capacity) {
            return Err(ConfigError::field(
                "runtime.channel_capacity",
                format!("must be between 1 and {MAX_CHANNEL_CAPACITY}"),
            ));
        }
        if !(1..=MAX_CAPTURE_PAYLOAD_BYTES).contains(&max_payload_bytes) {
            return Err(ConfigError::field(
                "capture.max_payload_bytes",
                format!("must be between 1 and {MAX_CAPTURE_PAYLOAD_BYTES}"),
            ));
        }
        let queued_payload_capacity_bytes = runtime
            .channel_capacity
            .checked_mul(max_payload_bytes)
            .ok_or_else(|| {
                ConfigError::field(
                    "runtime.channel_capacity * capture.max_payload_bytes",
                    "product cannot be represented on this platform",
                )
            })?;
        if queued_payload_capacity_bytes > MAX_QUEUED_PAYLOAD_BYTES {
            return Err(ConfigError::field(
                "runtime.channel_capacity * capture.max_payload_bytes",
                format!(
                    "product is {queued_payload_capacity_bytes} bytes; must not exceed {MAX_QUEUED_PAYLOAD_BYTES} bytes"
                ),
            ));
        }
        let provider_configured = provider.enabled;
        let provider = validate_provider(schema_version, provider, max_payload_bytes)?;
        let capture_run_policy = validate_capture_run_policy(
            schema_version,
            matches!(
                schema_version,
                CONFIG_SCHEMA_VERSION | CONFIG_SCHEMA_VERSION_DEVELOPMENT
            ),
            run_safety,
            max_payload_bytes,
        )?;
        let live_stationxml = validate_live_stationxml(
            schema_version,
            provider_configured,
            &provider,
            live_stationxml,
        )?;
        let repository_root = context
            .repository_root
            .as_deref()
            .map(normalize_path)
            .transpose()?;
        let capture_directory = resolve_data_directory(
            "capture.data_directory",
            data_directory,
            &context.platform_data_root,
        )?;
        if let Some(repository_root) = repository_root.as_ref()
            && paths_overlap(&capture_directory, repository_root)
        {
            return Err(ConfigError::field(
                "capture.data_directory",
                format!(
                    "resolved path `{}` overlaps Git worktree `{}`",
                    capture_directory.display(),
                    repository_root.display()
                ),
            ));
        }
        let capture_integration = validate_capture_integration(
            schema_version,
            integration,
            ledger_parent,
            &capture_directory,
            repository_root.as_deref(),
            &context.platform_data_root,
            capture_run_policy.as_ref(),
            max_payload_bytes,
            provider_configured,
        )?;
        let capture_directory = if let ValidatedCaptureIntegration::DevelopmentSerial(development) =
            &capture_integration
        {
            if let Some(profile) = provider.seedlink()
                && (profile.reconnect().maximum_attempts() > 3
                    || profile.session().subscriptions()[0].selectors().len() > 3)
            {
                return Err(ConfigError::field(
                    "provider.seedlink",
                    "development permits at most 3 retries and 3 selectors for one station",
                ));
            }
            if let Some(profile) = provider.seedlink() {
                for selector in profile.session().subscriptions()[0].selectors() {
                    let valid = match profile.session().protocol() {
                        SeedLinkProtocol::V3 => selector
                            .strip_suffix(".D")
                            .is_some_and(|code| code.len() == 5 && exact_selector_code(code)),
                        SeedLinkProtocol::V4 => {
                            development_v4_selector(selector).is_some_and(|(location, _)| {
                                allow_blank_v4_location || !location.is_empty()
                            })
                        }
                    };
                    if !valid {
                        return Err(ConfigError::field(
                            "provider.seedlink.selectors",
                            if allow_blank_v4_location
                                && profile.session().protocol() == SeedLinkProtocol::V4
                            {
                                "regional development requires an empty or two-character location and an exact three-character channel data selector; wildcards are not supported"
                            } else {
                                "development requires exact two-character location and three-character channel data selectors; wildcards are not supported"
                            },
                        ));
                    }
                }
            }
            development.run_directory.join("raw")
        } else {
            capture_directory
        };
        Ok(Self {
            schema_version,
            channel_capacity: runtime.channel_capacity,
            max_payload_bytes,
            queued_payload_capacity_bytes,
            capture_directory,
            capture_run_policy,
            capture_integration,
            provider,
            live_stationxml,
        })
    }

    /// Strict configuration schema admitted at startup.
    #[must_use]
    pub const fn schema_version(&self) -> u16 {
        self.schema_version
    }

    /// Returns the exact bounded channel capacity.
    #[must_use]
    pub const fn channel_capacity(&self) -> usize {
        self.channel_capacity
    }

    /// Returns the maximum accepted transport payload size.
    #[must_use]
    pub const fn max_payload_bytes(&self) -> usize {
        self.max_payload_bytes
    }

    /// Returns the maximum payload bytes represented by all configured queue slots.
    #[must_use]
    pub const fn queued_payload_capacity_bytes(&self) -> usize {
        self.queued_payload_capacity_bytes
    }

    /// Returns the resolved capture directory.
    #[must_use]
    pub fn capture_directory(&self) -> &Path {
        &self.capture_directory
    }

    /// Finite run policy required by every enabled provider configuration.
    #[must_use]
    pub const fn capture_run_policy(&self) -> Option<&ValidatedCaptureRunPolicy> {
        self.capture_run_policy.as_ref()
    }

    /// Strict capture-integration shape selected by the configuration schema.
    #[must_use]
    pub const fn capture_integration(&self) -> &ValidatedCaptureIntegration {
        &self.capture_integration
    }

    /// Returns the schema-3 reservation contract when configured.
    #[must_use]
    pub fn reserved_multi_inflight(&self) -> Option<&ValidatedReservedMultiInflightCapture> {
        match &self.capture_integration {
            ValidatedCaptureIntegration::DisabledCompatibility
            | ValidatedCaptureIntegration::DevelopmentSerial(_) => None,
            ValidatedCaptureIntegration::ReservedMultiInflight(config) => Some(config.as_ref()),
        }
    }

    /// Only an enabled explicit development profile has application transport wiring.
    #[must_use]
    pub const fn provider_execution_ready(&self) -> bool {
        matches!(
            self.capture_integration,
            ValidatedCaptureIntegration::DevelopmentSerial(_)
        ) && self.provider.is_enabled()
    }

    /// The explicit development profile, including its intentionally disabled form.
    #[must_use]
    pub fn development_capture(&self) -> Option<&ValidatedDevelopmentCapture> {
        match &self.capture_integration {
            ValidatedCaptureIntegration::DevelopmentSerial(config) => Some(config),
            _ => None,
        }
    }

    /// A command may narrow, but never expand, the configured development cap.
    pub fn with_development_record_limit(mut self, maximum: u64) -> Result<Self, ConfigError> {
        if self.development_capture().is_none() {
            return Err(ConfigError::field(
                "frames",
                "requires a development profile",
            ));
        }
        let policy = self
            .capture_run_policy
            .as_mut()
            .ok_or_else(|| ConfigError::field("frames", "missing run policy"))?;
        if maximum == 0 || maximum > policy.max_records {
            return Err(ConfigError::field(
                "frames",
                "must be positive and no greater than the configured record limit",
            ));
        }
        policy.max_records = maximum;
        Ok(self)
    }

    /// Returns the fail-closed external provider mode.
    #[must_use]
    pub const fn provider(&self) -> &ValidatedProvider {
        &self.provider
    }

    /// Returns the fail-closed live StationXML activation state.
    #[must_use]
    pub const fn live_stationxml(&self) -> &ValidatedLiveStationXmlActivation {
        &self.live_stationxml
    }

    /// Applies an explicit command-line capture directory through the same
    /// repository-containment checks as TOML configuration.
    pub fn with_capture_directory_override(
        mut self,
        path: &Path,
        context: &ConfigValidationContext,
    ) -> Result<Self, ConfigError> {
        if self.reserved_multi_inflight().is_some() || self.development_capture().is_some() {
            return Err(ConfigError::field(
                "capture.data_directory",
                "this integration binds raw and diagnostic roots together; a raw-root-only override is forbidden",
            ));
        }
        let resolved = normalize_path(path)?;
        if let Some(repository_root) = &context.repository_root {
            let repository_root = normalize_path(repository_root)?;
            if paths_overlap(&resolved, &repository_root) {
                return Err(ConfigError::field(
                    "capture.data_directory",
                    format!(
                        "resolved override `{}` overlaps Git worktree `{}`",
                        resolved.display(),
                        repository_root.display()
                    ),
                ));
            }
        }
        self.capture_directory = resolved;
        Ok(self)
    }
}

#[allow(clippy::too_many_arguments)]
fn validate_capture_integration(
    schema_version: u16,
    raw: Option<CaptureIntegrationConfig>,
    ledger_parent: Option<DataDirectoryConfig>,
    raw_capture_root: &Path,
    repository_root: Option<&Path>,
    platform_data_root: &Path,
    policy: Option<&ValidatedCaptureRunPolicy>,
    maximum_payload_bytes: usize,
    provider_configured: bool,
) -> Result<ValidatedCaptureIntegration, ConfigError> {
    if schema_version == CONFIG_SCHEMA_VERSION_DEVELOPMENT {
        let Some(CaptureIntegrationConfig::DevelopmentSerial {
            source_terms_id,
            rights_reference,
            retention_days,
        }) = raw
        else {
            return Err(ConfigError::field(
                "capture.integration",
                "schema 4 requires mode = development_serial",
            ));
        };
        if ledger_parent.is_some() {
            return Err(ConfigError::field(
                "capture.ledger_parent",
                "development derives raw and diagnostic paths from data_directory; RT0 ledger settings are not accepted",
            ));
        }
        for (field, value) in [
            ("capture.integration.source_terms_id", &source_terms_id),
            ("capture.integration.rights_reference", &rights_reference),
        ] {
            if value.trim().is_empty()
                || value.trim() != value
                || value.len() > 512
                || value.chars().any(char::is_control)
            {
                return Err(ConfigError::field(
                    field,
                    "requires 1..512 bytes of non-control provider-use provenance",
                ));
            }
        }
        if !(1..=30).contains(&retention_days) {
            return Err(ConfigError::field(
                "capture.integration.retention_days",
                "development retention must be 1..30 days; deletion remains an explicit operator responsibility",
            ));
        }
        let policy = policy.ok_or_else(|| {
            ConfigError::field(
                "capture.run_safety",
                "development requires a complete finite run policy",
            )
        })?;
        if policy.max_duration() > Duration::from_secs(300)
            || policy.max_records() > 4096
            || policy.max_original_payload_bytes() > 64 * 1024 * 1024
            || policy.max_finalized_bytes() > 128 * 1024 * 1024
            || policy.max_temporary_bytes() > 32 * 1024 * 1024
            || policy.max_staging_bytes() > 32 * 1024 * 1024
            || policy.max_file_count() > 8192
        {
            return Err(ConfigError::field(
                "capture.run_safety",
                "development caps are 300 seconds, 4096 records, 64 MiB raw, 128 MiB finalized, 32 MiB temporary/staging and 8192 files",
            ));
        }
        return Ok(ValidatedCaptureIntegration::DevelopmentSerial(Box::new(
            ValidatedDevelopmentCapture {
                source_terms_id,
                rights_reference,
                retention_days,
                run_directory: raw_capture_root.to_path_buf(),
            },
        )));
    }
    if schema_version != CONFIG_SCHEMA_VERSION {
        return Ok(ValidatedCaptureIntegration::DisabledCompatibility);
    }
    let raw = raw.ok_or_else(|| {
        ConfigError::field(
            "capture.integration",
            "schema 3 requires mode = `reserved_multi_inflight`",
        )
    })?;
    let ledger_parent = resolve_data_directory(
        "capture.ledger_parent",
        ledger_parent.ok_or_else(|| {
            ConfigError::field(
                "capture.ledger_parent",
                "schema 3 requires one explicit ledger parent root",
            )
        })?,
        platform_data_root,
    )?;
    require_utf8_path("capture.data_directory", raw_capture_root)?;
    require_utf8_path("capture.ledger_parent", &ledger_parent)?;
    if paths_overlap(raw_capture_root, &ledger_parent) {
        return Err(ConfigError::field(
            "capture.ledger_parent",
            "raw-capture root and ledger parent must not equal or contain one another",
        ));
    }
    if let Some(repository_root) = repository_root
        && paths_overlap(&ledger_parent, repository_root)
    {
        return Err(ConfigError::field(
            "capture.ledger_parent",
            format!(
                "resolved path `{}` overlaps Git worktree `{}`",
                ledger_parent.display(),
                repository_root.display()
            ),
        ));
    }
    let policy = policy.ok_or_else(|| {
        ConfigError::field(
            "capture.run_safety",
            "schema 3 reserved_multi_inflight capture requires the complete finite run policy",
        )
    })?;
    let CaptureIntegrationConfig::ReservedMultiInflight {
        maximum_in_flight_records,
        priority_queue_capacity,
        persistence_queue_capacity,
        admission_timeout_millis,
        shutdown_drain_timeout_millis,
        maximum_exposure_events,
        maximum_exposure_object_bytes,
        capture_run_ledger_child_identity,
        acquisition_exposure_child_identity,
        execution_mode,
        evidence_class,
        activation_registration_id,
        activation_registration_path,
        activation_registration_sha256,
    } = raw
    else {
        return Err(ConfigError::field(
            "capture.integration",
            "development_serial requires configuration schema 4",
        ));
    };
    if capture_run_ledger_child_identity != CAPTURE_RUN_LEDGER_CHILD_IDENTITY {
        return Err(ConfigError::field(
            "capture.integration.capture_run_ledger_child_identity",
            format!("must equal `{CAPTURE_RUN_LEDGER_CHILD_IDENTITY}`"),
        ));
    }
    if acquisition_exposure_child_identity != ACQUISITION_EXPOSURE_CHILD_IDENTITY {
        return Err(ConfigError::field(
            "capture.integration.acquisition_exposure_child_identity",
            format!("must equal `{ACQUISITION_EXPOSURE_CHILD_IDENTITY}`"),
        ));
    }
    if policy.max_records() > crate::capture_tee_reservation::MAX_RESERVED_CAPTURE_TEE_RECORDS {
        return Err(ConfigError::field(
            "capture.run_safety.max_records",
            format!(
                "reserved_multi_inflight format-1 capture permits at most {} records",
                crate::capture_tee_reservation::MAX_RESERVED_CAPTURE_TEE_RECORDS
            ),
        ));
    }
    let bounds = CaptureRunLedgerBounds::new(
        policy.max_records(),
        priority_queue_capacity,
        persistence_queue_capacity,
        maximum_in_flight_records,
        admission_timeout_millis,
        shutdown_drain_timeout_millis,
    )
    .map_err(|error| ConfigError::field("capture.integration", error.to_string()))?;
    if bounds.maximum_in_flight() < 2 || bounds.maximum_in_flight() > bounds.max_records() {
        return Err(ConfigError::field(
            "capture.integration.maximum_in_flight_records",
            format!("must be between 2 and {}", bounds.max_records()),
        ));
    }
    if bounds.priority_queue_capacity() != bounds.maximum_in_flight()
        || bounds.persistence_queue_capacity() != bounds.maximum_in_flight()
    {
        return Err(ConfigError::field(
            "capture.integration.priority_queue_capacity",
            "priority and persistence queue capacities must both equal maximum_in_flight_records",
        ));
    }
    let maximum_in_flight = usize::try_from(bounds.maximum_in_flight()).map_err(|_| {
        ConfigError::field(
            "capture.integration.maximum_in_flight_records",
            "does not fit this platform",
        )
    })?;
    let reserved_payload_bytes = maximum_in_flight
        .checked_mul(maximum_payload_bytes)
        .ok_or_else(|| {
            ConfigError::field(
                "capture.integration.maximum_in_flight_records * capture.max_payload_bytes",
                "product cannot be represented on this platform",
            )
        })?;
    if reserved_payload_bytes > MAX_QUEUED_PAYLOAD_BYTES {
        return Err(ConfigError::field(
            "capture.integration.maximum_in_flight_records * capture.max_payload_bytes",
            format!(
                "product is {reserved_payload_bytes} bytes; must not exceed {MAX_QUEUED_PAYLOAD_BYTES} bytes"
            ),
        ));
    }
    if !(1..=MAX_ACQUISITION_EXPOSURE_EVENTS).contains(&maximum_exposure_events) {
        return Err(ConfigError::field(
            "capture.integration.maximum_exposure_events",
            format!("must be between 1 and {MAX_ACQUISITION_EXPOSURE_EVENTS}"),
        ));
    }
    let minimum_events =
        crate::capture_exposure_ingress::minimum_acquisition_exposure_events(bounds.max_records())
            .ok_or_else(|| {
                ConfigError::field(
                    "capture.integration.maximum_exposure_events",
                    "required event budget overflowed u64",
                )
            })?;
    if maximum_exposure_events < minimum_events {
        return Err(ConfigError::field(
            "capture.integration.maximum_exposure_events",
            format!("must be at least {minimum_events} for the registered record bound"),
        ));
    }
    if !(MIN_ACQUISITION_EXPOSURE_OBJECT_BYTES..=MAX_ACQUISITION_EXPOSURE_OBJECT_BYTES)
        .contains(&maximum_exposure_object_bytes)
    {
        return Err(ConfigError::field(
            "capture.integration.maximum_exposure_object_bytes",
            format!(
                "must be between {MIN_ACQUISITION_EXPOSURE_OBJECT_BYTES} and {MAX_ACQUISITION_EXPOSURE_OBJECT_BYTES}"
            ),
        ));
    }
    let evidence_class = match evidence_class {
        CaptureEvidenceClassConfig::Prospective => EvidenceClass::Prospective,
        CaptureEvidenceClassConfig::SyntheticFaultInjection => {
            EvidenceClass::SyntheticFaultInjection
        }
        CaptureEvidenceClassConfig::ComponentOnly => EvidenceClass::ComponentOnly,
    };
    let (
        execution_mode,
        activation_registration_id,
        activation_registration_sha256,
        activation_registration_path,
    ) = match execution_mode {
        CaptureExecutionModeConfig::InjectedLocalFixture => {
            if provider_configured {
                return Err(ConfigError::field(
                    "capture.integration.execution_mode",
                    "injected_local_fixture requires provider.enabled = false",
                ));
            }
            if activation_registration_id.is_some()
                || activation_registration_path.is_some()
                || activation_registration_sha256.is_some()
            {
                return Err(ConfigError::field(
                    "capture.integration.activation_registration",
                    "must be absent for injected_local_fixture execution",
                ));
            }
            CaptureRunExecutionContext::injected_local_fixture(evidence_class).map_err(
                |error| ConfigError::field("capture.integration.evidence_class", error.to_string()),
            )?;
            (
                ValidatedCaptureExecutionMode::InjectedLocalFixture,
                None,
                None,
                None,
            )
        }
        CaptureExecutionModeConfig::RegisteredLive => {
            if !provider_configured {
                return Err(ConfigError::field(
                    "capture.integration.execution_mode",
                    "registered_live requires one enabled provider profile",
                ));
            }
            let id = activation_registration_id.ok_or_else(|| {
                ConfigError::field(
                    "capture.integration.activation_registration_id",
                    "is required for registered_live execution",
                )
            })?;
            let hash = activation_registration_sha256.ok_or_else(|| {
                ConfigError::field(
                    "capture.integration.activation_registration_sha256",
                    "is required for registered_live execution",
                )
            })?;
            let path = activation_registration_path.ok_or_else(|| {
                ConfigError::field(
                    "capture.integration.activation_registration_path",
                    "is required for registered_live execution",
                )
            })?;
            if !path.is_absolute() {
                return Err(ConfigError::field(
                    "capture.integration.activation_registration_path",
                    "must be absolute",
                ));
            }
            let path = normalize_path(&path)?;
            require_utf8_path("capture.integration.activation_registration_path", &path)?;
            let context = CaptureRunExecutionContext::registered_live(evidence_class, id, hash)
                .map_err(|error| {
                    ConfigError::field(
                        "capture.integration.activation_registration",
                        error.to_string(),
                    )
                })?;
            (
                ValidatedCaptureExecutionMode::RegisteredLive,
                context.activation_registration_id().map(str::to_owned),
                context.activation_registration_sha256().map(str::to_owned),
                Some(path),
            )
        }
    };
    let capture_run_ledger_root = ledger_parent.join(CAPTURE_RUN_LEDGER_CHILD_IDENTITY);
    let acquisition_exposure_root = ledger_parent.join(ACQUISITION_EXPOSURE_CHILD_IDENTITY);
    let application_diagnostics_root = ledger_parent.join(APPLICATION_DIAGNOSTICS_CHILD_IDENTITY);
    Ok(ValidatedCaptureIntegration::ReservedMultiInflight(
        Box::new(ValidatedReservedMultiInflightCapture {
            bounds,
            maximum_exposure_events,
            maximum_exposure_object_bytes,
            execution_mode,
            evidence_class,
            activation_registration_id,
            activation_registration_sha256,
            activation_registration_path,
            storage_topology: ValidatedCaptureStorageTopology {
                raw_capture_root: raw_capture_root.to_path_buf(),
                ledger_parent_root: ledger_parent,
                capture_run_ledger_root,
                acquisition_exposure_root,
                application_diagnostics_root,
                repository_root: repository_root.map(Path::to_path_buf),
            },
        }),
    ))
}

fn validate_capture_run_policy(
    schema_version: u16,
    required: bool,
    raw: Option<CaptureRunSafetyConfig>,
    max_payload_bytes: usize,
) -> Result<Option<ValidatedCaptureRunPolicy>, ConfigError> {
    let Some(raw) = raw else {
        if required {
            return Err(ConfigError::field(
                "capture.run_safety",
                "is required by configuration schema 3 reserved_multi_inflight capture",
            ));
        }
        return Ok(None);
    };
    if !matches!(
        schema_version,
        CONFIG_SCHEMA_VERSION_V2 | CONFIG_SCHEMA_VERSION | CONFIG_SCHEMA_VERSION_DEVELOPMENT
    ) {
        return Err(ConfigError::field(
            "capture.run_safety",
            "requires configuration schema version 2, 3 or 4",
        ));
    }
    validate_u64_range(
        "capture.run_safety.max_duration_millis",
        raw.max_duration_millis,
        MAX_CAPTURE_RUN_DURATION_MILLIS,
    )?;
    validate_u64_range(
        "capture.run_safety.capacity_check_interval_millis",
        raw.capacity_check_interval_millis,
        MAX_CAPACITY_CHECK_INTERVAL_MILLIS,
    )?;
    if raw.capacity_check_interval_millis > raw.max_duration_millis {
        return Err(ConfigError::field(
            "capture.run_safety.capacity_check_interval_millis",
            "must be no greater than max_duration_millis",
        ));
    }
    validate_u64_range(
        "capture.run_safety.max_records",
        raw.max_records,
        MAX_CAPTURE_RUN_RECORDS,
    )?;
    for (field, value) in [
        (
            "capture.run_safety.max_original_payload_bytes",
            raw.max_original_payload_bytes,
        ),
        (
            "capture.run_safety.max_finalized_bytes",
            raw.max_finalized_bytes,
        ),
        (
            "capture.run_safety.max_temporary_bytes",
            raw.max_temporary_bytes,
        ),
        (
            "capture.run_safety.max_staging_bytes",
            raw.max_staging_bytes,
        ),
        (
            "capture.run_safety.warning_free_bytes",
            raw.warning_free_bytes,
        ),
        ("capture.run_safety.stop_free_bytes", raw.stop_free_bytes),
        (
            "capture.run_safety.reserved_operator_bytes",
            raw.reserved_operator_bytes,
        ),
    ] {
        validate_u64_range(field, value, MAX_CAPTURE_RUN_BYTES)?;
    }
    validate_u64_range(
        "capture.run_safety.max_file_count",
        raw.max_file_count,
        MAX_CAPTURE_RUN_FILES,
    )?;
    if raw.warning_free_bytes <= raw.stop_free_bytes {
        return Err(ConfigError::field(
            "capture.run_safety.warning_free_bytes",
            "must be greater than stop_free_bytes",
        ));
    }
    if raw.max_temporary_bytes < raw.max_staging_bytes {
        return Err(ConfigError::field(
            "capture.run_safety.max_temporary_bytes",
            "must be at least max_staging_bytes",
        ));
    }
    let format_budget = CaptureFormatV1StorageBudget::for_payload_bytes(max_payload_bytes)
        .map_err(|error| ConfigError::field("capture.max_payload_bytes", error.to_string()))?;
    if raw.max_staging_bytes < format_budget.worst_case_temporary_bytes() {
        return Err(ConfigError::field(
            "capture.run_safety.max_staging_bytes",
            format!(
                "must be at least the format-1 worst-case temporary allocation of {} bytes",
                format_budget.worst_case_temporary_bytes()
            ),
        ));
    }
    if raw.max_original_payload_bytes < format_budget.original_payload_bytes() {
        return Err(ConfigError::field(
            "capture.run_safety.max_original_payload_bytes",
            format!(
                "must admit at least one maximum configured payload ({} bytes)",
                format_budget.original_payload_bytes()
            ),
        ));
    }
    if raw.max_finalized_bytes < format_budget.worst_case_finalized_bytes() {
        return Err(ConfigError::field(
            "capture.run_safety.max_finalized_bytes",
            format!(
                "must admit at least one worst-case format-1 record ({} bytes)",
                format_budget.worst_case_finalized_bytes()
            ),
        ));
    }
    if raw.max_file_count < format_budget.finalized_file_count() {
        return Err(ConfigError::field(
            "capture.run_safety.max_file_count",
            format!(
                "must admit the {} finalized files created by one format-1 record",
                format_budget.finalized_file_count()
            ),
        ));
    }
    let staging_and_reserve = raw
        .max_staging_bytes
        .checked_add(raw.reserved_operator_bytes)
        .ok_or_else(|| {
            ConfigError::field(
                "capture.run_safety.stop_free_bytes",
                "max_staging_bytes + reserved_operator_bytes overflowed u64",
            )
        })?;
    if raw.stop_free_bytes < staging_and_reserve {
        return Err(ConfigError::field(
            "capture.run_safety.stop_free_bytes",
            format!(
                "must be at least max_staging_bytes + reserved_operator_bytes ({staging_and_reserve})"
            ),
        ));
    }
    let required_start_available_bytes = raw
        .max_finalized_bytes
        .checked_add(raw.max_staging_bytes)
        .and_then(|value| value.checked_add(raw.reserved_operator_bytes))
        .ok_or_else(|| {
            ConfigError::field(
                "capture.run_safety.max_finalized_bytes",
                "startup available-space requirement overflowed u64",
            )
        })?;
    Ok(Some(ValidatedCaptureRunPolicy {
        max_duration: Duration::from_millis(raw.max_duration_millis),
        capacity_check_interval: Duration::from_millis(raw.capacity_check_interval_millis),
        max_records: raw.max_records,
        max_original_payload_bytes: raw.max_original_payload_bytes,
        max_finalized_bytes: raw.max_finalized_bytes,
        max_temporary_bytes: raw.max_temporary_bytes,
        max_file_count: raw.max_file_count,
        max_staging_bytes: raw.max_staging_bytes,
        warning_free_bytes: raw.warning_free_bytes,
        stop_free_bytes: raw.stop_free_bytes,
        reserved_operator_bytes: raw.reserved_operator_bytes,
        required_start_available_bytes,
    }))
}

fn validate_u64_range(field: &'static str, value: u64, maximum: u64) -> Result<(), ConfigError> {
    if !(1..=maximum).contains(&value) {
        return Err(ConfigError::field(
            field,
            format!("must be between 1 and {maximum}"),
        ));
    }
    Ok(())
}

fn validate_live_stationxml(
    schema_version: u16,
    provider_enabled: bool,
    provider: &ValidatedProvider,
    raw: LiveStationXmlActivationConfig,
) -> Result<ValidatedLiveStationXmlActivation, ConfigError> {
    if !raw.enabled && raw.development.is_none() {
        return Ok(ValidatedLiveStationXmlActivation::Disabled);
    }
    if schema_version != CONFIG_SCHEMA_VERSION_DEVELOPMENT || !raw.enabled || !provider_enabled {
        return Err(ConfigError::field(
            "live_stationxml.enabled",
            "metadata requires an enabled schema-4 development provider and explicit metadata profile",
        ));
    }
    let raw = raw.development.ok_or_else(|| {
        ConfigError::field(
            "live_stationxml.development",
            "an explicit bounded metadata profile is required",
        )
    })?;
    let provider = provider.seedlink().ok_or_else(|| {
        ConfigError::field(
            "live_stationxml.development",
            "a configured SeedLink source is required",
        )
    })?;
    Ok(ValidatedLiveStationXmlActivation::Development(Box::new(
        raw.validate(provider).map_err(|error| {
            ConfigError::field("live_stationxml.development", error.to_string())
        })?,
    )))
}

fn validate_provider(
    schema_version: u16,
    raw: ProviderConfig,
    capture_max_payload_bytes: usize,
) -> Result<ValidatedProvider, ConfigError> {
    let enabled = raw.enabled;
    if !enabled
        && raw.id.is_none()
        && raw.seedlink.is_none()
        && !raw.live_raw_retention_permitted
        && raw.retention_basis.is_none()
    {
        return Ok(ValidatedProvider::Disabled);
    }
    if enabled {
        if !matches!(
            schema_version,
            CONFIG_SCHEMA_VERSION | CONFIG_SCHEMA_VERSION_DEVELOPMENT
        ) {
            return Err(ConfigError::field(
                "schema_version",
                "enabled provider profiles require schema 3 reserved_multi_inflight configuration",
            ));
        }
        if raw.live_raw_retention_permitted || raw.retention_basis.is_some() {
            return Err(ConfigError::field(
                "provider.live_raw_retention_permitted",
                "schema 3 rejects legacy permission booleans and free-text retention assertions; accountable activation and retention registration remain separate gates",
            ));
        }
    } else if raw.live_raw_retention_permitted || raw.retention_basis.is_some() {
        return Err(ConfigError::field(
            "provider.live_raw_retention_permitted",
            "permission and its basis must remain absent while provider.enabled is false",
        ));
    }
    let provider_id = ProviderId::new(raw.id.ok_or_else(|| {
        ConfigError::field("provider.id", "is required when the provider is enabled")
    })?)
    .map_err(|error| ConfigError::field("provider.id", error.to_string()))?;
    let raw = raw.seedlink.ok_or_else(|| {
        ConfigError::field(
            "provider.seedlink",
            "a complete SeedLink profile is required when the provider is enabled",
        )
    })?;
    let protocol = match raw.protocol {
        SeedLinkProtocolConfig::V3 => SeedLinkProtocol::V3,
        SeedLinkProtocolConfig::V4 => SeedLinkProtocol::V4,
    };
    let security = match raw.security {
        SeedLinkSecurityConfig::Tls => SeedLinkTransportSecurity::Tls,
        SeedLinkSecurityConfig::Plaintext => SeedLinkTransportSecurity::Plaintext,
    };
    let endpoint = SeedLinkEndpoint::new(raw.host, raw.port, security)
        .map_err(|error| ConfigError::field("provider.seedlink", error.to_string()))?;
    let station_key = SeedLinkStationKey::new(raw.network, raw.station)
        .map_err(|error| ConfigError::field("provider.seedlink", error.to_string()))?;
    let subscription = SeedLinkStationSubscription::new(station_key.clone(), raw.selectors)
        .map_err(|error| ConfigError::field("provider.seedlink", error.to_string()))?;
    let frame_limits = FrameLimits::new(
        raw.max_v4_payload_bytes,
        raw.max_frame_bytes,
        Duration::from_millis(raw.frame_timeout_ms),
    )
    .map_err(|error| ConfigError::field("provider.seedlink", error.to_string()))?;
    if frame_limits.max_frame_bytes() > capture_max_payload_bytes {
        return Err(ConfigError::field(
            "capture.max_payload_bytes",
            format!(
                "must be at least provider.seedlink.max_frame_bytes ({})",
                frame_limits.max_frame_bytes()
            ),
        ));
    }
    let session = SeedLinkSessionConfig::new(
        endpoint,
        protocol,
        vec![subscription],
        raw.user_agent,
        Duration::from_millis(raw.connection_timeout_ms),
        Duration::from_millis(raw.negotiation_timeout_ms),
        frame_limits,
    )
    .map_err(|error| ConfigError::field("provider.seedlink", error.to_string()))?;
    let reconnect = ReconnectPolicy::new(
        Duration::from_millis(raw.reconnect_initial_ms),
        Duration::from_millis(raw.reconnect_maximum_ms),
        raw.reconnect_maximum_attempts,
    )
    .map_err(|error| ConfigError::field("provider.seedlink", error.to_string()))?;
    let protocol_label = session.protocol().as_str();
    let security_label = match session.endpoint().security() {
        SeedLinkTransportSecurity::Tls => "tls",
        SeedLinkTransportSecurity::Plaintext => "plaintext",
    };
    let endpoint_id = EndpointId::new(format!(
        "seedlink{protocol_label}+{security_label}://{}:{}",
        session.endpoint().host(),
        session.endpoint().port()
    ))
    .map_err(|error| ConfigError::field("provider.seedlink", error.to_string()))?;
    let selectors = session.subscriptions()[0].selectors().join(",");
    let source = format!(
        "SEEDLINK:{}_{}:{selectors}",
        station_key.network(),
        station_key.station()
    );
    let source_identity = SourceIdentity::new(source.clone(), source)
        .map_err(|error| ConfigError::field("provider.seedlink.selectors", error.to_string()))?;
    let profile = ValidatedSeedLinkProvider {
        provider_id,
        endpoint_id,
        source_identity,
        station_key,
        session,
        reconnect,
        multiplexed_development: false,
    };
    Ok(if enabled {
        ValidatedProvider::SeedLink(Box::new(profile))
    } else {
        ValidatedProvider::Disabled
    })
}

/// Strict configuration loading and validation failures.
#[derive(Debug, Error)]
pub enum ConfigError {
    /// Configuration crossed the pre-allocation byte bound.
    #[error("configuration is {actual} bytes; maximum is {maximum}")]
    Size { actual: usize, maximum: usize },
    /// Configuration bytes were not UTF-8.
    #[error("configuration is not valid UTF-8")]
    Encoding,
    /// Configuration file I/O failed.
    #[error("could not read configuration `{path}`: {source}")]
    Read {
        /// Configuration path.
        path: PathBuf,
        /// Original I/O error.
        #[source]
        source: std::io::Error,
    },
    /// TOML syntax, type, or unknown-field validation failed.
    #[error("could not parse configuration `{path}`: {source}")]
    Parse {
        /// Configuration path.
        path: PathBuf,
        /// Original TOML error, including line/column and field name.
        #[source]
        source: toml::de::Error,
    },
    /// A specific typed field violated a milestone invariant.
    #[error("invalid configuration field `{field}`: {message}")]
    Validation {
        /// Stable dotted field path.
        field: &'static str,
        /// Context without secret values.
        message: String,
    },
    /// The host platform data directory could not be located.
    #[error("could not resolve a platform data directory: {message}")]
    PlatformData { message: &'static str },
}

impl ConfigError {
    fn field(field: &'static str, message: impl Into<String>) -> Self {
        Self::Validation {
            field,
            message: message.into(),
        }
    }
}

/// Walks ancestors to find the nearest `.git` worktree marker.
#[must_use]
pub fn find_repository_root(start: &Path) -> Option<PathBuf> {
    let mut candidate = Some(start);
    while let Some(path) = candidate {
        if path.join(".git").exists() {
            return Some(path.to_path_buf());
        }
        candidate = path.parent();
    }
    None
}

fn platform_data_root() -> Result<PathBuf, ConfigError> {
    #[cfg(target_os = "windows")]
    {
        env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .ok_or(ConfigError::PlatformData {
                message: "LOCALAPPDATA is not set",
            })
    }
    #[cfg(target_os = "macos")]
    {
        env::var_os("HOME")
            .map(PathBuf::from)
            .map(|path| path.join("Library").join("Application Support"))
            .ok_or(ConfigError::PlatformData {
                message: "HOME is not set",
            })
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(path) = env::var_os("XDG_DATA_HOME") {
            return Ok(PathBuf::from(path));
        }
        env::var_os("HOME")
            .map(PathBuf::from)
            .map(|path| path.join(".local").join("share"))
            .ok_or(ConfigError::PlatformData {
                message: "neither XDG_DATA_HOME nor HOME is set",
            })
    }
    #[cfg(not(any(unix, target_os = "windows")))]
    {
        Err(ConfigError::PlatformData {
            message: "this target has no configured platform data strategy",
        })
    }
}

fn resolve_data_directory(
    field: &'static str,
    raw: DataDirectoryConfig,
    platform_data_root: &Path,
) -> Result<PathBuf, ConfigError> {
    let resolved = match raw {
        DataDirectoryConfig::PlatformData { relative } => {
            validate_relative_path(field, &relative)?;
            normalize_path(&platform_data_root.join(relative))?
        }
        DataDirectoryConfig::Absolute { path } => {
            if !path.is_absolute() {
                return Err(ConfigError::field(
                    field,
                    "must be absolute when kind is `absolute`",
                ));
            }
            normalize_path(&path)?
        }
    };
    require_utf8_path(field, &resolved)?;
    Ok(resolved)
}

fn require_utf8_path(field: &'static str, path: &Path) -> Result<(), ConfigError> {
    if path.to_str().is_none() {
        return Err(ConfigError::field(field, "must be valid UTF-8"));
    }
    Ok(())
}

fn validate_relative_path(field: &'static str, path: &Path) -> Result<(), ConfigError> {
    if path.as_os_str().is_empty() || path.is_absolute() {
        return Err(ConfigError::field(
            field,
            "must be a non-empty relative path",
        ));
    }
    if path.components().any(|component| {
        matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    }) {
        return Err(ConfigError::field(
            field,
            "must not contain a parent, root, or platform prefix component",
        ));
    }
    Ok(())
}

fn normalize_path(path: &Path) -> Result<PathBuf, ConfigError> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir()
            .map_err(|source| ConfigError::Read {
                path: path.to_path_buf(),
                source,
            })?
            .join(path)
    };
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    return Err(ConfigError::field(
                        "capture.data_directory",
                        "path traverses above its filesystem root",
                    ));
                }
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    Ok(normalized)
}

#[cfg(target_os = "windows")]
fn path_is_within(path: &Path, root: &Path) -> bool {
    let path = path.to_string_lossy().replace('/', "\\").to_lowercase();
    let root = root.to_string_lossy().replace('/', "\\").to_lowercase();
    let root = root.trim_end_matches('\\');
    path == root || path.starts_with(&format!("{root}\\"))
}

fn paths_overlap(left: &Path, right: &Path) -> bool {
    path_is_within(left, right) || path_is_within(right, left)
}

#[cfg(not(target_os = "windows"))]
fn path_is_within(path: &Path, root: &Path) -> bool {
    path.starts_with(root)
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{
        AppConfig, ConfigError, ConfigValidationContext, MAX_CONFIGURATION_BYTES,
        MAX_QUEUED_PAYLOAD_BYTES, ValidatedCaptureExecutionMode, ValidatedConfig,
        ValidatedLiveStationXmlActivation,
    };

    fn context() -> ConfigValidationContext {
        ConfigValidationContext::new(
            Some(absolute_test_path("workspace")),
            absolute_test_path("platform-data"),
        )
    }

    fn absolute_test_path(name: &str) -> PathBuf {
        std::env::temp_dir()
            .join("experimental-eew-config-tests")
            .join(name)
    }

    fn toml_path(path: &Path) -> String {
        path.display().to_string().replace('\\', "/")
    }

    fn injected_roots() -> (String, String) {
        (
            toml_path(&absolute_test_path("raw-capture")),
            toml_path(&absolute_test_path("capture-ledgers")),
        )
    }

    fn schema_three_injected(raw_root: &str, ledger_parent: &str) -> String {
        format!(
            r#"
                schema_version = 3
                [runtime]
                channel_capacity = 8
                [capture]
                max_payload_bytes = 2048
                [capture.run_safety]
                max_duration_millis = 60000
                capacity_check_interval_millis = 1000
                max_records = 4
                max_original_payload_bytes = 1048576
                max_finalized_bytes = 1048576
                max_temporary_bytes = 131072
                max_file_count = 8
                max_staging_bytes = 131072
                warning_free_bytes = 3145728
                stop_free_bytes = 2097152
                reserved_operator_bytes = 1048576
                [capture.data_directory]
                kind = "absolute"
                path = "{raw_root}"
                [capture.ledger_parent]
                kind = "absolute"
                path = "{ledger_parent}"
                [capture.integration]
                mode = "reserved_multi_inflight"
                maximum_in_flight_records = 2
                priority_queue_capacity = 2
                persistence_queue_capacity = 2
                admission_timeout_millis = 1000
                shutdown_drain_timeout_millis = 5000
                maximum_exposure_events = 64
                maximum_exposure_object_bytes = 4096
                capture_run_ledger_child_identity = "capture-run-ledger-v2"
                acquisition_exposure_child_identity = "acquisition-exposure-v1"
                execution_mode = "injected_local_fixture"
                evidence_class = "component_only"
                [provider]
                enabled = false
            "#
        )
    }

    #[test]
    fn conservative_config_is_valid() -> Result<(), Box<dyn std::error::Error>> {
        let raw: AppConfig = toml::from_str(
            r#"
                schema_version = 1
                [runtime]
                channel_capacity = 8
                [capture]
                max_payload_bytes = 1024
                [capture.data_directory]
                kind = "platform_data"
                relative = "experimental-eew/capture"
                [provider]
                enabled = false
            "#,
        )?;
        let validated = ValidatedConfig::validate(raw, &context())?;
        assert_eq!(validated.channel_capacity(), 8);
        assert_eq!(validated.max_payload_bytes(), 1024);
        assert_eq!(validated.queued_payload_capacity_bytes(), 8 * 1024);
        assert_eq!(
            validated.live_stationxml(),
            &ValidatedLiveStationXmlActivation::Disabled
        );
        Ok(())
    }

    #[test]
    fn live_stationxml_provider_execution_is_rejected_before_runtime()
    -> Result<(), Box<dyn std::error::Error>> {
        let raw: AppConfig = toml::from_str(
            r#"
                schema_version = 1
                [runtime]
                channel_capacity = 8
                [capture]
                max_payload_bytes = 1024
                [capture.data_directory]
                kind = "platform_data"
                relative = "experimental-eew/capture"
                [provider]
                enabled = false
                [live_stationxml]
                enabled = true
            "#,
        )?;
        let error = ValidatedConfig::validate(raw, &context())
            .expect_err("live metadata provider execution must remain locked");
        assert!(error.to_string().contains("live_stationxml.enabled"));
        Ok(())
    }

    #[test]
    fn queued_payload_admission_boundary_is_enforced() -> Result<(), Box<dyn std::error::Error>> {
        let boundary: AppConfig = toml::from_str(
            r#"
                schema_version = 1
                [runtime]
                channel_capacity = 16
                [capture]
                max_payload_bytes = 16777216
                [capture.data_directory]
                kind = "platform_data"
                relative = "experimental-eew/capture"
                [provider]
                enabled = false
            "#,
        )?;
        let validated = ValidatedConfig::validate(boundary, &context())?;
        assert_eq!(
            validated.queued_payload_capacity_bytes(),
            MAX_QUEUED_PAYLOAD_BYTES
        );

        let over_budget: AppConfig = toml::from_str(
            r#"
                schema_version = 1
                [runtime]
                channel_capacity = 17
                [capture]
                max_payload_bytes = 16777216
                [capture.data_directory]
                kind = "platform_data"
                relative = "experimental-eew/capture"
                [provider]
                enabled = false
            "#,
        )?;
        let error = ValidatedConfig::validate(over_budget, &context())
            .expect_err("queue payload product above 256 MiB must be rejected");
        assert!(
            error
                .to_string()
                .contains("runtime.channel_capacity * capture.max_payload_bytes")
        );
        Ok(())
    }

    #[test]
    fn unknown_fields_are_rejected() {
        let parsed = toml::from_str::<AppConfig>(
            r#"
                schema_version = 1
                unexpected = true
                [runtime]
                channel_capacity = 8
                [capture]
                max_payload_bytes = 1024
                [capture.data_directory]
                kind = "platform_data"
                relative = "experimental-eew/capture"
                [provider]
                enabled = false
            "#,
        );
        assert!(parsed.is_err());
    }

    #[test]
    fn schema_two_cannot_enable_a_provider_even_with_legacy_fields_absent()
    -> Result<(), Box<dyn std::error::Error>> {
        let raw: AppConfig = toml::from_str(
            r#"
                schema_version = 2
                [runtime]
                channel_capacity = 8
                [capture]
                max_payload_bytes = 1024
                [capture.data_directory]
                kind = "platform_data"
                relative = "experimental-eew/capture"
                [provider]
                enabled = true
            "#,
        )?;
        let error = ValidatedConfig::validate(raw, &context())
            .expect_err("schema 2 must not select the legacy serial provider path");
        assert!(error.to_string().contains("schema_version"));
        Ok(())
    }

    #[test]
    fn schema_one_cannot_enable_a_provider() -> Result<(), Box<dyn std::error::Error>> {
        let raw: AppConfig = toml::from_str(
            r#"
                schema_version = 1
                [runtime]
                channel_capacity = 8
                [capture]
                max_payload_bytes = 1024
                [capture.data_directory]
                kind = "platform_data"
                relative = "experimental-eew/capture"
                [provider]
                enabled = true
            "#,
        )?;
        let error = ValidatedConfig::validate(raw, &context())
            .expect_err("schema 1 must never reach an enabled provider path");
        assert!(error.to_string().contains("schema_version"));
        Ok(())
    }

    #[test]
    fn schema_two_enabled_provider_is_rejected_before_runtime()
    -> Result<(), Box<dyn std::error::Error>> {
        let raw: AppConfig = toml::from_str(
            r#"
                schema_version = 2
                [runtime]
                channel_capacity = 8
                [capture]
                max_payload_bytes = 2048
                [capture.data_directory]
                kind = "platform_data"
                relative = "experimental-eew/capture"
                [provider]
                enabled = true
                id = "fixture-provider"
                live_raw_retention_permitted = true
                retention_basis = "registered synthetic integration fixture"
                [provider.seedlink]
                host = "rtserve.test"
                port = 18000
                protocol = "v4"
                security = "tls"
                network = "FR"
                station = "ABJF"
                selectors = ["00_HH?.D"]
                user_agent = "experimental-eew/0.1"
                connection_timeout_ms = 2000
                negotiation_timeout_ms = 2000
                frame_timeout_ms = 2000
                max_v4_payload_bytes = 1024
                max_frame_bytes = 1296
                reconnect_initial_ms = 100
                reconnect_maximum_ms = 1000
                reconnect_maximum_attempts = 3
            "#,
        )?;
        let error = ValidatedConfig::validate(raw, &context())
            .expect_err("schema 2 provider execution must stay disabled");
        assert!(error.to_string().contains("schema_version"));
        Ok(())
    }

    #[test]
    fn complete_schema_three_registered_live_profile_is_structurally_validated()
    -> Result<(), Box<dyn std::error::Error>> {
        let activation_path = absolute_test_path("activation-fixture-0001.json");
        let activation_path_text = toml_path(&activation_path);
        let raw: AppConfig = toml::from_str(&format!(
            r#"
                schema_version = 3
                [runtime]
                channel_capacity = 8
                [capture]
                max_payload_bytes = 2048
                [capture.run_safety]
                max_duration_millis = 60000
                capacity_check_interval_millis = 1000
                max_records = 10
                max_original_payload_bytes = 1048576
                max_finalized_bytes = 1048576
                max_temporary_bytes = 131072
                max_file_count = 20
                max_staging_bytes = 131072
                warning_free_bytes = 3145728
                stop_free_bytes = 2097152
                reserved_operator_bytes = 1048576
                [capture.data_directory]
                kind = "platform_data"
                relative = "experimental-eew/raw-capture"
                [capture.ledger_parent]
                kind = "platform_data"
                relative = "experimental-eew/capture-ledgers"
                [capture.integration]
                mode = "reserved_multi_inflight"
                maximum_in_flight_records = 2
                priority_queue_capacity = 2
                persistence_queue_capacity = 2
                admission_timeout_millis = 1000
                shutdown_drain_timeout_millis = 5000
                maximum_exposure_events = 128
                maximum_exposure_object_bytes = 4096
                capture_run_ledger_child_identity = "capture-run-ledger-v2"
                acquisition_exposure_child_identity = "acquisition-exposure-v1"
                execution_mode = "registered_live"
                evidence_class = "prospective"
                activation_registration_id = "activation-fixture-0001"
                activation_registration_path = "{activation_path_text}"
                activation_registration_sha256 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
                [provider]
                enabled = true
                id = "epos-france"
                [provider.seedlink]
                host = "rtserve.test"
                port = 18000
                protocol = "v4"
                security = "tls"
                network = "FR"
                station = "ABJF"
                selectors = ["00_HH?.D"]
                user_agent = "experimental-eew/0.1"
                connection_timeout_ms = 2000
                negotiation_timeout_ms = 2000
                frame_timeout_ms = 2000
                max_v4_payload_bytes = 1024
                max_frame_bytes = 1296
                reconnect_initial_ms = 100
                reconnect_maximum_ms = 1000
                reconnect_maximum_attempts = 3
            "#
        ))?;
        let validated = ValidatedConfig::validate(raw, &context())?;
        let profile = validated
            .provider()
            .seedlink()
            .ok_or("validated provider unexpectedly disabled")?;
        assert_eq!(profile.provider_id().as_str(), "epos-france");
        assert_eq!(
            profile.endpoint_id().as_str(),
            "seedlink4+tls://rtserve.test:18000"
        );
        assert_eq!(profile.station_key().station(), "ABJF");
        let policy = validated
            .capture_run_policy()
            .ok_or("enabled provider is missing finite run policy")?;
        let reserved = validated
            .reserved_multi_inflight()
            .ok_or("schema 3 reservation contract missing")?;
        assert_eq!(validated.schema_version(), 3);
        assert_eq!(policy.max_records(), 10);
        assert_eq!(policy.required_start_available_bytes(), 2_228_224);
        assert_eq!(reserved.bounds().max_records(), policy.max_records());
        assert_eq!(reserved.bounds().maximum_in_flight(), 2);
        assert_eq!(
            reserved.execution_mode(),
            ValidatedCaptureExecutionMode::RegisteredLive
        );
        assert_eq!(
            reserved.evidence_class(),
            eew_domain::EvidenceClass::Prospective
        );
        assert_eq!(
            reserved.activation_registration_id(),
            Some("activation-fixture-0001")
        );
        assert_eq!(
            reserved.activation_registration_sha256(),
            Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
        );
        assert_eq!(
            reserved.activation_registration_path(),
            Some(activation_path.as_path())
        );
        assert!(!validated.provider_execution_ready());
        Ok(())
    }

    #[test]
    fn schema_three_injected_contract_binds_all_reservation_and_topology_fields()
    -> Result<(), Box<dyn std::error::Error>> {
        let (raw_root, ledger_parent) = injected_roots();
        let validated = ValidatedConfig::from_toml_bytes(
            schema_three_injected(&raw_root, &ledger_parent).as_bytes(),
            &context(),
        )?;
        let reserved = validated
            .reserved_multi_inflight()
            .ok_or("missing contract")?;
        assert_eq!(reserved.bounds().max_records(), 4);
        assert_eq!(reserved.bounds().priority_queue_capacity(), 2);
        assert_eq!(reserved.bounds().persistence_queue_capacity(), 2);
        assert_eq!(reserved.bounds().admission_timeout_millis(), 1_000);
        assert_eq!(reserved.bounds().shutdown_drain_timeout_millis(), 5_000);
        assert_eq!(reserved.maximum_exposure_events(), 64);
        assert_eq!(reserved.maximum_exposure_object_bytes(), 4_096);
        assert_eq!(
            reserved.execution_mode(),
            ValidatedCaptureExecutionMode::InjectedLocalFixture
        );
        assert_eq!(
            reserved.evidence_class(),
            eew_domain::EvidenceClass::ComponentOnly
        );
        assert!(reserved.activation_registration_id().is_none());
        assert!(reserved.activation_registration_sha256().is_none());
        assert!(reserved.activation_registration_path().is_none());
        assert!(
            reserved
                .storage_topology()
                .capture_run_ledger_root()
                .ends_with("capture-run-ledger-v2")
        );
        assert!(
            reserved
                .storage_topology()
                .acquisition_exposure_root()
                .ends_with("acquisition-exposure-v1")
        );
        Ok(())
    }

    #[test]
    fn schema_three_rejects_queue_exposure_and_root_contract_mismatch()
    -> Result<(), Box<dyn std::error::Error>> {
        let (raw_root, ledger_parent) = injected_roots();
        let base = schema_three_injected(&raw_root, &ledger_parent);
        for (needle, replacement, expected) in [
            (
                "priority_queue_capacity = 2",
                "priority_queue_capacity = 3",
                "queue capacities",
            ),
            (
                "maximum_exposure_events = 64",
                "maximum_exposure_events = 27",
                "maximum_exposure_events",
            ),
            (
                "capture-run-ledger-v2",
                "wrong-ledger-child",
                "capture_run_ledger_child_identity",
            ),
        ] {
            let error = ValidatedConfig::from_toml_bytes(
                base.replacen(needle, replacement, 1).as_bytes(),
                &context(),
            )
            .expect_err("contract mismatch must fail");
            assert!(error.to_string().contains(expected), "{error}");
        }
        let nested_parent = toml_path(&absolute_test_path("raw-capture").join("ledgers"));
        let nested = schema_three_injected(&raw_root, &nested_parent);
        assert!(
            ValidatedConfig::from_toml_bytes(nested.as_bytes(), &context())
                .expect_err("nested roots must fail")
                .to_string()
                .contains("must not equal or contain")
        );
        let equal = schema_three_injected(&raw_root, &raw_root);
        assert!(
            ValidatedConfig::from_toml_bytes(equal.as_bytes(), &context())
                .expect_err("equal roots must fail")
                .to_string()
                .contains("must not equal or contain")
        );
        Ok(())
    }

    #[test]
    fn schema_three_rejects_activation_claim_mismatch_and_legacy_permission_text()
    -> Result<(), Box<dyn std::error::Error>> {
        let (raw_root, ledger_parent) = injected_roots();
        let activation_path = toml_path(&absolute_test_path("activation-1.json"));
        let local_with_activation = schema_three_injected(&raw_root, &ledger_parent).replace(
            "evidence_class = \"component_only\"",
            "evidence_class = \"component_only\"\nactivation_registration_id = \"forbidden\"",
        );
        assert!(
            ValidatedConfig::from_toml_bytes(local_with_activation.as_bytes(), &context())
                .expect_err("local activation identity must fail")
                .to_string()
                .contains("must be absent")
        );
        let mut live = schema_three_injected(&raw_root, &ledger_parent)
            .replace("execution_mode = \"injected_local_fixture\"", "execution_mode = \"registered_live\"")
            .replace("evidence_class = \"component_only\"", &format!("evidence_class = \"prospective\"\nactivation_registration_id = \"activation-1\"\nactivation_registration_path = \"{activation_path}\"\nactivation_registration_sha256 = \"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\""))
            .replace("enabled = false", "enabled = true\nid = \"fixture-provider\"\nlive_raw_retention_permitted = true\nretention_basis = \"legacy free text\"\n[provider.seedlink]\nhost = \"fixture.invalid\"\nport = 18000\nprotocol = \"v4\"\nsecurity = \"tls\"\nnetwork = \"FR\"\nstation = \"ABJF\"\nselectors = [\"00_HH?.D\"]\nuser_agent = \"experimental-eew/0.1\"\nconnection_timeout_ms = 2000\nnegotiation_timeout_ms = 2000\nframe_timeout_ms = 2000\nmax_v4_payload_bytes = 1024\nmax_frame_bytes = 1296\nreconnect_initial_ms = 100\nreconnect_maximum_ms = 1000\nreconnect_maximum_attempts = 3");
        let error = ValidatedConfig::from_toml_bytes(live.as_bytes(), &context())
            .expect_err("legacy permission assertion must fail");
        assert!(error.to_string().contains("legacy permission"), "{error}");
        live = live.replace(
            "live_raw_retention_permitted = true\nretention_basis = \"legacy free text\"\n",
            "",
        );
        let validated = ValidatedConfig::from_toml_bytes(live.as_bytes(), &context());
        assert!(validated.is_ok(), "{validated:?}");
        Ok(())
    }

    #[test]
    fn bounded_configuration_reader_rejects_overlimit_and_non_utf8_input() {
        let overlimit = vec![b' '; MAX_CONFIGURATION_BYTES + 1];
        assert!(matches!(
            ValidatedConfig::from_toml_bytes(&overlimit, &context()),
            Err(ConfigError::Size { .. })
        ));
        assert!(matches!(
            ValidatedConfig::from_toml_bytes(&[0xff], &context()),
            Err(ConfigError::Encoding)
        ));
    }

    #[test]
    fn capture_run_threshold_relationships_fail_closed() -> Result<(), Box<dyn std::error::Error>> {
        let raw: AppConfig = toml::from_str(
            r#"
                schema_version = 2
                [runtime]
                channel_capacity = 8
                [capture]
                max_payload_bytes = 2048
                [capture.run_safety]
                max_duration_millis = 60000
                capacity_check_interval_millis = 1000
                max_records = 10
                max_original_payload_bytes = 1048576
                max_finalized_bytes = 1048576
                max_temporary_bytes = 131072
                max_file_count = 20
                max_staging_bytes = 131072
                warning_free_bytes = 2097152
                stop_free_bytes = 2097152
                reserved_operator_bytes = 1048576
                [capture.data_directory]
                kind = "platform_data"
                relative = "experimental-eew/capture"
                [provider]
                enabled = false
            "#,
        )?;
        let error = ValidatedConfig::validate(raw, &context())
            .expect_err("equal warning and stop thresholds must fail");
        assert!(
            error
                .to_string()
                .contains("capture.run_safety.warning_free_bytes")
        );
        Ok(())
    }

    #[test]
    fn capture_inside_repository_is_rejected() -> Result<(), Box<dyn std::error::Error>> {
        let capture_path = toml_path(&absolute_test_path("workspace").join("local-capture"));
        let raw: AppConfig = toml::from_str(&format!(
            r#"
                schema_version = 1
                [runtime]
                channel_capacity = 8
                [capture]
                max_payload_bytes = 1024
                [capture.data_directory]
                kind = "absolute"
                path = "{capture_path}"
                [provider]
                enabled = false
            "#
        ))?;
        assert!(ValidatedConfig::validate(raw, &context()).is_err());

        let capture_path = toml_path(
            absolute_test_path("workspace")
                .parent()
                .ok_or("workspace has no parent")?,
        );
        let raw: AppConfig = toml::from_str(&format!(
            r#"
                schema_version = 1
                [runtime]
                channel_capacity = 8
                [capture]
                max_payload_bytes = 1024
                [capture.data_directory]
                kind = "absolute"
                path = "{capture_path}"
                [provider]
                enabled = false
            "#
        ))?;
        assert!(
            ValidatedConfig::validate(raw, &context()).is_err(),
            "a capture root containing the worktree must also fail"
        );
        Ok(())
    }
}
