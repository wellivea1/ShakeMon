//! Bounded StationXML retrieval composition with durable, atomic visibility.
//!
//! This module binds the existing one-shot direct-HTTPS transport to one exact
//! live metadata profile. It enforces the caller-selected refresh interval,
//! validates response status and media policy, performs strict StationXML
//! admission, persists exact bytes and attempt evidence, and only then swaps a
//! proposed registry state into view. It does not select a polling default,
//! contact a provider on construction, restore freshness after restart, or
//! qualify metadata for warning use.

use eew_domain::{
    ContentHash, EndpointId, MonotonicTimestamp, ProviderId, ServerReceiptTimestamp,
    TransportSessionId,
};
use eew_ingest::{
    AdmittedStationXmlSnapshot, BoundedHttpBodyFraming, BoundedHttpsAttempt, BoundedHttpsClient,
    BoundedHttpsEvidence, BoundedHttpsFailure, BoundedHttpsFailureClass, BoundedHttpsLimits,
    BoundedHttpsPhaseTimings, BoundedHttpsRequest, BoundedHttpsResponse, StationXmlLimits,
    StationXmlSnapshotProvenance, admit_stationxml, validate_bounded_https_request,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::{
    Clock, ClockError, ClockReading, FilesystemStationXmlStore, LiveStationXmlFailureCategory,
    LiveStationXmlPinOutcome, LiveStationXmlRegistry, LiveStationXmlRegistryConfig,
    LiveStationXmlRegistryError, LiveStationXmlStateSummary, LiveStationXmlTransition,
    LiveStationXmlTransitionOutcome, StationXmlSnapshotReceipt, StationXmlStoreError,
    StationXmlTransitionReceipt,
};

/// Stable implementation identity for response/admission/storage composition.
pub const LIVE_STATIONXML_RETRIEVAL_ADAPTER_IDENTITY: &str =
    "eew-core/live-stationxml-retrieval-adapter/1";

/// Schema for one redacted, fixed-size retrieval-attempt record.
pub const LIVE_STATIONXML_RETRIEVAL_ATTEMPT_SCHEMA: &str = "eew.stationxml.retrieval-attempt/1";

/// Required FDSN StationXML success media type.
pub const LIVE_STATIONXML_MEDIA_TYPE: &str = "application/xml";

/// Required content-coding request and accepted identity response coding.
pub const LIVE_STATIONXML_ACCEPT_ENCODING: &str = "identity";

/// Compiled header-byte ceiling for this metadata adapter.
pub const MAX_LIVE_STATIONXML_RESPONSE_HEADER_BYTES: usize = 128 * 1024;

/// Compiled response-header field-count ceiling for this metadata adapter.
pub const MAX_LIVE_STATIONXML_RESPONSE_HEADER_FIELDS: usize = 512;

/// Compiled user-agent bound for one metadata retrieval profile.
pub const MAX_LIVE_STATIONXML_USER_AGENT_BYTES: usize = 512;

/// Compiled ceiling for a caller-selected connect or I/O stall timeout.
pub const MAX_LIVE_STATIONXML_STALL_TIMEOUT_NANOS: u64 = 60_000_000_000;

/// Compiled ceiling for one total retrieval deadline budget.
pub const MAX_LIVE_STATIONXML_TOTAL_TIMEOUT_NANOS: u64 = 300_000_000_000;

const RETRIEVAL_QUALIFICATION: &str = "component-only bounded metadata retrieval evidence; no provider, station inventory, operational freshness, scientific performance, latency performance, or warning capability is qualified";

/// Explicit resource and duration budgets used to build each one-shot request.
///
/// `request_timeout_nanos` and `total_timeout_nanos` are durations. The adapter
/// adds them to the transport's own monotonic reading for each attempt, rather
/// than reusing stale absolute deadlines from an earlier request.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveStationXmlRetrievalLimits {
    pub maximum_header_bytes: usize,
    pub maximum_header_fields: usize,
    pub connect_timeout_nanos: u64,
    pub read_write_timeout_nanos: u64,
    pub request_timeout_nanos: u64,
    pub total_timeout_nanos: u64,
}

/// Whether an executor is the production bounded client or a local fixture.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveStationXmlTransportKind {
    /// The accepted direct TLS one-shot client; a call may reach the configured host.
    BoundedDirectHttps,
    /// Deterministic injected evidence; the adapter itself performs no network I/O.
    InjectedLocalFixture,
}

/// Execution seam used by deterministic local fixtures and the bounded client.
pub trait LiveStationXmlAttemptTransport {
    /// Declares whether the executor can perform real direct HTTPS I/O.
    fn transport_kind(&self) -> LiveStationXmlTransportKind;

    /// Reads the executor's transport-monotonic domain for absolute deadlines.
    fn transport_monotonic_nanos(&self) -> u64;

    /// Executes exactly the request built and validated by the adapter.
    fn execute(&mut self, request: &BoundedHttpsRequest) -> BoundedHttpsAttempt;
}

impl LiveStationXmlAttemptTransport for BoundedHttpsClient {
    fn transport_kind(&self) -> LiveStationXmlTransportKind {
        LiveStationXmlTransportKind::BoundedDirectHttps
    }

    fn transport_monotonic_nanos(&self) -> u64 {
        self.monotonic_ns()
    }

    fn execute(&mut self, request: &BoundedHttpsRequest) -> BoundedHttpsAttempt {
        BoundedHttpsClient::execute(self, request)
    }
}

/// Exact request/profile binding without an implicit refresh or timeout default.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LiveStationXmlRetrievalProfile {
    provider: ProviderId,
    endpoint: EndpointId,
    source_url: String,
    host: String,
    request_target: String,
    user_agent: String,
    limits: LiveStationXmlRetrievalLimits,
    stationxml_limits: StationXmlLimits,
    maximum_body_bytes: usize,
    registry_identity_sha256: String,
    profile_identity_sha256: String,
    repeated_utf8_charset: bool,
    admission_profile: eew_ingest::StationXmlAdmissionProfile,
}

impl LiveStationXmlRetrievalProfile {
    /// Validates an exact HTTPS origin-form request against one registry profile.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        registry: &LiveStationXmlRegistryConfig,
        host: impl Into<String>,
        request_target: impl Into<String>,
        user_agent: impl Into<String>,
        limits: LiveStationXmlRetrievalLimits,
        stationxml_limits: StationXmlLimits,
    ) -> Result<Self, LiveStationXmlRefreshError> {
        let host = host.into();
        let request_target = request_target.into();
        let user_agent = user_agent.into();
        validate_retrieval_limits(limits)?;
        if !valid_dns_host(&host) {
            return Err(LiveStationXmlRefreshError::InvalidProfile {
                field: "host",
                reason: "must be one bounded ASCII DNS hostname without a port",
            });
        }
        if request_target.len() > 2_048
            || !request_target.starts_with('/')
            || request_target.contains('#')
            || !request_target.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return Err(LiveStationXmlRefreshError::InvalidProfile {
                field: "request_target",
                reason: "must be a bounded printable-ASCII origin-form target without a fragment",
            });
        }
        if user_agent.is_empty()
            || user_agent.len() > MAX_LIVE_STATIONXML_USER_AGENT_BYTES
            || !user_agent.is_ascii()
            || user_agent.bytes().any(|byte| byte < b' ' || byte == 0x7f)
        {
            return Err(LiveStationXmlRefreshError::InvalidProfile {
                field: "user_agent",
                reason: "must be bounded safe ASCII HTTP header text",
            });
        }
        let exact_url = format!("https://{host}{request_target}");
        if exact_url != registry.source_url() {
            return Err(LiveStationXmlRefreshError::InvalidProfile {
                field: "request_identity",
                reason: "HTTPS host and target must equal the registry source URL exactly",
            });
        }
        let stationxml_maximum = stationxml_limits.config().max_document_bytes;
        if stationxml_maximum != registry.maximum_snapshot_bytes() {
            return Err(LiveStationXmlRefreshError::InvalidProfile {
                field: "maximum_body_bytes",
                reason: "HTTPS, StationXML admission, and registry byte bounds must be identical",
            });
        }
        let registry_identity_sha256 = registry_profile_identity(registry)?;
        let mut profile = Self {
            provider: registry.provider().clone(),
            endpoint: registry.endpoint().clone(),
            source_url: registry.source_url().to_owned(),
            host,
            request_target,
            user_agent,
            limits,
            stationxml_limits,
            maximum_body_bytes: stationxml_maximum,
            registry_identity_sha256,
            profile_identity_sha256: String::new(),
            repeated_utf8_charset: false,
            admission_profile: eew_ingest::StationXmlAdmissionProfile::LegacyV2,
        };
        let probe = profile.request_at(0)?;
        validate_bounded_https_request(&probe).map_err(|_| {
            LiveStationXmlRefreshError::InvalidProfile {
                field: "request",
                reason: "exact bounded HTTPS request failed transport validation",
            }
        })?;
        profile.profile_identity_sha256 = profile_identity(&profile)?;
        Ok(profile)
    }

    /// Opts a development profile into the observed EPOS-France duplicate-UTF-8
    /// header convention. Every charset must still be exactly UTF-8; conflicting
    /// or unknown parameters remain rejected. The distinct policy is hash-bound;
    /// legacy profiles keep their original strict behavior and identities.
    pub fn with_repeated_utf8_charset(mut self) -> Result<Self, LiveStationXmlRefreshError> {
        self.repeated_utf8_charset = true;
        self.profile_identity_sha256 = profile_identity(&self)?;
        Ok(self)
    }

    /// Binds one explicit parser generation into request/profile provenance.
    pub fn with_admission_profile(
        mut self,
        profile: eew_ingest::StationXmlAdmissionProfile,
    ) -> Result<Self, LiveStationXmlRefreshError> {
        self.admission_profile = profile;
        self.profile_identity_sha256 = profile_identity(&self)?;
        Ok(self)
    }

    /// Exact hostname sent in the Host header and used for TLS identity.
    #[must_use]
    pub fn host(&self) -> &str {
        &self.host
    }

    /// Exact metadata provider identity bound into admitted provenance.
    #[must_use]
    pub const fn provider(&self) -> &ProviderId {
        &self.provider
    }

    /// Exact metadata endpoint identity bound into admitted provenance.
    #[must_use]
    pub const fn endpoint(&self) -> &EndpointId {
        &self.endpoint
    }

    /// Exact source URL shared by request evidence and snapshot provenance.
    #[must_use]
    pub fn source_url(&self) -> &str {
        &self.source_url
    }

    /// Exact origin-form target sent on the wire.
    #[must_use]
    pub fn request_target(&self) -> &str {
        &self.request_target
    }

    /// Exact caller-selected user agent.
    #[must_use]
    pub fn user_agent(&self) -> &str {
        &self.user_agent
    }

    /// Explicit resource and duration budgets.
    #[must_use]
    pub const fn limits(&self) -> LiveStationXmlRetrievalLimits {
        self.limits
    }

    /// Strict StationXML admission limits bound to the response byte ceiling.
    #[must_use]
    pub const fn stationxml_limits(&self) -> StationXmlLimits {
        self.stationxml_limits
    }

    /// Stable hash of the exact fixed profile, excluding per-attempt deadlines.
    #[must_use]
    pub fn profile_identity_sha256(&self) -> &str {
        &self.profile_identity_sha256
    }

    /// Stable hash of provider, endpoint, URL, required sources, scheduling,
    /// and registry capacity bounds.
    #[must_use]
    pub fn registry_identity_sha256(&self) -> &str {
        &self.registry_identity_sha256
    }

    fn request_at(
        &self,
        transport_started_monotonic_nanos: u64,
    ) -> Result<BoundedHttpsRequest, LiveStationXmlRefreshError> {
        let request_deadline_ns = transport_started_monotonic_nanos
            .checked_add(self.limits.request_timeout_nanos)
            .ok_or(LiveStationXmlRefreshError::TransportDeadlineOverflow)?;
        let total_deadline_ns = transport_started_monotonic_nanos
            .checked_add(self.limits.total_timeout_nanos)
            .ok_or(LiveStationXmlRefreshError::TransportDeadlineOverflow)?;
        let request = BoundedHttpsRequest {
            host: self.host.clone(),
            url: format!("https://{}{}", self.host, self.request_target),
            request_target: self.request_target.clone(),
            user_agent: self.user_agent.clone(),
            accept: LIVE_STATIONXML_MEDIA_TYPE.to_owned(),
            accept_encoding: LIVE_STATIONXML_ACCEPT_ENCODING.to_owned(),
            limits: BoundedHttpsLimits {
                maximum_header_bytes: self.limits.maximum_header_bytes,
                maximum_header_fields: self.limits.maximum_header_fields,
                maximum_body_bytes: self.maximum_body_bytes,
                connect_timeout_ns: self.limits.connect_timeout_nanos,
                read_write_timeout_ns: self.limits.read_write_timeout_nanos,
                request_deadline_ns,
                total_deadline_ns,
            },
        };
        validate_bounded_https_request(&request).map_err(|_| {
            LiveStationXmlRefreshError::InvalidProfile {
                field: "request",
                reason: "per-attempt bounded HTTPS request failed transport validation",
            }
        })?;
        Ok(request)
    }
}

/// Redacted transport evidence. Raw host, URL, headers, cookies, and ETag are absent.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LiveStationXmlTransportEvidenceSummary {
    pub requested_host_sha256: String,
    pub requested_url_sha256: String,
    pub resolved_address_count: usize,
    pub selected_address_is_first: bool,
    pub connected_peer_matches_selected: bool,
    pub dns_queries: u8,
    pub address_attempts: u8,
    pub connections_opened: u8,
    pub tls_protocol: Option<String>,
    pub tls_cipher_suite_sha256: Option<String>,
    pub alpn_http_1_1: bool,
    pub peer_certificate_sha256: Option<String>,
    pub redirects_followed: u8,
    pub retries: u8,
    pub proxy_used: bool,
    pub plaintext_fallback: bool,
    pub connection_reused: bool,
    pub http_bytes_received: u64,
    pub phases: BoundedHttpsPhaseTimings,
}

/// Stable typed transport failure evidence without diagnostic free text.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LiveStationXmlTransportFailureSummary {
    pub stage: String,
    pub category: String,
    pub class: BoundedHttpsFailureClass,
}

/// Redacted bounded response evidence. Header values are represented by hashes.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LiveStationXmlResponseEvidenceSummary {
    pub status: u16,
    pub http_1_1: bool,
    pub framing: BoundedHttpBodyFraming,
    pub entity_tag_present: bool,
    pub entity_tag_weak: bool,
    /// Hash of the opaque ETag header representation, never a content digest.
    pub entity_tag_header_sha256: Option<String>,
    pub media_type_header_sha256: Option<String>,
    pub stationxml_media_type_accepted: bool,
    pub content_encoding_header_sha256: Option<String>,
    pub identity_content_encoding: bool,
    pub location_header_present: bool,
    pub authentication_challenge_present: bool,
    pub set_cookie_present: bool,
    pub set_cookie_count: usize,
    pub upgrade_present: bool,
    pub declared_content_length: Option<u64>,
    pub header_bytes: usize,
    pub header_fields: usize,
    pub body_bytes: u64,
    /// Exact body SHA-256 when the body stayed within the configured bound.
    pub body_sha256: Option<String>,
}

/// Adapter stage reached by one executed retrieval attempt.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveStationXmlRetrievalAdapterOutcome {
    TransportRejected,
    HttpRejected,
    MediaTypeRejected,
    DocumentBoundsRejected,
    StationXmlAdmissionRejected,
    SnapshotStorageRejected,
    RegistryProcessed,
}

/// One fixed-size attempt record embedded atomically beside its registry transition.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LiveStationXmlRetrievalAttemptEvidence {
    pub schema_version: String,
    pub adapter_identity: String,
    pub profile_identity_sha256: String,
    pub request_identity_sha256: String,
    pub transition_ordinal: u64,
    pub retrieval_session_id: String,
    pub transport_kind: LiveStationXmlTransportKind,
    pub transport_started_monotonic_nanos: u64,
    pub request_deadline_monotonic_nanos: u64,
    pub total_deadline_monotonic_nanos: u64,
    pub maximum_header_bytes: usize,
    pub maximum_header_fields: usize,
    pub maximum_body_bytes: usize,
    pub started_utc: ServerReceiptTimestamp,
    pub started_monotonic: MonotonicTimestamp,
    pub retrieved_utc: ServerReceiptTimestamp,
    pub retrieved_monotonic: MonotonicTimestamp,
    pub observed_utc: ServerReceiptTimestamp,
    pub observed_monotonic: MonotonicTimestamp,
    pub transport: LiveStationXmlTransportEvidenceSummary,
    pub transport_failure: Option<LiveStationXmlTransportFailureSummary>,
    pub response: Option<LiveStationXmlResponseEvidenceSummary>,
    pub adapter_outcome: LiveStationXmlRetrievalAdapterOutcome,
    pub admitted_snapshot_sha256: Option<String>,
    pub experimental: bool,
    pub provider_qualified: bool,
    pub warning_capability: bool,
    pub qualification: String,
}

impl LiveStationXmlRetrievalAttemptEvidence {
    /// Strictly checks schema, hashes, clock order, and transition consistency.
    pub fn validate_against_transition(
        &self,
        transition: &LiveStationXmlTransition,
    ) -> Result<(), LiveStationXmlRefreshError> {
        if self.schema_version != LIVE_STATIONXML_RETRIEVAL_ATTEMPT_SCHEMA
            || self.adapter_identity != LIVE_STATIONXML_RETRIEVAL_ADAPTER_IDENTITY
            || !self.experimental
            || self.provider_qualified
            || self.warning_capability
            || self.qualification != RETRIEVAL_QUALIFICATION
        {
            return Err(LiveStationXmlRefreshError::AttemptEvidence {
                reason: "schema, identity, or claim-limit fields are inconsistent",
            });
        }
        for value in [
            Some(self.profile_identity_sha256.as_str()),
            Some(self.request_identity_sha256.as_str()),
            Some(self.transport.requested_host_sha256.as_str()),
            Some(self.transport.requested_url_sha256.as_str()),
            self.transport.tls_cipher_suite_sha256.as_deref(),
            self.transport.peer_certificate_sha256.as_deref(),
            self.response
                .as_ref()
                .and_then(|response| response.entity_tag_header_sha256.as_deref()),
            self.response
                .as_ref()
                .and_then(|response| response.media_type_header_sha256.as_deref()),
            self.response
                .as_ref()
                .and_then(|response| response.content_encoding_header_sha256.as_deref()),
            self.response
                .as_ref()
                .and_then(|response| response.body_sha256.as_deref()),
            self.admitted_snapshot_sha256.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            validate_sha256(value)?;
        }
        TransportSessionId::new(self.retrieval_session_id.clone()).map_err(|_| {
            LiveStationXmlRefreshError::AttemptEvidence {
                reason: "retrieval session identity is invalid",
            }
        })?;
        if self.transition_ordinal != transition.transition_ordinal
            || self.observed_utc != transition.observed_utc
            || self.observed_monotonic != transition.observed_monotonic
            || self.started_monotonic > self.retrieved_monotonic
            || self.retrieved_monotonic > self.observed_monotonic
            || self.request_deadline_monotonic_nanos <= self.transport_started_monotonic_nanos
            || self.total_deadline_monotonic_nanos < self.request_deadline_monotonic_nanos
            || self.maximum_header_bytes == 0
            || self.maximum_header_fields == 0
            || self.maximum_body_bytes == 0
        {
            return Err(LiveStationXmlRefreshError::AttemptEvidence {
                reason: "attempt ordinal, clock order, deadline, or bound fields are inconsistent",
            });
        }
        validate_transport_summary(&self.transport)?;
        if let Some(response) = &self.response {
            validate_response_summary(response, self.maximum_body_bytes)?;
        }
        if let Some(failure) = &self.transport_failure
            && (!safe_identifier(&failure.stage) || !safe_identifier(&failure.category))
        {
            return Err(LiveStationXmlRefreshError::AttemptEvidence {
                reason: "transport failure stage or category is invalid",
            });
        }
        validate_outcome_transition(self, transition)
    }
}

/// Completed refresh composition and durable receipts.
#[derive(Debug)]
pub struct LiveStationXmlRefreshResult {
    pub attempt: LiveStationXmlRetrievalAttemptEvidence,
    pub transition: LiveStationXmlTransition,
    pub snapshot_receipt: Option<StationXmlSnapshotReceipt>,
    pub transition_receipt: StationXmlTransitionReceipt,
    /// Detailed local diagnostic when snapshot persistence failed but the
    /// failure attempt and failure transition were themselves recorded.
    pub snapshot_storage_diagnostic: Option<String>,
}

/// Owns one live registry and its exact durable evidence chain.
#[derive(Debug)]
pub struct LiveStationXmlRefreshController {
    profile: LiveStationXmlRetrievalProfile,
    registry_session: TransportSessionId,
    store: FilesystemStationXmlStore,
    registry: LiveStationXmlRegistry,
    last_transport_attempt_monotonic: Option<MonotonicTimestamp>,
}

impl LiveStationXmlRefreshController {
    /// Creates an unavailable-on-restart controller without executing transport.
    pub fn new(
        registry_config: LiveStationXmlRegistryConfig,
        profile: LiveStationXmlRetrievalProfile,
        registry_session: TransportSessionId,
        store: FilesystemStationXmlStore,
    ) -> Result<Self, LiveStationXmlRefreshError> {
        if profile.stationxml_limits() != store.limits().stationxml() {
            return Err(LiveStationXmlRefreshError::InvalidProfile {
                field: "store_stationxml_limits",
                reason: "store read-back and retrieval admission limits must be identical",
            });
        }
        if profile.maximum_body_bytes != registry_config.maximum_snapshot_bytes() {
            return Err(LiveStationXmlRefreshError::InvalidProfile {
                field: "registry_snapshot_limit",
                reason: "retrieval and registry document bounds must be identical",
            });
        }
        if store.limits().maximum_snapshots() < registry_config.maximum_retained_snapshots() {
            return Err(LiveStationXmlRefreshError::InvalidProfile {
                field: "store_snapshot_capacity",
                reason: "durable snapshot capacity must cover the in-memory retained capacity",
            });
        }
        let expected_profile = profile_identity_against_registry(&profile, &registry_config)?;
        if expected_profile != profile.profile_identity_sha256 {
            return Err(LiveStationXmlRefreshError::InvalidProfile {
                field: "profile_identity",
                reason: "retrieval profile was built for a different registry identity",
            });
        }
        Ok(Self {
            profile,
            registry_session,
            store,
            registry: LiveStationXmlRegistry::new(registry_config),
            last_transport_attempt_monotonic: None,
        })
    }

    /// Exact immutable retrieval profile.
    #[must_use]
    pub const fn profile(&self) -> &LiveStationXmlRetrievalProfile {
        &self.profile
    }

    /// Read-only local evidence store handle.
    #[must_use]
    pub const fn store(&self) -> &FilesystemStationXmlStore {
        &self.store
    }

    /// An immutable-content view of the last durably committed registry state.
    /// A separate pin owner can keep issuing fresh pins while this controller
    /// performs blocking retrieval. Snapshot content is shared through Arc.
    #[must_use]
    pub fn pinning_view(&self) -> LiveStationXmlRegistry {
        self.registry.clone()
    }

    /// Fixed-size registry state at an injected observation boundary.
    pub fn summary(
        &self,
        observed: ClockReading,
    ) -> Result<LiveStationXmlStateSummary, LiveStationXmlRefreshError> {
        Ok(self.registry.summary(observed)?)
    }

    /// Pins the active content only after its snapshot and transition were durable.
    pub fn pin(
        &mut self,
        observed: ClockReading,
    ) -> Result<LiveStationXmlPinOutcome, LiveStationXmlRefreshError> {
        Ok(self.registry.pin(observed)?)
    }

    /// Executes and records one due refresh attempt.
    ///
    /// Expected transport, HTTP, media, admission, registry-selection, and
    /// snapshot-storage failures are returned as durable failed transitions.
    /// An `Err` means the adapter could not safely execute or durably record the
    /// attempt, and the visible registry state was not replaced.
    pub fn refresh<T: LiveStationXmlAttemptTransport, C: Clock>(
        &mut self,
        transport: &mut T,
        clock: &C,
        retrieval_session: TransportSessionId,
    ) -> Result<LiveStationXmlRefreshResult, LiveStationXmlRefreshError> {
        let started = clock.now()?;
        self.ensure_refresh_due(started)?;
        let transport_started = transport.transport_monotonic_nanos();
        let request = self.profile.request_at(transport_started)?;
        let transport_kind = transport.transport_kind();
        self.last_transport_attempt_monotonic = Some(started.monotonic);
        let raw_attempt = transport.execute(&request);
        let retrieved = clock.now()?;
        if retrieved.monotonic < started.monotonic {
            return Err(LiveStationXmlRefreshError::AttemptClockRegression);
        }
        self.last_transport_attempt_monotonic = Some(retrieved.monotonic);
        let classified = classify_attempt(
            &self.profile,
            &request,
            retrieval_session.clone(),
            retrieved,
            raw_attempt,
        );

        match classified.disposition {
            ClassifiedDisposition::Failure { category, outcome } => {
                let observed = clock.now()?;
                ensure_observation_order(retrieved, observed)?;
                let mut proposed = self.registry.clone();
                let transition = proposed.record_refresh_failure(category, observed)?;
                let attempt = build_attempt_evidence(
                    &self.profile,
                    &request,
                    transport_kind,
                    transport_started,
                    retrieval_session,
                    started,
                    retrieved,
                    observed,
                    classified.transport,
                    classified.transport_failure,
                    classified.response,
                    outcome,
                    None,
                    &transition,
                )?;
                let transition_receipt = self.store.persist_retrieval_transition(
                    &self.registry_session,
                    &attempt,
                    &transition,
                )?;
                self.registry = proposed;
                Ok(LiveStationXmlRefreshResult {
                    attempt,
                    transition,
                    snapshot_receipt: None,
                    transition_receipt,
                    snapshot_storage_diagnostic: None,
                })
            }
            ClassifiedDisposition::Candidate(candidate) => {
                let admitted_hash = candidate.raw_sha256().to_hex();
                match self.store.ensure_snapshot_content(&candidate) {
                    Ok(snapshot_receipt) => {
                        let observed = clock.now()?;
                        ensure_observation_order(retrieved, observed)?;
                        let mut proposed = self.registry.clone();
                        let transition =
                            proposed.apply_candidate(*candidate, retrieved, observed)?;
                        let attempt = build_attempt_evidence(
                            &self.profile,
                            &request,
                            transport_kind,
                            transport_started,
                            retrieval_session,
                            started,
                            retrieved,
                            observed,
                            classified.transport,
                            classified.transport_failure,
                            classified.response,
                            LiveStationXmlRetrievalAdapterOutcome::RegistryProcessed,
                            Some(admitted_hash),
                            &transition,
                        )?;
                        let transition_receipt = self.store.persist_retrieval_transition(
                            &self.registry_session,
                            &attempt,
                            &transition,
                        )?;
                        self.registry = proposed;
                        Ok(LiveStationXmlRefreshResult {
                            attempt,
                            transition,
                            snapshot_receipt: Some(snapshot_receipt),
                            transition_receipt,
                            snapshot_storage_diagnostic: None,
                        })
                    }
                    Err(storage_error) => {
                        let observed = clock.now()?;
                        ensure_observation_order(retrieved, observed)?;
                        let mut proposed = self.registry.clone();
                        let transition = proposed.record_refresh_failure(
                            LiveStationXmlFailureCategory::Storage,
                            observed,
                        )?;
                        let attempt = build_attempt_evidence(
                            &self.profile,
                            &request,
                            transport_kind,
                            transport_started,
                            retrieval_session,
                            started,
                            retrieved,
                            observed,
                            classified.transport,
                            classified.transport_failure,
                            classified.response,
                            LiveStationXmlRetrievalAdapterOutcome::SnapshotStorageRejected,
                            Some(admitted_hash),
                            &transition,
                        )?;
                        let transition_receipt = self.store.persist_retrieval_transition(
                            &self.registry_session,
                            &attempt,
                            &transition,
                        )?;
                        self.registry = proposed;
                        Ok(LiveStationXmlRefreshResult {
                            attempt,
                            transition,
                            snapshot_receipt: None,
                            transition_receipt,
                            snapshot_storage_diagnostic: Some(storage_error.to_string()),
                        })
                    }
                }
            }
        }
    }

    /// Persists an explicit forward-only rollback before exposing it in memory.
    pub fn rollback(
        &mut self,
        expected_active_version: u64,
        target_snapshot_sha256: ContentHash,
        operator_reason: &str,
        observed: ClockReading,
    ) -> Result<(LiveStationXmlTransition, StationXmlTransitionReceipt), LiveStationXmlRefreshError>
    {
        let mut proposed = self.registry.clone();
        let transition = proposed.rollback(
            expected_active_version,
            target_snapshot_sha256,
            operator_reason,
            observed,
        )?;
        let receipt = self
            .store
            .persist_transition(&self.registry_session, &transition)?;
        self.registry = proposed;
        Ok((transition, receipt))
    }

    fn ensure_refresh_due(&self, started: ClockReading) -> Result<(), LiveStationXmlRefreshError> {
        let state = self.registry.summary(started)?;
        if !state.refresh_due {
            return Err(LiveStationXmlRefreshError::RefreshNotDue);
        }
        if let Some(last) = self.last_transport_attempt_monotonic {
            if started.monotonic < last {
                return Err(LiveStationXmlRefreshError::AttemptClockRegression);
            }
            let elapsed = started.monotonic.duration_since(last)?.nanos();
            if elapsed < self.registry.config().refresh_interval().nanos() {
                return Err(LiveStationXmlRefreshError::RefreshNotDue);
            }
        }
        Ok(())
    }
}

/// Configuration, clock, registry, or durable evidence failure.
#[derive(Debug, Error)]
pub enum LiveStationXmlRefreshError {
    #[error("invalid live StationXML retrieval profile field `{field}`: {reason}")]
    InvalidProfile {
        field: &'static str,
        reason: &'static str,
    },
    #[error("live StationXML refresh is not yet due under the configured interval")]
    RefreshNotDue,
    #[error("live StationXML attempt clock regressed")]
    AttemptClockRegression,
    #[error("live StationXML transport deadline arithmetic overflowed")]
    TransportDeadlineOverflow,
    #[error("invalid live StationXML retrieval-attempt evidence: {reason}")]
    AttemptEvidence { reason: &'static str },
    #[error(transparent)]
    Clock(#[from] ClockError),
    #[error(transparent)]
    Registry(#[from] LiveStationXmlRegistryError),
    #[error(transparent)]
    Store(#[from] StationXmlStoreError),
    #[error(transparent)]
    Domain(#[from] eew_domain::DomainError),
}

struct ClassifiedAttempt {
    transport: LiveStationXmlTransportEvidenceSummary,
    transport_failure: Option<LiveStationXmlTransportFailureSummary>,
    response: Option<LiveStationXmlResponseEvidenceSummary>,
    disposition: ClassifiedDisposition,
}

enum ClassifiedDisposition {
    Failure {
        category: LiveStationXmlFailureCategory,
        outcome: LiveStationXmlRetrievalAdapterOutcome,
    },
    Candidate(Box<AdmittedStationXmlSnapshot>),
}

fn classify_attempt(
    profile: &LiveStationXmlRetrievalProfile,
    request: &BoundedHttpsRequest,
    retrieval_session: TransportSessionId,
    retrieved: ClockReading,
    attempt: BoundedHttpsAttempt,
) -> ClassifiedAttempt {
    let transport = summarize_transport(&attempt.evidence);
    if let Err(failure) = attempt.evidence.validate(request) {
        return ClassifiedAttempt {
            transport,
            transport_failure: Some(summarize_transport_failure(&failure)),
            response: attempt.result.as_ref().ok().map(|response| {
                summarize_response(
                    response,
                    profile.maximum_body_bytes,
                    profile.repeated_utf8_charset,
                )
            }),
            disposition: ClassifiedDisposition::Failure {
                category: LiveStationXmlFailureCategory::Transport,
                outcome: LiveStationXmlRetrievalAdapterOutcome::TransportRejected,
            },
        };
    }
    match attempt.result {
        Err(failure) => ClassifiedAttempt {
            transport,
            transport_failure: Some(summarize_transport_failure(&failure)),
            response: None,
            disposition: ClassifiedDisposition::Failure {
                category: LiveStationXmlFailureCategory::Transport,
                outcome: LiveStationXmlRetrievalAdapterOutcome::TransportRejected,
            },
        },
        Ok(response) => {
            let response_summary = summarize_response(
                &response,
                profile.maximum_body_bytes,
                profile.repeated_utf8_charset,
            );
            if !complete_response_transport(&attempt.evidence, &response) {
                return ClassifiedAttempt {
                    transport,
                    transport_failure: Some(LiveStationXmlTransportFailureSummary {
                        stage: "evidence".to_owned(),
                        category: "incomplete_success_evidence".to_owned(),
                        class: BoundedHttpsFailureClass::Local,
                    }),
                    response: Some(response_summary),
                    disposition: ClassifiedDisposition::Failure {
                        category: LiveStationXmlFailureCategory::Transport,
                        outcome: LiveStationXmlRetrievalAdapterOutcome::TransportRejected,
                    },
                };
            }
            if response.body.len() > profile.maximum_body_bytes {
                return ClassifiedAttempt {
                    transport,
                    transport_failure: None,
                    response: Some(response_summary),
                    disposition: ClassifiedDisposition::Failure {
                        category: LiveStationXmlFailureCategory::DocumentBounds,
                        outcome: LiveStationXmlRetrievalAdapterOutcome::DocumentBoundsRejected,
                    },
                };
            }
            if response.status != 200
                || response.http_version != "HTTP/1.1"
                || response.location_header_present
                || response.authentication_challenge_present
                || response.set_cookie_present
                || !response.set_cookie_names.is_empty()
                || response.upgrade_present
                || !identity_content_encoding(response.content_encoding.as_deref())
                || response.header_bytes > request.limits.maximum_header_bytes
                || response.header_fields > request.limits.maximum_header_fields
                || response
                    .declared_content_length
                    .is_some_and(|length| length != response.body.len() as u64)
            {
                return ClassifiedAttempt {
                    transport,
                    transport_failure: None,
                    response: Some(response_summary),
                    disposition: ClassifiedDisposition::Failure {
                        category: LiveStationXmlFailureCategory::Http,
                        outcome: LiveStationXmlRetrievalAdapterOutcome::HttpRejected,
                    },
                };
            }
            if !stationxml_media_type(
                response.media_type.as_deref(),
                profile.repeated_utf8_charset,
            ) {
                return ClassifiedAttempt {
                    transport,
                    transport_failure: None,
                    response: Some(response_summary),
                    disposition: ClassifiedDisposition::Failure {
                        category: LiveStationXmlFailureCategory::MediaType,
                        outcome: LiveStationXmlRetrievalAdapterOutcome::MediaTypeRejected,
                    },
                };
            }
            let provenance = match StationXmlSnapshotProvenance::new(
                profile.provider.clone(),
                profile.endpoint.clone(),
                retrieval_session,
                retrieved.utc,
                request.url.clone(),
            ) {
                Ok(provenance) => provenance.with_admission_profile(profile.admission_profile),
                Err(_) => {
                    return ClassifiedAttempt {
                        transport,
                        transport_failure: None,
                        response: Some(response_summary),
                        disposition: ClassifiedDisposition::Failure {
                            category: LiveStationXmlFailureCategory::StationXmlAdmission,
                            outcome:
                                LiveStationXmlRetrievalAdapterOutcome::StationXmlAdmissionRejected,
                        },
                    };
                }
            };
            match admit_stationxml(&response.body, provenance, profile.stationxml_limits) {
                Ok(candidate) => ClassifiedAttempt {
                    transport,
                    transport_failure: None,
                    response: Some(response_summary),
                    disposition: ClassifiedDisposition::Candidate(Box::new(candidate)),
                },
                Err(_) => ClassifiedAttempt {
                    transport,
                    transport_failure: None,
                    response: Some(response_summary),
                    disposition: ClassifiedDisposition::Failure {
                        category: LiveStationXmlFailureCategory::StationXmlAdmission,
                        outcome: LiveStationXmlRetrievalAdapterOutcome::StationXmlAdmissionRejected,
                    },
                },
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_attempt_evidence(
    profile: &LiveStationXmlRetrievalProfile,
    request: &BoundedHttpsRequest,
    transport_kind: LiveStationXmlTransportKind,
    transport_started: u64,
    retrieval_session: TransportSessionId,
    started: ClockReading,
    retrieved: ClockReading,
    observed: ClockReading,
    transport: LiveStationXmlTransportEvidenceSummary,
    transport_failure: Option<LiveStationXmlTransportFailureSummary>,
    response: Option<LiveStationXmlResponseEvidenceSummary>,
    adapter_outcome: LiveStationXmlRetrievalAdapterOutcome,
    admitted_snapshot_sha256: Option<String>,
    transition: &LiveStationXmlTransition,
) -> Result<LiveStationXmlRetrievalAttemptEvidence, LiveStationXmlRefreshError> {
    let attempt = LiveStationXmlRetrievalAttemptEvidence {
        schema_version: LIVE_STATIONXML_RETRIEVAL_ATTEMPT_SCHEMA.to_owned(),
        adapter_identity: LIVE_STATIONXML_RETRIEVAL_ADAPTER_IDENTITY.to_owned(),
        profile_identity_sha256: profile.profile_identity_sha256.clone(),
        request_identity_sha256: request_identity(request)?,
        transition_ordinal: transition.transition_ordinal,
        retrieval_session_id: retrieval_session.as_str().to_owned(),
        transport_kind,
        transport_started_monotonic_nanos: transport_started,
        request_deadline_monotonic_nanos: request.limits.request_deadline_ns,
        total_deadline_monotonic_nanos: request.limits.total_deadline_ns,
        maximum_header_bytes: request.limits.maximum_header_bytes,
        maximum_header_fields: request.limits.maximum_header_fields,
        maximum_body_bytes: request.limits.maximum_body_bytes,
        started_utc: started.utc,
        started_monotonic: started.monotonic,
        retrieved_utc: retrieved.utc,
        retrieved_monotonic: retrieved.monotonic,
        observed_utc: observed.utc,
        observed_monotonic: observed.monotonic,
        transport,
        transport_failure,
        response,
        adapter_outcome,
        admitted_snapshot_sha256,
        experimental: true,
        provider_qualified: false,
        warning_capability: false,
        qualification: RETRIEVAL_QUALIFICATION.to_owned(),
    };
    attempt.validate_against_transition(transition)?;
    Ok(attempt)
}

fn complete_response_transport(
    evidence: &BoundedHttpsEvidence,
    response: &BoundedHttpsResponse,
) -> bool {
    let body_bytes = u64::try_from(response.body.len()).unwrap_or(u64::MAX);
    let framing_consistent = match response.framing {
        BoundedHttpBodyFraming::ContentLength(length) => {
            length == body_bytes && response.declared_content_length == Some(length)
        }
        BoundedHttpBodyFraming::Chunked | BoundedHttpBodyFraming::ConnectionClose => {
            response.declared_content_length.is_none()
        }
    };
    evidence.dns_queries == 1
        && evidence.resolved_address_count > 0
        && evidence.selected_address_is_first
        && evidence.address_attempts == 1
        && evidence.connections_opened == 1
        && evidence.connected_peer_matches_selected
        && evidence.tls_protocol.is_some()
        && evidence.tls_cipher_suite.is_some()
        && evidence.peer_certificate_sha256.is_some()
        && evidence.phases.dns.is_some()
        && evidence.phases.tcp_connect.is_some()
        && evidence.phases.tls_handshake.is_some()
        && evidence.phases.request_write.is_some()
        && evidence.phases.response_header.is_some()
        && evidence.phases.response_body.is_some()
        && response.set_cookie_present == !response.set_cookie_names.is_empty()
        && response.header_fields >= response.set_cookie_names.len()
        && framing_consistent
        && evidence.http_bytes_received
            >= u64::try_from(response.header_bytes)
                .unwrap_or(u64::MAX)
                .saturating_add(body_bytes)
}

fn summarize_transport(evidence: &BoundedHttpsEvidence) -> LiveStationXmlTransportEvidenceSummary {
    LiveStationXmlTransportEvidenceSummary {
        requested_host_sha256: hash_text(
            b"eew-stationxml-transport-host-v1\0",
            &evidence.requested_host,
        ),
        requested_url_sha256: hash_text(
            b"eew-stationxml-transport-url-v1\0",
            &evidence.requested_url,
        ),
        resolved_address_count: evidence.resolved_address_count,
        selected_address_is_first: evidence.selected_address_is_first,
        connected_peer_matches_selected: evidence.connected_peer_matches_selected,
        dns_queries: evidence.dns_queries,
        address_attempts: evidence.address_attempts,
        connections_opened: evidence.connections_opened,
        tls_protocol: evidence.tls_protocol.clone(),
        tls_cipher_suite_sha256: evidence
            .tls_cipher_suite
            .as_deref()
            .map(|value| hash_text(b"eew-stationxml-tls-cipher-suite-v1\0", value)),
        alpn_http_1_1: evidence.alpn_protocol.as_deref() == Some("http/1.1"),
        peer_certificate_sha256: evidence.peer_certificate_sha256.clone(),
        redirects_followed: evidence.redirects_followed,
        retries: evidence.retries,
        proxy_used: evidence.proxy_used,
        plaintext_fallback: evidence.plaintext_fallback,
        connection_reused: evidence.connection_reused,
        http_bytes_received: evidence.http_bytes_received,
        phases: evidence.phases.clone(),
    }
}

fn summarize_transport_failure(
    failure: &BoundedHttpsFailure,
) -> LiveStationXmlTransportFailureSummary {
    LiveStationXmlTransportFailureSummary {
        stage: failure.stage.to_owned(),
        category: failure.category.to_owned(),
        class: failure.class(),
    }
}

fn summarize_response(
    response: &BoundedHttpsResponse,
    maximum_body_bytes: usize,
    repeated_utf8_charset: bool,
) -> LiveStationXmlResponseEvidenceSummary {
    LiveStationXmlResponseEvidenceSummary {
        status: response.status,
        http_1_1: response.http_version == "HTTP/1.1",
        framing: response.framing.clone(),
        entity_tag_present: response.entity_tag.is_some(),
        entity_tag_weak: response
            .entity_tag
            .as_ref()
            .is_some_and(|tag| tag.is_weak()),
        entity_tag_header_sha256: response
            .entity_tag
            .as_ref()
            .map(|tag| hash_text(b"eew-stationxml-opaque-etag-header-v1\0", tag.as_str())),
        media_type_header_sha256: response
            .media_type
            .as_deref()
            .map(|value| hash_text(b"eew-stationxml-media-type-header-v1\0", value)),
        stationxml_media_type_accepted: stationxml_media_type(
            response.media_type.as_deref(),
            repeated_utf8_charset,
        ),
        content_encoding_header_sha256: response
            .content_encoding
            .as_deref()
            .map(|value| hash_text(b"eew-stationxml-content-encoding-header-v1\0", value)),
        identity_content_encoding: identity_content_encoding(response.content_encoding.as_deref()),
        location_header_present: response.location_header_present,
        authentication_challenge_present: response.authentication_challenge_present,
        set_cookie_present: response.set_cookie_present,
        set_cookie_count: response.set_cookie_names.len(),
        upgrade_present: response.upgrade_present,
        declared_content_length: response.declared_content_length,
        header_bytes: response.header_bytes,
        header_fields: response.header_fields,
        body_bytes: u64::try_from(response.body.len()).unwrap_or(u64::MAX),
        body_sha256: (response.body.len() <= maximum_body_bytes)
            .then(|| lower_hex(&Sha256::digest(&response.body))),
    }
}

fn stationxml_media_type(value: Option<&str>, repeated_utf8_charset: bool) -> bool {
    let Some(value) = value else {
        return false;
    };
    let mut parts = value.split(';');
    if !parts
        .next()
        .is_some_and(|base| base.trim().eq_ignore_ascii_case(LIVE_STATIONXML_MEDIA_TYPE))
    {
        return false;
    }
    let mut charset_seen = false;
    for parameter in parts {
        let Some((name, value)) = parameter.trim().split_once('=') else {
            return false;
        };
        if (charset_seen && !repeated_utf8_charset) || !name.trim().eq_ignore_ascii_case("charset")
        {
            return false;
        }
        let value = value.trim();
        let value = match (value.strip_prefix('"'), value.strip_suffix('"')) {
            (Some(without_start), Some(_)) if value.len() >= 2 => {
                &without_start[..without_start.len().saturating_sub(1)]
            }
            (None, None) => value,
            _ => return false,
        };
        if !value.eq_ignore_ascii_case("utf-8") {
            return false;
        }
        charset_seen = true;
    }
    true
}

fn identity_content_encoding(value: Option<&str>) -> bool {
    value.is_none_or(|value| {
        value
            .trim()
            .eq_ignore_ascii_case(LIVE_STATIONXML_ACCEPT_ENCODING)
    })
}

fn validate_retrieval_limits(
    limits: LiveStationXmlRetrievalLimits,
) -> Result<(), LiveStationXmlRefreshError> {
    if !(4..=MAX_LIVE_STATIONXML_RESPONSE_HEADER_BYTES).contains(&limits.maximum_header_bytes) {
        return Err(LiveStationXmlRefreshError::InvalidProfile {
            field: "maximum_header_bytes",
            reason: "must be between 4 and the compiled StationXML adapter ceiling",
        });
    }
    if !(1..=MAX_LIVE_STATIONXML_RESPONSE_HEADER_FIELDS).contains(&limits.maximum_header_fields) {
        return Err(LiveStationXmlRefreshError::InvalidProfile {
            field: "maximum_header_fields",
            reason: "must be nonzero and within the compiled StationXML adapter ceiling",
        });
    }
    if limits.connect_timeout_nanos == 0
        || limits.read_write_timeout_nanos == 0
        || limits.request_timeout_nanos == 0
        || limits.total_timeout_nanos == 0
        || limits.connect_timeout_nanos > MAX_LIVE_STATIONXML_STALL_TIMEOUT_NANOS
        || limits.read_write_timeout_nanos > MAX_LIVE_STATIONXML_STALL_TIMEOUT_NANOS
        || limits.total_timeout_nanos > MAX_LIVE_STATIONXML_TOTAL_TIMEOUT_NANOS
        || limits.request_timeout_nanos > limits.total_timeout_nanos
        || limits.connect_timeout_nanos > limits.total_timeout_nanos
        || limits.read_write_timeout_nanos > limits.total_timeout_nanos
    {
        return Err(LiveStationXmlRefreshError::InvalidProfile {
            field: "timeout_budgets",
            reason: "must be nonzero, coherent, and within compiled stall/total ceilings",
        });
    }
    Ok(())
}

fn valid_dns_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host.is_ascii()
        && !host.starts_with('.')
        && !host.ends_with('.')
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

fn profile_identity(
    profile: &LiveStationXmlRetrievalProfile,
) -> Result<String, LiveStationXmlRefreshError> {
    let mut hasher = EvidenceHasher::new(b"eew-live-stationxml-retrieval-profile-v1\0");
    hasher.text("provider", profile.provider.as_str())?;
    hasher.text("endpoint", profile.endpoint.as_str())?;
    hasher.text("source_url", &profile.source_url)?;
    hasher.text(
        "registry_identity_sha256",
        &profile.registry_identity_sha256,
    )?;
    hasher.text("host", &profile.host)?;
    hasher.text("target", &profile.request_target)?;
    hasher.text("user_agent", &profile.user_agent)?;
    hasher.text("accept", LIVE_STATIONXML_MEDIA_TYPE)?;
    if profile.repeated_utf8_charset {
        hasher.text(
            "response_media_policy",
            "application-xml/repeated-utf8-charset/1",
        )?;
    }
    if profile.admission_profile != eew_ingest::StationXmlAdmissionProfile::LegacyV2 {
        hasher.text(
            "stationxml_admission",
            profile.admission_profile.parser_identity(),
        )?;
    }
    hasher.text("accept_encoding", LIVE_STATIONXML_ACCEPT_ENCODING)?;
    hasher.number("maximum_header_bytes", profile.limits.maximum_header_bytes)?;
    hasher.number(
        "maximum_header_fields",
        profile.limits.maximum_header_fields,
    )?;
    hasher.number("maximum_body_bytes", profile.maximum_body_bytes)?;
    hasher.u64(
        "connect_timeout_nanos",
        profile.limits.connect_timeout_nanos,
    )?;
    hasher.u64(
        "read_write_timeout_nanos",
        profile.limits.read_write_timeout_nanos,
    )?;
    hasher.u64(
        "request_timeout_nanos",
        profile.limits.request_timeout_nanos,
    )?;
    hasher.u64("total_timeout_nanos", profile.limits.total_timeout_nanos)?;
    hash_stationxml_limits(&mut hasher, profile.stationxml_limits)?;
    Ok(hasher.finish())
}

fn profile_identity_against_registry(
    profile: &LiveStationXmlRetrievalProfile,
    registry: &LiveStationXmlRegistryConfig,
) -> Result<String, LiveStationXmlRefreshError> {
    if format!("https://{}{}", profile.host, profile.request_target) != registry.source_url() {
        return Err(LiveStationXmlRefreshError::InvalidProfile {
            field: "registry_source_url",
            reason: "profile request identity differs from the registry source URL",
        });
    }
    if profile.provider != *registry.provider()
        || profile.endpoint != *registry.endpoint()
        || profile.source_url != registry.source_url()
    {
        return Err(LiveStationXmlRefreshError::InvalidProfile {
            field: "registry_identity",
            reason: "profile provider, endpoint, or source URL differs from the registry",
        });
    }
    if profile.registry_identity_sha256 != registry_profile_identity(registry)? {
        return Err(LiveStationXmlRefreshError::InvalidProfile {
            field: "registry_profile",
            reason: "profile required sources, schedule, or registry bounds differ",
        });
    }
    // The fixed profile hash intentionally binds the request and parser limits.
    // Provider/endpoint/source-set/refresh identities remain independently
    // authenticated by the registry transition and candidate provenance.
    profile_identity(profile)
}

fn registry_profile_identity(
    registry: &LiveStationXmlRegistryConfig,
) -> Result<String, LiveStationXmlRefreshError> {
    let mut hasher = EvidenceHasher::new(b"eew-live-stationxml-registry-profile-v1\0");
    hasher.text("provider", registry.provider().as_str())?;
    hasher.text("endpoint", registry.endpoint().as_str())?;
    hasher.text("source_url", registry.source_url())?;
    for source in registry.required_sources() {
        hasher.text("required_source", source)?;
    }
    hasher.u64("refresh_interval", registry.refresh_interval().nanos())?;
    hasher.u64("stale_after", registry.stale_after().nanos())?;
    hasher.number(
        "maximum_retained_snapshots",
        registry.maximum_retained_snapshots(),
    )?;
    hasher.number("maximum_snapshot_bytes", registry.maximum_snapshot_bytes())?;
    Ok(hasher.finish())
}

fn request_identity(request: &BoundedHttpsRequest) -> Result<String, LiveStationXmlRefreshError> {
    let mut hasher = EvidenceHasher::new(b"eew-live-stationxml-exact-https-request-v1\0");
    hasher.text("host", &request.host)?;
    hasher.text("url", &request.url)?;
    hasher.text("target", &request.request_target)?;
    hasher.text("user_agent", &request.user_agent)?;
    hasher.text("accept", &request.accept)?;
    hasher.text("accept_encoding", &request.accept_encoding)?;
    hasher.number("maximum_header_bytes", request.limits.maximum_header_bytes)?;
    hasher.number(
        "maximum_header_fields",
        request.limits.maximum_header_fields,
    )?;
    hasher.number("maximum_body_bytes", request.limits.maximum_body_bytes)?;
    hasher.u64("connect_timeout_ns", request.limits.connect_timeout_ns)?;
    hasher.u64(
        "read_write_timeout_ns",
        request.limits.read_write_timeout_ns,
    )?;
    hasher.u64("request_deadline_ns", request.limits.request_deadline_ns)?;
    hasher.u64("total_deadline_ns", request.limits.total_deadline_ns)?;
    Ok(hasher.finish())
}

fn hash_stationxml_limits(
    hasher: &mut EvidenceHasher,
    limits: StationXmlLimits,
) -> Result<(), LiveStationXmlRefreshError> {
    let limits = limits.config();
    for (name, value) in [
        ("stationxml_document", limits.max_document_bytes),
        ("stationxml_networks", limits.max_networks),
        ("stationxml_stations", limits.max_stations),
        ("stationxml_channels", limits.max_channels),
        ("stationxml_response_stages", limits.max_response_stages),
        ("stationxml_response_values", limits.max_response_values),
        ("stationxml_elements", limits.max_elements),
        ("stationxml_depth", limits.max_depth),
    ] {
        hasher.number(name, value)?;
    }
    Ok(())
}

fn validate_transport_summary(
    summary: &LiveStationXmlTransportEvidenceSummary,
) -> Result<(), LiveStationXmlRefreshError> {
    if summary.dns_queries > 1
        || summary.address_attempts > 1
        || summary.connections_opened > 1
        || summary.connections_opened > summary.address_attempts
        || summary.redirects_followed != 0
        || summary.retries != 0
        || summary.proxy_used
        || summary.plaintext_fallback
        || summary.connection_reused
        || summary
            .tls_protocol
            .as_deref()
            .is_some_and(|value| !matches!(value, "TLSv1_2" | "TLSv1_3"))
    {
        return Err(LiveStationXmlRefreshError::AttemptEvidence {
            reason: "redacted transport summary violates the direct one-shot contract",
        });
    }
    Ok(())
}

fn validate_response_summary(
    response: &LiveStationXmlResponseEvidenceSummary,
    maximum_body_bytes: usize,
) -> Result<(), LiveStationXmlRefreshError> {
    if response.entity_tag_present != response.entity_tag_header_sha256.is_some()
        || (!response.entity_tag_present && response.entity_tag_weak)
        || response.set_cookie_present != (response.set_cookie_count > 0)
        || response
            .body_sha256
            .as_ref()
            .is_some_and(|_| response.body_bytes > maximum_body_bytes as u64)
    {
        return Err(LiveStationXmlRefreshError::AttemptEvidence {
            reason: "redacted response summary fields are inconsistent",
        });
    }
    Ok(())
}

fn validate_outcome_transition(
    attempt: &LiveStationXmlRetrievalAttemptEvidence,
    transition: &LiveStationXmlTransition,
) -> Result<(), LiveStationXmlRefreshError> {
    let transport_rejected =
        attempt.adapter_outcome == LiveStationXmlRetrievalAdapterOutcome::TransportRejected;
    if transport_rejected != attempt.transport_failure.is_some() {
        return Err(LiveStationXmlRefreshError::AttemptEvidence {
            reason: "transport failure evidence disagrees with the adapter outcome",
        });
    }
    let expected_failure = match attempt.adapter_outcome {
        LiveStationXmlRetrievalAdapterOutcome::TransportRejected => {
            Some(LiveStationXmlFailureCategory::Transport)
        }
        LiveStationXmlRetrievalAdapterOutcome::HttpRejected => {
            Some(LiveStationXmlFailureCategory::Http)
        }
        LiveStationXmlRetrievalAdapterOutcome::MediaTypeRejected => {
            Some(LiveStationXmlFailureCategory::MediaType)
        }
        LiveStationXmlRetrievalAdapterOutcome::DocumentBoundsRejected => {
            Some(LiveStationXmlFailureCategory::DocumentBounds)
        }
        LiveStationXmlRetrievalAdapterOutcome::StationXmlAdmissionRejected => {
            Some(LiveStationXmlFailureCategory::StationXmlAdmission)
        }
        LiveStationXmlRetrievalAdapterOutcome::SnapshotStorageRejected => {
            Some(LiveStationXmlFailureCategory::Storage)
        }
        LiveStationXmlRetrievalAdapterOutcome::RegistryProcessed => None,
    };
    if let Some(category) = expected_failure {
        if !matches!(
            transition.transition,
            LiveStationXmlTransitionOutcome::RefreshFailed { category: observed }
                if observed == category
        ) || transition.snapshot_sha256.is_some()
            || transition.candidate_provenance.is_some()
            || (attempt.adapter_outcome
                == LiveStationXmlRetrievalAdapterOutcome::SnapshotStorageRejected)
                != attempt.admitted_snapshot_sha256.is_some()
        {
            return Err(LiveStationXmlRefreshError::AttemptEvidence {
                reason: "adapter failure outcome disagrees with the registry transition",
            });
        }
        if attempt.adapter_outcome != LiveStationXmlRetrievalAdapterOutcome::TransportRejected
            && attempt.response.is_none()
        {
            return Err(LiveStationXmlRefreshError::AttemptEvidence {
                reason: "response-policy failure omitted its response evidence",
            });
        }
        if let Some(admitted_hash) = attempt.admitted_snapshot_sha256.as_deref()
            && attempt
                .response
                .as_ref()
                .and_then(|response| response.body_sha256.as_deref())
                != Some(admitted_hash)
        {
            return Err(LiveStationXmlRefreshError::AttemptEvidence {
                reason: "admitted snapshot hash differs from the bounded response body hash",
            });
        }
        return Ok(());
    }
    let Some(admitted_hash) = attempt.admitted_snapshot_sha256.as_deref() else {
        return Err(LiveStationXmlRefreshError::AttemptEvidence {
            reason: "registry-processed attempt omitted its admitted snapshot hash",
        });
    };
    if transition.snapshot_sha256.as_deref() != Some(admitted_hash)
        || !matches!(
            transition.transition,
            LiveStationXmlTransitionOutcome::Activated { .. }
                | LiveStationXmlTransitionOutcome::ContentConfirmed
                | LiveStationXmlTransitionOutcome::CandidateRejected { .. }
        )
    {
        return Err(LiveStationXmlRefreshError::AttemptEvidence {
            reason: "registry-processed attempt disagrees with its candidate transition",
        });
    }
    let Some(response) = attempt.response.as_ref() else {
        return Err(LiveStationXmlRefreshError::AttemptEvidence {
            reason: "registry-processed attempt omitted response evidence",
        });
    };
    if response.body_sha256.as_deref() != Some(admitted_hash)
        || !response.stationxml_media_type_accepted
        || !response.identity_content_encoding
        || response.status != 200
        || !response.http_1_1
    {
        return Err(LiveStationXmlRefreshError::AttemptEvidence {
            reason: "registry-processed attempt lacks one accepted exact response body",
        });
    }
    let Some(provenance) = transition.candidate_provenance.as_ref() else {
        return Err(LiveStationXmlRefreshError::AttemptEvidence {
            reason: "registry-processed attempt omitted candidate provenance",
        });
    };
    if provenance.metadata_session_id != attempt.retrieval_session_id
        || provenance.metadata_retrieved_utc != attempt.retrieved_utc
        || provenance.metadata_retrieved_monotonic != attempt.retrieved_monotonic
    {
        return Err(LiveStationXmlRefreshError::AttemptEvidence {
            reason: "attempt and candidate retrieval provenance disagree",
        });
    }
    Ok(())
}

fn ensure_observation_order(
    retrieved: ClockReading,
    observed: ClockReading,
) -> Result<(), LiveStationXmlRefreshError> {
    if observed.monotonic < retrieved.monotonic {
        Err(LiveStationXmlRefreshError::AttemptClockRegression)
    } else {
        Ok(())
    }
}

fn validate_sha256(value: &str) -> Result<(), LiveStationXmlRefreshError> {
    if value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        Ok(())
    } else {
        Err(LiveStationXmlRefreshError::AttemptEvidence {
            reason: "evidence hash is not lowercase SHA-256",
        })
    }
}

fn safe_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn hash_text(domain: &[u8], text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update(text.as_bytes());
    lower_hex(&hasher.finalize())
}

fn lower_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(char::from(HEX[usize::from(byte >> 4)]));
        output.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    output
}

struct EvidenceHasher(Sha256);

impl EvidenceHasher {
    fn new(domain: &[u8]) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(domain);
        Self(hasher)
    }

    fn text(&mut self, name: &str, value: &str) -> Result<(), LiveStationXmlRefreshError> {
        self.bytes(name, value.as_bytes())
    }

    fn number(&mut self, name: &str, value: usize) -> Result<(), LiveStationXmlRefreshError> {
        let value =
            u64::try_from(value).map_err(|_| LiveStationXmlRefreshError::InvalidProfile {
                field: "numeric_bound",
                reason: "numeric bound cannot be represented as u64 evidence",
            })?;
        self.u64(name, value)
    }

    fn u64(&mut self, name: &str, value: u64) -> Result<(), LiveStationXmlRefreshError> {
        self.bytes(name, &value.to_le_bytes())
    }

    fn bytes(&mut self, name: &str, value: &[u8]) -> Result<(), LiveStationXmlRefreshError> {
        let name_length =
            u64::try_from(name.len()).map_err(|_| LiveStationXmlRefreshError::InvalidProfile {
                field: "evidence_field",
                reason: "field name length cannot be represented",
            })?;
        let value_length =
            u64::try_from(value.len()).map_err(|_| LiveStationXmlRefreshError::InvalidProfile {
                field: "evidence_field",
                reason: "field value length cannot be represented",
            })?;
        self.0.update(name_length.to_le_bytes());
        self.0.update(name.as_bytes());
        self.0.update(value_length.to_le_bytes());
        self.0.update(value);
        Ok(())
    }

    fn finish(self) -> String {
        lower_hex(&self.0.finalize())
    }
}
