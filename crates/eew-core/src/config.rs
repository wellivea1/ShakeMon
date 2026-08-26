use std::{
    env, fs,
    path::{Component, Path, PathBuf},
    time::Duration,
};

use serde::Deserialize;
use thiserror::Error;

use eew_capture::{CaptureFormatV1StorageBudget, MAX_CAPTURE_PAYLOAD_BYTES};
use eew_domain::{EndpointId, ProviderId, SourceIdentity};
use eew_ingest::{
    FrameLimits, ReconnectPolicy, SeedLinkEndpoint, SeedLinkProtocol, SeedLinkSessionConfig,
    SeedLinkStationKey, SeedLinkStationSubscription, SeedLinkTransportSecurity,
};

const CONFIG_SCHEMA_VERSION_V1: u16 = 1;
const CONFIG_SCHEMA_VERSION: u16 = 2;
const MAX_CAPTURE_RUN_DURATION_MILLIS: u64 = 7 * 24 * 60 * 60 * 1_000;
const MAX_CAPACITY_CHECK_INTERVAL_MILLIS: u64 = 60_000;
const MAX_CAPTURE_RUN_RECORDS: u64 = 1_000_000;
const MAX_CAPTURE_RUN_BYTES: u64 = 1_u64 << 40;
const MAX_CAPTURE_RUN_FILES: u64 = 2_000_000;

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
/// The current release accepts only `enabled = false`. Exact injected fixture
/// profiles are constructed through the separately validated daemon seam; a
/// future provider-backed mode requires its own authorization and schema.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct LiveStationXmlActivationConfig {
    enabled: bool,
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
    provider: ValidatedProvider,
    live_stationxml: ValidatedLiveStationXmlActivation,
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

/// Whether the daemon may own a live StationXML retrieval profile.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ValidatedLiveStationXmlActivation {
    /// No retrieval controller, provider contact, or live normalization is authorized.
    Disabled,
}

impl ValidatedLiveStationXmlActivation {
    /// Returns whether provider-backed live StationXML execution is authorized.
    #[must_use]
    pub const fn is_enabled(self) -> bool {
        false
    }
}

/// A disabled provider or one fully validated SeedLink capture profile.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ValidatedProvider {
    /// No external network connection is authorized.
    Disabled,
    /// A complete SeedLink profile whose live raw retention was explicitly permitted.
    SeedLink(Box<ValidatedSeedLinkProvider>),
}

impl ValidatedProvider {
    /// Returns whether this configuration authorizes an external provider connection.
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
}

impl ValidatedSeedLinkProvider {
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

    /// Exact configured subscription identity used before waveform decoding.
    #[must_use]
    pub const fn source_identity(&self) -> &SourceIdentity {
        &self.source_identity
    }

    /// Single configured station context used for v3 sequence accounting.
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
        let text = fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        let raw: AppConfig = toml::from_str(&text).map_err(|source| ConfigError::Parse {
            path: path.to_path_buf(),
            source,
        })?;
        Self::validate(raw, context)
    }

    /// Validates a parsed configuration using an explicit path context.
    pub fn validate(
        raw: AppConfig,
        context: &ConfigValidationContext,
    ) -> Result<Self, ConfigError> {
        if !matches!(
            raw.schema_version,
            CONFIG_SCHEMA_VERSION_V1 | CONFIG_SCHEMA_VERSION
        ) {
            return Err(ConfigError::field(
                "schema_version",
                format!(
                    "unsupported version {}; supported versions are {CONFIG_SCHEMA_VERSION_V1} and {CONFIG_SCHEMA_VERSION}",
                    raw.schema_version
                ),
            ));
        }
        if raw.schema_version == CONFIG_SCHEMA_VERSION_V1 && raw.provider.enabled {
            return Err(ConfigError::field(
                "schema_version",
                "version 1 remains readable only with provider.enabled = false; enabled providers require version 2 finite run safety",
            ));
        }
        if raw.schema_version == CONFIG_SCHEMA_VERSION_V1 && raw.capture.run_safety.is_some() {
            return Err(ConfigError::field(
                "capture.run_safety",
                "is a version 2 field and must be absent from version 1 configuration",
            ));
        }
        if !(1..=MAX_CHANNEL_CAPACITY).contains(&raw.runtime.channel_capacity) {
            return Err(ConfigError::field(
                "runtime.channel_capacity",
                format!("must be between 1 and {MAX_CHANNEL_CAPACITY}"),
            ));
        }
        if !(1..=MAX_CAPTURE_PAYLOAD_BYTES).contains(&raw.capture.max_payload_bytes) {
            return Err(ConfigError::field(
                "capture.max_payload_bytes",
                format!("must be between 1 and {MAX_CAPTURE_PAYLOAD_BYTES}"),
            ));
        }
        let queued_payload_capacity_bytes = raw
            .runtime
            .channel_capacity
            .checked_mul(raw.capture.max_payload_bytes)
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
        let provider = validate_provider(raw.provider, raw.capture.max_payload_bytes)?;
        let capture_run_policy = validate_capture_run_policy(
            raw.schema_version,
            provider.is_enabled(),
            raw.capture.run_safety,
            raw.capture.max_payload_bytes,
        )?;
        let live_stationxml = validate_live_stationxml(raw.live_stationxml)?;
        let capture_directory = match raw.capture.data_directory {
            DataDirectoryConfig::PlatformData { relative } => {
                validate_relative_path("capture.data_directory.relative", &relative)?;
                normalize_path(&context.platform_data_root.join(relative))?
            }
            DataDirectoryConfig::Absolute { path } => {
                if !path.is_absolute() {
                    return Err(ConfigError::field(
                        "capture.data_directory.path",
                        "must be absolute when kind is `absolute`",
                    ));
                }
                normalize_path(&path)?
            }
        };
        if let Some(repository_root) = &context.repository_root {
            let repository_root = normalize_path(repository_root)?;
            if path_is_within(&capture_directory, &repository_root) {
                return Err(ConfigError::field(
                    "capture.data_directory",
                    format!(
                        "resolved path `{}` is inside Git worktree `{}`",
                        capture_directory.display(),
                        repository_root.display()
                    ),
                ));
            }
        }
        Ok(Self {
            schema_version: raw.schema_version,
            channel_capacity: raw.runtime.channel_capacity,
            max_payload_bytes: raw.capture.max_payload_bytes,
            queued_payload_capacity_bytes,
            capture_directory,
            capture_run_policy,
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

    /// Returns the fail-closed external provider mode.
    #[must_use]
    pub const fn provider(&self) -> &ValidatedProvider {
        &self.provider
    }

    /// Returns the fail-closed live StationXML activation state.
    #[must_use]
    pub const fn live_stationxml(&self) -> ValidatedLiveStationXmlActivation {
        self.live_stationxml
    }

    /// Applies an explicit command-line capture directory through the same
    /// repository-containment checks as TOML configuration.
    pub fn with_capture_directory_override(
        mut self,
        path: &Path,
        context: &ConfigValidationContext,
    ) -> Result<Self, ConfigError> {
        let resolved = normalize_path(path)?;
        if let Some(repository_root) = &context.repository_root {
            let repository_root = normalize_path(repository_root)?;
            if path_is_within(&resolved, &repository_root) {
                return Err(ConfigError::field(
                    "capture.data_directory",
                    format!(
                        "resolved override `{}` is inside Git worktree `{}`",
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

fn validate_capture_run_policy(
    schema_version: u16,
    provider_enabled: bool,
    raw: Option<CaptureRunSafetyConfig>,
    max_payload_bytes: usize,
) -> Result<Option<ValidatedCaptureRunPolicy>, ConfigError> {
    let Some(raw) = raw else {
        if provider_enabled {
            return Err(ConfigError::field(
                "capture.run_safety",
                "is required before an enabled provider can contact the network",
            ));
        }
        return Ok(None);
    };
    if schema_version != CONFIG_SCHEMA_VERSION {
        return Err(ConfigError::field(
            "capture.run_safety",
            "requires configuration schema version 2",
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
    raw: LiveStationXmlActivationConfig,
) -> Result<ValidatedLiveStationXmlActivation, ConfigError> {
    if raw.enabled {
        return Err(ConfigError::field(
            "live_stationxml.enabled",
            "provider-backed metadata execution is not authorized in this release; use injected local fixtures in tests",
        ));
    }
    Ok(ValidatedLiveStationXmlActivation::Disabled)
}

fn validate_provider(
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
        if !raw.live_raw_retention_permitted {
            return Err(ConfigError::field(
                "provider.live_raw_retention_permitted",
                "must be true before a live provider connection may persist raw bytes",
            ));
        }
        let basis = raw.retention_basis.as_deref().ok_or_else(|| {
            ConfigError::field(
                "provider.retention_basis",
                "is required when live raw retention is permitted",
            )
        })?;
        if basis.is_empty()
            || basis.len() > 1_024
            || basis.trim() != basis
            || !basis
                .bytes()
                .all(|byte| byte == b' ' || byte.is_ascii_graphic())
        {
            return Err(ConfigError::field(
                "provider.retention_basis",
                "must contain 1 to 1024 printable ASCII bytes without edge whitespace",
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
    let path = path.to_string_lossy().to_lowercase();
    let root = root.to_string_lossy().to_lowercase();
    path == root || path.starts_with(&format!("{root}\\"))
}

#[cfg(not(target_os = "windows"))]
fn path_is_within(path: &Path, root: &Path) -> bool {
    path.starts_with(root)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{
        AppConfig, ConfigValidationContext, MAX_QUEUED_PAYLOAD_BYTES, ValidatedConfig,
        ValidatedLiveStationXmlActivation,
    };

    fn context() -> ConfigValidationContext {
        ConfigValidationContext::new(
            Some(PathBuf::from("C:/workspace")),
            PathBuf::from("C:/platform-data"),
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
            ValidatedLiveStationXmlActivation::Disabled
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
    fn provider_enablement_requires_explicit_raw_retention_permission()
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
            .expect_err("live retention must fail closed without permission");
        assert!(
            error
                .to_string()
                .contains("provider.live_raw_retention_permitted")
        );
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
    fn schema_two_enabled_provider_cannot_omit_finite_run_policy()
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
            .expect_err("enabled provider must require capture.run_safety");
        assert!(error.to_string().contains("capture.run_safety"));
        Ok(())
    }

    #[test]
    fn complete_permitted_seedlink_profile_is_validated() -> Result<(), Box<dyn std::error::Error>>
    {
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
                warning_free_bytes = 3145728
                stop_free_bytes = 2097152
                reserved_operator_bytes = 1048576
                [capture.data_directory]
                kind = "platform_data"
                relative = "experimental-eew/capture"
                [provider]
                enabled = true
                id = "epos-france"
                live_raw_retention_permitted = true
                retention_basis = "operator attests private experimental retention is permitted"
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
        assert_eq!(validated.schema_version(), 2);
        assert_eq!(policy.max_records(), 10);
        assert_eq!(policy.required_start_available_bytes(), 2_228_224);
        Ok(())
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
        let raw: AppConfig = toml::from_str(
            r#"
                schema_version = 1
                [runtime]
                channel_capacity = 8
                [capture]
                max_payload_bytes = 1024
                [capture.data_directory]
                kind = "absolute"
                path = "C:/workspace/local-capture"
                [provider]
                enabled = false
            "#,
        )?;
        assert!(ValidatedConfig::validate(raw, &context()).is_err());
        Ok(())
    }
}
