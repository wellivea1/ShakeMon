//! Deterministic ownership of one atomically active live StationXML snapshot.
//!
//! Retrieval remains outside this module. A caller admits exact StationXML bytes
//! through `eew-ingest`, then offers the immutable snapshot here. Records pin
//! one active content version before normalization, so a concurrent refresh
//! cannot substitute another epoch underneath queued work.

use std::sync::Arc;

use eew_domain::{
    ContentHash, DurationNanos, EndpointId, MonotonicTimestamp, ProviderId, ServerReceiptTimestamp,
    SourceIdentity, TransportSessionId,
};
use eew_ingest::AdmittedStationXmlSnapshot;
use serde::{Deserialize, Deserializer, Serialize, de::Error as _};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::ClockReading;

/// Stable implementation identity for the live StationXML selection boundary.
pub const LIVE_STATIONXML_REGISTRY_IDENTITY: &str = "eew-core/live-stationxml-active-snapshot/1";

/// Schema for fixed-size live StationXML registry state.
pub const LIVE_STATIONXML_STATE_SCHEMA: &str = "eew.stationxml.live-snapshot-state/1";

/// Schema for one live StationXML state transition.
pub const LIVE_STATIONXML_TRANSITION_SCHEMA: &str = "eew.stationxml.live-snapshot-transition/1";

/// Schema for the metadata selection pinned to one record.
pub const LIVE_STATIONXML_PIN_SCHEMA: &str = "eew.stationxml.live-snapshot-pin/1";

/// Maximum configured source identities in one registry.
pub const MAX_LIVE_STATIONXML_REQUIRED_SOURCES: usize = 256;

/// Maximum immutable content versions retained by one in-memory registry.
pub const MAX_LIVE_STATIONXML_RETAINED_SNAPSHOTS: usize = 16;

/// Maximum exact HTTPS source URL length.
pub const MAX_LIVE_STATIONXML_SOURCE_URL_BYTES: usize = 2_048;

/// Maximum admitted candidate bytes accepted by this live boundary.
pub const MAX_LIVE_STATIONXML_DOCUMENT_BYTES: usize = 64 * 1024 * 1024;

/// Maximum operator rollback-reason length before it is hashed for evidence.
pub const MAX_LIVE_STATIONXML_ROLLBACK_REASON_BYTES: usize = 512;

const EXPERIMENTAL_QUALIFICATION: &str = "component-only live metadata selection evidence; provider retrieval, operational metadata correctness, scientific performance, and warning capability remain unavailable";

/// Validated explicit bounds and identity for one live metadata registry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LiveStationXmlRegistryConfig {
    provider: ProviderId,
    endpoint: EndpointId,
    source_url: String,
    required_sources: Vec<String>,
    refresh_interval: DurationNanos,
    stale_after: DurationNanos,
    maximum_retained_snapshots: usize,
    maximum_snapshot_bytes: usize,
    source_url_sha256: String,
    required_sources_sha256: String,
}

impl LiveStationXmlRegistryConfig {
    /// Builds one strict profile without choosing a provider polling default.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        provider: ProviderId,
        endpoint: EndpointId,
        source_url: impl Into<String>,
        required_sources: Vec<SourceIdentity>,
        refresh_interval: DurationNanos,
        stale_after: DurationNanos,
        maximum_retained_snapshots: usize,
        maximum_snapshot_bytes: usize,
    ) -> Result<Self, LiveStationXmlRegistryError> {
        let source_url = source_url.into();
        if source_url.is_empty()
            || source_url.len() > MAX_LIVE_STATIONXML_SOURCE_URL_BYTES
            || source_url.trim() != source_url
            || !source_url.starts_with("https://")
            || !source_url.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return Err(LiveStationXmlRegistryError::InvalidConfig {
                field: "source_url",
                reason: "must be a nonempty bounded printable-ASCII HTTPS URL without edge whitespace",
            });
        }
        if required_sources.is_empty()
            || required_sources.len() > MAX_LIVE_STATIONXML_REQUIRED_SOURCES
        {
            return Err(LiveStationXmlRegistryError::InvalidConfig {
                field: "required_sources",
                reason: "must contain between 1 and 256 exact source identities",
            });
        }
        let mut required_sources = required_sources
            .into_iter()
            .map(|source| source.canonical().to_owned())
            .collect::<Vec<_>>();
        required_sources.sort_unstable();
        if required_sources.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(LiveStationXmlRegistryError::InvalidConfig {
                field: "required_sources",
                reason: "canonical source identities must be unique",
            });
        }
        if refresh_interval.nanos() == 0 {
            return Err(LiveStationXmlRegistryError::InvalidConfig {
                field: "refresh_interval",
                reason: "must be nonzero",
            });
        }
        if stale_after < refresh_interval {
            return Err(LiveStationXmlRegistryError::InvalidConfig {
                field: "stale_after",
                reason: "must be at least the refresh interval",
            });
        }
        if !(1..=MAX_LIVE_STATIONXML_RETAINED_SNAPSHOTS).contains(&maximum_retained_snapshots) {
            return Err(LiveStationXmlRegistryError::InvalidConfig {
                field: "maximum_retained_snapshots",
                reason: "must be between 1 and 16",
            });
        }
        if !(1..=MAX_LIVE_STATIONXML_DOCUMENT_BYTES).contains(&maximum_snapshot_bytes) {
            return Err(LiveStationXmlRegistryError::InvalidConfig {
                field: "maximum_snapshot_bytes",
                reason: "must be nonzero and within the StationXML compiled hard maximum",
            });
        }
        let source_url_sha256 = hash_text(b"eew-live-stationxml-url-v1\0", &source_url);
        let required_sources_sha256 = hash_ordered_text(
            b"eew-live-stationxml-required-sources-v1\0",
            &required_sources,
        )?;
        Ok(Self {
            provider,
            endpoint,
            source_url,
            required_sources,
            refresh_interval,
            stale_after,
            maximum_retained_snapshots,
            maximum_snapshot_bytes,
            source_url_sha256,
            required_sources_sha256,
        })
    }

    /// Exact metadata provider identity.
    #[must_use]
    pub const fn provider(&self) -> &ProviderId {
        &self.provider
    }

    /// Exact metadata endpoint identity.
    #[must_use]
    pub const fn endpoint(&self) -> &EndpointId {
        &self.endpoint
    }

    /// Exact configured retrieval URL.
    #[must_use]
    pub fn source_url(&self) -> &str {
        &self.source_url
    }

    /// Sorted exact canonical sources that every candidate must contain.
    #[must_use]
    pub fn required_sources(&self) -> &[String] {
        &self.required_sources
    }

    /// Caller-selected refresh interval.
    #[must_use]
    pub const fn refresh_interval(&self) -> DurationNanos {
        self.refresh_interval
    }

    /// Exact age at which no new record pin may be issued.
    #[must_use]
    pub const fn stale_after(&self) -> DurationNanos {
        self.stale_after
    }

    /// Maximum unique content versions retained in memory.
    #[must_use]
    pub const fn maximum_retained_snapshots(&self) -> usize {
        self.maximum_retained_snapshots
    }

    /// Maximum raw document bytes accepted by this registry.
    #[must_use]
    pub const fn maximum_snapshot_bytes(&self) -> usize {
        self.maximum_snapshot_bytes
    }
}

/// Why a refresh attempt failed without changing the active snapshot.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveStationXmlFailureCategory {
    /// No response was obtained from the configured retrieval boundary.
    RetrievalUnavailable,
    /// Transport establishment or bounded I/O failed.
    Transport,
    /// HTTP response policy rejected the response.
    Http,
    /// Response media type was unavailable or unsupported.
    MediaType,
    /// Candidate bytes exceeded a configured bound.
    DocumentBounds,
    /// Strict StationXML admission failed before this registry was called.
    StationXmlAdmission,
    /// Exact admitted bytes could not be durably stored before activation.
    Storage,
    /// Candidate provenance did not match the exact configured profile.
    ProfileIdentityMismatch,
    /// Candidate retrieval clocks did not agree with immutable provenance or activation order.
    RetrievalClockMismatch,
    /// A candidate completed before the most recently recorded refresh attempt.
    OutOfOrderCandidate,
    /// A candidate had already reached the configured stale cutoff at activation.
    CandidateStaleAtActivation,
    /// At least one exact configured source was absent.
    RequiredSourceMissing,
    /// The in-memory retained-content bound prohibited activation.
    RetainedCapacity,
    /// A caller-classified bounded failure not covered above.
    Other,
}

/// Cause attached to a strictly increasing active content version.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveStationXmlActivationCause {
    /// First usable snapshot in a process.
    InitialCandidate,
    /// Newly retrieved content differed from the active hash.
    ChangedCandidate,
    /// An operator explicitly reactivated one exact retained hash.
    ExplicitRollback,
}

/// High-level outcome of one recorded state transition.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum LiveStationXmlTransitionOutcome {
    /// A content version became active.
    Activated {
        /// Why the new forward version was created.
        cause: LiveStationXmlActivationCause,
    },
    /// Identical bytes confirmed freshness without a new content version.
    ContentConfirmed,
    /// An admitted candidate failed registry selection.
    CandidateRejected {
        /// Stable failure classification.
        category: LiveStationXmlFailureCategory,
    },
    /// Retrieval or admission failed before a candidate was available.
    RefreshFailed {
        /// Stable failure classification.
        category: LiveStationXmlFailureCategory,
    },
    /// One exact retained content hash was explicitly reactivated.
    RolledBack {
        /// Hash of the bounded operator reason; reason text is not exported.
        reason_sha256: String,
    },
}

/// Bounded retrieval provenance attached to a candidate transition.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LiveStationXmlCandidateProvenanceSummary {
    /// Exact retrieval-session identity.
    pub metadata_session_id: String,
    /// UTC boundary retained by the admitted snapshot.
    pub metadata_retrieved_utc: ServerReceiptTimestamp,
    /// Process-monotonic retrieval-completion boundary supplied by the adapter.
    pub metadata_retrieved_monotonic: MonotonicTimestamp,
    /// Hash of the exact source URL rather than the URL itself.
    pub metadata_source_url_sha256: String,
}

/// One deterministic registry transition without document or sample bytes.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct LiveStationXmlTransition {
    /// Versioned transition schema.
    pub schema_version: &'static str,
    /// Stable implementation identity.
    pub registry_identity: &'static str,
    /// Strictly increasing mutation ordinal.
    pub transition_ordinal: u64,
    /// UTC observation boundary, never used for an in-process duration.
    pub observed_utc: ServerReceiptTimestamp,
    /// Process-monotonic observation boundary.
    pub observed_monotonic: MonotonicTimestamp,
    /// Active content version before this transition.
    pub active_version_before: Option<u64>,
    /// Active content version after this transition.
    pub active_version_after: Option<u64>,
    /// Candidate or rollback target content hash when one exists.
    pub snapshot_sha256: Option<String>,
    /// Retrieval provenance when one exact candidate existed.
    pub candidate_provenance: Option<LiveStationXmlCandidateProvenanceSummary>,
    /// Typed outcome.
    pub transition: LiveStationXmlTransitionOutcome,
    /// This component evidence does not qualify a provider or warning system.
    pub experimental: bool,
    /// Provider retrieval is deliberately outside this first implementation.
    pub live_retrieval_implemented: bool,
    /// No warning capability follows from metadata selection.
    pub warning_capability: bool,
    /// Exact claim limit.
    pub qualification: &'static str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LiveStationXmlTransitionWire {
    schema_version: String,
    registry_identity: String,
    transition_ordinal: u64,
    observed_utc: ServerReceiptTimestamp,
    observed_monotonic: MonotonicTimestamp,
    active_version_before: Option<u64>,
    active_version_after: Option<u64>,
    snapshot_sha256: Option<String>,
    candidate_provenance: Option<LiveStationXmlCandidateProvenanceSummary>,
    transition: LiveStationXmlTransitionOutcome,
    experimental: bool,
    live_retrieval_implemented: bool,
    warning_capability: bool,
    qualification: String,
}

impl<'de> Deserialize<'de> for LiveStationXmlTransition {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = LiveStationXmlTransitionWire::deserialize(deserializer)?;
        validate_transition_wire(&wire).map_err(D::Error::custom)?;
        Ok(Self {
            schema_version: LIVE_STATIONXML_TRANSITION_SCHEMA,
            registry_identity: LIVE_STATIONXML_REGISTRY_IDENTITY,
            transition_ordinal: wire.transition_ordinal,
            observed_utc: wire.observed_utc,
            observed_monotonic: wire.observed_monotonic,
            active_version_before: wire.active_version_before,
            active_version_after: wire.active_version_after,
            snapshot_sha256: wire.snapshot_sha256,
            candidate_provenance: wire.candidate_provenance,
            transition: wire.transition,
            experimental: true,
            live_retrieval_implemented: false,
            warning_capability: false,
            qualification: EXPERIMENTAL_QUALIFICATION,
        })
    }
}

/// Current health of the active metadata content.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveStationXmlFreshness {
    /// No content has been activated in this process.
    Unavailable,
    /// Content is confirmed and the next configured attempt is not due.
    Fresh,
    /// Content is still usable but another refresh attempt is due.
    RefreshDue,
    /// The exact stale cutoff was reached; new pins are prohibited.
    Stale,
}

/// Summary of one prior failed attempt.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct LiveStationXmlFailureSummary {
    /// Transition ordinal of the failure.
    pub transition_ordinal: u64,
    /// Stable category.
    pub category: LiveStationXmlFailureCategory,
    /// UTC observation boundary.
    pub observed_utc: ServerReceiptTimestamp,
    /// Process-monotonic observation boundary.
    pub observed_monotonic: MonotonicTimestamp,
}

/// Fixed-size identity and timing state for the active content version.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct LiveStationXmlActiveSummary {
    /// Strictly increasing active version.
    pub version: u64,
    /// Exact immutable content hash.
    pub snapshot_sha256: String,
    /// Cause of this activation.
    pub cause: LiveStationXmlActivationCause,
    /// UTC activation boundary.
    pub activated_at_utc: ServerReceiptTimestamp,
    /// Process-monotonic activation boundary.
    pub activated_at_monotonic: MonotonicTimestamp,
    /// Transition that most recently confirmed these exact bytes.
    pub confirmation_transition_ordinal: u64,
    /// UTC confirmation boundary.
    pub last_confirmed_at_utc: ServerReceiptTimestamp,
    /// Process-monotonic confirmation boundary.
    pub last_confirmed_at_monotonic: MonotonicTimestamp,
    /// Exact process-monotonic cutoff; equality is stale.
    pub stale_at_monotonic: MonotonicTimestamp,
    /// Original admitted snapshot retrieval session.
    pub snapshot_retrieval_session_id: String,
    /// Original admitted snapshot retrieval UTC boundary.
    pub snapshot_retrieved_at_utc: ServerReceiptTimestamp,
}

/// Fixed-size current state for diagnostics and later product integration.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct LiveStationXmlStateSummary {
    /// Versioned state schema.
    pub schema_version: &'static str,
    /// Stable implementation identity.
    pub registry_identity: &'static str,
    /// Exact metadata provider identity.
    pub metadata_provider_id: String,
    /// Exact metadata endpoint identity.
    pub metadata_endpoint_id: String,
    /// Hash of the exact configured source URL.
    pub metadata_source_url_sha256: String,
    /// Hash of the sorted exact required-source set.
    pub required_sources_sha256: String,
    /// Number of exact required sources.
    pub required_source_count: usize,
    /// Caller-selected refresh interval.
    pub refresh_interval_nanos: u64,
    /// Caller-selected stale cutoff duration.
    pub stale_after_nanos: u64,
    /// Maximum retained unique content versions.
    pub maximum_retained_snapshots: usize,
    /// Currently retained unique content versions.
    pub retained_snapshot_count: usize,
    /// Most recent mutation ordinal.
    pub transition_ordinal: u64,
    /// Total recorded failed refresh/candidate attempts.
    pub failed_attempts: u64,
    /// Consecutive failures since the last candidate activation/confirmation.
    pub consecutive_failed_attempts: u64,
    /// Current active content when available.
    pub active: Option<LiveStationXmlActiveSummary>,
    /// Freshness at `observed_monotonic`.
    pub freshness: LiveStationXmlFreshness,
    /// Monotonic age since exact-content confirmation.
    pub confirmation_age_nanos: Option<u64>,
    /// Whether a configured refresh attempt is due.
    pub refresh_due: bool,
    /// Last failure remains visible after recovery.
    pub last_failure: Option<LiveStationXmlFailureSummary>,
    /// This component evidence does not qualify a provider or warning system.
    pub experimental: bool,
    /// Provider retrieval is deliberately outside this first implementation.
    pub live_retrieval_implemented: bool,
    /// No warning capability follows from metadata selection.
    pub warning_capability: bool,
    /// Exact claim limit.
    pub qualification: &'static str,
}

/// Why a record could not pin active metadata.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveStationXmlPinUnavailableReason {
    /// No snapshot has been activated since process start.
    NoActiveSnapshot,
    /// The active snapshot reached its exact stale cutoff.
    Stale,
}

/// Explicit unavailable outcome; raw capture may continue.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct LiveStationXmlPinUnavailable {
    /// UTC pin-attempt boundary.
    pub observed_utc: ServerReceiptTimestamp,
    /// Process-monotonic pin-attempt boundary.
    pub observed_monotonic: MonotonicTimestamp,
    /// Typed unavailable reason.
    pub reason: LiveStationXmlPinUnavailableReason,
    /// Active version when stale, otherwise absent.
    pub active_version: Option<u64>,
    /// Active content hash when stale, otherwise absent.
    pub snapshot_sha256: Option<String>,
}

/// Immutable metadata selection owned by one accepted record.
#[derive(Clone, Debug)]
pub struct LiveStationXmlPin {
    version: u64,
    snapshot: Arc<AdmittedStationXmlSnapshot>,
    cause: LiveStationXmlActivationCause,
    activated_at_utc: ServerReceiptTimestamp,
    activated_at_monotonic: MonotonicTimestamp,
    confirmation_transition_ordinal: u64,
    last_confirmed_at_utc: ServerReceiptTimestamp,
    last_confirmed_at_monotonic: MonotonicTimestamp,
    stale_at_monotonic: MonotonicTimestamp,
}

impl LiveStationXmlPin {
    /// Strictly increasing active content version selected for this record.
    #[must_use]
    pub const fn version(&self) -> u64 {
        self.version
    }

    /// Exact immutable snapshot selected once for this record.
    #[must_use]
    pub fn snapshot(&self) -> &AdmittedStationXmlSnapshot {
        &self.snapshot
    }

    /// Exact immutable content hash.
    #[must_use]
    pub fn snapshot_sha256(&self) -> ContentHash {
        self.snapshot.raw_sha256()
    }

    /// Normalizes one verified SeedLink capture against only this pinned
    /// snapshot. Missing or crossing epochs cannot fall back to another
    /// retained version.
    pub fn normalize_verified_capture(
        &self,
        capture: &eew_capture::VerifiedCapture,
        protocol: eew_ingest::SeedLinkProtocol,
    ) -> Result<crate::NormalizedWaveformRecord, crate::NormalizationError> {
        crate::normalize_verified_seedlink_capture_with_snapshot(capture, protocol, self.snapshot())
    }

    /// Fixed-size pin evidence suitable for a normalization record.
    #[must_use]
    pub fn summary(&self) -> LiveStationXmlPinSummary {
        LiveStationXmlPinSummary {
            schema_version: LIVE_STATIONXML_PIN_SCHEMA,
            registry_identity: LIVE_STATIONXML_REGISTRY_IDENTITY,
            active_version: self.version,
            snapshot_sha256: self.snapshot.raw_sha256().to_hex(),
            cause: self.cause,
            activated_at_utc: self.activated_at_utc,
            activated_at_monotonic: self.activated_at_monotonic,
            confirmation_transition_ordinal: self.confirmation_transition_ordinal,
            last_confirmed_at_utc: self.last_confirmed_at_utc,
            last_confirmed_at_monotonic: self.last_confirmed_at_monotonic,
            stale_at_monotonic: self.stale_at_monotonic,
            experimental: true,
            warning_capability: false,
            qualification: EXPERIMENTAL_QUALIFICATION,
        }
    }
}

/// Serializable fixed-size evidence for one record's metadata pin.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct LiveStationXmlPinSummary {
    /// Versioned pin schema.
    pub schema_version: &'static str,
    /// Stable implementation identity.
    pub registry_identity: &'static str,
    /// Strictly increasing active version.
    pub active_version: u64,
    /// Exact immutable content hash.
    pub snapshot_sha256: String,
    /// Cause of the selected activation.
    pub cause: LiveStationXmlActivationCause,
    /// UTC activation boundary.
    pub activated_at_utc: ServerReceiptTimestamp,
    /// Process-monotonic activation boundary.
    pub activated_at_monotonic: MonotonicTimestamp,
    /// Transition that most recently confirmed the selected content.
    pub confirmation_transition_ordinal: u64,
    /// UTC confirmation boundary.
    pub last_confirmed_at_utc: ServerReceiptTimestamp,
    /// Process-monotonic confirmation boundary.
    pub last_confirmed_at_monotonic: MonotonicTimestamp,
    /// Exact stale cutoff inherited by this pin.
    pub stale_at_monotonic: MonotonicTimestamp,
    /// Component-only claim marker.
    pub experimental: bool,
    /// No warning capability follows from metadata selection.
    pub warning_capability: bool,
    /// Exact claim limit.
    pub qualification: &'static str,
}

/// Available or explicitly unavailable record-pin result.
#[derive(Clone, Debug)]
pub enum LiveStationXmlPinOutcome {
    /// One exact snapshot was pinned before the stale cutoff.
    Available(LiveStationXmlPin),
    /// Normalization must remain unavailable while raw capture may continue.
    Unavailable(LiveStationXmlPinUnavailable),
}

#[derive(Clone, Debug)]
struct RetainedSnapshot {
    snapshot: Arc<AdmittedStationXmlSnapshot>,
    confirmation_transition_ordinal: u64,
    last_confirmed_at_utc: ServerReceiptTimestamp,
    last_confirmed_at_monotonic: MonotonicTimestamp,
    stale_at_monotonic: MonotonicTimestamp,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ActiveSnapshot {
    version: u64,
    snapshot_sha256: ContentHash,
    cause: LiveStationXmlActivationCause,
    activated_at_utc: ServerReceiptTimestamp,
    activated_at_monotonic: MonotonicTimestamp,
}

/// Process-local state machine for exact live StationXML content selection.
#[derive(Clone, Debug)]
pub struct LiveStationXmlRegistry {
    config: LiveStationXmlRegistryConfig,
    retained: Vec<RetainedSnapshot>,
    active: Option<ActiveSnapshot>,
    transition_ordinal: u64,
    last_observed_monotonic: Option<MonotonicTimestamp>,
    last_refresh_attempt_monotonic: Option<MonotonicTimestamp>,
    failed_attempts: u64,
    consecutive_failed_attempts: u64,
    last_failure: Option<LiveStationXmlFailureSummary>,
}

impl LiveStationXmlRegistry {
    /// Starts process-local metadata as unavailable; restart never invents freshness.
    #[must_use]
    pub fn new(config: LiveStationXmlRegistryConfig) -> Self {
        Self {
            config,
            retained: Vec::new(),
            active: None,
            transition_ordinal: 0,
            last_observed_monotonic: None,
            last_refresh_attempt_monotonic: None,
            failed_attempts: 0,
            consecutive_failed_attempts: 0,
            last_failure: None,
        }
    }

    /// Exact validated registry configuration.
    #[must_use]
    pub const fn config(&self) -> &LiveStationXmlRegistryConfig {
        &self.config
    }

    /// Offers one already admitted immutable candidate to the registry.
    ///
    /// `retrieved` is the adapter's coherent retrieval-completion reading; its
    /// UTC value must equal immutable snapshot provenance. `observed` is the
    /// later registry activation reading. Freshness begins at `retrieved`, not
    /// after parsing or activation work.
    ///
    /// Identity, source coverage, bounds, capacity, and all arithmetic are
    /// checked before content activation. A rejected candidate records a typed
    /// failure transition but never changes the active snapshot.
    pub fn apply_candidate(
        &mut self,
        candidate: AdmittedStationXmlSnapshot,
        retrieved: ClockReading,
        observed: ClockReading,
    ) -> Result<LiveStationXmlTransition, LiveStationXmlRegistryError> {
        self.validate_observed_clock(observed.monotonic)?;
        let ordinal = next_counter(self.transition_ordinal, "transition ordinal")?;
        let before = self.active.map(|active| active.version);
        let snapshot_sha256 = candidate.raw_sha256();
        let provenance = candidate_provenance(&candidate, retrieved.monotonic);
        let failure_category = self.validate_candidate(&candidate, retrieved, observed);
        if let Some(category) = failure_category {
            return self.commit_failure(
                ordinal,
                observed,
                before,
                Some(snapshot_sha256),
                Some(provenance),
                category,
                true,
            );
        }

        if self
            .last_refresh_attempt_monotonic
            .is_some_and(|last| retrieved.monotonic <= last)
        {
            return self.commit_failure(
                ordinal,
                observed,
                before,
                Some(snapshot_sha256),
                Some(provenance),
                LiveStationXmlFailureCategory::OutOfOrderCandidate,
                true,
            );
        }
        let stale_at = checked_deadline(retrieved.monotonic, self.config.stale_after)?;
        if observed.monotonic >= stale_at {
            return self.commit_failure(
                ordinal,
                observed,
                before,
                Some(snapshot_sha256),
                Some(provenance),
                LiveStationXmlFailureCategory::CandidateStaleAtActivation,
                true,
            );
        }
        if self
            .active
            .is_some_and(|active| active.snapshot_sha256 == snapshot_sha256)
        {
            let retained_index = self.retained_index(snapshot_sha256)?;
            let retained = &mut self.retained[retained_index];
            retained.confirmation_transition_ordinal = ordinal;
            retained.last_confirmed_at_utc = retrieved.utc;
            retained.last_confirmed_at_monotonic = retrieved.monotonic;
            retained.stale_at_monotonic = stale_at;
            self.commit_success(observed, ordinal);
            return Ok(self.transition(
                ordinal,
                observed,
                before,
                before,
                Some(snapshot_sha256),
                Some(provenance),
                LiveStationXmlTransitionOutcome::ContentConfirmed,
            ));
        }

        let next_version = next_version(self.active.map_or(0, |active| active.version))?;
        let existing_index = self
            .retained
            .iter()
            .position(|retained| retained.snapshot.raw_sha256() == snapshot_sha256);
        if existing_index.is_none() && self.retained.len() >= self.config.maximum_retained_snapshots
        {
            return self.commit_failure(
                ordinal,
                observed,
                before,
                Some(snapshot_sha256),
                Some(provenance),
                LiveStationXmlFailureCategory::RetainedCapacity,
                true,
            );
        }

        let retained = RetainedSnapshot {
            snapshot: Arc::new(candidate),
            confirmation_transition_ordinal: ordinal,
            last_confirmed_at_utc: retrieved.utc,
            last_confirmed_at_monotonic: retrieved.monotonic,
            stale_at_monotonic: stale_at,
        };
        if let Some(index) = existing_index {
            self.retained[index] = retained;
        } else {
            self.retained.push(retained);
        }
        let cause = if before.is_none() {
            LiveStationXmlActivationCause::InitialCandidate
        } else {
            LiveStationXmlActivationCause::ChangedCandidate
        };
        self.active = Some(ActiveSnapshot {
            version: next_version,
            snapshot_sha256,
            cause,
            activated_at_utc: observed.utc,
            activated_at_monotonic: observed.monotonic,
        });
        self.commit_success(observed, ordinal);
        Ok(self.transition(
            ordinal,
            observed,
            before,
            Some(next_version),
            Some(snapshot_sha256),
            Some(provenance),
            LiveStationXmlTransitionOutcome::Activated { cause },
        ))
    }

    /// Records a bounded failure that occurred before an admitted candidate existed.
    pub fn record_refresh_failure(
        &mut self,
        category: LiveStationXmlFailureCategory,
        observed: ClockReading,
    ) -> Result<LiveStationXmlTransition, LiveStationXmlRegistryError> {
        self.validate_observed_clock(observed.monotonic)?;
        let ordinal = next_counter(self.transition_ordinal, "transition ordinal")?;
        let before = self.active.map(|active| active.version);
        self.commit_failure(ordinal, observed, before, None, None, category, false)
    }

    /// Pins one exact active snapshot for a record, or returns typed unavailability.
    pub fn pin(
        &mut self,
        observed: ClockReading,
    ) -> Result<LiveStationXmlPinOutcome, LiveStationXmlRegistryError> {
        self.validate_observed_clock(observed.monotonic)?;
        self.last_observed_monotonic = Some(observed.monotonic);
        let Some(active) = self.active else {
            return Ok(LiveStationXmlPinOutcome::Unavailable(
                LiveStationXmlPinUnavailable {
                    observed_utc: observed.utc,
                    observed_monotonic: observed.monotonic,
                    reason: LiveStationXmlPinUnavailableReason::NoActiveSnapshot,
                    active_version: None,
                    snapshot_sha256: None,
                },
            ));
        };
        let retained = &self.retained[self.retained_index(active.snapshot_sha256)?];
        if observed.monotonic >= retained.stale_at_monotonic {
            return Ok(LiveStationXmlPinOutcome::Unavailable(
                LiveStationXmlPinUnavailable {
                    observed_utc: observed.utc,
                    observed_monotonic: observed.monotonic,
                    reason: LiveStationXmlPinUnavailableReason::Stale,
                    active_version: Some(active.version),
                    snapshot_sha256: Some(active.snapshot_sha256.to_hex()),
                },
            ));
        }
        Ok(LiveStationXmlPinOutcome::Available(LiveStationXmlPin {
            version: active.version,
            snapshot: Arc::clone(&retained.snapshot),
            cause: active.cause,
            activated_at_utc: active.activated_at_utc,
            activated_at_monotonic: active.activated_at_monotonic,
            confirmation_transition_ordinal: retained.confirmation_transition_ordinal,
            last_confirmed_at_utc: retained.last_confirmed_at_utc,
            last_confirmed_at_monotonic: retained.last_confirmed_at_monotonic,
            stale_at_monotonic: retained.stale_at_monotonic,
        }))
    }

    /// Explicitly reactivates one exact retained non-stale hash as a new version.
    pub fn rollback(
        &mut self,
        expected_active_version: u64,
        target_snapshot_sha256: ContentHash,
        operator_reason: &str,
        observed: ClockReading,
    ) -> Result<LiveStationXmlTransition, LiveStationXmlRegistryError> {
        self.validate_observed_clock(observed.monotonic)?;
        validate_operator_reason(operator_reason)?;
        let active = self
            .active
            .ok_or(LiveStationXmlRegistryError::NoActiveSnapshot)?;
        if active.version != expected_active_version {
            return Err(LiveStationXmlRegistryError::ActiveVersionMismatch {
                expected: expected_active_version,
                actual: active.version,
            });
        }
        if active.snapshot_sha256 == target_snapshot_sha256 {
            return Err(LiveStationXmlRegistryError::RollbackTargetAlreadyActive);
        }
        let target_index = self
            .retained
            .iter()
            .position(|retained| retained.snapshot.raw_sha256() == target_snapshot_sha256)
            .ok_or(LiveStationXmlRegistryError::RollbackTargetNotRetained)?;
        if observed.monotonic >= self.retained[target_index].stale_at_monotonic {
            return Err(LiveStationXmlRegistryError::RollbackTargetStale);
        }
        let ordinal = next_counter(self.transition_ordinal, "transition ordinal")?;
        let version = next_version(active.version)?;
        let reason_sha256 = hash_text(b"eew-live-stationxml-rollback-reason-v1\0", operator_reason);
        self.active = Some(ActiveSnapshot {
            version,
            snapshot_sha256: target_snapshot_sha256,
            cause: LiveStationXmlActivationCause::ExplicitRollback,
            activated_at_utc: observed.utc,
            activated_at_monotonic: observed.monotonic,
        });
        self.transition_ordinal = ordinal;
        self.last_observed_monotonic = Some(observed.monotonic);
        Ok(self.transition(
            ordinal,
            observed,
            Some(active.version),
            Some(version),
            Some(target_snapshot_sha256),
            None,
            LiveStationXmlTransitionOutcome::RolledBack { reason_sha256 },
        ))
    }

    /// Returns fixed-size state at one non-regressing observation boundary.
    pub fn summary(
        &self,
        observed: ClockReading,
    ) -> Result<LiveStationXmlStateSummary, LiveStationXmlRegistryError> {
        self.validate_observed_clock(observed.monotonic)?;
        let (active, confirmation_age_nanos, freshness) = if let Some(active) = self.active {
            let retained = &self.retained[self.retained_index(active.snapshot_sha256)?];
            let age = observed
                .monotonic
                .duration_since(retained.last_confirmed_at_monotonic)?
                .nanos();
            let freshness = if observed.monotonic >= retained.stale_at_monotonic {
                LiveStationXmlFreshness::Stale
            } else if self.refresh_due_at(observed.monotonic)? {
                LiveStationXmlFreshness::RefreshDue
            } else {
                LiveStationXmlFreshness::Fresh
            };
            (Some(active_summary(active, retained)), Some(age), freshness)
        } else {
            (None, None, LiveStationXmlFreshness::Unavailable)
        };
        Ok(LiveStationXmlStateSummary {
            schema_version: LIVE_STATIONXML_STATE_SCHEMA,
            registry_identity: LIVE_STATIONXML_REGISTRY_IDENTITY,
            metadata_provider_id: self.config.provider.as_str().to_owned(),
            metadata_endpoint_id: self.config.endpoint.as_str().to_owned(),
            metadata_source_url_sha256: self.config.source_url_sha256.clone(),
            required_sources_sha256: self.config.required_sources_sha256.clone(),
            required_source_count: self.config.required_sources.len(),
            refresh_interval_nanos: self.config.refresh_interval.nanos(),
            stale_after_nanos: self.config.stale_after.nanos(),
            maximum_retained_snapshots: self.config.maximum_retained_snapshots,
            retained_snapshot_count: self.retained.len(),
            transition_ordinal: self.transition_ordinal,
            failed_attempts: self.failed_attempts,
            consecutive_failed_attempts: self.consecutive_failed_attempts,
            active,
            freshness,
            confirmation_age_nanos,
            refresh_due: self.refresh_due_at(observed.monotonic)?,
            last_failure: self.last_failure.clone(),
            experimental: true,
            live_retrieval_implemented: false,
            warning_capability: false,
            qualification: EXPERIMENTAL_QUALIFICATION,
        })
    }

    fn validate_candidate(
        &self,
        candidate: &AdmittedStationXmlSnapshot,
        retrieved: ClockReading,
        observed: ClockReading,
    ) -> Option<LiveStationXmlFailureCategory> {
        let provenance = candidate.provenance();
        if provenance.provider() != &self.config.provider
            || provenance.endpoint() != &self.config.endpoint
            || provenance.source_url() != self.config.source_url
        {
            return Some(LiveStationXmlFailureCategory::ProfileIdentityMismatch);
        }
        if provenance.retrieved_at() != retrieved.utc
            || retrieved.monotonic > observed.monotonic
            || retrieved.utc > observed.utc
        {
            return Some(LiveStationXmlFailureCategory::RetrievalClockMismatch);
        }
        if candidate.raw_document().len() > self.config.maximum_snapshot_bytes {
            return Some(LiveStationXmlFailureCategory::DocumentBounds);
        }
        if self
            .config
            .required_sources
            .iter()
            .any(|source| candidate.catalog().epochs_for_source(source).is_empty())
        {
            return Some(LiveStationXmlFailureCategory::RequiredSourceMissing);
        }
        None
    }

    fn commit_success(&mut self, observed: ClockReading, ordinal: u64) {
        self.transition_ordinal = ordinal;
        self.last_observed_monotonic = Some(observed.monotonic);
        self.last_refresh_attempt_monotonic = Some(observed.monotonic);
        self.consecutive_failed_attempts = 0;
    }

    #[allow(clippy::too_many_arguments)]
    fn commit_failure(
        &mut self,
        ordinal: u64,
        observed: ClockReading,
        before: Option<u64>,
        snapshot_sha256: Option<ContentHash>,
        candidate_provenance: Option<LiveStationXmlCandidateProvenanceSummary>,
        category: LiveStationXmlFailureCategory,
        candidate_existed: bool,
    ) -> Result<LiveStationXmlTransition, LiveStationXmlRegistryError> {
        let failed_attempts = next_counter(self.failed_attempts, "failed-attempt count")?;
        let consecutive_failed_attempts = next_counter(
            self.consecutive_failed_attempts,
            "consecutive failed-attempt count",
        )?;
        let failure = LiveStationXmlFailureSummary {
            transition_ordinal: ordinal,
            category,
            observed_utc: observed.utc,
            observed_monotonic: observed.monotonic,
        };
        self.transition_ordinal = ordinal;
        self.last_observed_monotonic = Some(observed.monotonic);
        self.last_refresh_attempt_monotonic = Some(observed.monotonic);
        self.failed_attempts = failed_attempts;
        self.consecutive_failed_attempts = consecutive_failed_attempts;
        self.last_failure = Some(failure);
        let outcome = if candidate_existed {
            LiveStationXmlTransitionOutcome::CandidateRejected { category }
        } else {
            LiveStationXmlTransitionOutcome::RefreshFailed { category }
        };
        Ok(self.transition(
            ordinal,
            observed,
            before,
            before,
            snapshot_sha256,
            candidate_provenance,
            outcome,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn transition(
        &self,
        ordinal: u64,
        observed: ClockReading,
        active_version_before: Option<u64>,
        active_version_after: Option<u64>,
        snapshot_sha256: Option<ContentHash>,
        candidate_provenance: Option<LiveStationXmlCandidateProvenanceSummary>,
        transition: LiveStationXmlTransitionOutcome,
    ) -> LiveStationXmlTransition {
        LiveStationXmlTransition {
            schema_version: LIVE_STATIONXML_TRANSITION_SCHEMA,
            registry_identity: LIVE_STATIONXML_REGISTRY_IDENTITY,
            transition_ordinal: ordinal,
            observed_utc: observed.utc,
            observed_monotonic: observed.monotonic,
            active_version_before,
            active_version_after,
            snapshot_sha256: snapshot_sha256.map(ContentHash::to_hex),
            candidate_provenance,
            transition,
            experimental: true,
            live_retrieval_implemented: false,
            warning_capability: false,
            qualification: EXPERIMENTAL_QUALIFICATION,
        }
    }

    fn validate_observed_clock(
        &self,
        observed: MonotonicTimestamp,
    ) -> Result<(), LiveStationXmlRegistryError> {
        if let Some(previous) = self.last_observed_monotonic
            && observed < previous
        {
            return Err(LiveStationXmlRegistryError::ClockMovedBackwards {
                previous: previous.nanos(),
                observed: observed.nanos(),
            });
        }
        Ok(())
    }

    fn retained_index(&self, hash: ContentHash) -> Result<usize, LiveStationXmlRegistryError> {
        self.retained
            .iter()
            .position(|retained| retained.snapshot.raw_sha256() == hash)
            .ok_or(LiveStationXmlRegistryError::InternalInvariant)
    }

    fn refresh_due_at(
        &self,
        observed: MonotonicTimestamp,
    ) -> Result<bool, LiveStationXmlRegistryError> {
        self.last_refresh_attempt_monotonic
            .map_or(Ok(true), |last| {
                Ok(observed.duration_since(last)?.nanos() >= self.config.refresh_interval.nanos())
            })
    }
}

/// Configuration, clock, arithmetic, or explicit rollback failure.
#[derive(Clone, Debug, Error, Eq, PartialEq)]
pub enum LiveStationXmlRegistryError {
    /// One constructor field violated an explicit bound.
    #[error("invalid live StationXML registry config field `{field}`: {reason}")]
    InvalidConfig {
        /// Stable field name.
        field: &'static str,
        /// Stable claim-safe reason.
        reason: &'static str,
    },
    /// A process-monotonic observation regressed.
    #[error(
        "live StationXML monotonic clock moved backwards: previous={previous}, observed={observed}"
    )]
    ClockMovedBackwards {
        /// Last accepted observation.
        previous: u64,
        /// Regressing observation.
        observed: u64,
    },
    /// A stale deadline could not be represented.
    #[error("live StationXML stale-deadline arithmetic overflowed")]
    DeadlineOverflow,
    /// A strictly increasing counter was exhausted.
    #[error("live StationXML {counter} overflowed")]
    CounterOverflow {
        /// Stable counter identity.
        counter: &'static str,
    },
    /// No content exists to roll back from.
    #[error("live StationXML has no active snapshot")]
    NoActiveSnapshot,
    /// Optimistic rollback precondition did not match current state.
    #[error("live StationXML active version mismatch: expected={expected}, actual={actual}")]
    ActiveVersionMismatch {
        /// Caller-expected version.
        expected: u64,
        /// Actual active version.
        actual: u64,
    },
    /// Rollback target equals the current active content.
    #[error("live StationXML rollback target is already active")]
    RollbackTargetAlreadyActive,
    /// Rollback target hash is not retained.
    #[error("live StationXML rollback target is not retained")]
    RollbackTargetNotRetained,
    /// Rollback target has no unexpired confirmation.
    #[error("live StationXML rollback target is stale")]
    RollbackTargetStale,
    /// Operator reason was empty, unbounded, or unsafe text.
    #[error("live StationXML rollback reason is invalid")]
    InvalidRollbackReason,
    /// Active state did not reference retained content.
    #[error("live StationXML internal retained-snapshot invariant failed")]
    InternalInvariant,
    /// Typed domain clock arithmetic failed.
    #[error(transparent)]
    Domain(#[from] eew_domain::DomainError),
}

fn validate_transition_wire(wire: &LiveStationXmlTransitionWire) -> Result<(), &'static str> {
    if wire.schema_version != LIVE_STATIONXML_TRANSITION_SCHEMA {
        return Err("unsupported live StationXML transition schema");
    }
    if wire.registry_identity != LIVE_STATIONXML_REGISTRY_IDENTITY {
        return Err("live StationXML transition registry identity mismatch");
    }
    if wire.transition_ordinal == 0 {
        return Err("live StationXML transition ordinal must be nonzero");
    }
    if wire.active_version_before == Some(0) || wire.active_version_after == Some(0) {
        return Err("live StationXML active versions must be nonzero");
    }
    if !wire.experimental
        || wire.live_retrieval_implemented
        || wire.warning_capability
        || wire.qualification != EXPERIMENTAL_QUALIFICATION
    {
        return Err("live StationXML transition claim boundary mismatch");
    }
    if let Some(hash) = &wire.snapshot_sha256 {
        ContentHash::from_hex(hash)
            .map_err(|_| "live StationXML transition snapshot hash is invalid")?;
    }
    if let Some(provenance) = &wire.candidate_provenance {
        TransportSessionId::new(provenance.metadata_session_id.clone())
            .map_err(|_| "live StationXML transition candidate session is invalid")?;
        ContentHash::from_hex(&provenance.metadata_source_url_sha256)
            .map_err(|_| "live StationXML transition candidate URL hash is invalid")?;
        if provenance.metadata_retrieved_monotonic > wire.observed_monotonic
            || provenance.metadata_retrieved_utc > wire.observed_utc
        {
            return Err("live StationXML candidate retrieval follows its transition observation");
        }
    }
    let versions_advance = |before: Option<u64>, after: Option<u64>| {
        before
            .and_then(|before| before.checked_add(1))
            .is_some_and(|expected| after == Some(expected))
    };
    match &wire.transition {
        LiveStationXmlTransitionOutcome::Activated { cause } => {
            let versions_valid = match cause {
                LiveStationXmlActivationCause::InitialCandidate => {
                    wire.active_version_before.is_none() && wire.active_version_after == Some(1)
                }
                LiveStationXmlActivationCause::ChangedCandidate => {
                    versions_advance(wire.active_version_before, wire.active_version_after)
                }
                LiveStationXmlActivationCause::ExplicitRollback => false,
            };
            if !versions_valid
                || wire.snapshot_sha256.is_none()
                || wire.candidate_provenance.is_none()
            {
                return Err("live StationXML activation transition is inconsistent");
            }
        }
        LiveStationXmlTransitionOutcome::ContentConfirmed => {
            if wire.active_version_before.is_none()
                || wire.active_version_before != wire.active_version_after
                || wire.snapshot_sha256.is_none()
                || wire.candidate_provenance.is_none()
            {
                return Err("live StationXML confirmation transition is inconsistent");
            }
        }
        LiveStationXmlTransitionOutcome::CandidateRejected { .. } => {
            if wire.active_version_before != wire.active_version_after
                || wire.snapshot_sha256.is_none()
                || wire.candidate_provenance.is_none()
            {
                return Err("live StationXML rejected-candidate transition is inconsistent");
            }
        }
        LiveStationXmlTransitionOutcome::RefreshFailed { .. } => {
            if wire.active_version_before != wire.active_version_after
                || wire.snapshot_sha256.is_some()
                || wire.candidate_provenance.is_some()
            {
                return Err("live StationXML refresh-failure transition is inconsistent");
            }
        }
        LiveStationXmlTransitionOutcome::RolledBack { reason_sha256 } => {
            ContentHash::from_hex(reason_sha256)
                .map_err(|_| "live StationXML rollback reason hash is invalid")?;
            if !versions_advance(wire.active_version_before, wire.active_version_after)
                || wire.snapshot_sha256.is_none()
                || wire.candidate_provenance.is_some()
            {
                return Err("live StationXML rollback transition is inconsistent");
            }
        }
    }
    Ok(())
}

fn active_summary(
    active: ActiveSnapshot,
    retained: &RetainedSnapshot,
) -> LiveStationXmlActiveSummary {
    let provenance = retained.snapshot.provenance();
    LiveStationXmlActiveSummary {
        version: active.version,
        snapshot_sha256: active.snapshot_sha256.to_hex(),
        cause: active.cause,
        activated_at_utc: active.activated_at_utc,
        activated_at_monotonic: active.activated_at_monotonic,
        confirmation_transition_ordinal: retained.confirmation_transition_ordinal,
        last_confirmed_at_utc: retained.last_confirmed_at_utc,
        last_confirmed_at_monotonic: retained.last_confirmed_at_monotonic,
        stale_at_monotonic: retained.stale_at_monotonic,
        snapshot_retrieval_session_id: provenance.session().as_str().to_owned(),
        snapshot_retrieved_at_utc: provenance.retrieved_at(),
    }
}

fn candidate_provenance(
    candidate: &AdmittedStationXmlSnapshot,
    retrieved_monotonic: MonotonicTimestamp,
) -> LiveStationXmlCandidateProvenanceSummary {
    let provenance = candidate.provenance();
    LiveStationXmlCandidateProvenanceSummary {
        metadata_session_id: provenance.session().as_str().to_owned(),
        metadata_retrieved_utc: provenance.retrieved_at(),
        metadata_retrieved_monotonic: retrieved_monotonic,
        metadata_source_url_sha256: hash_text(
            b"eew-live-stationxml-url-v1\0",
            provenance.source_url(),
        ),
    }
}

fn checked_deadline(
    observed: MonotonicTimestamp,
    stale_after: DurationNanos,
) -> Result<MonotonicTimestamp, LiveStationXmlRegistryError> {
    observed
        .nanos()
        .checked_add(stale_after.nanos())
        .map(MonotonicTimestamp::from_nanos)
        .ok_or(LiveStationXmlRegistryError::DeadlineOverflow)
}

fn next_counter(current: u64, counter: &'static str) -> Result<u64, LiveStationXmlRegistryError> {
    current
        .checked_add(1)
        .ok_or(LiveStationXmlRegistryError::CounterOverflow { counter })
}

fn next_version(current: u64) -> Result<u64, LiveStationXmlRegistryError> {
    next_counter(current, "active version")
}

fn validate_operator_reason(reason: &str) -> Result<(), LiveStationXmlRegistryError> {
    if reason.is_empty()
        || reason.len() > MAX_LIVE_STATIONXML_ROLLBACK_REASON_BYTES
        || reason.trim() != reason
        || reason.chars().any(char::is_control)
    {
        return Err(LiveStationXmlRegistryError::InvalidRollbackReason);
    }
    Ok(())
}

fn hash_text(domain: &[u8], value: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update(value.as_bytes());
    ContentHash::from_bytes(hasher.finalize().into()).to_hex()
}

fn hash_ordered_text(
    domain: &[u8],
    values: &[String],
) -> Result<String, LiveStationXmlRegistryError> {
    let mut hasher = Sha256::new();
    hasher.update(domain);
    for value in values {
        let length =
            u64::try_from(value.len()).map_err(|_| LiveStationXmlRegistryError::InvalidConfig {
                field: "required_sources",
                reason: "source length cannot be represented",
            })?;
        hasher.update(length.to_be_bytes());
        hasher.update(value.as_bytes());
    }
    Ok(ContentHash::from_bytes(hasher.finalize().into()).to_hex())
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use eew_domain::{
        DurationNanos, EndpointId, MonotonicTimestamp, ProviderId, ServerReceiptTimestamp,
        SourceIdentity, TransportSessionId, UtcTimestamp,
    };
    use eew_ingest::{
        AdmittedStationXmlSnapshot, StationXmlLimits, StationXmlSnapshotProvenance,
        admit_stationxml,
    };

    use super::{
        LiveStationXmlActivationCause, LiveStationXmlFailureCategory, LiveStationXmlFreshness,
        LiveStationXmlPinOutcome, LiveStationXmlPinUnavailableReason, LiveStationXmlRegistry,
        LiveStationXmlRegistryConfig, LiveStationXmlRegistryError, LiveStationXmlTransitionOutcome,
        checked_deadline, next_counter, next_version,
    };
    use crate::ClockReading;

    const URL: &str = "https://metadata.invalid/fdsnws/station/1/query";
    const REQUIRED: &str = "FDSN:XF_TEST_00_H_H_Z";

    fn reading(utc: i64, monotonic: u64) -> Result<ClockReading, Box<dyn Error>> {
        Ok(ClockReading {
            utc: ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(utc)?),
            monotonic: MonotonicTimestamp::from_nanos(monotonic),
        })
    }

    fn config(capacity: usize) -> Result<LiveStationXmlRegistryConfig, Box<dyn Error>> {
        Ok(LiveStationXmlRegistryConfig::new(
            ProviderId::new("metadata-provider")?,
            EndpointId::new("https://metadata.invalid")?,
            URL,
            vec![SourceIdentity::new(REQUIRED, REQUIRED)?],
            DurationNanos::from_nanos(20),
            DurationNanos::from_nanos(100),
            capacity,
            1_000_000,
        )?)
    }

    fn stationxml(sensitivity: &str, network: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Source>registry-fixture</Source>
  <Created>2026-08-25T00:00:00Z</Created>
  <Network code="{network}" startDate="2026-01-01T00:00:00Z">
    <Station code="TEST" startDate="2026-01-01T00:00:00Z">
      <Latitude>34</Latitude><Longitude>-118</Longitude><Elevation>100</Elevation><Site><Name>Test</Name></Site>
      <Channel code="HHZ" locationCode="00" startDate="2026-01-01T00:00:00Z">
        <Latitude>34</Latitude><Longitude>-118</Longitude><Elevation>100</Elevation><Depth>0</Depth>
        <Azimuth>0</Azimuth><Dip>-90</Dip><SampleRate>100</SampleRate>
        <Response><InstrumentSensitivity><Value>{sensitivity}</Value><Frequency>1</Frequency><InputUnits><Name>M/S</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits></InstrumentSensitivity></Response>
      </Channel>
    </Station>
  </Network>
</FDSNStationXML>"#
        )
    }

    fn snapshot(
        sensitivity: &str,
        network: &str,
        session: &str,
        url: &str,
        retrieved_utc: i64,
    ) -> Result<AdmittedStationXmlSnapshot, Box<dyn Error>> {
        let provenance = StationXmlSnapshotProvenance::new(
            ProviderId::new("metadata-provider")?,
            EndpointId::new("https://metadata.invalid")?,
            TransportSessionId::new(session)?,
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(retrieved_utc)?),
            url,
        )?;
        Ok(admit_stationxml(
            stationxml(sensitivity, network).as_bytes(),
            provenance,
            StationXmlLimits::default(),
        )?)
    }

    fn available(
        outcome: LiveStationXmlPinOutcome,
    ) -> Result<super::LiveStationXmlPin, Box<dyn Error>> {
        match outcome {
            LiveStationXmlPinOutcome::Available(pin) => Ok(pin),
            LiveStationXmlPinOutcome::Unavailable(unavailable) => {
                Err(format!("pin unexpectedly unavailable: {:?}", unavailable.reason).into())
            }
        }
    }

    #[test]
    fn restart_begins_unavailable_and_config_is_value_independent() -> Result<(), Box<dyn Error>> {
        let mut registry = LiveStationXmlRegistry::new(config(2)?);
        let summary = registry.summary(reading(1_000, 10)?)?;
        assert_eq!(summary.freshness, LiveStationXmlFreshness::Unavailable);
        assert!(summary.refresh_due);
        assert!(matches!(
            registry.pin(reading(1_000, 10)?)?,
            LiveStationXmlPinOutcome::Unavailable(unavailable)
                if unavailable.reason == LiveStationXmlPinUnavailableReason::NoActiveSnapshot
        ));
        Ok(())
    }

    #[test]
    fn initial_activation_and_identical_confirmation_do_not_reset_version()
    -> Result<(), Box<dyn Error>> {
        let mut registry = LiveStationXmlRegistry::new(config(2)?);
        let first_snapshot = snapshot("2", "XF", "metadata-session-1", URL, 1_000)?;
        let hash = first_snapshot.raw_sha256();
        let first =
            registry.apply_candidate(first_snapshot, reading(1_000, 10)?, reading(1_001, 11)?)?;
        assert!(matches!(
            first.transition,
            LiveStationXmlTransitionOutcome::Activated {
                cause: LiveStationXmlActivationCause::InitialCandidate
            }
        ));
        assert_eq!(first.active_version_after, Some(1));

        let confirmed = registry.apply_candidate(
            snapshot("2", "XF", "metadata-session-2", URL, 1_010)?,
            reading(1_010, 30)?,
            reading(1_011, 31)?,
        )?;
        assert_eq!(confirmed.active_version_before, Some(1));
        assert_eq!(confirmed.active_version_after, Some(1));
        assert!(matches!(
            confirmed.transition,
            LiveStationXmlTransitionOutcome::ContentConfirmed
        ));
        let pin = available(registry.pin(reading(1_012, 32)?)?)?;
        assert_eq!(pin.version(), 1);
        assert_eq!(pin.snapshot_sha256(), hash);
        assert_eq!(pin.summary().confirmation_transition_ordinal, 2);
        Ok(())
    }

    #[test]
    fn transition_json_reader_round_trips_and_rejects_claim_or_shape_tampering()
    -> Result<(), Box<dyn Error>> {
        let mut registry = LiveStationXmlRegistry::new(config(2)?);
        let transition = registry.apply_candidate(
            snapshot("2", "XF", "metadata-session-1", URL, 1_000)?,
            reading(1_000, 10)?,
            reading(1_001, 11)?,
        )?;
        let bytes = serde_json::to_vec(&transition)?;
        let decoded: super::LiveStationXmlTransition = serde_json::from_slice(&bytes)?;
        assert_eq!(decoded, transition);

        let mut claim_tamper: serde_json::Value = serde_json::from_slice(&bytes)?;
        claim_tamper["experimental"] = serde_json::Value::Bool(false);
        assert!(serde_json::from_value::<super::LiveStationXmlTransition>(claim_tamper).is_err());

        let mut unknown_field: serde_json::Value = serde_json::from_slice(&bytes)?;
        unknown_field
            .as_object_mut()
            .ok_or("transition fixture was not an object")?
            .insert("unexpected".to_owned(), serde_json::Value::Bool(true));
        assert!(serde_json::from_value::<super::LiveStationXmlTransition>(unknown_field).is_err());

        let mut invalid_shape: serde_json::Value = serde_json::from_slice(&bytes)?;
        invalid_shape["active_version_after"] = serde_json::json!(2);
        assert!(serde_json::from_value::<super::LiveStationXmlTransition>(invalid_shape).is_err());
        Ok(())
    }

    #[test]
    fn a_pin_keeps_old_content_across_atomic_changed_activation() -> Result<(), Box<dyn Error>> {
        let mut registry = LiveStationXmlRegistry::new(config(2)?);
        let first = snapshot("2", "XF", "metadata-session-1", URL, 1_000)?;
        let first_hash = first.raw_sha256();
        registry.apply_candidate(first, reading(1_000, 10)?, reading(1_001, 11)?)?;
        let old_pin = available(registry.pin(reading(1_002, 12)?)?)?;

        let second = snapshot("3", "XF", "metadata-session-2", URL, 1_010)?;
        let second_hash = second.raw_sha256();
        let changed = registry.apply_candidate(second, reading(1_010, 20)?, reading(1_011, 21)?)?;
        assert!(matches!(
            changed.transition,
            LiveStationXmlTransitionOutcome::Activated {
                cause: LiveStationXmlActivationCause::ChangedCandidate
            }
        ));
        let new_pin = available(registry.pin(reading(1_012, 22)?)?)?;
        assert_eq!(old_pin.version(), 1);
        assert_eq!(old_pin.snapshot_sha256(), first_hash);
        assert_eq!(new_pin.version(), 2);
        assert_eq!(new_pin.snapshot_sha256(), second_hash);
        assert_ne!(first_hash, second_hash);
        Ok(())
    }

    #[test]
    fn invalid_candidate_and_refresh_failure_retain_active_content() -> Result<(), Box<dyn Error>> {
        let mut registry = LiveStationXmlRegistry::new(config(2)?);
        let first = snapshot("2", "XF", "metadata-session-1", URL, 1_000)?;
        let first_hash = first.raw_sha256();
        registry.apply_candidate(first, reading(1_000, 10)?, reading(1_001, 11)?)?;

        let rejected = registry.apply_candidate(
            snapshot("3", "ZZ", "metadata-session-2", URL, 1_010)?,
            reading(1_010, 20)?,
            reading(1_011, 21)?,
        )?;
        assert!(matches!(
            rejected.transition,
            LiveStationXmlTransitionOutcome::CandidateRejected {
                category: LiveStationXmlFailureCategory::RequiredSourceMissing
            }
        ));
        registry.record_refresh_failure(
            LiveStationXmlFailureCategory::Transport,
            reading(1_012, 30)?,
        )?;
        let pin = available(registry.pin(reading(1_013, 31)?)?)?;
        assert_eq!(pin.version(), 1);
        assert_eq!(pin.snapshot_sha256(), first_hash);
        let summary = registry.summary(reading(1_013, 31)?)?;
        assert_eq!(summary.failed_attempts, 2);
        assert_eq!(summary.consecutive_failed_attempts, 2);
        assert_eq!(summary.retained_snapshot_count, 1);
        Ok(())
    }

    #[test]
    fn retrieval_clock_mismatch_out_of_order_and_stale_candidates_are_rejected()
    -> Result<(), Box<dyn Error>> {
        let mut registry = LiveStationXmlRegistry::new(config(3)?);
        let first = snapshot("2", "XF", "metadata-session-1", URL, 1_000)?;
        let first_hash = first.raw_sha256();
        registry.apply_candidate(first, reading(1_000, 10)?, reading(1_001, 11)?)?;

        let mismatch = registry.apply_candidate(
            snapshot("3", "XF", "metadata-session-2", URL, 1_010)?,
            reading(1_009, 19)?,
            reading(1_011, 20)?,
        )?;
        assert!(matches!(
            mismatch.transition,
            LiveStationXmlTransitionOutcome::CandidateRejected {
                category: LiveStationXmlFailureCategory::RetrievalClockMismatch
            }
        ));

        let out_of_order = registry.apply_candidate(
            snapshot("3", "XF", "metadata-session-3", URL, 1_012)?,
            reading(1_012, 19)?,
            reading(1_013, 21)?,
        )?;
        assert!(matches!(
            out_of_order.transition,
            LiveStationXmlTransitionOutcome::CandidateRejected {
                category: LiveStationXmlFailureCategory::OutOfOrderCandidate
            }
        ));

        let stale = registry.apply_candidate(
            snapshot("3", "XF", "metadata-session-4", URL, 1_020)?,
            reading(1_020, 30)?,
            reading(1_120, 130)?,
        )?;
        assert!(matches!(
            stale.transition,
            LiveStationXmlTransitionOutcome::CandidateRejected {
                category: LiveStationXmlFailureCategory::CandidateStaleAtActivation
            }
        ));
        let summary = registry.summary(reading(1_120, 130)?)?;
        assert_eq!(
            summary
                .active
                .as_ref()
                .map(|active| active.snapshot_sha256.clone()),
            Some(first_hash.to_hex())
        );
        assert_eq!(summary.retained_snapshot_count, 1);
        Ok(())
    }

    #[test]
    fn exact_stale_cutoff_stops_new_pins_but_not_existing_pins() -> Result<(), Box<dyn Error>> {
        let mut registry = LiveStationXmlRegistry::new(config(2)?);
        let first = snapshot("2", "XF", "metadata-session-1", URL, 1_000)?;
        let hash = first.raw_sha256();
        registry.apply_candidate(first, reading(1_000, 10)?, reading(1_001, 11)?)?;
        let existing = available(registry.pin(reading(1_002, 109)?)?)?;
        assert_eq!(existing.snapshot_sha256(), hash);
        let cutoff = registry.pin(reading(1_003, 110)?)?;
        assert!(matches!(
            cutoff,
            LiveStationXmlPinOutcome::Unavailable(unavailable)
                if unavailable.reason == LiveStationXmlPinUnavailableReason::Stale
        ));
        assert_eq!(existing.snapshot_sha256(), hash);
        let summary = registry.summary(reading(1_003, 110)?)?;
        assert_eq!(summary.freshness, LiveStationXmlFreshness::Stale);
        Ok(())
    }

    #[test]
    fn rollback_is_explicit_forward_only_and_does_not_freshen_target() -> Result<(), Box<dyn Error>>
    {
        let mut registry = LiveStationXmlRegistry::new(config(2)?);
        let first = snapshot("2", "XF", "metadata-session-1", URL, 1_000)?;
        let first_hash = first.raw_sha256();
        registry.apply_candidate(first, reading(1_000, 10)?, reading(1_001, 11)?)?;
        let second = snapshot("3", "XF", "metadata-session-2", URL, 1_010)?;
        registry.apply_candidate(second, reading(1_010, 20)?, reading(1_011, 21)?)?;

        let rollback = registry.rollback(
            2,
            first_hash,
            "candidate response regression",
            reading(1_021, 30)?,
        )?;
        assert_eq!(rollback.active_version_before, Some(2));
        assert_eq!(rollback.active_version_after, Some(3));
        assert!(matches!(
            rollback.transition,
            LiveStationXmlTransitionOutcome::RolledBack { .. }
        ));
        let pin = available(registry.pin(reading(1_022, 31)?)?)?;
        assert_eq!(pin.version(), 3);
        assert_eq!(pin.snapshot_sha256(), first_hash);
        assert_eq!(pin.summary().stale_at_monotonic.nanos(), 110);
        assert!(matches!(
            registry.pin(reading(1_100, 110)?)?,
            LiveStationXmlPinOutcome::Unavailable(unavailable)
                if unavailable.reason == LiveStationXmlPinUnavailableReason::Stale
        ));
        Ok(())
    }

    #[test]
    fn capacity_rejection_and_clock_regression_are_atomic() -> Result<(), Box<dyn Error>> {
        let mut registry = LiveStationXmlRegistry::new(config(1)?);
        let first = snapshot("2", "XF", "metadata-session-1", URL, 1_000)?;
        let first_hash = first.raw_sha256();
        registry.apply_candidate(first, reading(1_000, 10)?, reading(1_001, 11)?)?;
        let rejected = registry.apply_candidate(
            snapshot("3", "XF", "metadata-session-2", URL, 1_010)?,
            reading(1_010, 20)?,
            reading(1_011, 21)?,
        )?;
        assert!(matches!(
            rejected.transition,
            LiveStationXmlTransitionOutcome::CandidateRejected {
                category: LiveStationXmlFailureCategory::RetainedCapacity
            }
        ));
        let before = registry.summary(reading(1_011, 21)?)?;
        assert!(matches!(
            registry
                .record_refresh_failure(LiveStationXmlFailureCategory::Other, reading(1_009, 19)?),
            Err(LiveStationXmlRegistryError::ClockMovedBackwards { .. })
        ));
        let after = registry.summary(reading(1_011, 21)?)?;
        assert_eq!(before, after);
        let pin = available(registry.pin(reading(1_012, 21)?)?)?;
        assert_eq!(pin.snapshot_sha256(), first_hash);
        Ok(())
    }

    #[test]
    fn summaries_hash_url_reason_and_omit_document_bytes() -> Result<(), Box<dyn Error>> {
        let mut registry = LiveStationXmlRegistry::new(config(2)?);
        registry.apply_candidate(
            snapshot("9", "XF", "metadata-session-1", URL, 1_000)?,
            reading(1_000, 10)?,
            reading(1_001, 11)?,
        )?;
        let json = serde_json::to_string(&registry.summary(reading(1_002, 11)?)?)?;
        assert!(!json.contains(URL));
        assert!(!json.contains("FDSNStationXML"));
        assert!(!json.contains("registry-fixture"));
        assert!(json.contains("live_retrieval_implemented"));
        assert!(json.contains("warning_capability"));
        Ok(())
    }

    #[test]
    fn config_and_counter_edges_fail_closed() -> Result<(), Box<dyn Error>> {
        let provider = ProviderId::new("metadata-provider")?;
        let endpoint = EndpointId::new("https://metadata.invalid")?;
        let source = SourceIdentity::new(REQUIRED, REQUIRED)?;
        assert!(
            LiveStationXmlRegistryConfig::new(
                provider.clone(),
                endpoint.clone(),
                "http://metadata.invalid/query",
                vec![source.clone()],
                DurationNanos::from_nanos(20),
                DurationNanos::from_nanos(100),
                2,
                1_000,
            )
            .is_err()
        );
        assert!(
            LiveStationXmlRegistryConfig::new(
                provider,
                endpoint,
                URL,
                vec![source.clone(), source],
                DurationNanos::from_nanos(20),
                DurationNanos::from_nanos(10),
                2,
                1_000,
            )
            .is_err()
        );
        assert!(matches!(
            next_counter(u64::MAX, "test"),
            Err(LiveStationXmlRegistryError::CounterOverflow { .. })
        ));
        assert!(matches!(
            next_version(u64::MAX),
            Err(LiveStationXmlRegistryError::CounterOverflow { .. })
        ));
        assert!(matches!(
            checked_deadline(
                MonotonicTimestamp::from_nanos(u64::MAX),
                DurationNanos::from_nanos(1)
            ),
            Err(LiveStationXmlRegistryError::DeadlineOverflow)
        ));
        Ok(())
    }
}
