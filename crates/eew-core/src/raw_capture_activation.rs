//! Strict pre-contact activation registration for one bounded raw-capture run.
//!
//! The reader validates structure, canonical encoding, finite bounds, exact
//! evidence references, and conservative claim limits. It does not establish
//! that a referenced fact is true and does not enable provider execution.

use eew_capture::{MAX_ACQUISITION_EXPOSURE_OBJECT_BYTES, MAX_CAPTURE_PAYLOAD_BYTES};
use eew_domain::{ContentHash, UtcTimestamp};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

/// Exact schema admitted by the activation-registration reader.
pub const RAW_CAPTURE_ACTIVATION_SCHEMA: &str = "eew.raw-capture.activation/1";
/// Largest canonical activation registration accepted by the reader.
pub const MAX_RAW_CAPTURE_ACTIVATION_BYTES: usize = 256 * 1024;
/// Largest number of evidence documents or references in one bounded list.
pub const MAX_ACTIVATION_EVIDENCE_REFERENCES: usize = 64;
/// Largest number of stations or selectors in one RT0 registration.
pub const MAX_ACTIVATION_FEED_SELECTIONS: usize = 32;
/// Largest number of command arguments retained by the registration.
pub const MAX_ACTIVATION_COMMAND_ARGUMENTS: usize = 64;

const MAX_IDENTIFIER_BYTES: usize = 128;
const MAX_TEXT_BYTES: usize = 4_096;
const MAX_URL_BYTES: usize = 2_048;
const MAX_COMMAND_ARGUMENT_BYTES: usize = 1_024;
const MAX_RUN_DURATION_MILLIS: u64 = 7 * 24 * 60 * 60 * 1_000;
const MAX_RUN_RECORDS: u64 = 1_000_000;
const MAX_RUN_BYTES: u64 = 1_u64 << 40;
const MAX_RUN_FILES: u64 = 2_000_000;
const MAX_QUEUE_CAPACITY: u64 = 4_096;
const MAX_QUEUE_WAIT_MILLIS: u64 = 60_000;
const MAX_SHUTDOWN_MILLIS: u64 = 10 * 60_000;
const MAX_CAPACITY_CHECK_MILLIS: u64 = 60_000;
const MAX_RECONNECT_OR_RETRY_COUNT: u64 = 1_024;
const MAX_LOCAL_RETENTION_SECONDS: u64 = 365 * 24 * 60 * 60;

/// Release stage fixed by an RT0 raw-capture registration.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivationReleaseStage {
    /// Legally permitted live capture and internal shadow only.
    R1LiveCaptureInternalShadow,
}

/// Real-time readiness level fixed by this schema.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivationReadinessLevel {
    /// Raw acquisition evidence only; no scientific products.
    Rt0RawAcquisitionShadow,
}

/// Transport protocol selected for the one registered endpoint.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum ActivationSeedLinkProtocol {
    #[serde(rename = "seedlink_3_1")]
    SeedLink31,
    #[serde(rename = "seedlink_4_0")]
    SeedLink40,
}

/// Authentication state selected for the provider transport.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivationTransportSecurity {
    Plaintext,
    Tls,
}

/// Explicit redistribution decision for RT0 objects and derived outputs.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivationRedistributionDisposition {
    Prohibited,
    PermittedWithAttribution,
}

/// Explicit backup decision for locally retained RT0 objects.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivationBackupRule {
    Prohibited,
    EncryptedApproved,
}

/// Explicit at-rest encryption decision.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivationEncryptionDisposition {
    Required,
    NotRequiredApproved,
}

/// Initial local retention tier for the short RT0 run.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivationRetentionTier {
    HotLocal,
}

/// Hard raw-capture feasibility gate.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ActivationGate {
    G01,
    G02,
    G03,
    G04,
    G05,
    G06,
    G07,
    G08,
    G09,
    G10,
    G11,
}

/// Only an all-pass registration is eligible for later execution checks.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivationGateVerdict {
    Pass,
}

/// Stable ID plus exact SHA-256 for one immutable evidence artifact.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ActivationEvidenceReference {
    pub id: String,
    pub sha256: String,
}

/// Exact official-source response metadata retained without the body.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ActivationSourceDocument {
    pub id: String,
    pub url: String,
    pub retrieved_utc_unix_nanos: i64,
    pub body_sha256: String,
    pub body_bytes: u64,
    pub body_retained: bool,
}

/// One role-specific approval bound to an immutable review artifact.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ActivationReviewApproval {
    pub reviewer: String,
    pub reviewed_utc_unix_nanos: i64,
    pub review: ActivationEvidenceReference,
}

/// Fixed accountable and independent approval roles.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ActivationReviews {
    pub data_provenance: ActivationReviewApproval,
    pub security: ActivationReviewApproval,
    pub engineering: ActivationReviewApproval,
    pub operations: ActivationReviewApproval,
    pub independent_security: ActivationReviewApproval,
    pub independent_operations: ActivationReviewApproval,
}

/// Registration identity and pre-contact authority binding.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ActivationIdentity {
    pub registration_id: String,
    pub release_stage: ActivationReleaseStage,
    pub readiness_level: ActivationReadinessLevel,
    pub frozen_utc_unix_nanos: i64,
    pub owner: String,
    pub activation_adr: ActivationEvidenceReference,
    pub authority_record: ActivationEvidenceReference,
    pub reviews: ActivationReviews,
}

/// Provider rights and local permission facts that must be reviewed together.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ActivationRights {
    pub artifact: ActivationEvidenceReference,
    pub license_spdx: String,
    pub network_doi: String,
    pub attribution_text: String,
    pub documents: Vec<ActivationSourceDocument>,
    pub open_data_only: bool,
    pub restricted_data_prohibited: bool,
    pub provider_contact_permitted: bool,
    pub inventory_preflight_permitted: bool,
    pub raw_waveform_request_permitted: bool,
    pub local_retention_permitted: bool,
    pub derived_statistics_permitted: bool,
    pub redistribution: ActivationRedistributionDisposition,
    pub fair_use_single_connection: bool,
    pub rights_recheck_deadline_utc_unix_nanos: i64,
}

/// Exact endpoint and bounded source selection.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ActivationFeed {
    pub region_id: String,
    pub region_adr: ActivationEvidenceReference,
    pub provider_id: String,
    pub endpoint_host: String,
    pub endpoint_port: u16,
    pub protocol: ActivationSeedLinkProtocol,
    pub transport_security: ActivationTransportSecurity,
    pub credential_permitted: bool,
    pub network: String,
    pub permanent_open_network_only: bool,
    pub stations: Vec<String>,
    pub selectors: Vec<String>,
    pub maximum_sources: u64,
    pub expected_record_bytes: u64,
    pub metadata_source_url: String,
    pub preflight: ActivationEvidenceReference,
    pub preflight_observed_utc_unix_nanos: i64,
    pub failover_permitted: bool,
}

/// Exact executable, source, configuration, and parser lineage.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ActivationSoftware {
    pub source_commit: String,
    pub source_tree: String,
    pub cargo_lock_sha256: String,
    pub fuzz_cargo_lock_sha256: String,
    pub build_provenance: ActivationEvidenceReference,
    pub executable_name: String,
    pub executable_sha256: String,
    pub configuration_sha256: String,
    pub rust_toolchain: String,
    pub command_argv: Vec<String>,
    pub parser_and_conformance_evidence: Vec<ActivationEvidenceReference>,
}

/// Registered reference machine and storage facts.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ActivationHost {
    pub profile: ActivationEvidenceReference,
    pub operating_system: String,
    pub architecture: String,
    pub filesystem: String,
    pub mount_options_sha256: String,
    pub storage_device_identity_sha256: String,
    pub runtime_identity: String,
    pub logical_cpu_count: u64,
    pub ram_bytes: u64,
    pub available_bytes: u64,
    pub capture_root_identity_sha256: String,
    pub ledger_root_identity_sha256: String,
    pub recovery_evidence: ActivationEvidenceReference,
    pub long_run_evidence: ActivationEvidenceReference,
}

/// Clock monitor, uncertainty, holdover, and stop thresholds.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ActivationClock {
    pub profile: ActivationEvidenceReference,
    pub utc_source: String,
    pub monotonic_source: String,
    pub valid_offset_max_micros: u64,
    pub degraded_offset_max_micros: u64,
    pub stop_offset_micros: u64,
    pub uncertainty_max_micros: u64,
    pub monitor_interval_millis: u64,
    pub holdover_max_millis: u64,
    pub stop_on_monitor_loss: bool,
    pub stop_on_sleep_resume: bool,
}

/// Exact versioned format and reader identities selected by the run.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ActivationFormats {
    pub capture_envelope_schema: String,
    pub chunk_schema: String,
    pub manifest_schema: String,
    pub compression: String,
    pub checksum: String,
    pub reader_schema: String,
    pub capture_run_ledger_schema: String,
    pub acquisition_exposure_schema: String,
    pub application_diagnostic_schema: String,
    pub tombstone_schema: String,
    pub compressed_chunks_required: bool,
    pub compatibility_evidence: ActivationEvidenceReference,
}

/// Every finite run, queue, object, and storage ceiling.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ActivationLimits {
    pub maximum_run_duration_millis: u64,
    pub maximum_records: u64,
    pub maximum_original_payload_bytes: u64,
    pub maximum_finalized_bytes: u64,
    pub maximum_temporary_bytes: u64,
    pub maximum_file_count: u64,
    pub maximum_payload_bytes: u64,
    pub maximum_in_flight_records: u64,
    pub priority_queue_capacity: u64,
    pub persistence_queue_capacity: u64,
    pub priority_wait_millis: u64,
    pub persistence_wait_millis: u64,
    pub shutdown_drain_millis: u64,
    pub maximum_exposure_events: u64,
    pub maximum_exposure_object_bytes: u64,
    pub maximum_reconnects: u64,
    pub maximum_retries: u64,
    pub capacity_check_interval_millis: u64,
    pub maximum_staging_bytes: u64,
    pub warning_free_bytes: u64,
    pub stop_free_bytes: u64,
    pub reserved_operator_bytes: u64,
    pub available_bytes: u64,
}

/// Local storage, expiry, reader, backup, and tombstone decisions.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ActivationRetention {
    pub initial_tier: ActivationRetentionTier,
    pub maximum_local_retention_seconds: u64,
    pub retention_expiry_utc_unix_nanos: i64,
    pub deletion_deadline_utc_unix_nanos: i64,
    pub access_identity: String,
    pub authorized_readers: Vec<String>,
    pub encryption: ActivationEncryptionDisposition,
    pub backup: ActivationBackupRule,
    pub deletion_procedure: ActivationEvidenceReference,
    pub tombstone_schema: String,
    pub automatic_deletion: bool,
    pub secure_erasure_claimed: bool,
    pub unregistered_sync_or_upload_permitted: bool,
}

/// Required stop conditions; every field must be true.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ActivationStopRules {
    pub terms_or_rights_change: bool,
    pub endpoint_or_selector_mismatch: bool,
    pub clock_invalid: bool,
    pub any_registered_limit_reached: bool,
    pub framing_or_integrity_failure: bool,
    pub credential_payload_or_path_leak: bool,
    pub provider_requests_stop_or_rate_limits: bool,
    pub accounting_or_finalization_failure: bool,
}

/// Operator, incident, revocation, command, and report bindings.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ActivationOperations {
    pub start_owner: String,
    pub stop_owner: String,
    pub incident_owner: String,
    pub incident_procedure: ActivationEvidenceReference,
    pub revocation_procedure: ActivationEvidenceReference,
    pub result_schema: String,
    pub machine_report_file_name: String,
    pub human_report_file_name: String,
    pub output_root_identity_sha256: String,
    pub metrics_schema: String,
    pub metrics_contract: ActivationEvidenceReference,
    pub logging_contract: ActivationEvidenceReference,
    pub redacted_logging_required: bool,
    pub raw_payload_logging_permitted: bool,
    pub credential_logging_permitted: bool,
    pub restricted_metadata_logging_permitted: bool,
    pub local_path_logging_permitted: bool,
    pub stop_rules: ActivationStopRules,
}

/// One hard-gate pass plus the exact evidence and decision record.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ActivationGateDecision {
    pub gate: ActivationGate,
    pub verdict: ActivationGateVerdict,
    pub evidence: Vec<ActivationEvidenceReference>,
    pub decision: ActivationEvidenceReference,
}

/// Claims that remain false at activation and after RT0.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ActivationClaimLimits {
    pub experimental: bool,
    pub provider_qualified: bool,
    pub complete_exposure: bool,
    pub scientific_processing: bool,
    pub detector_accuracy: bool,
    pub event_detection: bool,
    pub warning_capability: bool,
    pub latency_claim: bool,
    pub availability_claim: bool,
    pub operationally_qualified: bool,
    pub public_alert_distribution: bool,
    pub protective_automation: bool,
}

/// Strict serializable activation record. Execution APIs accept only the
/// validated wrapper returned by [`verify_raw_capture_activation_bytes`].
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RawCaptureActivation {
    pub schema_version: String,
    pub identity: ActivationIdentity,
    pub rights: ActivationRights,
    pub feed: ActivationFeed,
    pub software: ActivationSoftware,
    pub host: ActivationHost,
    pub clock: ActivationClock,
    pub formats: ActivationFormats,
    pub limits: ActivationLimits,
    pub retention: ActivationRetention,
    pub operations: ActivationOperations,
    pub gate_decisions: Vec<ActivationGateDecision>,
    pub claims: ActivationClaimLimits,
}

/// Canonical, fully validated activation plus its exact content hash.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidatedRawCaptureActivation {
    record: RawCaptureActivation,
    canonical_sha256: ContentHash,
}

impl ValidatedRawCaptureActivation {
    #[must_use]
    pub const fn record(&self) -> &RawCaptureActivation {
        &self.record
    }

    #[must_use]
    pub const fn canonical_sha256(&self) -> ContentHash {
        self.canonical_sha256
    }

    #[must_use]
    pub fn registration_id(&self) -> &str {
        &self.record.identity.registration_id
    }
}

/// Activation registration parsing and validation failure.
#[derive(Debug, Error)]
pub enum RawCaptureActivationError {
    #[error("activation registration is empty")]
    Empty,
    #[error("activation registration has {observed} bytes, exceeding {maximum}")]
    TooLarge { observed: usize, maximum: usize },
    #[error("activation registration JSON is invalid: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unsupported activation schema; expected `{expected}`")]
    UnsupportedSchema { expected: &'static str },
    #[error("activation registration is not canonical JSON")]
    NonCanonical,
    #[error("invalid activation field `{field}`: {reason}")]
    InvalidField { field: String, reason: String },
}

/// Parses, strictly validates, and canonical-hash binds one activation object.
pub fn verify_raw_capture_activation_bytes(
    bytes: &[u8],
) -> Result<ValidatedRawCaptureActivation, RawCaptureActivationError> {
    if bytes.is_empty() {
        return Err(RawCaptureActivationError::Empty);
    }
    if bytes.len() > MAX_RAW_CAPTURE_ACTIVATION_BYTES {
        return Err(RawCaptureActivationError::TooLarge {
            observed: bytes.len(),
            maximum: MAX_RAW_CAPTURE_ACTIVATION_BYTES,
        });
    }
    let record: RawCaptureActivation = serde_json::from_slice(bytes)?;
    if record.schema_version != RAW_CAPTURE_ACTIVATION_SCHEMA {
        return Err(RawCaptureActivationError::UnsupportedSchema {
            expected: RAW_CAPTURE_ACTIVATION_SCHEMA,
        });
    }
    validate_activation(&record)?;
    let canonical = serde_json::to_vec(&record)?;
    if canonical != bytes {
        return Err(RawCaptureActivationError::NonCanonical);
    }
    let canonical_sha256 = ContentHash::from_bytes(Sha256::digest(bytes).into());
    Ok(ValidatedRawCaptureActivation {
        record,
        canonical_sha256,
    })
}

fn validate_activation(record: &RawCaptureActivation) -> Result<(), RawCaptureActivationError> {
    validate_identity(&record.identity)?;
    validate_rights(&record.rights, record.identity.frozen_utc_unix_nanos)?;
    validate_feed(&record.feed, record.identity.frozen_utc_unix_nanos)?;
    validate_software(&record.software)?;
    validate_host(&record.host)?;
    validate_clock(&record.clock)?;
    validate_formats(&record.formats)?;
    validate_limits(&record.limits)?;
    if record.host.available_bytes != record.limits.available_bytes {
        return invalid(
            "host.available_bytes",
            "must exactly equal limits.available_bytes",
        );
    }
    if record.feed.expected_record_bytes > record.limits.maximum_payload_bytes {
        return invalid(
            "feed.expected_record_bytes",
            "cannot exceed limits.maximum_payload_bytes",
        );
    }
    validate_retention(&record.retention, record.identity.frozen_utc_unix_nanos)?;
    if record.formats.tombstone_schema != record.retention.tombstone_schema {
        return invalid(
            "retention.tombstone_schema",
            "must exactly match formats.tombstone_schema",
        );
    }
    validate_operations(
        &record.operations,
        &record.identity.owner,
        &record.identity.reviews,
        &record.host,
    )?;
    validate_gate_decisions(&record.gate_decisions)?;
    validate_claims(&record.claims)
}

fn validate_identity(value: &ActivationIdentity) -> Result<(), RawCaptureActivationError> {
    validate_identifier("identity.registration_id", &value.registration_id)?;
    validate_utc(
        "identity.frozen_utc_unix_nanos",
        value.frozen_utc_unix_nanos,
    )?;
    validate_text("identity.owner", &value.owner, MAX_TEXT_BYTES)?;
    validate_reference("identity.activation_adr", &value.activation_adr)?;
    validate_reference("identity.authority_record", &value.authority_record)?;
    validate_reviews(&value.reviews, value.frozen_utc_unix_nanos, &value.owner)
}

fn validate_reviews(
    value: &ActivationReviews,
    frozen_utc: i64,
    owner: &str,
) -> Result<(), RawCaptureActivationError> {
    let approvals = [
        ("reviews.data_provenance", &value.data_provenance),
        ("reviews.security", &value.security),
        ("reviews.engineering", &value.engineering),
        ("reviews.operations", &value.operations),
        ("reviews.independent_security", &value.independent_security),
        (
            "reviews.independent_operations",
            &value.independent_operations,
        ),
    ];
    for (field, approval) in approvals {
        validate_text(
            &format!("{field}.reviewer"),
            &approval.reviewer,
            MAX_TEXT_BYTES,
        )?;
        validate_utc(
            &format!("{field}.reviewed_utc_unix_nanos"),
            approval.reviewed_utc_unix_nanos,
        )?;
        if approval.reviewed_utc_unix_nanos > frozen_utc {
            return invalid(field, "review time is later than the registration freeze");
        }
        validate_reference(&format!("{field}.review"), &approval.review)?;
    }
    let independent = [
        value.independent_security.reviewer.as_str(),
        value.independent_operations.reviewer.as_str(),
    ];
    let non_independent = [
        owner,
        value.data_provenance.reviewer.as_str(),
        value.security.reviewer.as_str(),
        value.engineering.reviewer.as_str(),
        value.operations.reviewer.as_str(),
    ];
    if independent[0] == independent[1]
        || independent
            .iter()
            .any(|reviewer| non_independent.contains(reviewer))
    {
        return invalid(
            "identity.reviews",
            "independent reviewers must be distinct from each other, the owner, and non-independent reviewers",
        );
    }
    Ok(())
}

fn validate_rights(
    value: &ActivationRights,
    frozen_utc: i64,
) -> Result<(), RawCaptureActivationError> {
    validate_reference("rights.artifact", &value.artifact)?;
    validate_identifier("rights.license_spdx", &value.license_spdx)?;
    validate_text("rights.network_doi", &value.network_doi, MAX_TEXT_BYTES)?;
    validate_text(
        "rights.attribution_text",
        &value.attribution_text,
        MAX_TEXT_BYTES,
    )?;
    validate_documents(&value.documents, frozen_utc)?;
    if !value.open_data_only
        || !value.restricted_data_prohibited
        || !value.provider_contact_permitted
        || !value.inventory_preflight_permitted
        || !value.raw_waveform_request_permitted
        || !value.local_retention_permitted
        || !value.fair_use_single_connection
    {
        return invalid(
            "rights",
            "open-only, restricted-data prohibition, contact, preflight, waveform, retention, and single-connection facts must be explicit",
        );
    }
    validate_utc(
        "rights.rights_recheck_deadline_utc_unix_nanos",
        value.rights_recheck_deadline_utc_unix_nanos,
    )?;
    if value.rights_recheck_deadline_utc_unix_nanos <= frozen_utc {
        return invalid(
            "rights.rights_recheck_deadline_utc_unix_nanos",
            "must be later than the registration freeze",
        );
    }
    Ok(())
}

fn validate_documents(
    values: &[ActivationSourceDocument],
    frozen_utc: i64,
) -> Result<(), RawCaptureActivationError> {
    require_count(
        "rights.documents",
        values.len(),
        1,
        MAX_ACTIVATION_EVIDENCE_REFERENCES,
    )?;
    let mut previous = None;
    for (index, value) in values.iter().enumerate() {
        let field = format!("rights.documents[{index}]");
        validate_identifier(&format!("{field}.id"), &value.id)?;
        require_strict_order(&field, previous, &value.id)?;
        previous = Some(value.id.as_str());
        validate_https_url(&format!("{field}.url"), &value.url)?;
        validate_utc(
            &format!("{field}.retrieved_utc_unix_nanos"),
            value.retrieved_utc_unix_nanos,
        )?;
        if value.retrieved_utc_unix_nanos > frozen_utc {
            return invalid(
                &field,
                "source retrieval is later than the registration freeze",
            );
        }
        validate_hash(&format!("{field}.body_sha256"), &value.body_sha256)?;
        if value.body_bytes == 0 || value.body_retained {
            return invalid(&field, "source body must be nonempty and not retained");
        }
    }
    Ok(())
}

fn validate_feed(value: &ActivationFeed, frozen_utc: i64) -> Result<(), RawCaptureActivationError> {
    validate_identifier("feed.region_id", &value.region_id)?;
    validate_reference("feed.region_adr", &value.region_adr)?;
    validate_identifier("feed.provider_id", &value.provider_id)?;
    validate_host_name("feed.endpoint_host", &value.endpoint_host)?;
    if value.endpoint_port == 0 {
        return invalid("feed.endpoint_port", "must be nonzero");
    }
    if value.transport_security == ActivationTransportSecurity::Plaintext
        && value.credential_permitted
    {
        return invalid(
            "feed.credential_permitted",
            "plaintext transport cannot carry a credential",
        );
    }
    validate_network_code("feed.network", &value.network)?;
    if !value.permanent_open_network_only || value.failover_permitted {
        return invalid(
            "feed",
            "RT0 requires one permanent open network and forbids failover substitution",
        );
    }
    validate_sorted_codes(
        "feed.stations",
        &value.stations,
        MAX_ACTIVATION_FEED_SELECTIONS,
    )?;
    validate_sorted_text(
        "feed.selectors",
        &value.selectors,
        MAX_ACTIVATION_FEED_SELECTIONS,
        128,
    )?;
    if value.stations.len() != value.selectors.len() {
        return invalid(
            "feed.selectors",
            "must contain exactly one selector per registered station",
        );
    }
    for (index, (station, selector)) in value
        .stations
        .iter()
        .zip(value.selectors.iter())
        .enumerate()
    {
        let expected_prefix = format!("{}_{station}:", value.network);
        if !selector.starts_with(&expected_prefix) || selector.len() == expected_prefix.len() {
            return invalid(
                format!("feed.selectors[{index}]"),
                "must identify the paired registered network and station before a nonempty selector",
            );
        }
    }
    let selection_count = u64::try_from(value.selectors.len())
        .map_err(|_| field_error("feed.selectors", "count does not fit u64"))?;
    if value.maximum_sources < selection_count || value.maximum_sources > 256 {
        return invalid(
            "feed.maximum_sources",
            "must cover each selector and remain at most 256",
        );
    }
    let max_payload = u64::try_from(MAX_CAPTURE_PAYLOAD_BYTES)
        .map_err(|_| field_error("feed.expected_record_bytes", "platform conversion failed"))?;
    if value.expected_record_bytes == 0 || value.expected_record_bytes > max_payload {
        return invalid(
            "feed.expected_record_bytes",
            "must be inside the capture payload bound",
        );
    }
    validate_https_url("feed.metadata_source_url", &value.metadata_source_url)?;
    validate_reference("feed.preflight", &value.preflight)?;
    validate_utc(
        "feed.preflight_observed_utc_unix_nanos",
        value.preflight_observed_utc_unix_nanos,
    )?;
    if value.preflight_observed_utc_unix_nanos > frozen_utc {
        return invalid(
            "feed.preflight_observed_utc_unix_nanos",
            "preflight is later than the registration freeze",
        );
    }
    Ok(())
}

fn validate_software(value: &ActivationSoftware) -> Result<(), RawCaptureActivationError> {
    validate_git_oid("software.source_commit", &value.source_commit)?;
    validate_git_oid("software.source_tree", &value.source_tree)?;
    for (field, hash) in [
        ("software.cargo_lock_sha256", &value.cargo_lock_sha256),
        (
            "software.fuzz_cargo_lock_sha256",
            &value.fuzz_cargo_lock_sha256,
        ),
        ("software.executable_sha256", &value.executable_sha256),
        ("software.configuration_sha256", &value.configuration_sha256),
    ] {
        validate_hash(field, hash)?;
    }
    validate_reference("software.build_provenance", &value.build_provenance)?;
    validate_identifier("software.executable_name", &value.executable_name)?;
    validate_text(
        "software.rust_toolchain",
        &value.rust_toolchain,
        MAX_TEXT_BYTES,
    )?;
    require_count(
        "software.command_argv",
        value.command_argv.len(),
        1,
        MAX_ACTIVATION_COMMAND_ARGUMENTS,
    )?;
    for (index, argument) in value.command_argv.iter().enumerate() {
        validate_text(
            &format!("software.command_argv[{index}]"),
            argument,
            MAX_COMMAND_ARGUMENT_BYTES,
        )?;
    }
    validate_references(
        "software.parser_and_conformance_evidence",
        &value.parser_and_conformance_evidence,
        1,
        MAX_ACTIVATION_EVIDENCE_REFERENCES,
    )
}

fn validate_host(value: &ActivationHost) -> Result<(), RawCaptureActivationError> {
    validate_reference("host.profile", &value.profile)?;
    for (field, text) in [
        ("host.operating_system", &value.operating_system),
        ("host.architecture", &value.architecture),
        ("host.filesystem", &value.filesystem),
        ("host.runtime_identity", &value.runtime_identity),
    ] {
        validate_text(field, text, MAX_TEXT_BYTES)?;
    }
    for (field, hash) in [
        ("host.mount_options_sha256", &value.mount_options_sha256),
        (
            "host.storage_device_identity_sha256",
            &value.storage_device_identity_sha256,
        ),
        (
            "host.capture_root_identity_sha256",
            &value.capture_root_identity_sha256,
        ),
        (
            "host.ledger_root_identity_sha256",
            &value.ledger_root_identity_sha256,
        ),
    ] {
        validate_hash(field, hash)?;
    }
    if value.capture_root_identity_sha256 == value.ledger_root_identity_sha256 {
        return invalid("host", "capture and ledger roots must be identity-distinct");
    }
    if value.logical_cpu_count == 0 || value.ram_bytes == 0 || value.available_bytes == 0 {
        return invalid(
            "host",
            "CPU, RAM, and available storage facts must be nonzero",
        );
    }
    validate_reference("host.recovery_evidence", &value.recovery_evidence)?;
    validate_reference("host.long_run_evidence", &value.long_run_evidence)
}

fn validate_clock(value: &ActivationClock) -> Result<(), RawCaptureActivationError> {
    validate_reference("clock.profile", &value.profile)?;
    validate_text("clock.utc_source", &value.utc_source, MAX_TEXT_BYTES)?;
    validate_text(
        "clock.monotonic_source",
        &value.monotonic_source,
        MAX_TEXT_BYTES,
    )?;
    if value.valid_offset_max_micros == 0
        || value.valid_offset_max_micros >= value.degraded_offset_max_micros
        || value.degraded_offset_max_micros >= value.stop_offset_micros
        || value.uncertainty_max_micros == 0
        || value.monitor_interval_millis == 0
        || value.monitor_interval_millis > MAX_CAPACITY_CHECK_MILLIS
        || value.holdover_max_millis == 0
        || !value.stop_on_monitor_loss
        || !value.stop_on_sleep_resume
    {
        return invalid(
            "clock",
            "offset thresholds must be ordered and nonzero; monitor/holdover and fail-closed rules are required",
        );
    }
    Ok(())
}

fn validate_formats(value: &ActivationFormats) -> Result<(), RawCaptureActivationError> {
    for (field, identity) in [
        (
            "formats.capture_envelope_schema",
            &value.capture_envelope_schema,
        ),
        ("formats.chunk_schema", &value.chunk_schema),
        ("formats.manifest_schema", &value.manifest_schema),
        ("formats.compression", &value.compression),
        ("formats.checksum", &value.checksum),
        ("formats.reader_schema", &value.reader_schema),
        (
            "formats.capture_run_ledger_schema",
            &value.capture_run_ledger_schema,
        ),
        (
            "formats.acquisition_exposure_schema",
            &value.acquisition_exposure_schema,
        ),
        (
            "formats.application_diagnostic_schema",
            &value.application_diagnostic_schema,
        ),
        ("formats.tombstone_schema", &value.tombstone_schema),
    ] {
        validate_identifier(field, identity)?;
    }
    if !value.compressed_chunks_required || value.compression == "none" {
        return invalid(
            "formats.compression",
            "the qualified successor format must use bounded compression",
        );
    }
    if value.capture_envelope_schema.ends_with("/1")
        || value.chunk_schema.ends_with("/1")
        || value.manifest_schema.ends_with("/1")
        || value.reader_schema.ends_with("/1")
    {
        return invalid(
            "formats",
            "RT0 activation cannot select released file-heavy format 1 as its successor format",
        );
    }
    validate_reference(
        "formats.compatibility_evidence",
        &value.compatibility_evidence,
    )
}

fn validate_limits(value: &ActivationLimits) -> Result<(), RawCaptureActivationError> {
    require_range(
        "limits.maximum_run_duration_millis",
        value.maximum_run_duration_millis,
        1,
        MAX_RUN_DURATION_MILLIS,
    )?;
    require_range(
        "limits.maximum_records",
        value.maximum_records,
        1,
        MAX_RUN_RECORDS,
    )?;
    for (field, amount) in [
        (
            "limits.maximum_original_payload_bytes",
            value.maximum_original_payload_bytes,
        ),
        (
            "limits.maximum_finalized_bytes",
            value.maximum_finalized_bytes,
        ),
        (
            "limits.maximum_temporary_bytes",
            value.maximum_temporary_bytes,
        ),
        ("limits.maximum_staging_bytes", value.maximum_staging_bytes),
    ] {
        require_range(field, amount, 1, MAX_RUN_BYTES)?;
    }
    require_range(
        "limits.maximum_file_count",
        value.maximum_file_count,
        1,
        MAX_RUN_FILES,
    )?;
    let maximum_payload = u64::try_from(MAX_CAPTURE_PAYLOAD_BYTES)
        .map_err(|_| field_error("limits.maximum_payload_bytes", "platform conversion failed"))?;
    require_range(
        "limits.maximum_payload_bytes",
        value.maximum_payload_bytes,
        1,
        maximum_payload,
    )?;
    require_range(
        "limits.maximum_in_flight_records",
        value.maximum_in_flight_records,
        1,
        MAX_QUEUE_CAPACITY,
    )?;
    for (field, capacity) in [
        (
            "limits.priority_queue_capacity",
            value.priority_queue_capacity,
        ),
        (
            "limits.persistence_queue_capacity",
            value.persistence_queue_capacity,
        ),
    ] {
        require_range(field, capacity, 1, MAX_QUEUE_CAPACITY)?;
    }
    if value.priority_queue_capacity != value.persistence_queue_capacity
        || value.maximum_in_flight_records > value.priority_queue_capacity
    {
        return invalid(
            "limits",
            "branch queues must be equal and cover every in-flight record",
        );
    }
    for (field, wait) in [
        ("limits.priority_wait_millis", value.priority_wait_millis),
        (
            "limits.persistence_wait_millis",
            value.persistence_wait_millis,
        ),
    ] {
        require_range(field, wait, 1, MAX_QUEUE_WAIT_MILLIS)?;
    }
    require_range(
        "limits.shutdown_drain_millis",
        value.shutdown_drain_millis,
        1,
        MAX_SHUTDOWN_MILLIS,
    )?;
    require_range(
        "limits.maximum_exposure_events",
        value.maximum_exposure_events,
        1,
        eew_capture::MAX_ACQUISITION_EXPOSURE_EVENTS,
    )?;
    let maximum_exposure_bytes =
        u64::try_from(MAX_ACQUISITION_EXPOSURE_OBJECT_BYTES).map_err(|_| {
            field_error(
                "limits.maximum_exposure_object_bytes",
                "platform conversion failed",
            )
        })?;
    require_range(
        "limits.maximum_exposure_object_bytes",
        value.maximum_exposure_object_bytes,
        1,
        maximum_exposure_bytes,
    )?;
    require_range(
        "limits.maximum_reconnects",
        value.maximum_reconnects,
        0,
        MAX_RECONNECT_OR_RETRY_COUNT,
    )?;
    require_range(
        "limits.maximum_retries",
        value.maximum_retries,
        0,
        MAX_RECONNECT_OR_RETRY_COUNT,
    )?;
    require_range(
        "limits.capacity_check_interval_millis",
        value.capacity_check_interval_millis,
        1,
        MAX_CAPACITY_CHECK_MILLIS,
    )?;
    if value.warning_free_bytes <= value.stop_free_bytes {
        return invalid(
            "limits.warning_free_bytes",
            "must be greater than stop_free_bytes",
        );
    }
    let stop_required = value
        .maximum_staging_bytes
        .checked_add(value.reserved_operator_bytes)
        .ok_or_else(|| field_error("limits.stop_free_bytes", "required space overflows"))?;
    if value.stop_free_bytes < stop_required {
        return invalid(
            "limits.stop_free_bytes",
            "must cover maximum staging plus operator reserve",
        );
    }
    let available_required = value
        .maximum_finalized_bytes
        .checked_add(value.maximum_staging_bytes)
        .and_then(|sum| sum.checked_add(value.reserved_operator_bytes))
        .ok_or_else(|| field_error("limits.available_bytes", "required space overflows"))?;
    if value.available_bytes < available_required {
        return invalid(
            "limits.available_bytes",
            "must cover finalized, staging, and operator-reserve bytes",
        );
    }
    Ok(())
}

fn validate_retention(
    value: &ActivationRetention,
    frozen_utc: i64,
) -> Result<(), RawCaptureActivationError> {
    require_range(
        "retention.maximum_local_retention_seconds",
        value.maximum_local_retention_seconds,
        1,
        MAX_LOCAL_RETENTION_SECONDS,
    )?;
    validate_utc(
        "retention.retention_expiry_utc_unix_nanos",
        value.retention_expiry_utc_unix_nanos,
    )?;
    validate_utc(
        "retention.deletion_deadline_utc_unix_nanos",
        value.deletion_deadline_utc_unix_nanos,
    )?;
    if value.retention_expiry_utc_unix_nanos <= frozen_utc
        || value.deletion_deadline_utc_unix_nanos < value.retention_expiry_utc_unix_nanos
    {
        return invalid(
            "retention",
            "expiry must follow freeze and deletion deadline cannot precede expiry",
        );
    }
    validate_identifier("retention.access_identity", &value.access_identity)?;
    validate_sorted_text(
        "retention.authorized_readers",
        &value.authorized_readers,
        16,
        MAX_IDENTIFIER_BYTES,
    )?;
    if value
        .authorized_readers
        .binary_search(&value.access_identity)
        .is_err()
    {
        return invalid(
            "retention.authorized_readers",
            "must include retention.access_identity",
        );
    }
    validate_reference("retention.deletion_procedure", &value.deletion_procedure)?;
    validate_identifier("retention.tombstone_schema", &value.tombstone_schema)?;
    if value.automatic_deletion
        || value.secure_erasure_claimed
        || value.unregistered_sync_or_upload_permitted
    {
        return invalid(
            "retention",
            "automatic deletion, unsupported secure erasure, and unregistered sync/upload are prohibited",
        );
    }
    if value.backup == ActivationBackupRule::EncryptedApproved
        && value.encryption != ActivationEncryptionDisposition::Required
    {
        return invalid(
            "retention.backup",
            "an approved backup requires at-rest encryption",
        );
    }
    Ok(())
}

fn validate_operations(
    value: &ActivationOperations,
    registration_owner: &str,
    reviews: &ActivationReviews,
    host: &ActivationHost,
) -> Result<(), RawCaptureActivationError> {
    for (field, owner) in [
        ("operations.start_owner", &value.start_owner),
        ("operations.stop_owner", &value.stop_owner),
        ("operations.incident_owner", &value.incident_owner),
    ] {
        validate_text(field, owner, MAX_TEXT_BYTES)?;
    }
    if value.start_owner != registration_owner {
        return invalid(
            "operations.start_owner",
            "must equal the accountable registration owner",
        );
    }
    if value.stop_owner != reviews.operations.reviewer {
        return invalid(
            "operations.stop_owner",
            "must equal the accountable operations reviewer",
        );
    }
    if value.incident_owner != reviews.security.reviewer {
        return invalid(
            "operations.incident_owner",
            "must equal the accountable security reviewer",
        );
    }
    validate_reference("operations.incident_procedure", &value.incident_procedure)?;
    validate_reference(
        "operations.revocation_procedure",
        &value.revocation_procedure,
    )?;
    validate_identifier("operations.result_schema", &value.result_schema)?;
    validate_file_name(
        "operations.machine_report_file_name",
        &value.machine_report_file_name,
    )?;
    validate_file_name(
        "operations.human_report_file_name",
        &value.human_report_file_name,
    )?;
    if value.machine_report_file_name == value.human_report_file_name {
        return invalid(
            "operations",
            "machine and human report file names must differ",
        );
    }
    validate_hash(
        "operations.output_root_identity_sha256",
        &value.output_root_identity_sha256,
    )?;
    if value.output_root_identity_sha256 == host.capture_root_identity_sha256
        || value.output_root_identity_sha256 == host.ledger_root_identity_sha256
    {
        return invalid(
            "operations.output_root_identity_sha256",
            "result output must be identity-distinct from raw and ledger roots",
        );
    }
    validate_identifier("operations.metrics_schema", &value.metrics_schema)?;
    validate_reference("operations.metrics_contract", &value.metrics_contract)?;
    validate_reference("operations.logging_contract", &value.logging_contract)?;
    if !value.redacted_logging_required
        || value.raw_payload_logging_permitted
        || value.credential_logging_permitted
        || value.restricted_metadata_logging_permitted
        || value.local_path_logging_permitted
    {
        return invalid(
            "operations.logging_contract",
            "redaction is required and raw payload, credential, restricted metadata, and local-path logging are prohibited",
        );
    }
    let rules = &value.stop_rules;
    if !rules.terms_or_rights_change
        || !rules.endpoint_or_selector_mismatch
        || !rules.clock_invalid
        || !rules.any_registered_limit_reached
        || !rules.framing_or_integrity_failure
        || !rules.credential_payload_or_path_leak
        || !rules.provider_requests_stop_or_rate_limits
        || !rules.accounting_or_finalization_failure
    {
        return invalid(
            "operations.stop_rules",
            "every registered stop rule is required",
        );
    }
    Ok(())
}

fn validate_gate_decisions(
    values: &[ActivationGateDecision],
) -> Result<(), RawCaptureActivationError> {
    const EXPECTED: [ActivationGate; 11] = [
        ActivationGate::G01,
        ActivationGate::G02,
        ActivationGate::G03,
        ActivationGate::G04,
        ActivationGate::G05,
        ActivationGate::G06,
        ActivationGate::G07,
        ActivationGate::G08,
        ActivationGate::G09,
        ActivationGate::G10,
        ActivationGate::G11,
    ];
    if values.len() != EXPECTED.len() {
        return invalid(
            "gate_decisions",
            "must contain exactly one ordered decision for G01 through G11",
        );
    }
    for (index, (value, expected)) in values.iter().zip(EXPECTED).enumerate() {
        if value.gate != expected || value.verdict != ActivationGateVerdict::Pass {
            return invalid(
                format!("gate_decisions[{index}]"),
                "gate identity/order must be exact and verdict must be pass",
            );
        }
        validate_references(
            &format!("gate_decisions[{index}].evidence"),
            &value.evidence,
            1,
            MAX_ACTIVATION_EVIDENCE_REFERENCES,
        )?;
        validate_reference(
            &format!("gate_decisions[{index}].decision"),
            &value.decision,
        )?;
    }
    Ok(())
}

fn validate_claims(value: &ActivationClaimLimits) -> Result<(), RawCaptureActivationError> {
    if !value.experimental
        || value.provider_qualified
        || value.complete_exposure
        || value.scientific_processing
        || value.detector_accuracy
        || value.event_detection
        || value.warning_capability
        || value.latency_claim
        || value.availability_claim
        || value.operationally_qualified
        || value.public_alert_distribution
        || value.protective_automation
    {
        return invalid(
            "claims",
            "RT0 must remain experimental with every provider, exposure, science, warning, latency, availability, operational, distribution, and automation claim false",
        );
    }
    Ok(())
}

fn validate_references(
    field: &str,
    values: &[ActivationEvidenceReference],
    minimum: usize,
    maximum: usize,
) -> Result<(), RawCaptureActivationError> {
    require_count(field, values.len(), minimum, maximum)?;
    let mut previous = None;
    for (index, value) in values.iter().enumerate() {
        validate_reference(&format!("{field}[{index}]"), value)?;
        require_strict_order(field, previous, &value.id)?;
        previous = Some(value.id.as_str());
    }
    Ok(())
}

fn validate_reference(
    field: &str,
    value: &ActivationEvidenceReference,
) -> Result<(), RawCaptureActivationError> {
    validate_identifier(&format!("{field}.id"), &value.id)?;
    validate_hash(&format!("{field}.sha256"), &value.sha256)
}

fn validate_hash(field: &str, value: &str) -> Result<(), RawCaptureActivationError> {
    let canonical = ContentHash::from_hex(value)
        .map_err(|error| field_error(field, error.to_string()))?
        .to_hex();
    if canonical != value {
        return invalid(field, "hash is not canonical lower-case hexadecimal");
    }
    Ok(())
}

fn validate_git_oid(field: &str, value: &str) -> Result<(), RawCaptureActivationError> {
    if value.len() != 40
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return invalid(field, "expected exactly 40 lower-case hexadecimal digits");
    }
    Ok(())
}

fn validate_utc(field: &str, value: i64) -> Result<(), RawCaptureActivationError> {
    UtcTimestamp::from_unix_nanos(value)
        .map(|_| ())
        .map_err(|error| field_error(field, error.to_string()))
}

fn validate_identifier(field: &str, value: &str) -> Result<(), RawCaptureActivationError> {
    if value.is_empty()
        || value.len() > MAX_IDENTIFIER_BYTES
        || value.trim() != value
        || !value.is_ascii()
        || !value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'/' | b':' | b'+')
        })
    {
        return invalid(
            field,
            "must be bounded, trimmed ASCII using alphanumeric or ._-/+: characters",
        );
    }
    Ok(())
}

fn validate_text(
    field: &str,
    value: &str,
    maximum: usize,
) -> Result<(), RawCaptureActivationError> {
    if value.is_empty()
        || value.len() > maximum
        || value.trim() != value
        || value.chars().any(char::is_control)
    {
        return invalid(
            field,
            "must be nonempty, bounded, trimmed, and control-free",
        );
    }
    Ok(())
}

fn validate_https_url(field: &str, value: &str) -> Result<(), RawCaptureActivationError> {
    validate_text(field, value, MAX_URL_BYTES)?;
    if !value.starts_with("https://")
        || value[8..].is_empty()
        || value.contains(char::is_whitespace)
    {
        return invalid(field, "must be an absolute HTTPS URL without whitespace");
    }
    Ok(())
}

fn validate_host_name(field: &str, value: &str) -> Result<(), RawCaptureActivationError> {
    if value.is_empty()
        || value.len() > 253
        || value.trim() != value
        || value.bytes().any(|byte| byte.is_ascii_uppercase())
        || !value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'-')
        })
        || value.starts_with('.')
        || value.ends_with('.')
    {
        return invalid(
            field,
            "must be a bounded canonical lower-case DNS host name",
        );
    }
    Ok(())
}

fn validate_network_code(field: &str, value: &str) -> Result<(), RawCaptureActivationError> {
    if !(1..=2).contains(&value.len())
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
    {
        return invalid(
            field,
            "must be a one- or two-character upper-case FDSN code",
        );
    }
    Ok(())
}

fn validate_sorted_codes(
    field: &str,
    values: &[String],
    maximum: usize,
) -> Result<(), RawCaptureActivationError> {
    require_count(field, values.len(), 1, maximum)?;
    let mut previous = None;
    for (index, value) in values.iter().enumerate() {
        if value.is_empty()
            || value.len() > 8
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
        {
            return invalid(format!("{field}[{index}]"), "invalid station code");
        }
        require_strict_order(field, previous, value)?;
        previous = Some(value.as_str());
    }
    Ok(())
}

fn validate_sorted_text(
    field: &str,
    values: &[String],
    maximum_count: usize,
    maximum_bytes: usize,
) -> Result<(), RawCaptureActivationError> {
    require_count(field, values.len(), 1, maximum_count)?;
    let mut previous = None;
    for (index, value) in values.iter().enumerate() {
        validate_text(&format!("{field}[{index}]"), value, maximum_bytes)?;
        require_strict_order(field, previous, value)?;
        previous = Some(value.as_str());
    }
    Ok(())
}

fn validate_file_name(field: &str, value: &str) -> Result<(), RawCaptureActivationError> {
    validate_text(field, value, 255)?;
    if value == "."
        || value == ".."
        || value.contains('/')
        || value.contains('\\')
        || value.contains(':')
    {
        return invalid(field, "must be a single safe file name without a path");
    }
    Ok(())
}

fn require_count(
    field: &str,
    observed: usize,
    minimum: usize,
    maximum: usize,
) -> Result<(), RawCaptureActivationError> {
    if !(minimum..=maximum).contains(&observed) {
        return invalid(
            field,
            format!("count {observed} is outside {minimum}..={maximum}"),
        );
    }
    Ok(())
}

fn require_range(
    field: &str,
    observed: u64,
    minimum: u64,
    maximum: u64,
) -> Result<(), RawCaptureActivationError> {
    if !(minimum..=maximum).contains(&observed) {
        return invalid(
            field,
            format!("value {observed} is outside {minimum}..={maximum}"),
        );
    }
    Ok(())
}

fn require_strict_order(
    field: &str,
    previous: Option<&str>,
    current: &str,
) -> Result<(), RawCaptureActivationError> {
    if previous.is_some_and(|value| value >= current) {
        return invalid(field, "entries must be strictly byte-sorted and unique");
    }
    Ok(())
}

fn field_error(field: impl Into<String>, reason: impl Into<String>) -> RawCaptureActivationError {
    RawCaptureActivationError::InvalidField {
        field: field.into(),
        reason: reason.into(),
    }
}

fn invalid<T>(
    field: impl Into<String>,
    reason: impl Into<String>,
) -> Result<T, RawCaptureActivationError> {
    Err(field_error(field, reason))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FREEZE: i64 = 1_800_000_000_000_000_000;

    fn hash(value: u8) -> String {
        format!("{value:064x}")
    }

    fn reference(id: &str, value: u8) -> ActivationEvidenceReference {
        ActivationEvidenceReference {
            id: id.to_owned(),
            sha256: hash(value),
        }
    }

    fn approval(name: &str, id: &str, value: u8) -> ActivationReviewApproval {
        ActivationReviewApproval {
            reviewer: name.to_owned(),
            reviewed_utc_unix_nanos: FREEZE - 1,
            review: reference(id, value),
        }
    }

    fn valid_activation() -> RawCaptureActivation {
        let gate_decisions = [
            ActivationGate::G01,
            ActivationGate::G02,
            ActivationGate::G03,
            ActivationGate::G04,
            ActivationGate::G05,
            ActivationGate::G06,
            ActivationGate::G07,
            ActivationGate::G08,
            ActivationGate::G09,
            ActivationGate::G10,
            ActivationGate::G11,
        ]
        .into_iter()
        .enumerate()
        .map(|(index, gate)| {
            let hash_index = u8::try_from(index).expect("eleven gates fit in u8");
            ActivationGateDecision {
                gate,
                verdict: ActivationGateVerdict::Pass,
                evidence: vec![reference(
                    &format!("g{:02}-evidence", index + 1),
                    hash_index + 20,
                )],
                decision: reference(&format!("g{:02}-decision", index + 1), hash_index + 40),
            }
        })
        .collect();
        RawCaptureActivation {
            schema_version: RAW_CAPTURE_ACTIVATION_SCHEMA.to_owned(),
            identity: ActivationIdentity {
                registration_id: "rt0-fr-0001".to_owned(),
                release_stage: ActivationReleaseStage::R1LiveCaptureInternalShadow,
                readiness_level: ActivationReadinessLevel::Rt0RawAcquisitionShadow,
                frozen_utc_unix_nanos: FREEZE,
                owner: "Research operator".to_owned(),
                activation_adr: reference("adr-activation", 1),
                authority_record: reference("user-authority", 2),
                reviews: ActivationReviews {
                    data_provenance: approval("Data reviewer", "review-data", 3),
                    security: approval("Security reviewer", "review-security", 4),
                    engineering: approval("Engineering reviewer", "review-engineering", 5),
                    operations: approval("Operations reviewer", "review-operations", 6),
                    independent_security: approval(
                        "Independent security reviewer",
                        "review-independent-security",
                        7,
                    ),
                    independent_operations: approval(
                        "Independent operations reviewer",
                        "review-independent-operations",
                        8,
                    ),
                },
            },
            rights: ActivationRights {
                artifact: reference("provider-rights", 9),
                license_spdx: "CC-BY-4.0".to_owned(),
                network_doi: "10.15778/RESIF.FR".to_owned(),
                attribution_text: "Epos-France network FR, doi:10.15778/RESIF.FR".to_owned(),
                documents: vec![ActivationSourceDocument {
                    id: "data-policy".to_owned(),
                    url: "https://example.test/data-policy".to_owned(),
                    retrieved_utc_unix_nanos: FREEZE - 2,
                    body_sha256: hash(10),
                    body_bytes: 100,
                    body_retained: false,
                }],
                open_data_only: true,
                restricted_data_prohibited: true,
                provider_contact_permitted: true,
                inventory_preflight_permitted: true,
                raw_waveform_request_permitted: true,
                local_retention_permitted: true,
                derived_statistics_permitted: true,
                redistribution: ActivationRedistributionDisposition::Prohibited,
                fair_use_single_connection: true,
                rights_recheck_deadline_utc_unix_nanos: FREEZE + 1_000_000_000,
            },
            feed: ActivationFeed {
                region_id: "metropolitan-france".to_owned(),
                region_adr: reference("adr-0026", 11),
                provider_id: "epos-france-direct".to_owned(),
                endpoint_host: "rtserve.resif.fr".to_owned(),
                endpoint_port: 18_000,
                protocol: ActivationSeedLinkProtocol::SeedLink31,
                transport_security: ActivationTransportSecurity::Plaintext,
                credential_permitted: false,
                network: "FR".to_owned(),
                permanent_open_network_only: true,
                stations: vec!["ABJF".to_owned(), "AGO".to_owned(), "ARGR".to_owned()],
                selectors: vec![
                    "FR_ABJF:00HH?.D".to_owned(),
                    "FR_AGO:00HH?.D".to_owned(),
                    "FR_ARGR:00HH?.D".to_owned(),
                ],
                maximum_sources: 9,
                expected_record_bytes: 512,
                metadata_source_url: "https://example.test/fdsn/station".to_owned(),
                preflight: reference("no-retention-preflight", 12),
                preflight_observed_utc_unix_nanos: FREEZE - 1,
                failover_permitted: false,
            },
            software: ActivationSoftware {
                source_commit: "1".repeat(40),
                source_tree: "2".repeat(40),
                cargo_lock_sha256: hash(13),
                fuzz_cargo_lock_sha256: hash(14),
                build_provenance: reference("build-provenance", 15),
                executable_name: "eewctl".to_owned(),
                executable_sha256: hash(16),
                configuration_sha256: hash(17),
                rust_toolchain: "1.97.0-x86_64-pc-windows-msvc".to_owned(),
                command_argv: vec![
                    "eewctl".to_owned(),
                    "provider".to_owned(),
                    "capture".to_owned(),
                ],
                parser_and_conformance_evidence: vec![reference("parser-evidence", 18)],
            },
            host: ActivationHost {
                profile: reference("host-profile", 19),
                operating_system: "Windows 11".to_owned(),
                architecture: "x86_64".to_owned(),
                filesystem: "NTFS".to_owned(),
                mount_options_sha256: hash(20),
                storage_device_identity_sha256: hash(21),
                runtime_identity: "least-privilege-rt0".to_owned(),
                logical_cpu_count: 8,
                ram_bytes: 16 * 1024 * 1024 * 1024,
                available_bytes: 40 * 1024 * 1024,
                capture_root_identity_sha256: hash(22),
                ledger_root_identity_sha256: hash(23),
                recovery_evidence: reference("recovery-evidence", 24),
                long_run_evidence: reference("long-run-evidence", 25),
            },
            clock: ActivationClock {
                profile: reference("clock-profile", 26),
                utc_source: "authenticated OS time service".to_owned(),
                monotonic_source: "std::time::Instant".to_owned(),
                valid_offset_max_micros: 1_000,
                degraded_offset_max_micros: 10_000,
                stop_offset_micros: 100_000,
                uncertainty_max_micros: 1_000,
                monitor_interval_millis: 1_000,
                holdover_max_millis: 10_000,
                stop_on_monitor_loss: true,
                stop_on_sleep_resume: true,
            },
            formats: ActivationFormats {
                capture_envelope_schema: "eew.capture-envelope/2".to_owned(),
                chunk_schema: "eew.capture-chunk/2".to_owned(),
                manifest_schema: "eew.capture-manifest/2".to_owned(),
                compression: "eew.capture-compression.zlib-deflate/1".to_owned(),
                checksum: "sha256".to_owned(),
                reader_schema: "eew.capture-reader/2".to_owned(),
                capture_run_ledger_schema: "eew.capture-run-ledger/2".to_owned(),
                acquisition_exposure_schema: "eew.acquisition-exposure/1".to_owned(),
                application_diagnostic_schema: "eew.acquisition.application-final/1".to_owned(),
                tombstone_schema: "eew.capture-retention-tombstone/1".to_owned(),
                compressed_chunks_required: true,
                compatibility_evidence: reference("format-compatibility", 27),
            },
            limits: ActivationLimits {
                maximum_run_duration_millis: 60_000,
                maximum_records: 1_000,
                maximum_original_payload_bytes: 1_000_000,
                maximum_finalized_bytes: 10 * 1024 * 1024,
                maximum_temporary_bytes: 2 * 1024 * 1024,
                maximum_file_count: 1_000,
                maximum_payload_bytes: 4_096,
                maximum_in_flight_records: 8,
                priority_queue_capacity: 8,
                persistence_queue_capacity: 8,
                priority_wait_millis: 1,
                persistence_wait_millis: 1,
                shutdown_drain_millis: 10_000,
                maximum_exposure_events: 10_000,
                maximum_exposure_object_bytes: 64 * 1024,
                maximum_reconnects: 0,
                maximum_retries: 0,
                capacity_check_interval_millis: 1_000,
                maximum_staging_bytes: 4 * 1024 * 1024,
                warning_free_bytes: 16 * 1024 * 1024,
                stop_free_bytes: 8 * 1024 * 1024,
                reserved_operator_bytes: 4 * 1024 * 1024,
                available_bytes: 40 * 1024 * 1024,
            },
            retention: ActivationRetention {
                initial_tier: ActivationRetentionTier::HotLocal,
                maximum_local_retention_seconds: 86_400,
                retention_expiry_utc_unix_nanos: FREEZE + 2_000_000_000,
                deletion_deadline_utc_unix_nanos: FREEZE + 3_000_000_000,
                access_identity: "rt0-local-operator".to_owned(),
                authorized_readers: vec!["rt0-local-operator".to_owned()],
                encryption: ActivationEncryptionDisposition::NotRequiredApproved,
                backup: ActivationBackupRule::Prohibited,
                deletion_procedure: reference("deletion-procedure", 28),
                tombstone_schema: "eew.capture-retention-tombstone/1".to_owned(),
                automatic_deletion: false,
                secure_erasure_claimed: false,
                unregistered_sync_or_upload_permitted: false,
            },
            operations: ActivationOperations {
                start_owner: "Research operator".to_owned(),
                stop_owner: "Operations reviewer".to_owned(),
                incident_owner: "Security reviewer".to_owned(),
                incident_procedure: reference("incident-procedure", 29),
                revocation_procedure: reference("revocation-procedure", 30),
                result_schema: "eew.rt0-result/1".to_owned(),
                machine_report_file_name: "rt0-result.json".to_owned(),
                human_report_file_name: "rt0-result.md".to_owned(),
                output_root_identity_sha256: hash(31),
                metrics_schema: "eew.rt0-metrics/1".to_owned(),
                metrics_contract: reference("metrics-contract", 32),
                logging_contract: reference("logging-contract", 33),
                redacted_logging_required: true,
                raw_payload_logging_permitted: false,
                credential_logging_permitted: false,
                restricted_metadata_logging_permitted: false,
                local_path_logging_permitted: false,
                stop_rules: ActivationStopRules {
                    terms_or_rights_change: true,
                    endpoint_or_selector_mismatch: true,
                    clock_invalid: true,
                    any_registered_limit_reached: true,
                    framing_or_integrity_failure: true,
                    credential_payload_or_path_leak: true,
                    provider_requests_stop_or_rate_limits: true,
                    accounting_or_finalization_failure: true,
                },
            },
            gate_decisions,
            claims: ActivationClaimLimits {
                experimental: true,
                provider_qualified: false,
                complete_exposure: false,
                scientific_processing: false,
                detector_accuracy: false,
                event_detection: false,
                warning_capability: false,
                latency_claim: false,
                availability_claim: false,
                operationally_qualified: false,
                public_alert_distribution: false,
                protective_automation: false,
            },
        }
    }

    fn canonical(value: &RawCaptureActivation) -> Vec<u8> {
        serde_json::to_vec(value).expect("test activation must serialize")
    }

    #[test]
    fn valid_activation_is_canonical_hash_bound_and_still_non_scientific() {
        let value = valid_activation();
        let bytes = canonical(&value);
        let validated = verify_raw_capture_activation_bytes(&bytes).expect("valid activation");
        assert_eq!(validated.record(), &value);
        assert_eq!(validated.registration_id(), "rt0-fr-0001");
        assert_eq!(
            validated.canonical_sha256(),
            ContentHash::from_bytes(Sha256::digest(&bytes).into())
        );
        assert!(!validated.record().claims.scientific_processing);
        assert!(!validated.record().claims.warning_capability);
    }

    #[test]
    fn unknown_schema_unknown_field_and_noncanonical_json_fail() {
        let value = valid_activation();
        let mut unknown_schema = value.clone();
        unknown_schema.schema_version = "eew.raw-capture.activation/2".to_owned();
        assert!(matches!(
            verify_raw_capture_activation_bytes(&canonical(&unknown_schema)),
            Err(RawCaptureActivationError::UnsupportedSchema { .. })
        ));

        let mut json: serde_json::Value = serde_json::from_slice(&canonical(&value)).unwrap();
        json.as_object_mut()
            .unwrap()
            .insert("unknown".to_owned(), serde_json::Value::Bool(true));
        assert!(matches!(
            verify_raw_capture_activation_bytes(&serde_json::to_vec(&json).unwrap()),
            Err(RawCaptureActivationError::Json(_))
        ));

        let pretty = serde_json::to_vec_pretty(&value).unwrap();
        assert!(matches!(
            verify_raw_capture_activation_bytes(&pretty),
            Err(RawCaptureActivationError::NonCanonical)
        ));
    }

    #[test]
    fn empty_and_overlimit_inputs_fail_before_unbounded_parse() {
        assert!(matches!(
            verify_raw_capture_activation_bytes(&[]),
            Err(RawCaptureActivationError::Empty)
        ));
        let bytes = vec![b' '; MAX_RAW_CAPTURE_ACTIVATION_BYTES + 1];
        assert!(matches!(
            verify_raw_capture_activation_bytes(&bytes),
            Err(RawCaptureActivationError::TooLarge { .. })
        ));
    }

    #[test]
    fn all_eleven_gate_passes_are_required_in_exact_order() {
        let mut value = valid_activation();
        value.gate_decisions.pop();
        assert!(verify_raw_capture_activation_bytes(&canonical(&value)).is_err());

        let mut value = valid_activation();
        value.gate_decisions.swap(0, 1);
        assert!(verify_raw_capture_activation_bytes(&canonical(&value)).is_err());

        let mut value = valid_activation();
        value.gate_decisions[0].evidence.clear();
        assert!(verify_raw_capture_activation_bytes(&canonical(&value)).is_err());
    }

    #[test]
    fn plaintext_credentials_restricted_data_and_failover_are_refused() {
        let mut value = valid_activation();
        value.feed.credential_permitted = true;
        assert!(verify_raw_capture_activation_bytes(&canonical(&value)).is_err());

        let mut value = valid_activation();
        value.rights.restricted_data_prohibited = false;
        assert!(verify_raw_capture_activation_bytes(&canonical(&value)).is_err());

        let mut value = valid_activation();
        value.feed.failover_permitted = true;
        assert!(verify_raw_capture_activation_bytes(&canonical(&value)).is_err());
    }

    #[test]
    fn evidence_and_feed_lists_must_be_sorted_unique_and_bounded() {
        let mut value = valid_activation();
        value.feed.stations.swap(0, 1);
        assert!(verify_raw_capture_activation_bytes(&canonical(&value)).is_err());

        let mut value = valid_activation();
        value.software.parser_and_conformance_evidence =
            vec![reference("z-evidence", 1), reference("a-evidence", 2)];
        assert!(verify_raw_capture_activation_bytes(&canonical(&value)).is_err());

        let mut value = valid_activation();
        value.rights.documents[0].body_retained = true;
        assert!(verify_raw_capture_activation_bytes(&canonical(&value)).is_err());
    }

    #[test]
    fn independent_reviewers_cannot_alias_owners_or_each_other() {
        let mut value = valid_activation();
        value.identity.reviews.independent_security.reviewer = value.identity.owner.clone();
        assert!(verify_raw_capture_activation_bytes(&canonical(&value)).is_err());

        let mut value = valid_activation();
        value.identity.reviews.independent_operations.reviewer =
            value.identity.reviews.independent_security.reviewer.clone();
        assert!(verify_raw_capture_activation_bytes(&canonical(&value)).is_err());
    }

    #[test]
    fn capacity_arithmetic_and_queue_ownership_are_checked() {
        let mut value = valid_activation();
        value.limits.warning_free_bytes = value.limits.stop_free_bytes;
        assert!(verify_raw_capture_activation_bytes(&canonical(&value)).is_err());

        let mut value = valid_activation();
        value.limits.persistence_queue_capacity = 7;
        assert!(verify_raw_capture_activation_bytes(&canonical(&value)).is_err());

        let mut value = valid_activation();
        value.host.available_bytes -= 1;
        assert!(verify_raw_capture_activation_bytes(&canonical(&value)).is_err());

        let mut value = valid_activation();
        value.feed.expected_record_bytes = value.limits.maximum_payload_bytes + 1;
        assert!(verify_raw_capture_activation_bytes(&canonical(&value)).is_err());
    }

    #[test]
    fn clock_thresholds_and_temporal_order_are_fail_closed() {
        let mut value = valid_activation();
        value.clock.degraded_offset_max_micros = value.clock.valid_offset_max_micros;
        assert!(verify_raw_capture_activation_bytes(&canonical(&value)).is_err());

        let mut value = valid_activation();
        value.rights.rights_recheck_deadline_utc_unix_nanos = FREEZE;
        assert!(verify_raw_capture_activation_bytes(&canonical(&value)).is_err());

        let mut value = valid_activation();
        value.identity.reviews.security.reviewed_utc_unix_nanos = FREEZE + 1;
        assert!(verify_raw_capture_activation_bytes(&canonical(&value)).is_err());
    }

    #[test]
    fn format_one_uncompressed_and_unsafe_retention_are_refused() {
        let mut value = valid_activation();
        value.formats.capture_envelope_schema = "eew.capture-envelope/1".to_owned();
        assert!(verify_raw_capture_activation_bytes(&canonical(&value)).is_err());

        let mut value = valid_activation();
        value.formats.compression = "none".to_owned();
        assert!(verify_raw_capture_activation_bytes(&canonical(&value)).is_err());

        let mut value = valid_activation();
        value.retention.unregistered_sync_or_upload_permitted = true;
        assert!(verify_raw_capture_activation_bytes(&canonical(&value)).is_err());

        let mut value = valid_activation();
        value.retention.tombstone_schema = "eew.capture-retention-tombstone/2".to_owned();
        assert!(verify_raw_capture_activation_bytes(&canonical(&value)).is_err());

        let mut value = valid_activation();
        value.retention.authorized_readers = vec!["different-reader".to_owned()];
        assert!(verify_raw_capture_activation_bytes(&canonical(&value)).is_err());
    }

    #[test]
    fn feed_owners_output_and_logging_are_cross_bound() {
        let mut value = valid_activation();
        value.feed.selectors[0] = "FR_AAA:00HH?.D".to_owned();
        assert!(verify_raw_capture_activation_bytes(&canonical(&value)).is_err());

        let mut value = valid_activation();
        value.operations.stop_owner = "Different operator".to_owned();
        assert!(verify_raw_capture_activation_bytes(&canonical(&value)).is_err());

        let mut value = valid_activation();
        value.operations.output_root_identity_sha256 =
            value.host.capture_root_identity_sha256.clone();
        assert!(verify_raw_capture_activation_bytes(&canonical(&value)).is_err());

        let mut value = valid_activation();
        value.operations.raw_payload_logging_permitted = true;
        assert!(verify_raw_capture_activation_bytes(&canonical(&value)).is_err());
    }

    #[test]
    fn every_science_warning_latency_and_operational_claim_is_fixed_false() {
        let mut value = valid_activation();
        value.claims.warning_capability = true;
        assert!(verify_raw_capture_activation_bytes(&canonical(&value)).is_err());

        let mut value = valid_activation();
        value.claims.latency_claim = true;
        assert!(verify_raw_capture_activation_bytes(&canonical(&value)).is_err());

        let mut value = valid_activation();
        value.claims.experimental = false;
        assert!(verify_raw_capture_activation_bytes(&canonical(&value)).is_err());
    }
}
