//! Strict reference-host and clock evidence for one future RT0 activation.
//!
//! The artifacts in this module contain no paths, machine or user account
//! names, provider bytes, credentials, network constructor, or contact
//! authority. Platform probes remain separate and must supply redacted facts.

use std::collections::BTreeSet;

use eew_domain::{ContentHash, UtcTimestamp};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::rt0_control::Rt0ClaimLimits;

/// Exact immutable reference-host profile schema.
pub const RT0_REFERENCE_HOST_PROFILE_SCHEMA: &str = "eew.rt0-reference-host-profile/1";
/// Exact immutable reference-clock profile schema.
pub const RT0_REFERENCE_CLOCK_PROFILE_SCHEMA: &str = "eew.rt0-reference-clock-profile/1";
/// Exact redacted point-observation schema.
pub const RT0_REFERENCE_HOST_OBSERVATION_SCHEMA: &str = "eew.rt0-reference-host-observation/1";
/// Exact redacted Windows probe-result schema.
pub const RT0_REFERENCE_HOST_PROBE_RESULT_SCHEMA: &str = "eew.rt0-reference-host-probe-result/1";
/// Maximum bytes accepted for any profile or observation artifact.
pub const MAX_RT0_REFERENCE_HOST_ARTIFACT_BYTES: usize = 64 * 1024;
/// Maximum bytes accepted for a two-observation redacted probe result.
pub const MAX_RT0_REFERENCE_HOST_PROBE_RESULT_BYTES: usize = 512 * 1024;
/// Maximum observations admitted to one bounded precontact assessment.
pub const MAX_RT0_REFERENCE_HOST_OBSERVATIONS: usize = 4_096;

const MAX_IDENTIFIER_BYTES: usize = 128;
const MAX_OBSERVATION_SEQUENCE: u64 = 1_000_000;
const MAX_CLOCK_INTERVAL_MILLIS: u64 = 60_000;
const MAX_HOLDOVER_MILLIS: u64 = 24 * 60 * 60 * 1_000;
const MAX_CROSS_DOMAIN_DELTA_MICROS: u64 = 1_000_000;
const MAX_ALLOCATION_UNIT_BYTES: u64 = 1024 * 1024;

/// Exact policy role IDs, in canonical byte order.
pub const RT0_REFERENCE_HOST_ROLE_IDS: [&str; 4] = [
    "rt0-capture-service",
    "rt0-data-provenance-owner",
    "rt0-incident-owner",
    "rt0-operations-owner",
];

/// Identity-distinct storage roots required by the RT0 control chain.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Rt0ReferenceStorageRoot {
    Raw,
    Ledger,
    Output,
    Retention,
}

const RT0_REFERENCE_STORAGE_ROOTS: [Rt0ReferenceStorageRoot; 4] = [
    Rt0ReferenceStorageRoot::Raw,
    Rt0ReferenceStorageRoot::Ledger,
    Rt0ReferenceStorageRoot::Output,
    Rt0ReferenceStorageRoot::Retention,
];

/// One path-free root identity and ACL disposition frozen in the host profile.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rt0ReferenceRootProfile {
    pub root: Rt0ReferenceStorageRoot,
    pub root_identity_sha256: String,
    pub acl_descriptor_sha256: String,
    pub acl_owner_identity_sha256: String,
    pub inheritance_protected: bool,
    pub least_privilege_verified: bool,
    pub required_access_verified: bool,
    pub authorized_readers_verified: bool,
    pub unexpected_read_principal_count: u64,
    pub unexpected_write_principal_count: u64,
}

/// Immutable, path-free machine/storage profile selected by a later activation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rt0ReferenceHostProfile {
    pub schema_version: String,
    pub profile_id: String,
    pub frozen_utc_unix_nanos: i64,
    pub probe_implementation_sha256: String,
    pub operating_system: String,
    pub architecture: String,
    pub filesystem: String,
    pub mount_options_sha256: String,
    pub storage_device_identity_sha256: String,
    pub runtime_role_id: String,
    pub runtime_identity_sha256: String,
    pub logical_cpu_count: u64,
    pub ram_bytes: u64,
    pub volume_total_bytes: u64,
    pub allocation_unit_bytes: u64,
    pub roots: Vec<Rt0ReferenceRootProfile>,
    pub authorized_reader_role_ids: Vec<String>,
    pub maximum_finalized_bytes: u64,
    pub maximum_staging_bytes: u64,
    pub reserved_operator_bytes: u64,
    pub warning_free_bytes: u64,
    pub stop_free_bytes: u64,
    pub required_available_bytes: u64,
    pub local_fixed_storage: bool,
    pub root_paths_are_non_repository: bool,
    pub root_paths_are_non_sync: bool,
    pub root_paths_are_pairwise_distinct: bool,
    pub reparse_points_absent: bool,
    pub directory_sync_supported: bool,
    pub hard_link_count_supported: bool,
    pub no_clobber_supported: bool,
    pub backup_disabled: bool,
    pub indexing_disabled: bool,
    pub claims: Rt0ClaimLimits,
}

/// Immutable clock thresholds and sources selected by a later activation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rt0ReferenceClockProfile {
    pub schema_version: String,
    pub profile_id: String,
    pub frozen_utc_unix_nanos: i64,
    pub probe_implementation_sha256: String,
    pub utc_source: String,
    pub monotonic_source: String,
    pub monitor_backend: String,
    pub valid_offset_max_micros: u64,
    pub degraded_offset_max_micros: u64,
    pub stop_offset_micros: u64,
    pub uncertainty_max_micros: u64,
    pub monitor_interval_millis: u64,
    pub holdover_max_millis: u64,
    pub maximum_observation_gap_millis: u64,
    pub maximum_cross_domain_delta_micros: u64,
    pub stop_on_monitor_loss: bool,
    pub stop_on_sleep_resume: bool,
    pub claims: Rt0ClaimLimits,
}

/// State reported by the host's UTC synchronization monitor.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Rt0ClockMonitorStatus {
    Synchronized,
    Unsynchronized,
    Unavailable,
}

/// Clock facts carried by one redacted host observation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rt0ReferenceClockObservation {
    pub status: Rt0ClockMonitorStatus,
    pub utc_source: String,
    pub monotonic_source: String,
    pub offset_micros: Option<i64>,
    pub uncertainty_micros: Option<u64>,
    pub last_success_age_millis: Option<u64>,
    pub sleep_resume_generation: u64,
    pub sleep_resume_observed: bool,
}

/// Redacted re-observation of one root's identity and access contract.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rt0ReferenceRootObservation {
    pub root: Rt0ReferenceStorageRoot,
    pub root_identity_sha256: String,
    pub acl_descriptor_sha256: String,
    pub acl_owner_identity_sha256: String,
    pub inheritance_protected: bool,
    pub least_privilege_verified: bool,
    pub required_access_verified: bool,
    pub authorized_readers_verified: bool,
    pub unexpected_read_principal_count: u64,
    pub unexpected_write_principal_count: u64,
}

/// One canonical, path-free host/capacity/ACL/clock observation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rt0ReferenceHostObservation {
    pub schema_version: String,
    pub observation_id: String,
    pub host_profile_sha256: String,
    pub clock_profile_sha256: String,
    pub probe_implementation_sha256: String,
    pub probe_evidence_sha256: String,
    pub sequence: u64,
    pub observed_utc_unix_nanos: i64,
    pub observed_monotonic_nanos: u64,
    pub operating_system: String,
    pub architecture: String,
    pub filesystem: String,
    pub mount_options_sha256: String,
    pub storage_device_identity_sha256: String,
    pub runtime_identity_sha256: String,
    pub logical_cpu_count: u64,
    pub ram_bytes: u64,
    pub volume_total_bytes: u64,
    pub allocation_unit_bytes: u64,
    pub available_bytes: u64,
    pub roots: Vec<Rt0ReferenceRootObservation>,
    pub local_fixed_storage: bool,
    pub root_paths_are_non_repository: bool,
    pub root_paths_are_non_sync: bool,
    pub root_paths_are_pairwise_distinct: bool,
    pub reparse_points_absent: bool,
    pub directory_sync_supported: bool,
    pub hard_link_count_supported: bool,
    pub no_clobber_supported: bool,
    pub backup_disabled: bool,
    pub indexing_disabled: bool,
    pub filesystem_quiescent: bool,
    pub probe_failure: Option<Rt0ReferenceHostProbeFailure>,
    pub clock: Rt0ReferenceClockObservation,
    pub claims: Rt0ClaimLimits,
}

/// Bounded top-level probe failure categories; free-form host errors are absent.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Rt0ReferenceHostProbeFailure {
    HostFactsUnavailable,
    StorageFactsUnavailable,
    AclFactsUnavailable,
    CapacityUnavailable,
    ClockFactsUnavailable,
}

/// Stable reasons an observation sequence cannot support precontact readiness.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Rt0ReferenceHostNoGoReason {
    ProbeFailure,
    HostIdentityDrift,
    StorageIdentityDrift,
    AclDrift,
    UnsafeFilesystem,
    UnsafeAcl,
    CapacityBelowRequired,
    ClockSourceDrift,
    ClockMonitorUnavailable,
    ClockUnsynchronized,
    ClockOffsetDegraded,
    ClockOffsetInvalid,
    ClockUncertaintyInvalid,
    ClockHoldoverExpired,
    ClockRegression,
    ObservationSequenceGap,
    ObservationIntervalExceeded,
    CrossDomainDiscontinuity,
    SleepResumeObserved,
}

/// Typed assessment verdict for one bounded sequence.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Rt0ReferenceHostVerdict {
    Ready,
    NoGo,
}

/// Deterministic assessment of one bounded observation sequence.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rt0ReferenceHostAssessment {
    pub verdict: Rt0ReferenceHostVerdict,
    pub reasons: Vec<Rt0ReferenceHostNoGoReason>,
    pub observation_count: u64,
    pub first_observed_utc_unix_nanos: i64,
    pub last_observed_utc_unix_nanos: i64,
    pub first_observed_monotonic_nanos: u64,
    pub last_observed_monotonic_nanos: u64,
    pub minimum_available_bytes: u64,
    pub maximum_absolute_offset_micros: Option<u64>,
    pub maximum_uncertainty_micros: Option<u64>,
    pub observation_chain_sha256: String,
    pub claims: Rt0ClaimLimits,
}

/// Final disposition of one bounded reference-host probe.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Rt0ReferenceHostProbeDisposition {
    CompleteReady,
    CompleteNoGo,
}

/// Redacted, path-free result from one exact probe implementation and source tree.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rt0ReferenceHostProbeResult {
    pub schema_version: String,
    pub run_id: String,
    pub source_commit: String,
    pub source_tree: String,
    pub executable_sha256: String,
    pub script_sha256: String,
    pub started_utc_unix_nanos: i64,
    pub ended_utc_unix_nanos: i64,
    pub private_evidence_sha256: String,
    pub private_evidence_bytes: u64,
    pub private_evidence_retained_outside_repository: bool,
    pub host_profile_sha256: String,
    pub clock_profile_sha256: String,
    pub observation_sha256: Vec<String>,
    pub host_profile: Rt0ReferenceHostProfile,
    pub clock_profile: Rt0ReferenceClockProfile,
    pub observations: Vec<Rt0ReferenceHostObservation>,
    pub assessment: Rt0ReferenceHostAssessment,
    pub disposition: Rt0ReferenceHostProbeDisposition,
    pub reference_host_boundary_prepared: bool,
    pub provider_contacted: bool,
    pub actual_reference_host_qualified: bool,
    pub claims: Rt0ClaimLimits,
}

/// Canonical validated host profile.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidatedRt0ReferenceHostProfile {
    record: Rt0ReferenceHostProfile,
    canonical_bytes: Vec<u8>,
    canonical_sha256: ContentHash,
}

impl ValidatedRt0ReferenceHostProfile {
    #[must_use]
    pub const fn record(&self) -> &Rt0ReferenceHostProfile {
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

/// Canonical validated clock profile.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidatedRt0ReferenceClockProfile {
    record: Rt0ReferenceClockProfile,
    canonical_bytes: Vec<u8>,
    canonical_sha256: ContentHash,
}

impl ValidatedRt0ReferenceClockProfile {
    #[must_use]
    pub const fn record(&self) -> &Rt0ReferenceClockProfile {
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

/// Canonical validated point observation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidatedRt0ReferenceHostObservation {
    record: Rt0ReferenceHostObservation,
    canonical_bytes: Vec<u8>,
    canonical_sha256: ContentHash,
}

/// Canonical validated redacted probe result.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidatedRt0ReferenceHostProbeResult {
    record: Rt0ReferenceHostProbeResult,
    canonical_bytes: Vec<u8>,
    canonical_sha256: ContentHash,
}

impl ValidatedRt0ReferenceHostProbeResult {
    #[must_use]
    pub const fn record(&self) -> &Rt0ReferenceHostProbeResult {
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

impl ValidatedRt0ReferenceHostObservation {
    #[must_use]
    pub const fn record(&self) -> &Rt0ReferenceHostObservation {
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

/// Ready-only token produced from at least two exact, contiguous observations.
///
/// This proves only that the supplied redacted facts satisfy their component
/// contract. It is not an activation, provider contact, recovery drill,
/// long-duration campaign, or independent review.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreparedRt0ReferenceHostBoundary {
    host_profile: ValidatedRt0ReferenceHostProfile,
    clock_profile: ValidatedRt0ReferenceClockProfile,
    first_observation: ValidatedRt0ReferenceHostObservation,
    latest_observation: ValidatedRt0ReferenceHostObservation,
    assessment: Rt0ReferenceHostAssessment,
}

impl PreparedRt0ReferenceHostBoundary {
    #[must_use]
    pub const fn host_profile(&self) -> &ValidatedRt0ReferenceHostProfile {
        &self.host_profile
    }

    #[must_use]
    pub const fn clock_profile(&self) -> &ValidatedRt0ReferenceClockProfile {
        &self.clock_profile
    }

    #[must_use]
    pub const fn first_observation(&self) -> &ValidatedRt0ReferenceHostObservation {
        &self.first_observation
    }

    #[must_use]
    pub const fn latest_observation(&self) -> &ValidatedRt0ReferenceHostObservation {
        &self.latest_observation
    }

    #[must_use]
    pub const fn assessment(&self) -> &Rt0ReferenceHostAssessment {
        &self.assessment
    }

    #[must_use]
    pub const fn provider_contacted(&self) -> bool {
        false
    }
}

/// Strict reader, structural validation, or readiness-assessment failure.
#[derive(Debug, Error)]
pub enum Rt0ReferenceHostError {
    #[error("{artifact} artifact is empty")]
    Empty { artifact: &'static str },
    #[error("{artifact} artifact has {observed} bytes, exceeding {maximum}")]
    TooLarge {
        artifact: &'static str,
        observed: usize,
        maximum: usize,
    },
    #[error("{artifact} JSON is invalid: {source}")]
    Json {
        artifact: &'static str,
        #[source]
        source: serde_json::Error,
    },
    #[error("unsupported {artifact} schema; expected `{expected}`")]
    UnsupportedSchema {
        artifact: &'static str,
        expected: &'static str,
    },
    #[error("{artifact} artifact is not canonical JSON")]
    NonCanonical { artifact: &'static str },
    #[error("invalid reference-host field `{field}`: {reason}")]
    InvalidField { field: String, reason: String },
    #[error("reference-host assessment is no-go: {reasons:?}")]
    QualificationNoGo {
        reasons: Vec<Rt0ReferenceHostNoGoReason>,
    },
}

/// Validates and canonically encodes one host profile.
pub fn prepare_rt0_reference_host_profile(
    record: Rt0ReferenceHostProfile,
) -> Result<ValidatedRt0ReferenceHostProfile, Rt0ReferenceHostError> {
    validate_host_profile(&record)?;
    let canonical_bytes = canonical_json(&record, "reference-host profile")?;
    Ok(ValidatedRt0ReferenceHostProfile {
        canonical_sha256: sha256(&canonical_bytes),
        canonical_bytes,
        record,
    })
}

/// Reads one untrusted canonical host profile.
pub fn verify_rt0_reference_host_profile_bytes(
    bytes: &[u8],
) -> Result<ValidatedRt0ReferenceHostProfile, Rt0ReferenceHostError> {
    let record: Rt0ReferenceHostProfile = parse_canonical(bytes, "reference-host profile")?;
    validate_host_profile(&record)?;
    Ok(ValidatedRt0ReferenceHostProfile {
        record,
        canonical_bytes: bytes.to_vec(),
        canonical_sha256: sha256(bytes),
    })
}

/// Validates and canonically encodes one clock profile.
pub fn prepare_rt0_reference_clock_profile(
    record: Rt0ReferenceClockProfile,
) -> Result<ValidatedRt0ReferenceClockProfile, Rt0ReferenceHostError> {
    validate_clock_profile(&record)?;
    let canonical_bytes = canonical_json(&record, "reference-clock profile")?;
    Ok(ValidatedRt0ReferenceClockProfile {
        canonical_sha256: sha256(&canonical_bytes),
        canonical_bytes,
        record,
    })
}

/// Reads one untrusted canonical clock profile.
pub fn verify_rt0_reference_clock_profile_bytes(
    bytes: &[u8],
) -> Result<ValidatedRt0ReferenceClockProfile, Rt0ReferenceHostError> {
    let record: Rt0ReferenceClockProfile = parse_canonical(bytes, "reference-clock profile")?;
    validate_clock_profile(&record)?;
    Ok(ValidatedRt0ReferenceClockProfile {
        record,
        canonical_bytes: bytes.to_vec(),
        canonical_sha256: sha256(bytes),
    })
}

/// Validates and canonically encodes one point observation against exact profiles.
pub fn prepare_rt0_reference_host_observation(
    record: Rt0ReferenceHostObservation,
    host_profile: &ValidatedRt0ReferenceHostProfile,
    clock_profile: &ValidatedRt0ReferenceClockProfile,
) -> Result<ValidatedRt0ReferenceHostObservation, Rt0ReferenceHostError> {
    validate_observation(&record, host_profile, clock_profile)?;
    let canonical_bytes = canonical_json(&record, "reference-host observation")?;
    Ok(ValidatedRt0ReferenceHostObservation {
        canonical_sha256: sha256(&canonical_bytes),
        canonical_bytes,
        record,
    })
}

/// Reads one untrusted canonical point observation against exact profiles.
pub fn verify_rt0_reference_host_observation_bytes(
    bytes: &[u8],
    host_profile: &ValidatedRt0ReferenceHostProfile,
    clock_profile: &ValidatedRt0ReferenceClockProfile,
) -> Result<ValidatedRt0ReferenceHostObservation, Rt0ReferenceHostError> {
    let record: Rt0ReferenceHostObservation = parse_canonical(bytes, "reference-host observation")?;
    validate_observation(&record, host_profile, clock_profile)?;
    Ok(ValidatedRt0ReferenceHostObservation {
        record,
        canonical_bytes: bytes.to_vec(),
        canonical_sha256: sha256(bytes),
    })
}

/// Validates and canonically encodes one redacted reference-host probe result.
pub fn prepare_rt0_reference_host_probe_result(
    record: Rt0ReferenceHostProbeResult,
) -> Result<ValidatedRt0ReferenceHostProbeResult, Rt0ReferenceHostError> {
    validate_probe_result(&record)?;
    let canonical_bytes = canonical_json(&record, "reference-host probe result")?;
    if canonical_bytes.len() > MAX_RT0_REFERENCE_HOST_PROBE_RESULT_BYTES {
        return Err(Rt0ReferenceHostError::TooLarge {
            artifact: "reference-host probe result",
            observed: canonical_bytes.len(),
            maximum: MAX_RT0_REFERENCE_HOST_PROBE_RESULT_BYTES,
        });
    }
    Ok(ValidatedRt0ReferenceHostProbeResult {
        canonical_sha256: sha256(&canonical_bytes),
        canonical_bytes,
        record,
    })
}

/// Reads one untrusted canonical redacted reference-host probe result.
pub fn verify_rt0_reference_host_probe_result_bytes(
    bytes: &[u8],
) -> Result<ValidatedRt0ReferenceHostProbeResult, Rt0ReferenceHostError> {
    let record: Rt0ReferenceHostProbeResult = parse_canonical_with_limit(
        bytes,
        "reference-host probe result",
        MAX_RT0_REFERENCE_HOST_PROBE_RESULT_BYTES,
    )?;
    validate_probe_result(&record)?;
    Ok(ValidatedRt0ReferenceHostProbeResult {
        record,
        canonical_bytes: bytes.to_vec(),
        canonical_sha256: sha256(bytes),
    })
}

/// Assesses a bounded sequence without hiding a no-go result.
pub fn assess_rt0_reference_host(
    host_profile: &ValidatedRt0ReferenceHostProfile,
    clock_profile: &ValidatedRt0ReferenceClockProfile,
    observations: &[ValidatedRt0ReferenceHostObservation],
) -> Result<Rt0ReferenceHostAssessment, Rt0ReferenceHostError> {
    if !(2..=MAX_RT0_REFERENCE_HOST_OBSERVATIONS).contains(&observations.len()) {
        return invalid(
            "observations",
            format!(
                "count {} is outside 2..={MAX_RT0_REFERENCE_HOST_OBSERVATIONS}",
                observations.len()
            ),
        );
    }
    let profile = host_profile.record();
    let clock_profile_record = clock_profile.record();
    let mut reasons = BTreeSet::new();
    let mut minimum_available_bytes = u64::MAX;
    let mut maximum_absolute_offset_micros = None;
    let mut maximum_uncertainty_micros = None;
    let mut chain = Sha256::new();
    chain.update(host_profile.canonical_sha256().as_bytes());
    chain.update(clock_profile.canonical_sha256().as_bytes());

    for (index, observation) in observations.iter().enumerate() {
        validate_observation(observation.record(), host_profile, clock_profile)?;
        chain.update(observation.canonical_sha256().as_bytes());
        let record = observation.record();
        assess_point(profile, clock_profile_record, record, &mut reasons);
        minimum_available_bytes = minimum_available_bytes.min(record.available_bytes);
        if let Some(offset) = record.clock.offset_micros {
            let absolute = offset.unsigned_abs();
            maximum_absolute_offset_micros = Some(
                maximum_absolute_offset_micros
                    .map_or(absolute, |current: u64| current.max(absolute)),
            );
        }
        if let Some(uncertainty) = record.clock.uncertainty_micros {
            maximum_uncertainty_micros = Some(
                maximum_uncertainty_micros
                    .map_or(uncertainty, |current: u64| current.max(uncertainty)),
            );
        }
        if index > 0 {
            assess_transition(
                observations[index - 1].record(),
                record,
                clock_profile_record,
                &mut reasons,
            )?;
        } else if record.sequence != 1 {
            reasons.insert(Rt0ReferenceHostNoGoReason::ObservationSequenceGap);
        }
    }

    let first = observations
        .first()
        .ok_or_else(|| field_error("observations", "first observation is absent"))?
        .record();
    let last = observations
        .last()
        .ok_or_else(|| field_error("observations", "last observation is absent"))?
        .record();
    let reasons: Vec<_> = reasons.into_iter().collect();
    Ok(Rt0ReferenceHostAssessment {
        verdict: if reasons.is_empty() {
            Rt0ReferenceHostVerdict::Ready
        } else {
            Rt0ReferenceHostVerdict::NoGo
        },
        reasons,
        observation_count: u64::try_from(observations.len())
            .map_err(|_| field_error("observations", "observation count does not fit u64"))?,
        first_observed_utc_unix_nanos: first.observed_utc_unix_nanos,
        last_observed_utc_unix_nanos: last.observed_utc_unix_nanos,
        first_observed_monotonic_nanos: first.observed_monotonic_nanos,
        last_observed_monotonic_nanos: last.observed_monotonic_nanos,
        minimum_available_bytes,
        maximum_absolute_offset_micros,
        maximum_uncertainty_micros,
        observation_chain_sha256: ContentHash::from_bytes(chain.finalize().into()).to_hex(),
        claims: Rt0ClaimLimits::conservative(),
    })
}

/// Produces a ready-only token from a fully assessed sequence.
pub fn prepare_rt0_reference_host_boundary(
    host_profile: ValidatedRt0ReferenceHostProfile,
    clock_profile: ValidatedRt0ReferenceClockProfile,
    observations: Vec<ValidatedRt0ReferenceHostObservation>,
) -> Result<PreparedRt0ReferenceHostBoundary, Rt0ReferenceHostError> {
    let assessment = assess_rt0_reference_host(&host_profile, &clock_profile, &observations)?;
    if assessment.verdict != Rt0ReferenceHostVerdict::Ready {
        return Err(Rt0ReferenceHostError::QualificationNoGo {
            reasons: assessment.reasons,
        });
    }
    let first_observation = observations
        .first()
        .cloned()
        .ok_or_else(|| field_error("observations", "first observation is absent"))?;
    let latest_observation = observations
        .last()
        .cloned()
        .ok_or_else(|| field_error("observations", "last observation is absent"))?;
    Ok(PreparedRt0ReferenceHostBoundary {
        host_profile,
        clock_profile,
        first_observation,
        latest_observation,
        assessment,
    })
}

fn validate_probe_result(value: &Rt0ReferenceHostProbeResult) -> Result<(), Rt0ReferenceHostError> {
    require_exact(
        "probe_result.schema_version",
        RT0_REFERENCE_HOST_PROBE_RESULT_SCHEMA,
        &value.schema_version,
    )?;
    validate_identifier("probe_result.run_id", &value.run_id)?;
    validate_lower_hex("probe_result.source_commit", &value.source_commit, 40)?;
    validate_lower_hex("probe_result.source_tree", &value.source_tree, 40)?;
    for (field, hash) in [
        ("probe_result.executable_sha256", &value.executable_sha256),
        ("probe_result.script_sha256", &value.script_sha256),
        (
            "probe_result.private_evidence_sha256",
            &value.private_evidence_sha256,
        ),
        (
            "probe_result.host_profile_sha256",
            &value.host_profile_sha256,
        ),
        (
            "probe_result.clock_profile_sha256",
            &value.clock_profile_sha256,
        ),
    ] {
        validate_hash(field, hash)?;
    }
    validate_utc(
        "probe_result.started_utc_unix_nanos",
        value.started_utc_unix_nanos,
    )?;
    validate_utc(
        "probe_result.ended_utc_unix_nanos",
        value.ended_utc_unix_nanos,
    )?;
    if value.ended_utc_unix_nanos < value.started_utc_unix_nanos {
        return invalid(
            "probe_result.ended_utc_unix_nanos",
            "must not precede the probe start",
        );
    }
    if value.private_evidence_bytes == 0 || !value.private_evidence_retained_outside_repository {
        return invalid(
            "probe_result.private_evidence",
            "nonempty private evidence retained outside the repository is required",
        );
    }
    if value.provider_contacted || value.actual_reference_host_qualified {
        return invalid(
            "probe_result.claim_boundary",
            "the precontact probe cannot contact a provider or qualify an actual host",
        );
    }
    require_conservative_claims("probe_result.claims", value.claims)?;
    if value.observations.len() != 2 || value.observation_sha256.len() != 2 {
        return invalid(
            "probe_result.observations",
            "exactly two observations and two matching hashes are required",
        );
    }
    for (index, hash) in value.observation_sha256.iter().enumerate() {
        validate_hash(&format!("probe_result.observation_sha256[{index}]"), hash)?;
    }

    let host = prepare_rt0_reference_host_profile(value.host_profile.clone())?;
    let clock = prepare_rt0_reference_clock_profile(value.clock_profile.clone())?;
    require_exact(
        "probe_result.host_profile_sha256",
        &host.canonical_sha256().to_hex(),
        &value.host_profile_sha256,
    )?;
    require_exact(
        "probe_result.clock_profile_sha256",
        &clock.canonical_sha256().to_hex(),
        &value.clock_profile_sha256,
    )?;
    require_exact(
        "probe_result.host_profile.profile_id",
        &format!("{}-host", value.run_id),
        &host.record().profile_id,
    )?;
    require_exact(
        "probe_result.clock_profile.profile_id",
        &format!("{}-clock", value.run_id),
        &clock.record().profile_id,
    )?;
    for (field, observed) in [
        (
            "probe_result.host_profile.probe_implementation_sha256",
            &host.record().probe_implementation_sha256,
        ),
        (
            "probe_result.clock_profile.probe_implementation_sha256",
            &clock.record().probe_implementation_sha256,
        ),
    ] {
        require_exact(field, &value.executable_sha256, observed)?;
    }
    if clock.record().frozen_utc_unix_nanos != value.started_utc_unix_nanos {
        return invalid(
            "probe_result.clock_profile.frozen_utc_unix_nanos",
            "must equal the bounded probe start",
        );
    }

    let mut observations = Vec::with_capacity(value.observations.len());
    for (index, record) in value.observations.iter().enumerate() {
        let expected_sequence = u64::try_from(index + 1)
            .map_err(|_| field_error("probe_result.observations", "index does not fit u64"))?;
        if record.sequence != expected_sequence {
            return invalid(
                format!("probe_result.observations[{index}].sequence"),
                "must be the exact contiguous sequence 1, 2",
            );
        }
        require_exact(
            &format!("probe_result.observations[{index}].observation_id"),
            &format!("{}-observation-{expected_sequence}", value.run_id),
            &record.observation_id,
        )?;
        require_exact(
            &format!("probe_result.observations[{index}].probe_implementation_sha256"),
            &value.executable_sha256,
            &record.probe_implementation_sha256,
        )?;
        if record.observed_utc_unix_nanos < value.started_utc_unix_nanos
            || record.observed_utc_unix_nanos > value.ended_utc_unix_nanos
            || record.observed_monotonic_nanos == 0
        {
            return invalid(
                format!("probe_result.observations[{index}].time"),
                "must be nonzero and inside the bounded probe interval",
            );
        }
        let observation = prepare_rt0_reference_host_observation(record.clone(), &host, &clock)?;
        require_exact(
            &format!("probe_result.observation_sha256[{index}]"),
            &observation.canonical_sha256().to_hex(),
            &value.observation_sha256[index],
        )?;
        observations.push(observation);
    }
    if host.record().frozen_utc_unix_nanos != observations[0].record().observed_utc_unix_nanos {
        return invalid(
            "probe_result.host_profile.frozen_utc_unix_nanos",
            "must equal the first point-observation time",
        );
    }

    let assessment = assess_rt0_reference_host(&host, &clock, &observations)?;
    if assessment != value.assessment {
        return invalid(
            "probe_result.assessment",
            "must equal the deterministic assessment of the exact nested artifacts",
        );
    }
    let boundary_prepared = match prepare_rt0_reference_host_boundary(
        host.clone(),
        clock.clone(),
        observations.clone(),
    ) {
        Ok(_) => true,
        Err(Rt0ReferenceHostError::QualificationNoGo { .. }) => false,
        Err(error) => return Err(error),
    };
    let expected_disposition = if assessment.verdict == Rt0ReferenceHostVerdict::Ready {
        Rt0ReferenceHostProbeDisposition::CompleteReady
    } else {
        Rt0ReferenceHostProbeDisposition::CompleteNoGo
    };
    if boundary_prepared != value.reference_host_boundary_prepared
        || value.reference_host_boundary_prepared
            != (assessment.verdict == Rt0ReferenceHostVerdict::Ready)
        || value.disposition != expected_disposition
    {
        return invalid(
            "probe_result.disposition",
            "must match the rederived assessment and ready-only boundary constructor",
        );
    }
    Ok(())
}

fn validate_host_profile(value: &Rt0ReferenceHostProfile) -> Result<(), Rt0ReferenceHostError> {
    require_exact(
        "host_profile.schema_version",
        RT0_REFERENCE_HOST_PROFILE_SCHEMA,
        &value.schema_version,
    )?;
    validate_identifier("host_profile.profile_id", &value.profile_id)?;
    validate_utc(
        "host_profile.frozen_utc_unix_nanos",
        value.frozen_utc_unix_nanos,
    )?;
    for (field, hash) in [
        (
            "host_profile.probe_implementation_sha256",
            &value.probe_implementation_sha256,
        ),
        (
            "host_profile.mount_options_sha256",
            &value.mount_options_sha256,
        ),
        (
            "host_profile.storage_device_identity_sha256",
            &value.storage_device_identity_sha256,
        ),
        (
            "host_profile.runtime_identity_sha256",
            &value.runtime_identity_sha256,
        ),
    ] {
        validate_hash(field, hash)?;
    }
    for (field, text) in [
        ("host_profile.operating_system", &value.operating_system),
        ("host_profile.architecture", &value.architecture),
        ("host_profile.filesystem", &value.filesystem),
    ] {
        validate_text(field, text)?;
    }
    validate_identifier("host_profile.runtime_role_id", &value.runtime_role_id)?;
    require_exact(
        "host_profile.runtime_role_id",
        RT0_REFERENCE_HOST_ROLE_IDS[0],
        &value.runtime_role_id,
    )?;
    if value.logical_cpu_count == 0
        || value.ram_bytes == 0
        || value.volume_total_bytes == 0
        || value.allocation_unit_bytes == 0
        || !value.allocation_unit_bytes.is_power_of_two()
        || value.allocation_unit_bytes > MAX_ALLOCATION_UNIT_BYTES
    {
        return invalid(
            "host_profile.machine",
            "CPU, RAM, volume, and bounded power-of-two allocation-unit facts are required",
        );
    }
    validate_roots_profile(&value.roots)?;
    let expected_roles: Vec<String> = RT0_REFERENCE_HOST_ROLE_IDS
        .iter()
        .map(|value| (*value).to_owned())
        .collect();
    if value.authorized_reader_role_ids != expected_roles {
        return invalid(
            "host_profile.authorized_reader_role_ids",
            "must exactly equal the four canonical policy role IDs",
        );
    }
    for (field, amount) in [
        (
            "host_profile.maximum_finalized_bytes",
            value.maximum_finalized_bytes,
        ),
        (
            "host_profile.maximum_staging_bytes",
            value.maximum_staging_bytes,
        ),
        (
            "host_profile.reserved_operator_bytes",
            value.reserved_operator_bytes,
        ),
        ("host_profile.warning_free_bytes", value.warning_free_bytes),
        ("host_profile.stop_free_bytes", value.stop_free_bytes),
        (
            "host_profile.required_available_bytes",
            value.required_available_bytes,
        ),
    ] {
        if amount == 0 {
            return invalid(field, "must be nonzero");
        }
    }
    if value.warning_free_bytes <= value.stop_free_bytes {
        return invalid(
            "host_profile.warning_free_bytes",
            "must exceed the stop threshold",
        );
    }
    let stop_required = value
        .maximum_staging_bytes
        .checked_add(value.reserved_operator_bytes)
        .ok_or_else(|| field_error("host_profile.stop_free_bytes", "arithmetic overflow"))?;
    if value.stop_free_bytes < stop_required {
        return invalid(
            "host_profile.stop_free_bytes",
            "must cover maximum staging plus operator reserve",
        );
    }
    let available_required = value
        .maximum_finalized_bytes
        .checked_add(value.maximum_staging_bytes)
        .and_then(|sum| sum.checked_add(value.reserved_operator_bytes))
        .ok_or_else(|| {
            field_error(
                "host_profile.required_available_bytes",
                "arithmetic overflow",
            )
        })?;
    if value.required_available_bytes < available_required
        || value.required_available_bytes < value.warning_free_bytes
        || value.volume_total_bytes < value.required_available_bytes
    {
        return invalid(
            "host_profile.required_available_bytes",
            "must cover finalized, staging, reserve, warning, and fit the volume",
        );
    }
    require_conservative_claims("host_profile.claims", value.claims)
}

fn validate_roots_profile(values: &[Rt0ReferenceRootProfile]) -> Result<(), Rt0ReferenceHostError> {
    if values.len() != RT0_REFERENCE_STORAGE_ROOTS.len() {
        return invalid("host_profile.roots", "exactly four roots are required");
    }
    let mut identities = BTreeSet::new();
    for (index, (value, expected)) in values.iter().zip(RT0_REFERENCE_STORAGE_ROOTS).enumerate() {
        if value.root != expected {
            return invalid(
                format!("host_profile.roots[{index}].root"),
                "roots must be raw, ledger, output, retention in that order",
            );
        }
        for (suffix, hash) in [
            ("root_identity_sha256", &value.root_identity_sha256),
            ("acl_descriptor_sha256", &value.acl_descriptor_sha256),
            (
                "acl_owner_identity_sha256",
                &value.acl_owner_identity_sha256,
            ),
        ] {
            validate_hash(&format!("host_profile.roots[{index}].{suffix}"), hash)?;
        }
        if !identities.insert(value.root_identity_sha256.as_str()) {
            return invalid(
                "host_profile.roots",
                "all root identities must be pairwise distinct",
            );
        }
    }
    Ok(())
}

fn validate_clock_profile(value: &Rt0ReferenceClockProfile) -> Result<(), Rt0ReferenceHostError> {
    require_exact(
        "clock_profile.schema_version",
        RT0_REFERENCE_CLOCK_PROFILE_SCHEMA,
        &value.schema_version,
    )?;
    validate_identifier("clock_profile.profile_id", &value.profile_id)?;
    validate_utc(
        "clock_profile.frozen_utc_unix_nanos",
        value.frozen_utc_unix_nanos,
    )?;
    validate_hash(
        "clock_profile.probe_implementation_sha256",
        &value.probe_implementation_sha256,
    )?;
    for (field, source) in [
        ("clock_profile.utc_source", &value.utc_source),
        ("clock_profile.monotonic_source", &value.monotonic_source),
    ] {
        validate_text(field, source)?;
    }
    validate_identifier("clock_profile.monitor_backend", &value.monitor_backend)?;
    if value.valid_offset_max_micros == 0
        || value.valid_offset_max_micros >= value.degraded_offset_max_micros
        || value.degraded_offset_max_micros >= value.stop_offset_micros
        || value.uncertainty_max_micros == 0
        || value.monitor_interval_millis == 0
        || value.monitor_interval_millis > MAX_CLOCK_INTERVAL_MILLIS
        || value.holdover_max_millis == 0
        || value.holdover_max_millis > MAX_HOLDOVER_MILLIS
        || value.maximum_observation_gap_millis < value.monitor_interval_millis
        || value.maximum_observation_gap_millis > value.holdover_max_millis
        || value.maximum_cross_domain_delta_micros == 0
        || value.maximum_cross_domain_delta_micros > MAX_CROSS_DOMAIN_DELTA_MICROS
        || !value.stop_on_monitor_loss
        || !value.stop_on_sleep_resume
    {
        return invalid(
            "clock_profile",
            "ordered offsets, bounded intervals/holdover/delta, and fail-closed rules are required",
        );
    }
    require_conservative_claims("clock_profile.claims", value.claims)
}

fn validate_observation(
    value: &Rt0ReferenceHostObservation,
    host_profile: &ValidatedRt0ReferenceHostProfile,
    clock_profile: &ValidatedRt0ReferenceClockProfile,
) -> Result<(), Rt0ReferenceHostError> {
    require_exact(
        "observation.schema_version",
        RT0_REFERENCE_HOST_OBSERVATION_SCHEMA,
        &value.schema_version,
    )?;
    validate_identifier("observation.observation_id", &value.observation_id)?;
    require_exact(
        "observation.host_profile_sha256",
        &host_profile.canonical_sha256().to_hex(),
        &canonical_hash(
            "observation.host_profile_sha256",
            &value.host_profile_sha256,
        )?,
    )?;
    require_exact(
        "observation.clock_profile_sha256",
        &clock_profile.canonical_sha256().to_hex(),
        &canonical_hash(
            "observation.clock_profile_sha256",
            &value.clock_profile_sha256,
        )?,
    )?;
    validate_hash(
        "observation.probe_implementation_sha256",
        &value.probe_implementation_sha256,
    )?;
    validate_hash(
        "observation.probe_evidence_sha256",
        &value.probe_evidence_sha256,
    )?;
    if value.sequence == 0 || value.sequence > MAX_OBSERVATION_SEQUENCE {
        return invalid("observation.sequence", "must be inside 1..=1,000,000");
    }
    validate_utc(
        "observation.observed_utc_unix_nanos",
        value.observed_utc_unix_nanos,
    )?;
    if value.observed_utc_unix_nanos < host_profile.record().frozen_utc_unix_nanos
        || value.observed_utc_unix_nanos < clock_profile.record().frozen_utc_unix_nanos
    {
        return invalid(
            "observation.observed_utc_unix_nanos",
            "an observation cannot precede either immutable profile freeze",
        );
    }
    for (field, text) in [
        ("observation.operating_system", &value.operating_system),
        ("observation.architecture", &value.architecture),
        ("observation.filesystem", &value.filesystem),
    ] {
        validate_text(field, text)?;
    }
    for (field, hash) in [
        (
            "observation.mount_options_sha256",
            &value.mount_options_sha256,
        ),
        (
            "observation.storage_device_identity_sha256",
            &value.storage_device_identity_sha256,
        ),
        (
            "observation.runtime_identity_sha256",
            &value.runtime_identity_sha256,
        ),
    ] {
        validate_hash(field, hash)?;
    }
    if value.logical_cpu_count == 0
        || value.ram_bytes == 0
        || value.volume_total_bytes == 0
        || value.allocation_unit_bytes == 0
        || !value.allocation_unit_bytes.is_power_of_two()
        || value.allocation_unit_bytes > MAX_ALLOCATION_UNIT_BYTES
        || value.available_bytes > value.volume_total_bytes
    {
        return invalid(
            "observation.machine",
            "CPU, RAM, volume, allocation unit, and available bytes are inconsistent",
        );
    }
    validate_roots_observation(&value.roots)?;
    validate_clock_observation(&value.clock)?;
    require_conservative_claims("observation.claims", value.claims)
}

fn validate_roots_observation(
    values: &[Rt0ReferenceRootObservation],
) -> Result<(), Rt0ReferenceHostError> {
    if values.len() != RT0_REFERENCE_STORAGE_ROOTS.len() {
        return invalid("observation.roots", "exactly four roots are required");
    }
    for (index, (value, expected)) in values.iter().zip(RT0_REFERENCE_STORAGE_ROOTS).enumerate() {
        if value.root != expected {
            return invalid(
                format!("observation.roots[{index}].root"),
                "roots must be raw, ledger, output, retention in that order",
            );
        }
        for (suffix, hash) in [
            ("root_identity_sha256", &value.root_identity_sha256),
            ("acl_descriptor_sha256", &value.acl_descriptor_sha256),
            (
                "acl_owner_identity_sha256",
                &value.acl_owner_identity_sha256,
            ),
        ] {
            validate_hash(&format!("observation.roots[{index}].{suffix}"), hash)?;
        }
    }
    Ok(())
}

fn validate_clock_observation(
    value: &Rt0ReferenceClockObservation,
) -> Result<(), Rt0ReferenceHostError> {
    validate_text("observation.clock.utc_source", &value.utc_source)?;
    validate_text(
        "observation.clock.monotonic_source",
        &value.monotonic_source,
    )?;
    match value.status {
        Rt0ClockMonitorStatus::Synchronized => {
            if value.offset_micros.is_none()
                || value.uncertainty_micros.is_none()
                || value.last_success_age_millis.is_none()
            {
                return invalid(
                    "observation.clock",
                    "a synchronized observation requires offset, uncertainty, and last-success age",
                );
            }
            if value.offset_micros == Some(i64::MIN) {
                return invalid(
                    "observation.clock.offset_micros",
                    "i64::MIN cannot be represented as an absolute offset",
                );
            }
        }
        Rt0ClockMonitorStatus::Unsynchronized | Rt0ClockMonitorStatus::Unavailable => {
            if value.offset_micros.is_some()
                || value.uncertainty_micros.is_some()
                || value.last_success_age_millis.is_some()
            {
                return invalid(
                    "observation.clock",
                    "unavailable or unsynchronized observations cannot reuse stale numeric facts",
                );
            }
        }
    }
    Ok(())
}

fn assess_point(
    profile: &Rt0ReferenceHostProfile,
    clock_profile: &Rt0ReferenceClockProfile,
    observation: &Rt0ReferenceHostObservation,
    reasons: &mut BTreeSet<Rt0ReferenceHostNoGoReason>,
) {
    if observation.probe_failure.is_some() {
        reasons.insert(Rt0ReferenceHostNoGoReason::ProbeFailure);
    }
    if observation.probe_implementation_sha256 != profile.probe_implementation_sha256
        || observation.probe_implementation_sha256 != clock_profile.probe_implementation_sha256
        || observation.operating_system != profile.operating_system
        || observation.architecture != profile.architecture
        || observation.runtime_identity_sha256 != profile.runtime_identity_sha256
        || observation.logical_cpu_count != profile.logical_cpu_count
        || observation.ram_bytes != profile.ram_bytes
    {
        reasons.insert(Rt0ReferenceHostNoGoReason::HostIdentityDrift);
    }
    if observation.filesystem != profile.filesystem
        || observation.mount_options_sha256 != profile.mount_options_sha256
        || observation.storage_device_identity_sha256 != profile.storage_device_identity_sha256
        || observation.volume_total_bytes != profile.volume_total_bytes
        || observation.allocation_unit_bytes != profile.allocation_unit_bytes
        || observation
            .roots
            .iter()
            .zip(&profile.roots)
            .any(|(observed, expected)| {
                observed.root != expected.root
                    || observed.root_identity_sha256 != expected.root_identity_sha256
            })
    {
        reasons.insert(Rt0ReferenceHostNoGoReason::StorageIdentityDrift);
    }
    if observation
        .roots
        .iter()
        .zip(&profile.roots)
        .any(|(observed, expected)| {
            observed.acl_descriptor_sha256 != expected.acl_descriptor_sha256
                || observed.acl_owner_identity_sha256 != expected.acl_owner_identity_sha256
                || observed.inheritance_protected != expected.inheritance_protected
                || observed.least_privilege_verified != expected.least_privilege_verified
                || observed.required_access_verified != expected.required_access_verified
                || observed.authorized_readers_verified != expected.authorized_readers_verified
                || observed.unexpected_read_principal_count
                    != expected.unexpected_read_principal_count
                || observed.unexpected_write_principal_count
                    != expected.unexpected_write_principal_count
        })
    {
        reasons.insert(Rt0ReferenceHostNoGoReason::AclDrift);
    }
    let filesystem_safe = profile.local_fixed_storage
        && profile.root_paths_are_non_repository
        && profile.root_paths_are_non_sync
        && profile.root_paths_are_pairwise_distinct
        && profile.reparse_points_absent
        && profile.directory_sync_supported
        && profile.hard_link_count_supported
        && profile.no_clobber_supported
        && profile.backup_disabled
        && profile.indexing_disabled
        && observation.local_fixed_storage
        && observation.root_paths_are_non_repository
        && observation.root_paths_are_non_sync
        && observation.root_paths_are_pairwise_distinct
        && observation.reparse_points_absent
        && observation.directory_sync_supported
        && observation.hard_link_count_supported
        && observation.no_clobber_supported
        && observation.backup_disabled
        && observation.indexing_disabled
        && observation.filesystem_quiescent;
    if !filesystem_safe {
        reasons.insert(Rt0ReferenceHostNoGoReason::UnsafeFilesystem);
    }
    let acl_safe = profile.roots.iter().all(root_profile_safe)
        && observation.roots.iter().all(root_observation_safe);
    if !acl_safe {
        reasons.insert(Rt0ReferenceHostNoGoReason::UnsafeAcl);
    }
    if observation.available_bytes < profile.required_available_bytes {
        reasons.insert(Rt0ReferenceHostNoGoReason::CapacityBelowRequired);
    }
    if observation.clock.utc_source != clock_profile.utc_source
        || observation.clock.monotonic_source != clock_profile.monotonic_source
    {
        reasons.insert(Rt0ReferenceHostNoGoReason::ClockSourceDrift);
    }
    match observation.clock.status {
        Rt0ClockMonitorStatus::Unavailable => {
            reasons.insert(Rt0ReferenceHostNoGoReason::ClockMonitorUnavailable);
        }
        Rt0ClockMonitorStatus::Unsynchronized => {
            reasons.insert(Rt0ReferenceHostNoGoReason::ClockUnsynchronized);
        }
        Rt0ClockMonitorStatus::Synchronized => {
            if let Some(offset) = observation.clock.offset_micros {
                let absolute = offset.unsigned_abs();
                if absolute > clock_profile.degraded_offset_max_micros {
                    reasons.insert(Rt0ReferenceHostNoGoReason::ClockOffsetInvalid);
                } else if absolute > clock_profile.valid_offset_max_micros {
                    reasons.insert(Rt0ReferenceHostNoGoReason::ClockOffsetDegraded);
                }
                if absolute >= clock_profile.stop_offset_micros {
                    reasons.insert(Rt0ReferenceHostNoGoReason::ClockOffsetInvalid);
                }
            }
            if observation
                .clock
                .uncertainty_micros
                .is_some_and(|value| value > clock_profile.uncertainty_max_micros)
            {
                reasons.insert(Rt0ReferenceHostNoGoReason::ClockUncertaintyInvalid);
            }
            if observation
                .clock
                .last_success_age_millis
                .is_some_and(|value| value > clock_profile.holdover_max_millis)
            {
                reasons.insert(Rt0ReferenceHostNoGoReason::ClockHoldoverExpired);
            }
        }
    }
    if observation.clock.sleep_resume_observed {
        reasons.insert(Rt0ReferenceHostNoGoReason::SleepResumeObserved);
    }
}

fn assess_transition(
    previous: &Rt0ReferenceHostObservation,
    current: &Rt0ReferenceHostObservation,
    clock_profile: &Rt0ReferenceClockProfile,
    reasons: &mut BTreeSet<Rt0ReferenceHostNoGoReason>,
) -> Result<(), Rt0ReferenceHostError> {
    if current.sequence != previous.sequence.saturating_add(1) {
        reasons.insert(Rt0ReferenceHostNoGoReason::ObservationSequenceGap);
    }
    if current.observed_utc_unix_nanos <= previous.observed_utc_unix_nanos
        || current.observed_monotonic_nanos <= previous.observed_monotonic_nanos
    {
        reasons.insert(Rt0ReferenceHostNoGoReason::ClockRegression);
        return Ok(());
    }
    let utc_delta =
        i128::from(current.observed_utc_unix_nanos) - i128::from(previous.observed_utc_unix_nanos);
    let monotonic_delta = i128::from(current.observed_monotonic_nanos)
        - i128::from(previous.observed_monotonic_nanos);
    let observation_gap_nanos = clock_profile
        .maximum_observation_gap_millis
        .checked_mul(1_000_000)
        .ok_or_else(|| {
            field_error(
                "clock_profile.maximum_observation_gap_millis",
                "nanosecond conversion overflow",
            )
        })?;
    if monotonic_delta > i128::from(observation_gap_nanos) {
        reasons.insert(Rt0ReferenceHostNoGoReason::ObservationIntervalExceeded);
    }
    let delta_difference = (utc_delta - monotonic_delta).unsigned_abs();
    let maximum_difference_nanos = u128::from(clock_profile.maximum_cross_domain_delta_micros)
        .checked_mul(1_000)
        .ok_or_else(|| {
            field_error(
                "clock_profile.maximum_cross_domain_delta_micros",
                "nanosecond conversion overflow",
            )
        })?;
    if delta_difference > maximum_difference_nanos {
        reasons.insert(Rt0ReferenceHostNoGoReason::CrossDomainDiscontinuity);
    }
    if current.clock.sleep_resume_generation != previous.clock.sleep_resume_generation {
        reasons.insert(Rt0ReferenceHostNoGoReason::SleepResumeObserved);
    }
    Ok(())
}

fn root_profile_safe(value: &Rt0ReferenceRootProfile) -> bool {
    value.inheritance_protected
        && value.least_privilege_verified
        && value.required_access_verified
        && value.authorized_readers_verified
        && value.unexpected_read_principal_count == 0
        && value.unexpected_write_principal_count == 0
}

fn root_observation_safe(value: &Rt0ReferenceRootObservation) -> bool {
    value.inheritance_protected
        && value.least_privilege_verified
        && value.required_access_verified
        && value.authorized_readers_verified
        && value.unexpected_read_principal_count == 0
        && value.unexpected_write_principal_count == 0
}

fn require_conservative_claims(
    field: &str,
    claims: Rt0ClaimLimits,
) -> Result<(), Rt0ReferenceHostError> {
    if claims != Rt0ClaimLimits::conservative() {
        return invalid(field, "all RT0 claim limits must remain conservative");
    }
    Ok(())
}

fn parse_canonical<T: DeserializeOwned + Serialize>(
    bytes: &[u8],
    artifact: &'static str,
) -> Result<T, Rt0ReferenceHostError> {
    parse_canonical_with_limit(bytes, artifact, MAX_RT0_REFERENCE_HOST_ARTIFACT_BYTES)
}

fn parse_canonical_with_limit<T: DeserializeOwned + Serialize>(
    bytes: &[u8],
    artifact: &'static str,
    maximum: usize,
) -> Result<T, Rt0ReferenceHostError> {
    if bytes.is_empty() {
        return Err(Rt0ReferenceHostError::Empty { artifact });
    }
    if bytes.len() > maximum {
        return Err(Rt0ReferenceHostError::TooLarge {
            artifact,
            observed: bytes.len(),
            maximum,
        });
    }
    let value = serde_json::from_slice(bytes)
        .map_err(|source| Rt0ReferenceHostError::Json { artifact, source })?;
    let canonical = canonical_json(&value, artifact)?;
    if canonical != bytes {
        return Err(Rt0ReferenceHostError::NonCanonical { artifact });
    }
    Ok(value)
}

fn canonical_json<T: Serialize>(
    value: &T,
    artifact: &'static str,
) -> Result<Vec<u8>, Rt0ReferenceHostError> {
    serde_json::to_vec(value).map_err(|source| Rt0ReferenceHostError::Json { artifact, source })
}

fn sha256(bytes: &[u8]) -> ContentHash {
    ContentHash::from_bytes(Sha256::digest(bytes).into())
}

fn canonical_hash(field: &str, value: &str) -> Result<String, Rt0ReferenceHostError> {
    let canonical = ContentHash::from_hex(value)
        .map_err(|error| field_error(field, error.to_string()))?
        .to_hex();
    if canonical != value {
        return invalid(field, "hash is not canonical lower-case hexadecimal");
    }
    Ok(canonical)
}

fn validate_hash(field: &str, value: &str) -> Result<(), Rt0ReferenceHostError> {
    canonical_hash(field, value).map(|_| ())
}

fn validate_lower_hex(
    field: &str,
    value: &str,
    exact_bytes: usize,
) -> Result<(), Rt0ReferenceHostError> {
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

fn validate_identifier(field: &str, value: &str) -> Result<(), Rt0ReferenceHostError> {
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

fn validate_text(field: &str, value: &str) -> Result<(), Rt0ReferenceHostError> {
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

fn validate_utc(field: &str, value: i64) -> Result<(), Rt0ReferenceHostError> {
    UtcTimestamp::from_unix_nanos(value)
        .map(|_| ())
        .map_err(|error| field_error(field, error.to_string()))
}

fn require_exact(field: &str, expected: &str, observed: &str) -> Result<(), Rt0ReferenceHostError> {
    if expected != observed {
        return invalid(field, format!("expected `{expected}`"));
    }
    Ok(())
}

fn field_error(field: impl Into<String>, reason: impl Into<String>) -> Rt0ReferenceHostError {
    Rt0ReferenceHostError::InvalidField {
        field: field.into(),
        reason: reason.into(),
    }
}

fn invalid<T>(
    field: impl Into<String>,
    reason: impl Into<String>,
) -> Result<T, Rt0ReferenceHostError> {
    Err(field_error(field, reason))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FREEZE: i64 = 1_800_000_000_000_000_000;

    fn hash(value: char) -> String {
        std::iter::repeat_n(value, 64).collect()
    }

    fn roots() -> Vec<Rt0ReferenceRootProfile> {
        RT0_REFERENCE_STORAGE_ROOTS
            .into_iter()
            .enumerate()
            .map(|(index, root)| {
                let digit =
                    char::from_digit(u32::try_from(index + 1).unwrap_or(1), 16).unwrap_or('1');
                Rt0ReferenceRootProfile {
                    root,
                    root_identity_sha256: hash(digit),
                    acl_descriptor_sha256: hash(char::from(
                        b'a' + u8::try_from(index).unwrap_or(0),
                    )),
                    acl_owner_identity_sha256: hash(char::from(
                        b'5' + u8::try_from(index).unwrap_or(0),
                    )),
                    inheritance_protected: true,
                    least_privilege_verified: true,
                    required_access_verified: true,
                    authorized_readers_verified: true,
                    unexpected_read_principal_count: 0,
                    unexpected_write_principal_count: 0,
                }
            })
            .collect()
    }

    fn host_profile_record() -> Rt0ReferenceHostProfile {
        Rt0ReferenceHostProfile {
            schema_version: RT0_REFERENCE_HOST_PROFILE_SCHEMA.to_owned(),
            profile_id: "rt0-reference-host-0001".to_owned(),
            frozen_utc_unix_nanos: FREEZE,
            probe_implementation_sha256: hash('9'),
            operating_system: "windows-11-24h2".to_owned(),
            architecture: "x86_64".to_owned(),
            filesystem: "ntfs".to_owned(),
            mount_options_sha256: hash('8'),
            storage_device_identity_sha256: hash('7'),
            runtime_role_id: RT0_REFERENCE_HOST_ROLE_IDS[0].to_owned(),
            runtime_identity_sha256: hash('6'),
            logical_cpu_count: 8,
            ram_bytes: 16 * 1024 * 1024 * 1024,
            volume_total_bytes: 512 * 1024 * 1024 * 1024,
            allocation_unit_bytes: 4_096,
            roots: roots(),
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
            root_paths_are_non_sync: true,
            root_paths_are_pairwise_distinct: true,
            reparse_points_absent: true,
            directory_sync_supported: true,
            hard_link_count_supported: true,
            no_clobber_supported: true,
            backup_disabled: true,
            indexing_disabled: true,
            claims: Rt0ClaimLimits::conservative(),
        }
    }

    fn clock_profile_record() -> Rt0ReferenceClockProfile {
        Rt0ReferenceClockProfile {
            schema_version: RT0_REFERENCE_CLOCK_PROFILE_SCHEMA.to_owned(),
            profile_id: "rt0-reference-clock-0001".to_owned(),
            frozen_utc_unix_nanos: FREEZE,
            probe_implementation_sha256: hash('9'),
            utc_source: "windows-time-service".to_owned(),
            monotonic_source: "query-performance-counter".to_owned(),
            monitor_backend: "w32time-local-status".to_owned(),
            valid_offset_max_micros: 1_000,
            degraded_offset_max_micros: 10_000,
            stop_offset_micros: 100_000,
            uncertainty_max_micros: 5_000,
            monitor_interval_millis: 1_000,
            holdover_max_millis: 10_000,
            maximum_observation_gap_millis: 2_000,
            maximum_cross_domain_delta_micros: 100,
            stop_on_monitor_loss: true,
            stop_on_sleep_resume: true,
            claims: Rt0ClaimLimits::conservative(),
        }
    }

    fn observation(
        sequence: u64,
        host: &ValidatedRt0ReferenceHostProfile,
        clock: &ValidatedRt0ReferenceClockProfile,
    ) -> Rt0ReferenceHostObservation {
        let profile = host.record();
        Rt0ReferenceHostObservation {
            schema_version: RT0_REFERENCE_HOST_OBSERVATION_SCHEMA.to_owned(),
            observation_id: format!("rt0-reference-observation-{sequence:04}"),
            host_profile_sha256: host.canonical_sha256().to_hex(),
            clock_profile_sha256: clock.canonical_sha256().to_hex(),
            probe_implementation_sha256: profile.probe_implementation_sha256.clone(),
            probe_evidence_sha256: hash('f'),
            sequence,
            observed_utc_unix_nanos: FREEZE + i64::try_from(sequence).unwrap_or(0) * 1_000_000_000,
            observed_monotonic_nanos: sequence * 1_000_000_000,
            operating_system: profile.operating_system.clone(),
            architecture: profile.architecture.clone(),
            filesystem: profile.filesystem.clone(),
            mount_options_sha256: profile.mount_options_sha256.clone(),
            storage_device_identity_sha256: profile.storage_device_identity_sha256.clone(),
            runtime_identity_sha256: profile.runtime_identity_sha256.clone(),
            logical_cpu_count: profile.logical_cpu_count,
            ram_bytes: profile.ram_bytes,
            volume_total_bytes: profile.volume_total_bytes,
            allocation_unit_bytes: profile.allocation_unit_bytes,
            available_bytes: profile.required_available_bytes,
            roots: profile
                .roots
                .iter()
                .map(|value| Rt0ReferenceRootObservation {
                    root: value.root,
                    root_identity_sha256: value.root_identity_sha256.clone(),
                    acl_descriptor_sha256: value.acl_descriptor_sha256.clone(),
                    acl_owner_identity_sha256: value.acl_owner_identity_sha256.clone(),
                    inheritance_protected: value.inheritance_protected,
                    least_privilege_verified: value.least_privilege_verified,
                    required_access_verified: value.required_access_verified,
                    authorized_readers_verified: value.authorized_readers_verified,
                    unexpected_read_principal_count: value.unexpected_read_principal_count,
                    unexpected_write_principal_count: value.unexpected_write_principal_count,
                })
                .collect(),
            local_fixed_storage: true,
            root_paths_are_non_repository: true,
            root_paths_are_non_sync: true,
            root_paths_are_pairwise_distinct: true,
            reparse_points_absent: true,
            directory_sync_supported: true,
            hard_link_count_supported: true,
            no_clobber_supported: true,
            backup_disabled: true,
            indexing_disabled: true,
            filesystem_quiescent: true,
            probe_failure: None,
            clock: Rt0ReferenceClockObservation {
                status: Rt0ClockMonitorStatus::Synchronized,
                utc_source: clock.record().utc_source.clone(),
                monotonic_source: clock.record().monotonic_source.clone(),
                offset_micros: Some(10),
                uncertainty_micros: Some(20),
                last_success_age_millis: Some(100),
                sleep_resume_generation: 1,
                sleep_resume_observed: false,
            },
            claims: Rt0ClaimLimits::conservative(),
        }
    }

    fn profiles() -> Result<
        (
            ValidatedRt0ReferenceHostProfile,
            ValidatedRt0ReferenceClockProfile,
        ),
        Rt0ReferenceHostError,
    > {
        Ok((
            prepare_rt0_reference_host_profile(host_profile_record())?,
            prepare_rt0_reference_clock_profile(clock_profile_record())?,
        ))
    }

    fn probe_result_record() -> Result<Rt0ReferenceHostProbeResult, Rt0ReferenceHostError> {
        let run_id = "rt0-reference-probe-0001";
        let mut host_record = host_profile_record();
        host_record.profile_id = format!("{run_id}-host");
        host_record.frozen_utc_unix_nanos = FREEZE + 1_000_000_000;
        let mut clock_record = clock_profile_record();
        clock_record.profile_id = format!("{run_id}-clock");
        let host = prepare_rt0_reference_host_profile(host_record)?;
        let clock = prepare_rt0_reference_clock_profile(clock_record)?;
        let mut first_record = observation(1, &host, &clock);
        first_record.observation_id = format!("{run_id}-observation-1");
        let first = prepare_rt0_reference_host_observation(first_record, &host, &clock)?;
        let mut second_record = observation(2, &host, &clock);
        second_record.observation_id = format!("{run_id}-observation-2");
        let second = prepare_rt0_reference_host_observation(second_record, &host, &clock)?;
        let assessment =
            assess_rt0_reference_host(&host, &clock, &[first.clone(), second.clone()])?;
        Ok(Rt0ReferenceHostProbeResult {
            schema_version: RT0_REFERENCE_HOST_PROBE_RESULT_SCHEMA.to_owned(),
            run_id: run_id.to_owned(),
            source_commit: "a".repeat(40),
            source_tree: "2".repeat(40),
            executable_sha256: hash('9'),
            script_sha256: hash('a'),
            started_utc_unix_nanos: FREEZE,
            ended_utc_unix_nanos: second.record().observed_utc_unix_nanos,
            private_evidence_sha256: hash('b'),
            private_evidence_bytes: 1_024,
            private_evidence_retained_outside_repository: true,
            host_profile_sha256: host.canonical_sha256().to_hex(),
            clock_profile_sha256: clock.canonical_sha256().to_hex(),
            observation_sha256: vec![
                first.canonical_sha256().to_hex(),
                second.canonical_sha256().to_hex(),
            ],
            host_profile: host.record().clone(),
            clock_profile: clock.record().clone(),
            observations: vec![first.record().clone(), second.record().clone()],
            assessment,
            disposition: Rt0ReferenceHostProbeDisposition::CompleteReady,
            reference_host_boundary_prepared: true,
            provider_contacted: false,
            actual_reference_host_qualified: false,
            claims: Rt0ClaimLimits::conservative(),
        })
    }

    #[test]
    fn canonical_profiles_and_observation_round_trip() -> Result<(), Box<dyn std::error::Error>> {
        let (host, clock) = profiles()?;
        assert_eq!(
            verify_rt0_reference_host_profile_bytes(host.canonical_bytes())?,
            host
        );
        assert_eq!(
            verify_rt0_reference_clock_profile_bytes(clock.canonical_bytes())?,
            clock
        );
        let observed =
            prepare_rt0_reference_host_observation(observation(1, &host, &clock), &host, &clock)?;
        assert_eq!(
            verify_rt0_reference_host_observation_bytes(observed.canonical_bytes(), &host, &clock,)?,
            observed
        );
        Ok(())
    }

    #[test]
    fn readers_reject_noncanonical_unknown_and_overbound_bytes()
    -> Result<(), Box<dyn std::error::Error>> {
        let host = prepare_rt0_reference_host_profile(host_profile_record())?;
        let mut noncanonical = host.canonical_bytes().to_vec();
        noncanonical.push(b'\n');
        assert!(matches!(
            verify_rt0_reference_host_profile_bytes(&noncanonical),
            Err(Rt0ReferenceHostError::NonCanonical { .. })
        ));
        let unknown = br#"{"schema_version":"eew.rt0-reference-host-profile/1","unknown":true}"#;
        assert!(matches!(
            verify_rt0_reference_host_profile_bytes(unknown),
            Err(Rt0ReferenceHostError::Json { .. })
        ));
        let overbound = vec![b' '; MAX_RT0_REFERENCE_HOST_ARTIFACT_BYTES + 1];
        assert!(matches!(
            verify_rt0_reference_host_profile_bytes(&overbound),
            Err(Rt0ReferenceHostError::TooLarge { .. })
        ));
        Ok(())
    }

    #[test]
    fn canonical_probe_result_round_trips_through_the_shared_reader()
    -> Result<(), Box<dyn std::error::Error>> {
        let result = prepare_rt0_reference_host_probe_result(probe_result_record()?)?;
        assert_eq!(
            verify_rt0_reference_host_probe_result_bytes(result.canonical_bytes())?,
            result
        );
        assert_eq!(
            result.record().disposition,
            Rt0ReferenceHostProbeDisposition::CompleteReady
        );
        assert!(result.record().reference_host_boundary_prepared);
        assert!(!result.record().provider_contacted);
        assert!(!result.record().actual_reference_host_qualified);
        Ok(())
    }

    #[test]
    fn probe_result_reader_rejects_tamper_aliases_and_overbound_bytes()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut tampered = probe_result_record()?;
        tampered.observations[1].available_bytes -= 1;
        assert!(
            verify_rt0_reference_host_probe_result_bytes(&serde_json::to_vec(&tampered)?).is_err()
        );

        let mut aliased = probe_result_record()?;
        aliased.source_commit.make_ascii_uppercase();
        assert!(prepare_rt0_reference_host_probe_result(aliased).is_err());

        let mut overclaimed = probe_result_record()?;
        overclaimed.actual_reference_host_qualified = true;
        assert!(prepare_rt0_reference_host_probe_result(overclaimed).is_err());

        let overbound = vec![b' '; MAX_RT0_REFERENCE_HOST_PROBE_RESULT_BYTES + 1];
        assert!(matches!(
            verify_rt0_reference_host_probe_result_bytes(&overbound),
            Err(Rt0ReferenceHostError::TooLarge { .. })
        ));
        Ok(())
    }

    #[test]
    fn profile_rejects_alias_and_bad_capacity_arithmetic() {
        let mut alias = host_profile_record();
        alias.roots[1].root_identity_sha256 = alias.roots[0].root_identity_sha256.clone();
        assert!(prepare_rt0_reference_host_profile(alias).is_err());

        let mut capacity = host_profile_record();
        capacity.stop_free_bytes -= 1;
        assert!(prepare_rt0_reference_host_profile(capacity).is_err());
    }

    #[test]
    fn observation_cannot_predate_its_profiles() -> Result<(), Box<dyn std::error::Error>> {
        let (host, clock) = profiles()?;
        let mut value = observation(1, &host, &clock);
        value.observed_utc_unix_nanos = FREEZE - 1;
        assert!(prepare_rt0_reference_host_observation(value, &host, &clock).is_err());
        Ok(())
    }

    #[test]
    fn two_exact_observations_produce_only_a_precontact_ready_token()
    -> Result<(), Box<dyn std::error::Error>> {
        let (host, clock) = profiles()?;
        let first =
            prepare_rt0_reference_host_observation(observation(1, &host, &clock), &host, &clock)?;
        let second =
            prepare_rt0_reference_host_observation(observation(2, &host, &clock), &host, &clock)?;
        let prepared = prepare_rt0_reference_host_boundary(host, clock, vec![first, second])?;
        assert_eq!(
            prepared.assessment().verdict,
            Rt0ReferenceHostVerdict::Ready
        );
        assert!(!prepared.provider_contacted());
        assert_eq!(prepared.assessment().observation_count, 2);
        Ok(())
    }

    #[test]
    fn capacity_acl_and_filesystem_failures_are_preserved_as_no_go()
    -> Result<(), Box<dyn std::error::Error>> {
        let (host, clock) = profiles()?;
        let first =
            prepare_rt0_reference_host_observation(observation(1, &host, &clock), &host, &clock)?;
        let mut second_record = observation(2, &host, &clock);
        second_record.available_bytes = host.record().required_available_bytes - 1;
        second_record.roots[0].least_privilege_verified = false;
        second_record.directory_sync_supported = false;
        let second = prepare_rt0_reference_host_observation(second_record, &host, &clock)?;
        let assessment = assess_rt0_reference_host(&host, &clock, &[first, second])?;
        assert_eq!(assessment.verdict, Rt0ReferenceHostVerdict::NoGo);
        for reason in [
            Rt0ReferenceHostNoGoReason::AclDrift,
            Rt0ReferenceHostNoGoReason::UnsafeAcl,
            Rt0ReferenceHostNoGoReason::UnsafeFilesystem,
            Rt0ReferenceHostNoGoReason::CapacityBelowRequired,
        ] {
            assert!(assessment.reasons.contains(&reason));
        }
        Ok(())
    }

    #[test]
    fn monitor_loss_and_stale_numeric_reuse_are_distinct() -> Result<(), Box<dyn std::error::Error>>
    {
        let (host, clock) = profiles()?;
        let mut unavailable = observation(1, &host, &clock);
        unavailable.clock.status = Rt0ClockMonitorStatus::Unavailable;
        unavailable.clock.offset_micros = None;
        unavailable.clock.uncertainty_micros = None;
        unavailable.clock.last_success_age_millis = None;
        let first = prepare_rt0_reference_host_observation(unavailable, &host, &clock)?;
        let second =
            prepare_rt0_reference_host_observation(observation(2, &host, &clock), &host, &clock)?;
        let assessment = assess_rt0_reference_host(&host, &clock, &[first, second])?;
        assert!(
            assessment
                .reasons
                .contains(&Rt0ReferenceHostNoGoReason::ClockMonitorUnavailable)
        );

        let mut stale = observation(1, &host, &clock);
        stale.clock.status = Rt0ClockMonitorStatus::Unavailable;
        assert!(prepare_rt0_reference_host_observation(stale, &host, &clock).is_err());
        Ok(())
    }

    #[test]
    fn degraded_invalid_and_uncertain_clock_slices_fail_closed()
    -> Result<(), Box<dyn std::error::Error>> {
        let (host, clock) = profiles()?;
        let first =
            prepare_rt0_reference_host_observation(observation(1, &host, &clock), &host, &clock)?;
        let mut degraded_record = observation(2, &host, &clock);
        degraded_record.clock.offset_micros =
            Some(i64::try_from(clock.record().valid_offset_max_micros + 1).unwrap_or(i64::MAX));
        degraded_record.clock.uncertainty_micros = Some(clock.record().uncertainty_max_micros + 1);
        let degraded = prepare_rt0_reference_host_observation(degraded_record, &host, &clock)?;
        let assessment = assess_rt0_reference_host(&host, &clock, &[first, degraded])?;
        assert!(
            assessment
                .reasons
                .contains(&Rt0ReferenceHostNoGoReason::ClockOffsetDegraded)
        );
        assert!(
            assessment
                .reasons
                .contains(&Rt0ReferenceHostNoGoReason::ClockUncertaintyInvalid)
        );
        Ok(())
    }

    #[test]
    fn sequence_sleep_and_cross_domain_discontinuity_fail_closed()
    -> Result<(), Box<dyn std::error::Error>> {
        let (host, clock) = profiles()?;
        let first =
            prepare_rt0_reference_host_observation(observation(1, &host, &clock), &host, &clock)?;
        let mut second_record = observation(3, &host, &clock);
        second_record.observed_utc_unix_nanos += 1_000_000;
        second_record.clock.sleep_resume_generation = 2;
        let second = prepare_rt0_reference_host_observation(second_record, &host, &clock)?;
        let assessment = assess_rt0_reference_host(&host, &clock, &[first, second])?;
        for reason in [
            Rt0ReferenceHostNoGoReason::ObservationSequenceGap,
            Rt0ReferenceHostNoGoReason::CrossDomainDiscontinuity,
            Rt0ReferenceHostNoGoReason::SleepResumeObserved,
        ] {
            assert!(assessment.reasons.contains(&reason));
        }
        Ok(())
    }

    #[test]
    fn static_host_and_acl_drift_are_not_reinterpreted() -> Result<(), Box<dyn std::error::Error>> {
        let (host, clock) = profiles()?;
        let first =
            prepare_rt0_reference_host_observation(observation(1, &host, &clock), &host, &clock)?;
        let mut second_record = observation(2, &host, &clock);
        second_record.runtime_identity_sha256 = hash('0');
        second_record.roots[0].acl_descriptor_sha256 = hash('1');
        let second = prepare_rt0_reference_host_observation(second_record, &host, &clock)?;
        let assessment = assess_rt0_reference_host(&host, &clock, &[first, second])?;
        assert!(
            assessment
                .reasons
                .contains(&Rt0ReferenceHostNoGoReason::HostIdentityDrift)
        );
        assert!(
            assessment
                .reasons
                .contains(&Rt0ReferenceHostNoGoReason::AclDrift)
        );
        Ok(())
    }
}
