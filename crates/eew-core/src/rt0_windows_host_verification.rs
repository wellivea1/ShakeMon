//! Strict, path-free verification contract for remediating one failed Windows
//! RT0 reference-host candidate.
//!
//! This module performs no platform I/O and grants no mutation, provider-contact,
//! reference-host, or activation authority. A separate verifier may retain
//! protected local evidence and supply only the canonical facts defined here.

use std::collections::BTreeSet;

use eew_domain::{ContentHash, UtcTimestamp};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::{
    rt0_control::Rt0ClaimLimits,
    rt0_reference_host::{
        Rt0ClockMonitorStatus, Rt0ReferenceClockObservation, Rt0ReferenceHostNoGoReason,
        Rt0ReferenceHostProbeDisposition, ValidatedRt0ReferenceHostProbeResult,
    },
};

/// Exact immutable verification-registration schema.
pub const RT0_WINDOWS_HOST_VERIFICATION_REGISTRATION_SCHEMA: &str =
    "eew.rt0-windows-host-verification-registration/1";
/// Exact path-free verification-observation schema.
pub const RT0_WINDOWS_HOST_VERIFICATION_OBSERVATION_SCHEMA: &str =
    "eew.rt0-windows-host-verification-observation/1";
/// Exact redacted verification-result schema.
pub const RT0_WINDOWS_HOST_VERIFICATION_RESULT_SCHEMA: &str =
    "eew.rt0-windows-host-verification-result/1";
/// Maximum registration bytes accepted before deserialization.
pub const MAX_RT0_WINDOWS_HOST_VERIFICATION_REGISTRATION_BYTES: usize = 128 * 1024;
/// Maximum result bytes accepted before deserialization.
pub const MAX_RT0_WINDOWS_HOST_VERIFICATION_RESULT_BYTES: usize = 512 * 1024;

const MAX_OBSERVATIONS: usize = 4;
const MIN_OBSERVATIONS: usize = 2;
const MAX_IDENTIFIER_BYTES: usize = 128;
const MAX_PRIVATE_EVIDENCE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_OBSERVATION_SEQUENCE: u64 = 1_000_000;
const REQUIRED_BASELINE_REASONS: [Rt0ReferenceHostNoGoReason; 4] = [
    Rt0ReferenceHostNoGoReason::ProbeFailure,
    Rt0ReferenceHostNoGoReason::UnsafeFilesystem,
    Rt0ReferenceHostNoGoReason::UnsafeAcl,
    Rt0ReferenceHostNoGoReason::ClockMonitorUnavailable,
];

/// Frozen Windows mechanism for the directory metadata-flush point check.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Rt0WindowsDirectoryFlushBackend {
    Win32GenericWriteFlushFileBuffersV1,
}

/// Frozen Windows mechanism for detecting registered and policy-declared sync roots.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Rt0WindowsSyncInventoryBackend {
    CloudFilesAndProtectedPolicyV1,
}

/// Frozen mechanism for checking all project-owned backup scopes.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Rt0WindowsBackupInventoryBackend {
    ProtectedOwnedBackupInventoryV1,
}

/// Frozen Windows indexing exclusion mechanism.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Rt0WindowsIndexingBackend {
    NotContentIndexedAttributeV1,
}

/// Frozen ACL mechanism requiring a protected explicit role-to-SID allowlist.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Rt0WindowsAclVerificationBackend {
    ProtectedExplicitAllowlistV1,
}

/// Frozen clock mechanism requiring structured, policy-bound monitor output.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Rt0WindowsClockMonitorBackend {
    StructuredExternalMonitorV1,
}

/// Immutable, path-free requirements for one verify-only remediation attempt.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rt0WindowsHostVerificationRegistration {
    pub schema_version: String,
    pub registration_id: String,
    pub frozen_utc_unix_nanos: i64,
    pub baseline_probe_result_sha256: String,
    pub baseline_run_id: String,
    pub baseline_source_commit: String,
    pub baseline_source_tree: String,
    pub baseline_private_evidence_sha256: String,
    pub baseline_host_profile_sha256: String,
    pub baseline_clock_profile_sha256: String,
    pub baseline_observation_chain_sha256: String,
    pub baseline_reasons: Vec<Rt0ReferenceHostNoGoReason>,
    pub target_source_commit: String,
    pub target_source_tree: String,
    pub verifier_implementation_sha256: String,
    pub remediation_plan_sha256: String,
    pub rollback_plan_sha256: String,
    pub directory_flush_backend: Rt0WindowsDirectoryFlushBackend,
    pub sync_inventory_backend: Rt0WindowsSyncInventoryBackend,
    pub sync_policy_sha256: String,
    pub backup_inventory_backend: Rt0WindowsBackupInventoryBackend,
    pub backup_policy_sha256: String,
    pub indexing_backend: Rt0WindowsIndexingBackend,
    pub acl_verification_backend: Rt0WindowsAclVerificationBackend,
    pub acl_policy_sha256: String,
    pub clock_monitor_backend: Rt0WindowsClockMonitorBackend,
    pub clock_monitor_backend_id: String,
    pub clock_monitor_policy_sha256: String,
    pub utc_source: String,
    pub monotonic_source: String,
    pub valid_offset_max_micros: u64,
    pub uncertainty_max_micros: u64,
    pub holdover_max_millis: u64,
    pub maximum_observation_gap_millis: u64,
    pub maximum_cross_domain_delta_micros: u64,
    pub required_observations: u64,
    pub automatic_mutation_authorized: bool,
    pub network_contact_authorized: bool,
    pub provider_contact_authorized: bool,
    pub claims: Rt0ClaimLimits,
}

/// Bounded platform-verifier failure categories; free-form local errors are absent.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Rt0WindowsHostVerificationProbeFailure {
    FilesystemFactsUnavailable,
    SyncInventoryUnavailable,
    BackupInventoryUnavailable,
    AclFactsUnavailable,
    ClockFactsUnavailable,
}

/// One path-free verify-only observation after external remediation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rt0WindowsHostVerificationObservation {
    pub schema_version: String,
    pub observation_id: String,
    pub registration_sha256: String,
    pub verifier_implementation_sha256: String,
    pub protected_observation_sha256: String,
    pub change_record_sha256: String,
    pub sequence: u64,
    pub observed_utc_unix_nanos: i64,
    pub observed_monotonic_nanos: u64,
    pub directory_flush_supported: bool,
    pub sync_policy_sha256: String,
    pub sync_inventory_complete: bool,
    pub roots_outside_sync_roots: bool,
    pub backup_policy_sha256: String,
    pub backup_inventory_complete: bool,
    pub roots_excluded_from_owned_backup_sets: bool,
    pub indexing_disabled: bool,
    pub acl_policy_sha256: String,
    pub acl_inheritance_protected: bool,
    pub acl_required_access_verified: bool,
    pub acl_least_privilege_verified: bool,
    pub acl_authorized_readers_verified: bool,
    pub unexpected_read_principal_count: u64,
    pub unexpected_write_principal_count: u64,
    pub clock_monitor_policy_sha256: String,
    pub clock_monitor_backend_id: String,
    pub clock: Rt0ReferenceClockObservation,
    pub probe_failure: Option<Rt0WindowsHostVerificationProbeFailure>,
    pub verifier_mutation_performed: bool,
    pub network_contacted: bool,
    pub provider_contacted: bool,
    pub claims: Rt0ClaimLimits,
}

/// Stable reasons a verification sequence cannot proceed to a fresh host probe.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Rt0WindowsHostVerificationNoGoReason {
    ProbeFailure,
    DirectoryFlushUnavailable,
    SyncInventoryUnavailable,
    RootInsideSyncRoot,
    BackupInventoryUnavailable,
    RootInsideOwnedBackupSet,
    IndexingEnabled,
    UnsafeAclInheritance,
    RequiredAclAccessUnavailable,
    AclLeastPrivilegeUnverified,
    AclAuthorizedReadersUnverified,
    ClockMonitorUnavailable,
    ClockUnsynchronized,
    ClockOffsetInvalid,
    ClockUncertaintyInvalid,
    ClockHoldoverExpired,
    ClockRegression,
    ObservationSequenceGap,
    ObservationIntervalExceeded,
    CrossDomainDiscontinuity,
    SleepResumeObserved,
}

/// Deterministic verdict for the verify-only contract.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Rt0WindowsHostVerificationVerdict {
    ReadyForReprobe,
    NoGo,
}

/// Deterministic assessment of two bounded verification observations.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rt0WindowsHostVerificationAssessment {
    pub verdict: Rt0WindowsHostVerificationVerdict,
    pub reasons: Vec<Rt0WindowsHostVerificationNoGoReason>,
    pub observation_count: u64,
    pub first_observed_utc_unix_nanos: i64,
    pub last_observed_utc_unix_nanos: i64,
    pub first_observed_monotonic_nanos: u64,
    pub last_observed_monotonic_nanos: u64,
    pub maximum_absolute_offset_micros: Option<u64>,
    pub maximum_uncertainty_micros: Option<u64>,
    pub observation_chain_sha256: String,
    pub claims: Rt0ClaimLimits,
}

/// Final disposition of one bounded verify-only attempt.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Rt0WindowsHostVerificationDisposition {
    CompleteReadyForReprobe,
    CompleteNoGo,
}

/// Redacted result from one exact verifier and immutable no-go baseline.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rt0WindowsHostVerificationResult {
    pub schema_version: String,
    pub verification_id: String,
    pub registration_sha256: String,
    pub source_commit: String,
    pub source_tree: String,
    pub verifier_implementation_sha256: String,
    pub started_utc_unix_nanos: i64,
    pub ended_utc_unix_nanos: i64,
    pub private_evidence_sha256: String,
    pub private_evidence_bytes: u64,
    pub private_evidence_retained_outside_repository: bool,
    pub change_record_sha256: String,
    pub observation_sha256: Vec<String>,
    pub observations: Vec<Rt0WindowsHostVerificationObservation>,
    pub assessment: Rt0WindowsHostVerificationAssessment,
    pub disposition: Rt0WindowsHostVerificationDisposition,
    pub immutable_no_go_baseline_retained: bool,
    pub ready_for_reprobe: bool,
    pub reference_host_boundary_prepared: bool,
    pub verifier_mutation_performed: bool,
    pub network_contacted: bool,
    pub provider_contacted: bool,
    pub actual_reference_host_qualified: bool,
    pub claims: Rt0ClaimLimits,
}

/// Canonical validated verification registration.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidatedRt0WindowsHostVerificationRegistration {
    record: Rt0WindowsHostVerificationRegistration,
    canonical_bytes: Vec<u8>,
    canonical_sha256: ContentHash,
}

impl ValidatedRt0WindowsHostVerificationRegistration {
    #[must_use]
    pub const fn record(&self) -> &Rt0WindowsHostVerificationRegistration {
        &self.record
    }

    #[must_use]
    pub fn canonical_bytes(&self) -> &[u8] {
        &self.canonical_bytes
    }

    #[must_use]
    pub const fn canonical_sha256(&self) -> ContentHash {
        self.canonical_sha256
    }
}

/// Canonical validated verification observation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidatedRt0WindowsHostVerificationObservation {
    record: Rt0WindowsHostVerificationObservation,
    canonical_bytes: Vec<u8>,
    canonical_sha256: ContentHash,
}

impl ValidatedRt0WindowsHostVerificationObservation {
    #[must_use]
    pub const fn record(&self) -> &Rt0WindowsHostVerificationObservation {
        &self.record
    }

    #[must_use]
    pub fn canonical_bytes(&self) -> &[u8] {
        &self.canonical_bytes
    }

    #[must_use]
    pub const fn canonical_sha256(&self) -> ContentHash {
        self.canonical_sha256
    }
}

/// Canonical validated verification result.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidatedRt0WindowsHostVerificationResult {
    record: Rt0WindowsHostVerificationResult,
    canonical_bytes: Vec<u8>,
    canonical_sha256: ContentHash,
}

impl ValidatedRt0WindowsHostVerificationResult {
    #[must_use]
    pub const fn record(&self) -> &Rt0WindowsHostVerificationResult {
        &self.record
    }

    #[must_use]
    pub fn canonical_bytes(&self) -> &[u8] {
        &self.canonical_bytes
    }

    #[must_use]
    pub const fn canonical_sha256(&self) -> ContentHash {
        self.canonical_sha256
    }
}

/// Validation failures for the Windows verify-only contract.
#[derive(Debug, Error)]
pub enum Rt0WindowsHostVerificationError {
    #[error("invalid {field}: {reason}")]
    Invalid { field: String, reason: String },
    #[error("{artifact} exceeded {maximum} bytes (observed {observed})")]
    TooLarge {
        artifact: &'static str,
        observed: usize,
        maximum: usize,
    },
    #[error("{artifact} is not canonical JSON")]
    NonCanonical { artifact: &'static str },
    #[error("{artifact} JSON is invalid")]
    Json {
        artifact: &'static str,
        #[source]
        source: serde_json::Error,
    },
}

/// Validates and canonically encodes one verify-only registration.
pub fn prepare_rt0_windows_host_verification_registration(
    record: Rt0WindowsHostVerificationRegistration,
    baseline: &ValidatedRt0ReferenceHostProbeResult,
) -> Result<ValidatedRt0WindowsHostVerificationRegistration, Rt0WindowsHostVerificationError> {
    validate_registration(&record, baseline)?;
    let canonical_bytes = canonical_json(&record, "Windows host verification registration")?;
    enforce_size(
        "Windows host verification registration",
        canonical_bytes.len(),
        MAX_RT0_WINDOWS_HOST_VERIFICATION_REGISTRATION_BYTES,
    )?;
    Ok(ValidatedRt0WindowsHostVerificationRegistration {
        canonical_sha256: sha256(&canonical_bytes),
        canonical_bytes,
        record,
    })
}

/// Reads one untrusted canonical verify-only registration against its baseline.
pub fn verify_rt0_windows_host_verification_registration_bytes(
    bytes: &[u8],
    baseline: &ValidatedRt0ReferenceHostProbeResult,
) -> Result<ValidatedRt0WindowsHostVerificationRegistration, Rt0WindowsHostVerificationError> {
    let record = parse_canonical_with_limit(
        bytes,
        "Windows host verification registration",
        MAX_RT0_WINDOWS_HOST_VERIFICATION_REGISTRATION_BYTES,
    )?;
    validate_registration(&record, baseline)?;
    Ok(ValidatedRt0WindowsHostVerificationRegistration {
        record,
        canonical_bytes: bytes.to_vec(),
        canonical_sha256: sha256(bytes),
    })
}

/// Validates and canonically encodes one verify-only observation.
pub fn prepare_rt0_windows_host_verification_observation(
    record: Rt0WindowsHostVerificationObservation,
    registration: &ValidatedRt0WindowsHostVerificationRegistration,
) -> Result<ValidatedRt0WindowsHostVerificationObservation, Rt0WindowsHostVerificationError> {
    validate_observation(&record, registration)?;
    let canonical_bytes = canonical_json(&record, "Windows host verification observation")?;
    enforce_size(
        "Windows host verification observation",
        canonical_bytes.len(),
        MAX_RT0_WINDOWS_HOST_VERIFICATION_REGISTRATION_BYTES,
    )?;
    Ok(ValidatedRt0WindowsHostVerificationObservation {
        canonical_sha256: sha256(&canonical_bytes),
        canonical_bytes,
        record,
    })
}

/// Reads one untrusted canonical verify-only observation.
pub fn verify_rt0_windows_host_verification_observation_bytes(
    bytes: &[u8],
    registration: &ValidatedRt0WindowsHostVerificationRegistration,
) -> Result<ValidatedRt0WindowsHostVerificationObservation, Rt0WindowsHostVerificationError> {
    let record = parse_canonical_with_limit(
        bytes,
        "Windows host verification observation",
        MAX_RT0_WINDOWS_HOST_VERIFICATION_REGISTRATION_BYTES,
    )?;
    validate_observation(&record, registration)?;
    Ok(ValidatedRt0WindowsHostVerificationObservation {
        record,
        canonical_bytes: bytes.to_vec(),
        canonical_sha256: sha256(bytes),
    })
}

/// Deterministically assesses the bounded verify-only sequence.
pub fn assess_rt0_windows_host_verification(
    registration: &ValidatedRt0WindowsHostVerificationRegistration,
    observations: &[ValidatedRt0WindowsHostVerificationObservation],
) -> Result<Rt0WindowsHostVerificationAssessment, Rt0WindowsHostVerificationError> {
    let required = usize::try_from(registration.record.required_observations)
        .map_err(|_| invalid_error("registration.required_observations", "does not fit usize"))?;
    if observations.len() != required || !(MIN_OBSERVATIONS..=MAX_OBSERVATIONS).contains(&required)
    {
        return invalid(
            "observations",
            "the sequence must contain the exact registered bounded count",
        );
    }
    let mut reasons = BTreeSet::new();
    let mut maximum_absolute_offset_micros = None;
    let mut maximum_uncertainty_micros = None;
    let mut chain = Sha256::new();
    chain.update(registration.canonical_sha256().as_bytes());

    for (index, observation) in observations.iter().enumerate() {
        validate_observation(observation.record(), registration)?;
        chain.update(observation.canonical_sha256().as_bytes());
        assess_point(registration.record(), observation.record(), &mut reasons);
        if let Some(offset) = observation.record().clock.offset_micros {
            let absolute = offset.unsigned_abs();
            maximum_absolute_offset_micros = Some(
                maximum_absolute_offset_micros
                    .map_or(absolute, |current: u64| current.max(absolute)),
            );
        }
        if let Some(uncertainty) = observation.record().clock.uncertainty_micros {
            maximum_uncertainty_micros = Some(
                maximum_uncertainty_micros
                    .map_or(uncertainty, |current: u64| current.max(uncertainty)),
            );
        }
        if index == 0 {
            if observation.record().sequence != 1 {
                reasons.insert(Rt0WindowsHostVerificationNoGoReason::ObservationSequenceGap);
            }
        } else {
            assess_transition(
                registration.record(),
                observations[index - 1].record(),
                observation.record(),
                &mut reasons,
            )?;
        }
    }

    let first = observations
        .first()
        .ok_or_else(|| invalid_error("observations", "first observation is absent"))?
        .record();
    let last = observations
        .last()
        .ok_or_else(|| invalid_error("observations", "last observation is absent"))?
        .record();
    let reasons: Vec<_> = reasons.into_iter().collect();
    Ok(Rt0WindowsHostVerificationAssessment {
        verdict: if reasons.is_empty() {
            Rt0WindowsHostVerificationVerdict::ReadyForReprobe
        } else {
            Rt0WindowsHostVerificationVerdict::NoGo
        },
        reasons,
        observation_count: u64::try_from(observations.len())
            .map_err(|_| invalid_error("observations", "count does not fit u64"))?,
        first_observed_utc_unix_nanos: first.observed_utc_unix_nanos,
        last_observed_utc_unix_nanos: last.observed_utc_unix_nanos,
        first_observed_monotonic_nanos: first.observed_monotonic_nanos,
        last_observed_monotonic_nanos: last.observed_monotonic_nanos,
        maximum_absolute_offset_micros,
        maximum_uncertainty_micros,
        observation_chain_sha256: ContentHash::from_bytes(chain.finalize().into()).to_hex(),
        claims: Rt0ClaimLimits::conservative(),
    })
}

/// Validates and canonically encodes one redacted verify-only result.
pub fn prepare_rt0_windows_host_verification_result(
    record: Rt0WindowsHostVerificationResult,
    registration: &ValidatedRt0WindowsHostVerificationRegistration,
) -> Result<ValidatedRt0WindowsHostVerificationResult, Rt0WindowsHostVerificationError> {
    validate_result(&record, registration)?;
    let canonical_bytes = canonical_json(&record, "Windows host verification result")?;
    enforce_size(
        "Windows host verification result",
        canonical_bytes.len(),
        MAX_RT0_WINDOWS_HOST_VERIFICATION_RESULT_BYTES,
    )?;
    Ok(ValidatedRt0WindowsHostVerificationResult {
        canonical_sha256: sha256(&canonical_bytes),
        canonical_bytes,
        record,
    })
}

/// Reads one untrusted canonical redacted verify-only result.
pub fn verify_rt0_windows_host_verification_result_bytes(
    bytes: &[u8],
    registration: &ValidatedRt0WindowsHostVerificationRegistration,
) -> Result<ValidatedRt0WindowsHostVerificationResult, Rt0WindowsHostVerificationError> {
    let record = parse_canonical_with_limit(
        bytes,
        "Windows host verification result",
        MAX_RT0_WINDOWS_HOST_VERIFICATION_RESULT_BYTES,
    )?;
    validate_result(&record, registration)?;
    Ok(ValidatedRt0WindowsHostVerificationResult {
        record,
        canonical_bytes: bytes.to_vec(),
        canonical_sha256: sha256(bytes),
    })
}

fn validate_registration(
    value: &Rt0WindowsHostVerificationRegistration,
    baseline: &ValidatedRt0ReferenceHostProbeResult,
) -> Result<(), Rt0WindowsHostVerificationError> {
    require_exact(
        "registration.schema_version",
        RT0_WINDOWS_HOST_VERIFICATION_REGISTRATION_SCHEMA,
        &value.schema_version,
    )?;
    validate_identifier("registration.registration_id", &value.registration_id)?;
    validate_utc(
        "registration.frozen_utc_unix_nanos",
        value.frozen_utc_unix_nanos,
    )?;
    let baseline_record = baseline.record();
    if baseline_record.disposition != Rt0ReferenceHostProbeDisposition::CompleteNoGo
        || baseline_record.reference_host_boundary_prepared
        || baseline_record.provider_contacted
        || baseline_record.actual_reference_host_qualified
    {
        return invalid(
            "registration.baseline",
            "the baseline must be an immutable complete-no-go result without authority or contact",
        );
    }
    if value.frozen_utc_unix_nanos <= baseline_record.ended_utc_unix_nanos {
        return invalid(
            "registration.frozen_utc_unix_nanos",
            "the registration must be frozen after the baseline ended",
        );
    }
    require_exact_hash(
        "registration.baseline_probe_result_sha256",
        &baseline.canonical_sha256().to_hex(),
        &value.baseline_probe_result_sha256,
    )?;
    for (field, expected, observed) in [
        (
            "registration.baseline_run_id",
            baseline_record.run_id.as_str(),
            value.baseline_run_id.as_str(),
        ),
        (
            "registration.baseline_source_commit",
            baseline_record.source_commit.as_str(),
            value.baseline_source_commit.as_str(),
        ),
        (
            "registration.baseline_source_tree",
            baseline_record.source_tree.as_str(),
            value.baseline_source_tree.as_str(),
        ),
        (
            "registration.baseline_private_evidence_sha256",
            baseline_record.private_evidence_sha256.as_str(),
            value.baseline_private_evidence_sha256.as_str(),
        ),
        (
            "registration.baseline_host_profile_sha256",
            baseline_record.host_profile_sha256.as_str(),
            value.baseline_host_profile_sha256.as_str(),
        ),
        (
            "registration.baseline_clock_profile_sha256",
            baseline_record.clock_profile_sha256.as_str(),
            value.baseline_clock_profile_sha256.as_str(),
        ),
        (
            "registration.baseline_observation_chain_sha256",
            baseline_record.assessment.observation_chain_sha256.as_str(),
            value.baseline_observation_chain_sha256.as_str(),
        ),
    ] {
        if expected != observed {
            return invalid(field, "does not match the exact baseline");
        }
    }
    if value.baseline_reasons != baseline_record.assessment.reasons
        || !is_strictly_sorted(&value.baseline_reasons)
        || !REQUIRED_BASELINE_REASONS
            .iter()
            .all(|required| value.baseline_reasons.contains(required))
    {
        return invalid(
            "registration.baseline_reasons",
            "must exactly preserve the canonical observed blocker set",
        );
    }
    validate_lower_hex(
        "registration.target_source_commit",
        &value.target_source_commit,
        40,
    )?;
    validate_lower_hex(
        "registration.target_source_tree",
        &value.target_source_tree,
        40,
    )?;
    for (field, hash) in [
        (
            "registration.verifier_implementation_sha256",
            &value.verifier_implementation_sha256,
        ),
        (
            "registration.remediation_plan_sha256",
            &value.remediation_plan_sha256,
        ),
        (
            "registration.rollback_plan_sha256",
            &value.rollback_plan_sha256,
        ),
        ("registration.sync_policy_sha256", &value.sync_policy_sha256),
        (
            "registration.backup_policy_sha256",
            &value.backup_policy_sha256,
        ),
        ("registration.acl_policy_sha256", &value.acl_policy_sha256),
        (
            "registration.clock_monitor_policy_sha256",
            &value.clock_monitor_policy_sha256,
        ),
    ] {
        validate_hash(field, hash)?;
    }
    validate_identifier(
        "registration.clock_monitor_backend_id",
        &value.clock_monitor_backend_id,
    )?;
    validate_text("registration.utc_source", &value.utc_source)?;
    validate_text("registration.monotonic_source", &value.monotonic_source)?;
    let baseline_clock = &baseline_record.clock_profile;
    if value.utc_source != baseline_clock.utc_source
        || value.monotonic_source != baseline_clock.monotonic_source
        || value.valid_offset_max_micros != baseline_clock.valid_offset_max_micros
        || value.uncertainty_max_micros != baseline_clock.uncertainty_max_micros
        || value.holdover_max_millis != baseline_clock.holdover_max_millis
        || value.maximum_observation_gap_millis != baseline_clock.maximum_observation_gap_millis
        || value.maximum_cross_domain_delta_micros
            != baseline_clock.maximum_cross_domain_delta_micros
    {
        return invalid(
            "registration.clock_thresholds",
            "clock sources and thresholds must exactly preserve the no-go baseline",
        );
    }
    if value.required_observations != MIN_OBSERVATIONS as u64 {
        return invalid(
            "registration.required_observations",
            "the bounded verification requires exactly two observations",
        );
    }
    if value.automatic_mutation_authorized
        || value.network_contact_authorized
        || value.provider_contact_authorized
    {
        return invalid(
            "registration.authority",
            "the verification contract grants neither host mutation nor new network/provider contact",
        );
    }
    require_conservative_claims("registration.claims", value.claims)
}

fn validate_observation(
    value: &Rt0WindowsHostVerificationObservation,
    registration: &ValidatedRt0WindowsHostVerificationRegistration,
) -> Result<(), Rt0WindowsHostVerificationError> {
    require_exact(
        "observation.schema_version",
        RT0_WINDOWS_HOST_VERIFICATION_OBSERVATION_SCHEMA,
        &value.schema_version,
    )?;
    validate_identifier("observation.observation_id", &value.observation_id)?;
    require_exact_hash(
        "observation.registration_sha256",
        &registration.canonical_sha256().to_hex(),
        &value.registration_sha256,
    )?;
    let registered = registration.record();
    require_exact_hash(
        "observation.verifier_implementation_sha256",
        &registered.verifier_implementation_sha256,
        &value.verifier_implementation_sha256,
    )?;
    validate_hash(
        "observation.protected_observation_sha256",
        &value.protected_observation_sha256,
    )?;
    validate_hash(
        "observation.change_record_sha256",
        &value.change_record_sha256,
    )?;
    if value.sequence == 0 || value.sequence > MAX_OBSERVATION_SEQUENCE {
        return invalid("observation.sequence", "must be inside 1..=1,000,000");
    }
    validate_utc(
        "observation.observed_utc_unix_nanos",
        value.observed_utc_unix_nanos,
    )?;
    if value.observed_utc_unix_nanos < registered.frozen_utc_unix_nanos
        || value.observed_monotonic_nanos == 0
    {
        return invalid(
            "observation.time",
            "the observation must follow registration freeze and have a positive monotonic instant",
        );
    }
    for (field, expected, observed) in [
        (
            "observation.sync_policy_sha256",
            registered.sync_policy_sha256.as_str(),
            value.sync_policy_sha256.as_str(),
        ),
        (
            "observation.backup_policy_sha256",
            registered.backup_policy_sha256.as_str(),
            value.backup_policy_sha256.as_str(),
        ),
        (
            "observation.acl_policy_sha256",
            registered.acl_policy_sha256.as_str(),
            value.acl_policy_sha256.as_str(),
        ),
        (
            "observation.clock_monitor_policy_sha256",
            registered.clock_monitor_policy_sha256.as_str(),
            value.clock_monitor_policy_sha256.as_str(),
        ),
        (
            "observation.clock_monitor_backend_id",
            registered.clock_monitor_backend_id.as_str(),
            value.clock_monitor_backend_id.as_str(),
        ),
    ] {
        if expected != observed {
            return invalid(field, "does not match the registered protected policy");
        }
    }
    if (!value.sync_inventory_complete && value.roots_outside_sync_roots)
        || (!value.backup_inventory_complete && value.roots_excluded_from_owned_backup_sets)
    {
        return invalid(
            "observation.inventory",
            "an incomplete inventory cannot assert root exclusion",
        );
    }
    if value.acl_least_privilege_verified
        && (!value.acl_inheritance_protected
            || !value.acl_required_access_verified
            || !value.acl_authorized_readers_verified
            || value.unexpected_read_principal_count != 0
            || value.unexpected_write_principal_count != 0)
    {
        return invalid(
            "observation.acl",
            "least privilege requires protected inheritance, required access, exact readers, and zero unexpected principals",
        );
    }
    if value.acl_authorized_readers_verified
        && (value.unexpected_read_principal_count != 0
            || value.unexpected_write_principal_count != 0)
    {
        return invalid(
            "observation.acl",
            "authorized-reader verification requires zero unexpected principals",
        );
    }
    validate_clock_observation(&value.clock, registered)?;
    if value.verifier_mutation_performed || value.network_contacted || value.provider_contacted {
        return invalid(
            "observation.authority",
            "a verify-only observation cannot mutate the host or initiate network/provider contact",
        );
    }
    require_conservative_claims("observation.claims", value.claims)
}

fn validate_clock_observation(
    clock: &Rt0ReferenceClockObservation,
    registration: &Rt0WindowsHostVerificationRegistration,
) -> Result<(), Rt0WindowsHostVerificationError> {
    if clock.utc_source != registration.utc_source
        || clock.monotonic_source != registration.monotonic_source
    {
        return invalid(
            "observation.clock.sources",
            "clock sources must exactly match the registration",
        );
    }
    match clock.status {
        Rt0ClockMonitorStatus::Synchronized => {
            if clock.offset_micros.is_none()
                || clock.uncertainty_micros.is_none()
                || clock.last_success_age_millis.is_none()
            {
                return invalid(
                    "observation.clock",
                    "synchronized status requires offset, uncertainty, and last-success age",
                );
            }
            if clock.offset_micros == Some(i64::MIN) {
                return invalid("observation.clock.offset_micros", "cannot be i64::MIN");
            }
        }
        Rt0ClockMonitorStatus::Unsynchronized | Rt0ClockMonitorStatus::Unavailable => {
            if clock.offset_micros.is_some()
                || clock.uncertainty_micros.is_some()
                || clock.last_success_age_millis.is_some()
            {
                return invalid(
                    "observation.clock",
                    "non-synchronized status cannot carry trusted timing facts",
                );
            }
        }
    }
    Ok(())
}

fn assess_point(
    registration: &Rt0WindowsHostVerificationRegistration,
    observation: &Rt0WindowsHostVerificationObservation,
    reasons: &mut BTreeSet<Rt0WindowsHostVerificationNoGoReason>,
) {
    if observation.probe_failure.is_some() {
        reasons.insert(Rt0WindowsHostVerificationNoGoReason::ProbeFailure);
    }
    if !observation.directory_flush_supported {
        reasons.insert(Rt0WindowsHostVerificationNoGoReason::DirectoryFlushUnavailable);
    }
    if !observation.sync_inventory_complete {
        reasons.insert(Rt0WindowsHostVerificationNoGoReason::SyncInventoryUnavailable);
    } else if !observation.roots_outside_sync_roots {
        reasons.insert(Rt0WindowsHostVerificationNoGoReason::RootInsideSyncRoot);
    }
    if !observation.backup_inventory_complete {
        reasons.insert(Rt0WindowsHostVerificationNoGoReason::BackupInventoryUnavailable);
    } else if !observation.roots_excluded_from_owned_backup_sets {
        reasons.insert(Rt0WindowsHostVerificationNoGoReason::RootInsideOwnedBackupSet);
    }
    if !observation.indexing_disabled {
        reasons.insert(Rt0WindowsHostVerificationNoGoReason::IndexingEnabled);
    }
    if !observation.acl_inheritance_protected {
        reasons.insert(Rt0WindowsHostVerificationNoGoReason::UnsafeAclInheritance);
    }
    if !observation.acl_required_access_verified {
        reasons.insert(Rt0WindowsHostVerificationNoGoReason::RequiredAclAccessUnavailable);
    }
    if !observation.acl_least_privilege_verified {
        reasons.insert(Rt0WindowsHostVerificationNoGoReason::AclLeastPrivilegeUnverified);
    }
    if !observation.acl_authorized_readers_verified
        || observation.unexpected_read_principal_count != 0
        || observation.unexpected_write_principal_count != 0
    {
        reasons.insert(Rt0WindowsHostVerificationNoGoReason::AclAuthorizedReadersUnverified);
    }
    match observation.clock.status {
        Rt0ClockMonitorStatus::Unavailable => {
            reasons.insert(Rt0WindowsHostVerificationNoGoReason::ClockMonitorUnavailable);
        }
        Rt0ClockMonitorStatus::Unsynchronized => {
            reasons.insert(Rt0WindowsHostVerificationNoGoReason::ClockUnsynchronized);
        }
        Rt0ClockMonitorStatus::Synchronized => {
            if observation
                .clock
                .offset_micros
                .is_none_or(|offset| offset.unsigned_abs() > registration.valid_offset_max_micros)
            {
                reasons.insert(Rt0WindowsHostVerificationNoGoReason::ClockOffsetInvalid);
            }
            if observation
                .clock
                .uncertainty_micros
                .is_none_or(|value| value > registration.uncertainty_max_micros)
            {
                reasons.insert(Rt0WindowsHostVerificationNoGoReason::ClockUncertaintyInvalid);
            }
            if observation
                .clock
                .last_success_age_millis
                .is_none_or(|value| value > registration.holdover_max_millis)
            {
                reasons.insert(Rt0WindowsHostVerificationNoGoReason::ClockHoldoverExpired);
            }
        }
    }
    if observation.clock.sleep_resume_observed {
        reasons.insert(Rt0WindowsHostVerificationNoGoReason::SleepResumeObserved);
    }
}

fn assess_transition(
    registration: &Rt0WindowsHostVerificationRegistration,
    previous: &Rt0WindowsHostVerificationObservation,
    current: &Rt0WindowsHostVerificationObservation,
    reasons: &mut BTreeSet<Rt0WindowsHostVerificationNoGoReason>,
) -> Result<(), Rt0WindowsHostVerificationError> {
    if current.sequence != previous.sequence.saturating_add(1) {
        reasons.insert(Rt0WindowsHostVerificationNoGoReason::ObservationSequenceGap);
    }
    if current.observed_utc_unix_nanos <= previous.observed_utc_unix_nanos
        || current.observed_monotonic_nanos <= previous.observed_monotonic_nanos
    {
        reasons.insert(Rt0WindowsHostVerificationNoGoReason::ClockRegression);
        return Ok(());
    }
    let monotonic_delta = current
        .observed_monotonic_nanos
        .checked_sub(previous.observed_monotonic_nanos)
        .ok_or_else(|| invalid_error("observations.time", "monotonic subtraction failed"))?;
    let maximum_gap_nanos = registration
        .maximum_observation_gap_millis
        .checked_mul(1_000_000)
        .ok_or_else(|| invalid_error("registration.maximum_observation_gap_millis", "overflow"))?;
    if monotonic_delta > maximum_gap_nanos {
        reasons.insert(Rt0WindowsHostVerificationNoGoReason::ObservationIntervalExceeded);
    }
    let utc_delta = u64::try_from(
        current
            .observed_utc_unix_nanos
            .checked_sub(previous.observed_utc_unix_nanos)
            .ok_or_else(|| invalid_error("observations.time", "UTC subtraction failed"))?,
    )
    .map_err(|_| invalid_error("observations.time", "UTC delta is negative"))?;
    let cross_domain_delta_micros = utc_delta.abs_diff(monotonic_delta) / 1_000;
    if cross_domain_delta_micros > registration.maximum_cross_domain_delta_micros {
        reasons.insert(Rt0WindowsHostVerificationNoGoReason::CrossDomainDiscontinuity);
    }
    if current.clock.sleep_resume_generation != previous.clock.sleep_resume_generation {
        reasons.insert(Rt0WindowsHostVerificationNoGoReason::SleepResumeObserved);
    }
    Ok(())
}

fn validate_result(
    value: &Rt0WindowsHostVerificationResult,
    registration: &ValidatedRt0WindowsHostVerificationRegistration,
) -> Result<(), Rt0WindowsHostVerificationError> {
    require_exact(
        "result.schema_version",
        RT0_WINDOWS_HOST_VERIFICATION_RESULT_SCHEMA,
        &value.schema_version,
    )?;
    validate_identifier("result.verification_id", &value.verification_id)?;
    require_exact_hash(
        "result.registration_sha256",
        &registration.canonical_sha256().to_hex(),
        &value.registration_sha256,
    )?;
    let registered = registration.record();
    for (field, expected, observed) in [
        (
            "result.source_commit",
            registered.target_source_commit.as_str(),
            value.source_commit.as_str(),
        ),
        (
            "result.source_tree",
            registered.target_source_tree.as_str(),
            value.source_tree.as_str(),
        ),
        (
            "result.verifier_implementation_sha256",
            registered.verifier_implementation_sha256.as_str(),
            value.verifier_implementation_sha256.as_str(),
        ),
    ] {
        if expected != observed {
            return invalid(field, "does not match the registration");
        }
    }
    validate_utc(
        "result.started_utc_unix_nanos",
        value.started_utc_unix_nanos,
    )?;
    validate_utc("result.ended_utc_unix_nanos", value.ended_utc_unix_nanos)?;
    if value.started_utc_unix_nanos < registered.frozen_utc_unix_nanos
        || value.ended_utc_unix_nanos <= value.started_utc_unix_nanos
    {
        return invalid("result.time", "the result interval is invalid");
    }
    validate_hash(
        "result.private_evidence_sha256",
        &value.private_evidence_sha256,
    )?;
    validate_hash("result.change_record_sha256", &value.change_record_sha256)?;
    if value.private_evidence_bytes == 0
        || value.private_evidence_bytes > MAX_PRIVATE_EVIDENCE_BYTES
        || !value.private_evidence_retained_outside_repository
    {
        return invalid(
            "result.private_evidence",
            "protected evidence must be retained outside repositories inside its byte bound",
        );
    }
    if value.observations.len() != value.observation_sha256.len() {
        return invalid("result.observations", "observation hash count differs");
    }
    let mut validated = Vec::with_capacity(value.observations.len());
    let mut protected_observations = BTreeSet::new();
    for (index, (observation, expected_hash)) in value
        .observations
        .iter()
        .zip(&value.observation_sha256)
        .enumerate()
    {
        let prepared =
            prepare_rt0_windows_host_verification_observation(observation.clone(), registration)?;
        require_exact_hash(
            &format!("result.observation_sha256[{index}]"),
            &prepared.canonical_sha256().to_hex(),
            expected_hash,
        )?;
        if observation.observed_utc_unix_nanos < value.started_utc_unix_nanos
            || observation.observed_utc_unix_nanos > value.ended_utc_unix_nanos
        {
            return invalid(
                format!("result.observations[{index}].time"),
                "observation is outside the result interval",
            );
        }
        if observation.change_record_sha256 != value.change_record_sha256 {
            return invalid(
                format!("result.observations[{index}].change_record_sha256"),
                "does not match the exact result change record",
            );
        }
        if !protected_observations.insert(observation.protected_observation_sha256.clone()) {
            return invalid(
                "result.observations",
                "protected observation hashes must be unique",
            );
        }
        validated.push(prepared);
    }
    let assessment = assess_rt0_windows_host_verification(registration, &validated)?;
    if value.assessment != assessment {
        return invalid(
            "result.assessment",
            "does not equal deterministic reassessment",
        );
    }
    let ready = assessment.verdict == Rt0WindowsHostVerificationVerdict::ReadyForReprobe;
    let disposition = if ready {
        Rt0WindowsHostVerificationDisposition::CompleteReadyForReprobe
    } else {
        Rt0WindowsHostVerificationDisposition::CompleteNoGo
    };
    if value.disposition != disposition || value.ready_for_reprobe != ready {
        return invalid(
            "result.disposition",
            "disposition and ready-for-reprobe flag disagree with assessment",
        );
    }
    if !value.immutable_no_go_baseline_retained
        || value.reference_host_boundary_prepared
        || value.verifier_mutation_performed
        || value.network_contacted
        || value.provider_contacted
        || value.actual_reference_host_qualified
    {
        return invalid(
            "result.authority",
            "verification must retain the baseline and grant no mutation, contact, host, or boundary authority",
        );
    }
    require_conservative_claims("result.claims", value.claims)
}

fn enforce_size(
    artifact: &'static str,
    observed: usize,
    maximum: usize,
) -> Result<(), Rt0WindowsHostVerificationError> {
    if observed > maximum {
        Err(Rt0WindowsHostVerificationError::TooLarge {
            artifact,
            observed,
            maximum,
        })
    } else {
        Ok(())
    }
}

fn parse_canonical_with_limit<T: DeserializeOwned + Serialize>(
    bytes: &[u8],
    artifact: &'static str,
    maximum: usize,
) -> Result<T, Rt0WindowsHostVerificationError> {
    enforce_size(artifact, bytes.len(), maximum)?;
    let value = serde_json::from_slice(bytes)
        .map_err(|source| Rt0WindowsHostVerificationError::Json { artifact, source })?;
    if canonical_json(&value, artifact)? != bytes {
        return Err(Rt0WindowsHostVerificationError::NonCanonical { artifact });
    }
    Ok(value)
}

fn canonical_json<T: Serialize>(
    value: &T,
    artifact: &'static str,
) -> Result<Vec<u8>, Rt0WindowsHostVerificationError> {
    serde_json::to_vec(value)
        .map_err(|source| Rt0WindowsHostVerificationError::Json { artifact, source })
}

fn sha256(bytes: &[u8]) -> ContentHash {
    ContentHash::from_bytes(Sha256::digest(bytes).into())
}

fn validate_hash(field: &str, value: &str) -> Result<(), Rt0WindowsHostVerificationError> {
    let canonical = ContentHash::from_hex(value)
        .map_err(|error| invalid_error(field, error.to_string()))?
        .to_hex();
    if canonical != value {
        return invalid(field, "hash is not canonical lower-case hexadecimal");
    }
    Ok(())
}

fn require_exact_hash(
    field: &str,
    expected: &str,
    observed: &str,
) -> Result<(), Rt0WindowsHostVerificationError> {
    validate_hash(field, observed)?;
    if expected != observed {
        return invalid(field, "hash does not match the exact registered value");
    }
    Ok(())
}

fn validate_lower_hex(
    field: &str,
    value: &str,
    exact_bytes: usize,
) -> Result<(), Rt0WindowsHostVerificationError> {
    if value.len() != exact_bytes
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return invalid(
            field,
            format!("must be exactly {exact_bytes} lower-case hexadecimal bytes"),
        );
    }
    Ok(())
}

fn validate_identifier(field: &str, value: &str) -> Result<(), Rt0WindowsHostVerificationError> {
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

fn validate_text(field: &str, value: &str) -> Result<(), Rt0WindowsHostVerificationError> {
    if value.is_empty()
        || value.len() > 256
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

fn validate_utc(field: &str, value: i64) -> Result<(), Rt0WindowsHostVerificationError> {
    UtcTimestamp::from_unix_nanos(value)
        .map(|_| ())
        .map_err(|error| invalid_error(field, error.to_string()))
}

fn require_exact(
    field: &str,
    expected: &str,
    observed: &str,
) -> Result<(), Rt0WindowsHostVerificationError> {
    if expected == observed {
        Ok(())
    } else {
        invalid(field, "does not match the required schema/value")
    }
}

fn require_conservative_claims(
    field: &str,
    claims: Rt0ClaimLimits,
) -> Result<(), Rt0WindowsHostVerificationError> {
    if claims == Rt0ClaimLimits::conservative() {
        Ok(())
    } else {
        invalid(field, "all verification claims must remain conservative")
    }
}

fn is_strictly_sorted<T: Ord>(values: &[T]) -> bool {
    values.windows(2).all(|pair| pair[0] < pair[1])
}

fn invalid<T>(
    field: impl Into<String>,
    reason: impl Into<String>,
) -> Result<T, Rt0WindowsHostVerificationError> {
    Err(invalid_error(field, reason))
}

fn invalid_error(
    field: impl Into<String>,
    reason: impl Into<String>,
) -> Rt0WindowsHostVerificationError {
    Rt0WindowsHostVerificationError::Invalid {
        field: field.into(),
        reason: reason.into(),
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        RT0_REFERENCE_CLOCK_PROFILE_SCHEMA, RT0_REFERENCE_HOST_OBSERVATION_SCHEMA,
        RT0_REFERENCE_HOST_PROBE_RESULT_SCHEMA, RT0_REFERENCE_HOST_PROFILE_SCHEMA,
        RT0_REFERENCE_HOST_ROLE_IDS, Rt0ReferenceClockProfile, Rt0ReferenceHostObservation,
        Rt0ReferenceHostProbeFailure, Rt0ReferenceHostProbeResult, Rt0ReferenceHostProfile,
        Rt0ReferenceRootObservation, Rt0ReferenceRootProfile, Rt0ReferenceStorageRoot,
        ValidatedRt0ReferenceHostProbeResult, assess_rt0_reference_host,
        prepare_rt0_reference_clock_profile, prepare_rt0_reference_host_observation,
        prepare_rt0_reference_host_probe_result, prepare_rt0_reference_host_profile,
    };

    use super::*;

    const FREEZE: i64 = 1_800_000_000_000_000_000;
    const RUN_ID: &str = "rt0-windows-negative-baseline-0001";

    fn hash(value: char) -> String {
        std::iter::repeat_n(value, 64).collect()
    }

    fn baseline() -> Result<ValidatedRt0ReferenceHostProbeResult, Box<dyn std::error::Error>> {
        let roots = [
            Rt0ReferenceStorageRoot::Raw,
            Rt0ReferenceStorageRoot::Ledger,
            Rt0ReferenceStorageRoot::Output,
            Rt0ReferenceStorageRoot::Retention,
        ]
        .into_iter()
        .enumerate()
        .map(|(index, root)| Rt0ReferenceRootProfile {
            root,
            root_identity_sha256: hash(char::from(b'1' + u8::try_from(index).unwrap_or(0))),
            acl_descriptor_sha256: hash(char::from(b'a' + u8::try_from(index).unwrap_or(0))),
            acl_owner_identity_sha256: hash('5'),
            inheritance_protected: false,
            least_privilege_verified: false,
            required_access_verified: true,
            authorized_readers_verified: false,
            unexpected_read_principal_count: 5,
            unexpected_write_principal_count: 5,
        })
        .collect();
        let host = prepare_rt0_reference_host_profile(Rt0ReferenceHostProfile {
            schema_version: RT0_REFERENCE_HOST_PROFILE_SCHEMA.to_owned(),
            profile_id: format!("{RUN_ID}-host"),
            frozen_utc_unix_nanos: FREEZE + 500_000_000,
            probe_implementation_sha256: hash('9'),
            operating_system: "Microsoft Windows 11".to_owned(),
            architecture: "x86_64".to_owned(),
            filesystem: "NTFS".to_owned(),
            mount_options_sha256: hash('8'),
            storage_device_identity_sha256: hash('7'),
            runtime_role_id: RT0_REFERENCE_HOST_ROLE_IDS[0].to_owned(),
            runtime_identity_sha256: hash('6'),
            logical_cpu_count: 8,
            ram_bytes: 16 * 1024 * 1024 * 1024,
            volume_total_bytes: 512 * 1024 * 1024 * 1024,
            allocation_unit_bytes: 4_096,
            roots,
            authorized_reader_role_ids: RT0_REFERENCE_HOST_ROLE_IDS
                .iter()
                .map(|value| (*value).to_owned())
                .collect(),
            maximum_finalized_bytes: 96 * 1024 * 1024,
            maximum_staging_bytes: 32 * 1024 * 1024,
            reserved_operator_bytes: 64 * 1024 * 1024,
            warning_free_bytes: 192 * 1024 * 1024,
            stop_free_bytes: 96 * 1024 * 1024,
            required_available_bytes: 192 * 1024 * 1024,
            local_fixed_storage: true,
            root_paths_are_non_repository: true,
            root_paths_are_non_sync: false,
            root_paths_are_pairwise_distinct: true,
            reparse_points_absent: true,
            directory_sync_supported: false,
            hard_link_count_supported: true,
            no_clobber_supported: true,
            backup_disabled: false,
            indexing_disabled: false,
            claims: Rt0ClaimLimits::conservative(),
        })?;
        let clock = prepare_rt0_reference_clock_profile(Rt0ReferenceClockProfile {
            schema_version: RT0_REFERENCE_CLOCK_PROFILE_SCHEMA.to_owned(),
            profile_id: format!("{RUN_ID}-clock"),
            frozen_utc_unix_nanos: FREEZE,
            probe_implementation_sha256: hash('9'),
            utc_source: "windows-system-time".to_owned(),
            monotonic_source: "rust-std-instant".to_owned(),
            monitor_backend: "windows-w32tm-unqualified-v1".to_owned(),
            valid_offset_max_micros: 1_000,
            degraded_offset_max_micros: 10_000,
            stop_offset_micros: 100_000,
            uncertainty_max_micros: 1_000,
            monitor_interval_millis: 1_000,
            holdover_max_millis: 10_000,
            maximum_observation_gap_millis: 2_000,
            maximum_cross_domain_delta_micros: 1_000_000,
            stop_on_monitor_loss: true,
            stop_on_sleep_resume: true,
            claims: Rt0ClaimLimits::conservative(),
        })?;
        let observations = (1_u64..=2)
            .map(|sequence| {
                let roots = host
                    .record()
                    .roots
                    .iter()
                    .map(|root| Rt0ReferenceRootObservation {
                        root: root.root,
                        root_identity_sha256: root.root_identity_sha256.clone(),
                        acl_descriptor_sha256: root.acl_descriptor_sha256.clone(),
                        acl_owner_identity_sha256: root.acl_owner_identity_sha256.clone(),
                        inheritance_protected: false,
                        least_privilege_verified: false,
                        required_access_verified: true,
                        authorized_readers_verified: false,
                        unexpected_read_principal_count: 5,
                        unexpected_write_principal_count: 5,
                    })
                    .collect();
                prepare_rt0_reference_host_observation(
                    Rt0ReferenceHostObservation {
                        schema_version: RT0_REFERENCE_HOST_OBSERVATION_SCHEMA.to_owned(),
                        observation_id: format!("{RUN_ID}-observation-{sequence}"),
                        host_profile_sha256: host.canonical_sha256().to_hex(),
                        clock_profile_sha256: clock.canonical_sha256().to_hex(),
                        probe_implementation_sha256: hash('9'),
                        probe_evidence_sha256: hash(if sequence == 1 { 'a' } else { 'b' }),
                        sequence,
                        observed_utc_unix_nanos: FREEZE
                            + i64::try_from(sequence).unwrap_or(0) * 500_000_000,
                        observed_monotonic_nanos: sequence * 500_000_000,
                        operating_system: host.record().operating_system.clone(),
                        architecture: host.record().architecture.clone(),
                        filesystem: host.record().filesystem.clone(),
                        mount_options_sha256: host.record().mount_options_sha256.clone(),
                        storage_device_identity_sha256: host
                            .record()
                            .storage_device_identity_sha256
                            .clone(),
                        runtime_identity_sha256: host.record().runtime_identity_sha256.clone(),
                        logical_cpu_count: host.record().logical_cpu_count,
                        ram_bytes: host.record().ram_bytes,
                        volume_total_bytes: host.record().volume_total_bytes,
                        allocation_unit_bytes: host.record().allocation_unit_bytes,
                        available_bytes: host.record().required_available_bytes,
                        roots,
                        local_fixed_storage: true,
                        root_paths_are_non_repository: true,
                        root_paths_are_non_sync: false,
                        root_paths_are_pairwise_distinct: true,
                        reparse_points_absent: true,
                        directory_sync_supported: false,
                        hard_link_count_supported: true,
                        no_clobber_supported: true,
                        backup_disabled: false,
                        indexing_disabled: false,
                        filesystem_quiescent: true,
                        probe_failure: Some(Rt0ReferenceHostProbeFailure::ClockFactsUnavailable),
                        clock: Rt0ReferenceClockObservation {
                            status: Rt0ClockMonitorStatus::Unavailable,
                            utc_source: clock.record().utc_source.clone(),
                            monotonic_source: clock.record().monotonic_source.clone(),
                            offset_micros: None,
                            uncertainty_micros: None,
                            last_success_age_millis: None,
                            sleep_resume_generation: 0,
                            sleep_resume_observed: false,
                        },
                        claims: Rt0ClaimLimits::conservative(),
                    },
                    &host,
                    &clock,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        let assessment = assess_rt0_reference_host(&host, &clock, &observations)?;
        let record = Rt0ReferenceHostProbeResult {
            schema_version: RT0_REFERENCE_HOST_PROBE_RESULT_SCHEMA.to_owned(),
            run_id: RUN_ID.to_owned(),
            source_commit: "1".repeat(40),
            source_tree: "2".repeat(40),
            executable_sha256: hash('9'),
            script_sha256: hash('a'),
            started_utc_unix_nanos: FREEZE,
            ended_utc_unix_nanos: observations[1].record().observed_utc_unix_nanos,
            private_evidence_sha256: hash('b'),
            private_evidence_bytes: 1_024,
            private_evidence_retained_outside_repository: true,
            host_profile_sha256: host.canonical_sha256().to_hex(),
            clock_profile_sha256: clock.canonical_sha256().to_hex(),
            observation_sha256: observations
                .iter()
                .map(|value| value.canonical_sha256().to_hex())
                .collect(),
            host_profile: host.record().clone(),
            clock_profile: clock.record().clone(),
            observations: observations
                .iter()
                .map(|value| value.record().clone())
                .collect(),
            assessment,
            disposition: Rt0ReferenceHostProbeDisposition::CompleteNoGo,
            reference_host_boundary_prepared: false,
            provider_contacted: false,
            actual_reference_host_qualified: false,
            claims: Rt0ClaimLimits::conservative(),
        };
        Ok(prepare_rt0_reference_host_probe_result(record)?)
    }

    fn registration_record(
        baseline: &ValidatedRt0ReferenceHostProbeResult,
    ) -> Rt0WindowsHostVerificationRegistration {
        let record = baseline.record();
        Rt0WindowsHostVerificationRegistration {
            schema_version: RT0_WINDOWS_HOST_VERIFICATION_REGISTRATION_SCHEMA.to_owned(),
            registration_id: "rt0-windows-host-verification-0001".to_owned(),
            frozen_utc_unix_nanos: record.ended_utc_unix_nanos + 1_000_000,
            baseline_probe_result_sha256: baseline.canonical_sha256().to_hex(),
            baseline_run_id: record.run_id.clone(),
            baseline_source_commit: record.source_commit.clone(),
            baseline_source_tree: record.source_tree.clone(),
            baseline_private_evidence_sha256: record.private_evidence_sha256.clone(),
            baseline_host_profile_sha256: record.host_profile_sha256.clone(),
            baseline_clock_profile_sha256: record.clock_profile_sha256.clone(),
            baseline_observation_chain_sha256: record.assessment.observation_chain_sha256.clone(),
            baseline_reasons: record.assessment.reasons.clone(),
            target_source_commit: "3".repeat(40),
            target_source_tree: "4".repeat(40),
            verifier_implementation_sha256: hash('c'),
            remediation_plan_sha256: hash('1'),
            rollback_plan_sha256: hash('2'),
            directory_flush_backend:
                Rt0WindowsDirectoryFlushBackend::Win32GenericWriteFlushFileBuffersV1,
            sync_inventory_backend: Rt0WindowsSyncInventoryBackend::CloudFilesAndProtectedPolicyV1,
            sync_policy_sha256: hash('d'),
            backup_inventory_backend:
                Rt0WindowsBackupInventoryBackend::ProtectedOwnedBackupInventoryV1,
            backup_policy_sha256: hash('e'),
            indexing_backend: Rt0WindowsIndexingBackend::NotContentIndexedAttributeV1,
            acl_verification_backend:
                Rt0WindowsAclVerificationBackend::ProtectedExplicitAllowlistV1,
            acl_policy_sha256: hash('f'),
            clock_monitor_backend: Rt0WindowsClockMonitorBackend::StructuredExternalMonitorV1,
            clock_monitor_backend_id: "eew.windows-structured-clock-monitor/1".to_owned(),
            clock_monitor_policy_sha256: hash('a'),
            utc_source: record.clock_profile.utc_source.clone(),
            monotonic_source: record.clock_profile.monotonic_source.clone(),
            valid_offset_max_micros: record.clock_profile.valid_offset_max_micros,
            uncertainty_max_micros: record.clock_profile.uncertainty_max_micros,
            holdover_max_millis: record.clock_profile.holdover_max_millis,
            maximum_observation_gap_millis: record.clock_profile.maximum_observation_gap_millis,
            maximum_cross_domain_delta_micros: record
                .clock_profile
                .maximum_cross_domain_delta_micros,
            required_observations: 2,
            automatic_mutation_authorized: false,
            network_contact_authorized: false,
            provider_contact_authorized: false,
            claims: Rt0ClaimLimits::conservative(),
        }
    }

    fn prepared_registration() -> Result<
        (
            ValidatedRt0ReferenceHostProbeResult,
            ValidatedRt0WindowsHostVerificationRegistration,
        ),
        Box<dyn std::error::Error>,
    > {
        let baseline = baseline()?;
        let registration = prepare_rt0_windows_host_verification_registration(
            registration_record(&baseline),
            &baseline,
        )?;
        Ok((baseline, registration))
    }

    fn observation_record(
        sequence: u64,
        registration: &ValidatedRt0WindowsHostVerificationRegistration,
        ready: bool,
    ) -> Rt0WindowsHostVerificationObservation {
        let registered = registration.record();
        Rt0WindowsHostVerificationObservation {
            schema_version: RT0_WINDOWS_HOST_VERIFICATION_OBSERVATION_SCHEMA.to_owned(),
            observation_id: format!("rt0-windows-host-verification-observation-{sequence}"),
            registration_sha256: registration.canonical_sha256().to_hex(),
            verifier_implementation_sha256: registered.verifier_implementation_sha256.clone(),
            protected_observation_sha256: hash(if sequence == 1 { '1' } else { '2' }),
            change_record_sha256: hash('3'),
            sequence,
            observed_utc_unix_nanos: registered.frozen_utc_unix_nanos
                + i64::try_from(sequence).unwrap_or(0) * 500_000_000,
            observed_monotonic_nanos: sequence * 500_000_000,
            directory_flush_supported: ready,
            sync_policy_sha256: registered.sync_policy_sha256.clone(),
            sync_inventory_complete: ready,
            roots_outside_sync_roots: ready,
            backup_policy_sha256: registered.backup_policy_sha256.clone(),
            backup_inventory_complete: ready,
            roots_excluded_from_owned_backup_sets: ready,
            indexing_disabled: ready,
            acl_policy_sha256: registered.acl_policy_sha256.clone(),
            acl_inheritance_protected: ready,
            acl_required_access_verified: ready,
            acl_least_privilege_verified: ready,
            acl_authorized_readers_verified: ready,
            unexpected_read_principal_count: if ready { 0 } else { 5 },
            unexpected_write_principal_count: if ready { 0 } else { 5 },
            clock_monitor_policy_sha256: registered.clock_monitor_policy_sha256.clone(),
            clock_monitor_backend_id: registered.clock_monitor_backend_id.clone(),
            clock: Rt0ReferenceClockObservation {
                status: if ready {
                    Rt0ClockMonitorStatus::Synchronized
                } else {
                    Rt0ClockMonitorStatus::Unavailable
                },
                utc_source: registered.utc_source.clone(),
                monotonic_source: registered.monotonic_source.clone(),
                offset_micros: ready.then_some(100),
                uncertainty_micros: ready.then_some(200),
                last_success_age_millis: ready.then_some(500),
                sleep_resume_generation: 0,
                sleep_resume_observed: false,
            },
            probe_failure: (!ready)
                .then_some(Rt0WindowsHostVerificationProbeFailure::ClockFactsUnavailable),
            verifier_mutation_performed: false,
            network_contacted: false,
            provider_contacted: false,
            claims: Rt0ClaimLimits::conservative(),
        }
    }

    fn result_record(
        registration: &ValidatedRt0WindowsHostVerificationRegistration,
        ready: bool,
    ) -> Result<Rt0WindowsHostVerificationResult, Box<dyn std::error::Error>> {
        let observations = (1..=2)
            .map(|sequence| {
                prepare_rt0_windows_host_verification_observation(
                    observation_record(sequence, registration, ready),
                    registration,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        let assessment = assess_rt0_windows_host_verification(registration, &observations)?;
        let ready_for_reprobe =
            assessment.verdict == Rt0WindowsHostVerificationVerdict::ReadyForReprobe;
        Ok(Rt0WindowsHostVerificationResult {
            schema_version: RT0_WINDOWS_HOST_VERIFICATION_RESULT_SCHEMA.to_owned(),
            verification_id: "rt0-windows-host-verification-result-0001".to_owned(),
            registration_sha256: registration.canonical_sha256().to_hex(),
            source_commit: registration.record().target_source_commit.clone(),
            source_tree: registration.record().target_source_tree.clone(),
            verifier_implementation_sha256: registration
                .record()
                .verifier_implementation_sha256
                .clone(),
            started_utc_unix_nanos: registration.record().frozen_utc_unix_nanos + 1,
            ended_utc_unix_nanos: observations[1].record().observed_utc_unix_nanos + 1,
            private_evidence_sha256: hash('b'),
            private_evidence_bytes: 2_048,
            private_evidence_retained_outside_repository: true,
            change_record_sha256: hash('3'),
            observation_sha256: observations
                .iter()
                .map(|value| value.canonical_sha256().to_hex())
                .collect(),
            observations: observations
                .iter()
                .map(|value| value.record().clone())
                .collect(),
            assessment,
            disposition: if ready_for_reprobe {
                Rt0WindowsHostVerificationDisposition::CompleteReadyForReprobe
            } else {
                Rt0WindowsHostVerificationDisposition::CompleteNoGo
            },
            immutable_no_go_baseline_retained: true,
            ready_for_reprobe,
            reference_host_boundary_prepared: false,
            verifier_mutation_performed: false,
            network_contacted: false,
            provider_contacted: false,
            actual_reference_host_qualified: false,
            claims: Rt0ClaimLimits::conservative(),
        })
    }

    #[test]
    fn registration_round_trips_and_cannot_weaken_the_observed_thresholds()
    -> Result<(), Box<dyn std::error::Error>> {
        let (baseline, registration) = prepared_registration()?;
        assert_eq!(
            verify_rt0_windows_host_verification_registration_bytes(
                registration.canonical_bytes(),
                &baseline,
            )?,
            registration
        );
        let mut weakened = registration_record(&baseline);
        weakened.valid_offset_max_micros += 1;
        assert!(prepare_rt0_windows_host_verification_registration(weakened, &baseline).is_err());
        let mut mutation = registration_record(&baseline);
        mutation.automatic_mutation_authorized = true;
        assert!(prepare_rt0_windows_host_verification_registration(mutation, &baseline).is_err());
        Ok(())
    }

    #[test]
    fn all_pass_sequence_prepares_only_reprobe_readiness() -> Result<(), Box<dyn std::error::Error>>
    {
        let (_, registration) = prepared_registration()?;
        let result = prepare_rt0_windows_host_verification_result(
            result_record(&registration, true)?,
            &registration,
        )?;
        assert_eq!(
            result.record().disposition,
            Rt0WindowsHostVerificationDisposition::CompleteReadyForReprobe
        );
        assert!(result.record().ready_for_reprobe);
        assert!(!result.record().reference_host_boundary_prepared);
        assert!(!result.record().provider_contacted);
        assert!(!result.record().actual_reference_host_qualified);
        assert_eq!(
            verify_rt0_windows_host_verification_result_bytes(
                result.canonical_bytes(),
                &registration,
            )?,
            result
        );
        Ok(())
    }

    #[test]
    fn unavailable_facts_are_retained_as_typed_no_go_reasons()
    -> Result<(), Box<dyn std::error::Error>> {
        let (_, registration) = prepared_registration()?;
        let result = prepare_rt0_windows_host_verification_result(
            result_record(&registration, false)?,
            &registration,
        )?;
        assert_eq!(
            result.record().disposition,
            Rt0WindowsHostVerificationDisposition::CompleteNoGo
        );
        for reason in [
            Rt0WindowsHostVerificationNoGoReason::ProbeFailure,
            Rt0WindowsHostVerificationNoGoReason::DirectoryFlushUnavailable,
            Rt0WindowsHostVerificationNoGoReason::SyncInventoryUnavailable,
            Rt0WindowsHostVerificationNoGoReason::BackupInventoryUnavailable,
            Rt0WindowsHostVerificationNoGoReason::IndexingEnabled,
            Rt0WindowsHostVerificationNoGoReason::UnsafeAclInheritance,
            Rt0WindowsHostVerificationNoGoReason::ClockMonitorUnavailable,
        ] {
            assert!(result.record().assessment.reasons.contains(&reason));
        }
        Ok(())
    }

    #[test]
    fn readers_reject_unknown_noncanonical_overbound_and_tampered_input()
    -> Result<(), Box<dyn std::error::Error>> {
        let (baseline, registration) = prepared_registration()?;
        let mut unknown = serde_json::to_value(registration.record())?;
        unknown["unexpected"] = serde_json::json!(true);
        assert!(
            verify_rt0_windows_host_verification_registration_bytes(
                &serde_json::to_vec(&unknown)?,
                &baseline,
            )
            .is_err()
        );
        let mut noncanonical = registration.canonical_bytes().to_vec();
        noncanonical.push(b'\n');
        assert!(
            verify_rt0_windows_host_verification_registration_bytes(&noncanonical, &baseline)
                .is_err()
        );
        assert!(matches!(
            verify_rt0_windows_host_verification_result_bytes(
                &vec![b' '; MAX_RT0_WINDOWS_HOST_VERIFICATION_RESULT_BYTES + 1],
                &registration,
            ),
            Err(Rt0WindowsHostVerificationError::TooLarge { .. })
        ));
        let mut tampered = result_record(&registration, true)?;
        tampered.observations[1].indexing_disabled = false;
        assert!(prepare_rt0_windows_host_verification_result(tampered, &registration).is_err());
        let mut wrong_change = result_record(&registration, true)?;
        wrong_change.observations[1].change_record_sha256 = hash('4');
        assert!(prepare_rt0_windows_host_verification_result(wrong_change, &registration).is_err());
        let mut repeated_observation = result_record(&registration, true)?;
        repeated_observation.observations[1].protected_observation_sha256 = repeated_observation
            .observations[0]
            .protected_observation_sha256
            .clone();
        assert!(
            prepare_rt0_windows_host_verification_result(repeated_observation, &registration)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn observation_cannot_assert_inventory_without_complete_evidence()
    -> Result<(), Box<dyn std::error::Error>> {
        let (_, registration) = prepared_registration()?;
        let mut observation = observation_record(1, &registration, true);
        observation.sync_inventory_complete = false;
        assert!(
            prepare_rt0_windows_host_verification_observation(observation, &registration).is_err()
        );
        let mut observation = observation_record(1, &registration, true);
        observation.verifier_mutation_performed = true;
        assert!(
            prepare_rt0_windows_host_verification_observation(observation, &registration).is_err()
        );
        Ok(())
    }
}
