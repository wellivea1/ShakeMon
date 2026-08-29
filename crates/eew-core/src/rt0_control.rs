//! Activation-bound RT0 control artifacts.
//!
//! This module is deliberately pre-contact. It validates immutable control,
//! result, revocation, and retention evidence but cannot construct a provider
//! transport or delete a capture object.

use std::{
    collections::BTreeSet,
    path::{Component, Path},
    sync::Arc,
};

use eew_capture::{
    CAPTURE_CHUNK_SCHEMA_V2, CAPTURE_COMPRESSION_PROFILE_V2, CAPTURE_ENVELOPE_SCHEMA_V2,
    CAPTURE_MANIFEST_SCHEMA_V2, CAPTURE_READER_SCHEMA_V2, CaptureStorage, CaptureStorageIdentity,
};
use eew_domain::ContentHash;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::{
    ACQUISITION_APPLICATION_DIAGNOSTIC_SCHEMA, ActivationBackupRule,
    ActivationEncryptionDisposition, ActivationEvidenceReference, ActivationGate,
    ActivationReadinessLevel, ActivationReleaseStage, ActivationRetentionTier,
    ActivationSeedLinkProtocol, ActivationTransportSecurity, PreparedRt0ReferenceHostBoundary,
    Rt0ReferenceStorageRoot, ValidatedRawCaptureActivation,
};

/// Exact control-registration schema.
pub const RT0_CONTROL_REGISTRATION_SCHEMA: &str = "eew.rt0-control-registration/1";
/// Exact redacted result schema.
pub const RT0_RESULT_SCHEMA: &str = "eew.rt0-result/1";
/// Exact metrics schema carried by every result.
pub const RT0_METRICS_SCHEMA: &str = "eew.rt0-metrics/1";
/// Exact single-use revocation schema.
pub const RT0_REVOCATION_SCHEMA: &str = "eew.rt0-revocation/1";
/// Exact manual deletion-registration schema.
pub const RT0_DELETION_REGISTRATION_SCHEMA: &str = "eew.rt0-deletion-registration/1";
/// Exact create-new deletion-intent schema.
pub const RT0_DELETION_INTENT_SCHEMA: &str = "eew.rt0-deletion-intent/1";
/// Exact create-new final tombstone schema.
pub const RT0_RETENTION_TOMBSTONE_SCHEMA: &str = "eew.capture-retention-tombstone/1";
/// Exact versioned reader identity.
pub const RT0_CONTROL_READER_SCHEMA: &str = "eew.rt0-control-reader/1";
/// Exact immutable write/read-back receipt identity.
pub const RT0_CONTROL_RECEIPT_SCHEMA: &str = "eew.rt0-control-receipt/1";
/// Content-addressed successor-result suffix.
pub const RT0_RESULT_REVISION_FILE_SUFFIX: &str = ".rt0-result.json";
/// Content-addressed deletion-registration suffix.
pub const RT0_DELETION_REGISTRATION_FILE_SUFFIX: &str = ".rt0-deletion-registration.json";
/// Content-addressed deletion-intent suffix.
pub const RT0_DELETION_INTENT_FILE_SUFFIX: &str = ".rt0-deletion-intent.json";
/// Content-addressed final-tombstone suffix.
pub const RT0_RETENTION_TOMBSTONE_FILE_SUFFIX: &str = ".rt0-retention-tombstone.json";
/// Activation-facing capture-run-ledger family identity.
pub const RT0_CAPTURE_RUN_LEDGER_SCHEMA: &str = "eew.capture-run-ledger/2";
/// Activation-facing acquisition-exposure family identity.
pub const RT0_ACQUISITION_EXPOSURE_SCHEMA: &str = "eew.acquisition-exposure/1";

/// Maximum bytes admitted for any RT0 control artifact.
pub const MAX_RT0_CONTROL_ARTIFACT_BYTES: usize = 256 * 1024;
/// Maximum raw chunk/manifest objects named by a result or deletion attempt.
pub const MAX_RT0_RAW_OBJECTS: usize = 64;
/// Maximum evidence references retained by one result.
pub const MAX_RT0_RESULT_EVIDENCE_REFERENCES: usize = 64;

const MAX_IDENTIFIER_BYTES: usize = 128;
const MAX_TEXT_BYTES: usize = 512;
const MAX_FILE_NAME_BYTES: usize = 192;
const MAX_COMMAND_ARGUMENTS: usize = 64;
const POLICY_RUN_DURATION_MILLIS: u64 = 300_000;
const POLICY_RECORDS: u64 = 4_096;
const POLICY_ORIGINAL_BYTES: u64 = 64 * 1024 * 1024;
const POLICY_FINALIZED_BYTES: u64 = 96 * 1024 * 1024;
const POLICY_TEMPORARY_BYTES: u64 = 32 * 1024 * 1024;
const POLICY_FILE_COUNT: u64 = 64;
const POLICY_PAYLOAD_BYTES: u64 = 16 * 1024 * 1024;
const POLICY_IN_FLIGHT: u64 = 8;
const POLICY_QUEUE_CAPACITY: u64 = 8;
const POLICY_QUEUE_WAIT_MILLIS: u64 = 10;
const POLICY_SHUTDOWN_DRAIN_MILLIS: u64 = 30_000;
const POLICY_EXPOSURE_EVENTS: u64 = 65_536;
const POLICY_EXPOSURE_OBJECT_BYTES: u64 = 65_536;
const POLICY_RECONNECTS: u64 = 1;
const POLICY_CAPACITY_INTERVAL_MILLIS: u64 = 1_000;
const POLICY_STAGING_BYTES: u64 = 32 * 1024 * 1024;
const POLICY_WARNING_FREE_BYTES: u64 = 192 * 1024 * 1024;
const POLICY_STOP_FREE_BYTES: u64 = 96 * 1024 * 1024;
const POLICY_OPERATOR_RESERVE_BYTES: u64 = 64 * 1024 * 1024;
const POLICY_REQUIRED_AVAILABLE_BYTES: u64 = 192 * 1024 * 1024;
const POLICY_RETENTION_SECONDS: u64 = 86_400;
const POLICY_CONTROL_FREEZE_WINDOW_NANOS: i64 = 900_000_000_000;
const EXPECTED_PROVIDER: &str = "epos-france-direct";
const EXPECTED_REGION: &str = "metropolitan-france";
const EXPECTED_ENDPOINT: &str = "rtserve.resif.fr";
const EXPECTED_ENDPOINT_PORT: u16 = 18_000;
const EXPECTED_NETWORK: &str = "FR";
const EXPECTED_LICENSE: &str = "CC-BY-4.0";
const EXPECTED_DOI: &str = "10.15778/RESIF.FR";
const EXPECTED_ATTRIBUTION: &str =
    "Data source: EPOS-France FR network, DOI 10.15778/RESIF.FR, licensed CC BY 4.0.";

/// Exact ordered counter IDs required in every RT0 result.
pub const RT0_COUNTER_IDS: [&str; 27] = [
    "accepted_records",
    "accounting_failures",
    "alarms",
    "complete_frames",
    "connection_attempts",
    "duplicate_conflicting_records",
    "duplicate_identical_records",
    "excluded_complete_frames",
    "exposure_events",
    "finalized_files",
    "forwarded_records",
    "framing_or_identity_rejections",
    "gaps_or_discontinuities",
    "incomplete_objects",
    "lost_or_withheld_records",
    "manifest_or_readback_failures",
    "original_payload_bytes",
    "persisted_records",
    "reconnects",
    "recovery_required_outcomes",
    "rejected_records",
    "requested_streams",
    "resume_advances",
    "resume_resets_or_unavailable",
    "sessions",
    "temporary_peak_bytes",
    "verified_records",
];

/// Exact ordered scalar IDs and units required in every RT0 result.
pub const RT0_SCALAR_IDS: [(&str, Rt0MetricUnit); 6] = [
    (
        "actual_start_utc_unix_nanos",
        Rt0MetricUnit::UnixNanoseconds,
    ),
    ("actual_stop_utc_unix_nanos", Rt0MetricUnit::UnixNanoseconds),
    ("maximum_observed_queue_depth", Rt0MetricUnit::Records),
    ("minimum_observed_free_bytes", Rt0MetricUnit::Bytes),
    ("monotonic_run_duration_nanos", Rt0MetricUnit::Nanoseconds),
    ("raw_objects_remaining_at_report", Rt0MetricUnit::Objects),
];

/// Exact ordered duration-histogram IDs.
pub const RT0_DURATION_HISTOGRAM_IDS: [&str; 9] = [
    "clock_valid_holdover_interval_micros",
    "enqueue_wait_micros",
    "inter_arrival_micros",
    "local_frame_read_micros",
    "manifest_finalize_micros",
    "persistence_micros",
    "readback_verify_micros",
    "storage_sync_micros",
    "tee_resolution_micros",
];

/// Exact ordered byte-histogram IDs.
pub const RT0_BYTE_HISTOGRAM_IDS: [&str; 2] = ["compressed_chunk_bytes", "original_record_bytes"];

/// Exact inclusive duration buckets in microseconds.
pub const RT0_DURATION_HISTOGRAM_BOUNDS: [u64; 17] = [
    10, 25, 50, 100, 250, 500, 1_000, 2_500, 5_000, 10_000, 25_000, 50_000, 100_000, 250_000,
    500_000, 1_000_000, 5_000_000,
];

/// Exact inclusive byte buckets.
pub const RT0_BYTE_HISTOGRAM_BOUNDS: [u64; 14] = [
    64, 128, 256, 512, 1_024, 2_048, 4_096, 8_192, 16_384, 65_536, 262_144, 1_048_576, 4_194_304,
    16_777_216,
];

/// Exact ordered clock-state IDs.
pub const RT0_CLOCK_STATE_IDS: [&str; 5] = [
    "degraded",
    "invalid_stop",
    "monitor_lost_stop",
    "sleep_resume_stop",
    "valid",
];

/// Conservative claims copied into every RT0 control artifact.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rt0ClaimLimits {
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

impl Rt0ClaimLimits {
    /// Returns the only claim set accepted by RT0 control readers.
    #[must_use]
    pub const fn conservative() -> Self {
        Self {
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
        }
    }
}

/// Immutable supplement that fills the control-plane fields absent from the
/// released activation schema.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rt0ControlRegistration {
    pub schema_version: String,
    pub control_registration_id: String,
    pub activation_registration_id: String,
    pub activation_sha256: String,
    pub frozen_utc_unix_nanos: i64,
    pub rights_retention_policy: ActivationEvidenceReference,
    pub metrics_contract: ActivationEvidenceReference,
    pub logging_contract: ActivationEvidenceReference,
    pub incident_procedure: ActivationEvidenceReference,
    pub revocation_procedure: ActivationEvidenceReference,
    pub deletion_procedure: ActivationEvidenceReference,
    pub output_root_identity_sha256: String,
    pub retention_root_identity_sha256: String,
    pub result_schema: String,
    pub metrics_schema: String,
    pub revocation_schema: String,
    pub deletion_registration_schema: String,
    pub deletion_intent_schema: String,
    pub tombstone_schema: String,
    pub reader_schema: String,
    pub machine_result_file_name: String,
    pub human_result_file_name: String,
    pub revocation_file_name: String,
    pub result_revision_file_suffix: String,
    pub deletion_registration_file_suffix: String,
    pub deletion_intent_file_suffix: String,
    pub tombstone_file_suffix: String,
    pub maximum_artifact_bytes: u64,
    pub manual_deletion_required: bool,
    pub automatic_retry_permitted: bool,
    pub same_activation_reuse_permitted: bool,
    pub in_place_scope_change_permitted: bool,
    pub provider_construction_enabled: bool,
    pub claims: Rt0ClaimLimits,
}

/// Canonical, fully validated control registration and its exact hash.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidatedRt0ControlRegistration {
    record: Rt0ControlRegistration,
    canonical_bytes: Vec<u8>,
    canonical_sha256: ContentHash,
}

impl ValidatedRt0ControlRegistration {
    #[must_use]
    pub const fn record(&self) -> &Rt0ControlRegistration {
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

/// Exact runtime facts rechecked before a future live owner can consume an
/// activation. This value carries no contact authority by itself.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Rt0RuntimeBinding {
    pub source_commit: String,
    pub source_tree: String,
    pub cargo_lock_sha256: String,
    pub fuzz_cargo_lock_sha256: String,
    pub executable_name: String,
    pub executable_sha256: String,
    pub configuration_sha256: String,
    pub rust_toolchain: String,
    pub command_argv: Vec<String>,
    pub host_profile_sha256: String,
    pub clock_profile_sha256: String,
    pub capture_root_identity_sha256: String,
    pub ledger_root_identity_sha256: String,
    pub output_root_identity_sha256: String,
    pub retention_root_identity_sha256: String,
}

/// Pairwise-distinct opaque storage handles checked without exposing paths.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Rt0StorageRootIdentities {
    raw: CaptureStorageIdentity,
    ledger: CaptureStorageIdentity,
    output: CaptureStorageIdentity,
    retention: CaptureStorageIdentity,
}

impl Rt0StorageRootIdentities {
    pub fn new(
        raw: CaptureStorageIdentity,
        ledger: CaptureStorageIdentity,
        output: CaptureStorageIdentity,
        retention: CaptureStorageIdentity,
    ) -> Result<Self, Rt0ControlError> {
        let values = [raw, ledger, output, retention];
        for left in 0..values.len() {
            for right in (left + 1)..values.len() {
                if values[left] == values[right] {
                    return invalid(
                        "storage_roots",
                        "raw, ledger, output, and retention handles must be pairwise distinct",
                    );
                }
            }
        }
        Ok(Self {
            raw,
            ledger,
            output,
            retention,
        })
    }

    #[must_use]
    pub const fn raw(self) -> CaptureStorageIdentity {
        self.raw
    }

    #[must_use]
    pub const fn ledger(self) -> CaptureStorageIdentity {
        self.ledger
    }

    #[must_use]
    pub const fn output(self) -> CaptureStorageIdentity {
        self.output
    }

    #[must_use]
    pub const fn retention(self) -> CaptureStorageIdentity {
        self.retention
    }
}

/// Fully cross-checked pre-contact authority. It deliberately exposes no method
/// that constructs a provider transport or registered-live execution context.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreparedRt0PrecontactAuthority {
    activation: ValidatedRawCaptureActivation,
    control: ValidatedRt0ControlRegistration,
    runtime: Rt0RuntimeBinding,
    storage_roots: Rt0StorageRootIdentities,
    reference_host: PreparedRt0ReferenceHostBoundary,
}

impl PreparedRt0PrecontactAuthority {
    #[must_use]
    pub const fn activation(&self) -> &ValidatedRawCaptureActivation {
        &self.activation
    }

    #[must_use]
    pub const fn control(&self) -> &ValidatedRt0ControlRegistration {
        &self.control
    }

    #[must_use]
    pub const fn provider_contacted(&self) -> bool {
        false
    }

    #[must_use]
    pub const fn runtime(&self) -> &Rt0RuntimeBinding {
        &self.runtime
    }

    #[must_use]
    pub const fn storage_roots(&self) -> Rt0StorageRootIdentities {
        self.storage_roots
    }

    #[must_use]
    pub const fn reference_host(&self) -> &PreparedRt0ReferenceHostBoundary {
        &self.reference_host
    }
}

/// Validates and canonically encodes a raw control registration.
pub fn prepare_rt0_control_registration(
    record: Rt0ControlRegistration,
    activation: &ValidatedRawCaptureActivation,
) -> Result<ValidatedRt0ControlRegistration, Rt0ControlError> {
    let canonical_bytes = canonical_json(&record, "control registration")?;
    validate_control_registration(&record, activation)?;
    Ok(ValidatedRt0ControlRegistration {
        canonical_sha256: sha256(&canonical_bytes),
        canonical_bytes,
        record,
    })
}

/// Reads one untrusted canonical control registration against an exact
/// validated activation.
pub fn verify_rt0_control_registration_bytes(
    bytes: &[u8],
    activation: &ValidatedRawCaptureActivation,
) -> Result<ValidatedRt0ControlRegistration, Rt0ControlError> {
    let record: Rt0ControlRegistration = parse_canonical(bytes, "control registration")?;
    validate_control_registration(&record, activation)?;
    Ok(ValidatedRt0ControlRegistration {
        record,
        canonical_bytes: bytes.to_vec(),
        canonical_sha256: sha256(bytes),
    })
}

/// Cross-checks exact runtime and opaque storage identities without enabling
/// contact.
pub fn prepare_rt0_precontact_authority(
    activation: ValidatedRawCaptureActivation,
    control: ValidatedRt0ControlRegistration,
    runtime: Rt0RuntimeBinding,
    storage_roots: Rt0StorageRootIdentities,
    reference_host: PreparedRt0ReferenceHostBoundary,
) -> Result<PreparedRt0PrecontactAuthority, Rt0ControlError> {
    validate_control_registration(control.record(), &activation)?;
    validate_runtime_binding(&runtime, &activation, &control)?;
    validate_storage_root_bindings(storage_roots, &runtime)?;
    validate_reference_host_binding(
        &reference_host,
        &activation,
        &control,
        &runtime,
        storage_roots,
    )?;
    Ok(PreparedRt0PrecontactAuthority {
        activation,
        control,
        runtime,
        storage_roots,
        reference_host,
    })
}

fn validate_reference_host_binding(
    reference_host: &PreparedRt0ReferenceHostBoundary,
    activation: &ValidatedRawCaptureActivation,
    control: &ValidatedRt0ControlRegistration,
    runtime: &Rt0RuntimeBinding,
    storage_roots: Rt0StorageRootIdentities,
) -> Result<(), Rt0ControlError> {
    let activation_record = activation.record();
    let host_profile = reference_host.host_profile();
    let host = host_profile.record();
    let clock_profile = reference_host.clock_profile();
    let clock = clock_profile.record();
    let latest = reference_host.latest_observation().record();
    let host_hash = host_profile.canonical_sha256().to_hex();
    let clock_hash = clock_profile.canonical_sha256().to_hex();

    for (field, expected, observed) in [
        (
            "reference_host.host_profile_sha256",
            &activation_record.host.profile.sha256,
            &host_hash,
        ),
        (
            "reference_host.runtime_host_profile_sha256",
            &runtime.host_profile_sha256,
            &host_hash,
        ),
        (
            "reference_host.clock_profile_sha256",
            &activation_record.clock.profile.sha256,
            &clock_hash,
        ),
        (
            "reference_host.runtime_clock_profile_sha256",
            &runtime.clock_profile_sha256,
            &clock_hash,
        ),
        (
            "reference_host.operating_system",
            &activation_record.host.operating_system,
            &host.operating_system,
        ),
        (
            "reference_host.architecture",
            &activation_record.host.architecture,
            &host.architecture,
        ),
        (
            "reference_host.filesystem",
            &activation_record.host.filesystem,
            &host.filesystem,
        ),
        (
            "reference_host.mount_options_sha256",
            &activation_record.host.mount_options_sha256,
            &host.mount_options_sha256,
        ),
        (
            "reference_host.storage_device_identity_sha256",
            &activation_record.host.storage_device_identity_sha256,
            &host.storage_device_identity_sha256,
        ),
        (
            "reference_host.runtime_role_id",
            &activation_record.host.runtime_identity,
            &host.runtime_role_id,
        ),
        (
            "reference_host.utc_source",
            &activation_record.clock.utc_source,
            &clock.utc_source,
        ),
        (
            "reference_host.monotonic_source",
            &activation_record.clock.monotonic_source,
            &clock.monotonic_source,
        ),
    ] {
        require_exact(field, expected, observed)?;
    }

    for (field, expected, observed) in [
        (
            "reference_host.logical_cpu_count",
            activation_record.host.logical_cpu_count,
            host.logical_cpu_count,
        ),
        (
            "reference_host.ram_bytes",
            activation_record.host.ram_bytes,
            host.ram_bytes,
        ),
        (
            "reference_host.available_bytes",
            activation_record.host.available_bytes,
            latest.available_bytes,
        ),
        (
            "reference_host.maximum_finalized_bytes",
            activation_record.limits.maximum_finalized_bytes,
            host.maximum_finalized_bytes,
        ),
        (
            "reference_host.maximum_staging_bytes",
            activation_record.limits.maximum_staging_bytes,
            host.maximum_staging_bytes,
        ),
        (
            "reference_host.reserved_operator_bytes",
            activation_record.limits.reserved_operator_bytes,
            host.reserved_operator_bytes,
        ),
        (
            "reference_host.warning_free_bytes",
            activation_record.limits.warning_free_bytes,
            host.warning_free_bytes,
        ),
        (
            "reference_host.stop_free_bytes",
            activation_record.limits.stop_free_bytes,
            host.stop_free_bytes,
        ),
        (
            "reference_host.required_available_bytes",
            activation_record.limits.available_bytes,
            host.required_available_bytes,
        ),
        (
            "reference_host.valid_offset_max_micros",
            activation_record.clock.valid_offset_max_micros,
            clock.valid_offset_max_micros,
        ),
        (
            "reference_host.degraded_offset_max_micros",
            activation_record.clock.degraded_offset_max_micros,
            clock.degraded_offset_max_micros,
        ),
        (
            "reference_host.stop_offset_micros",
            activation_record.clock.stop_offset_micros,
            clock.stop_offset_micros,
        ),
        (
            "reference_host.uncertainty_max_micros",
            activation_record.clock.uncertainty_max_micros,
            clock.uncertainty_max_micros,
        ),
        (
            "reference_host.monitor_interval_millis",
            activation_record.clock.monitor_interval_millis,
            clock.monitor_interval_millis,
        ),
        (
            "reference_host.holdover_max_millis",
            activation_record.clock.holdover_max_millis,
            clock.holdover_max_millis,
        ),
    ] {
        compare_u64(field, expected, observed)?;
    }

    if host.frozen_utc_unix_nanos > activation_record.identity.frozen_utc_unix_nanos
        || clock.frozen_utc_unix_nanos > activation_record.identity.frozen_utc_unix_nanos
        || latest.observed_utc_unix_nanos > activation_record.identity.frozen_utc_unix_nanos
    {
        return invalid(
            "reference_host.time",
            "profiles and latest observation must precede the activation freeze",
        );
    }
    let latest_age_nanos = activation_record
        .identity
        .frozen_utc_unix_nanos
        .checked_sub(latest.observed_utc_unix_nanos)
        .ok_or_else(|| Rt0ControlError::InvalidField {
            field: "reference_host.latest_observation_age".to_owned(),
            reason: "activation/latest-observation subtraction overflowed".to_owned(),
        })?;
    let maximum_age_nanos = clock
        .maximum_observation_gap_millis
        .checked_mul(1_000_000)
        .and_then(|value| i64::try_from(value).ok())
        .ok_or_else(|| Rt0ControlError::InvalidField {
            field: "reference_host.latest_observation_age".to_owned(),
            reason: "registered observation age overflowed i64 nanoseconds".to_owned(),
        })?;
    if latest_age_nanos > maximum_age_nanos {
        return invalid(
            "reference_host.latest_observation_age",
            "latest ready observation is stale at activation freeze",
        );
    }
    if !activation_record.clock.stop_on_monitor_loss
        || !activation_record.clock.stop_on_sleep_resume
        || !clock.stop_on_monitor_loss
        || !clock.stop_on_sleep_resume
    {
        return invalid(
            "reference_host.clock_stop_rules",
            "monitor loss and sleep/resume must remain fail-closed",
        );
    }

    let roots = [
        (
            Rt0ReferenceStorageRoot::Raw,
            storage_roots.raw,
            &activation_record.host.capture_root_identity_sha256,
        ),
        (
            Rt0ReferenceStorageRoot::Ledger,
            storage_roots.ledger,
            &activation_record.host.ledger_root_identity_sha256,
        ),
        (
            Rt0ReferenceStorageRoot::Output,
            storage_roots.output,
            &activation_record.operations.output_root_identity_sha256,
        ),
        (
            Rt0ReferenceStorageRoot::Retention,
            storage_roots.retention,
            &control.record.retention_root_identity_sha256,
        ),
    ];
    for (root, opaque, registered) in roots {
        let profiled = host
            .roots
            .iter()
            .find(|value| value.root == root)
            .ok_or_else(|| Rt0ControlError::InvalidField {
                field: "reference_host.roots".to_owned(),
                reason: "required root profile is absent".to_owned(),
            })?;
        require_exact(
            "reference_host.root_identity_sha256",
            registered,
            &profiled.root_identity_sha256,
        )?;
        if !opaque.matches_registered_sha256(&profiled.root_identity_sha256) {
            return invalid(
                "reference_host.root_identity_sha256",
                "opaque storage handle differs from the exact host profile",
            );
        }
    }
    Ok(())
}

fn validate_storage_root_bindings(
    storage_roots: Rt0StorageRootIdentities,
    runtime: &Rt0RuntimeBinding,
) -> Result<(), Rt0ControlError> {
    for (field, observed, registered) in [
        (
            "storage_roots.raw",
            storage_roots.raw,
            &runtime.capture_root_identity_sha256,
        ),
        (
            "storage_roots.ledger",
            storage_roots.ledger,
            &runtime.ledger_root_identity_sha256,
        ),
        (
            "storage_roots.output",
            storage_roots.output,
            &runtime.output_root_identity_sha256,
        ),
        (
            "storage_roots.retention",
            storage_roots.retention,
            &runtime.retention_root_identity_sha256,
        ),
    ] {
        if !observed.matches_registered_sha256(registered) {
            return invalid(
                field,
                "opaque storage identity differs from its registered SHA-256",
            );
        }
    }
    Ok(())
}

fn validate_control_registration(
    value: &Rt0ControlRegistration,
    activation: &ValidatedRawCaptureActivation,
) -> Result<(), Rt0ControlError> {
    require_exact(
        "control.schema_version",
        RT0_CONTROL_REGISTRATION_SCHEMA,
        &value.schema_version,
    )?;
    validate_registration_id(
        "control.control_registration_id",
        &value.control_registration_id,
    )?;
    if value.control_registration_id == activation.registration_id() {
        return invalid(
            "control.control_registration_id",
            "control and activation registration IDs must differ",
        );
    }
    require_exact(
        "control.activation_registration_id",
        activation.registration_id(),
        &value.activation_registration_id,
    )?;
    require_exact(
        "control.activation_sha256",
        &activation.canonical_sha256().to_hex(),
        &canonical_hash("control.activation_sha256", &value.activation_sha256)?,
    )?;
    validate_utc("control.frozen_utc_unix_nanos", value.frozen_utc_unix_nanos)?;
    let activation_record = activation.record();
    if value.frozen_utc_unix_nanos < activation_record.identity.frozen_utc_unix_nanos
        || value.frozen_utc_unix_nanos
            > activation_record
                .identity
                .frozen_utc_unix_nanos
                .checked_add(POLICY_CONTROL_FREEZE_WINDOW_NANOS)
                .ok_or_else(|| Rt0ControlError::InvalidField {
                    field: "control.frozen_utc_unix_nanos".to_owned(),
                    reason: "activation freeze window overflowed i64".to_owned(),
                })?
    {
        return invalid(
            "control.frozen_utc_unix_nanos",
            "control must freeze between activation freeze and the 15-minute start deadline",
        );
    }
    if value.frozen_utc_unix_nanos
        > activation_record
            .rights
            .rights_recheck_deadline_utc_unix_nanos
    {
        return invalid(
            "control.frozen_utc_unix_nanos",
            "control registration cannot outlive the activation rights recheck",
        );
    }

    for (field, reference) in [
        (
            "control.rights_retention_policy",
            &value.rights_retention_policy,
        ),
        ("control.metrics_contract", &value.metrics_contract),
        ("control.logging_contract", &value.logging_contract),
        ("control.incident_procedure", &value.incident_procedure),
        ("control.revocation_procedure", &value.revocation_procedure),
        ("control.deletion_procedure", &value.deletion_procedure),
    ] {
        validate_reference(field, reference)?;
    }
    if !activation_record.gate_decisions.iter().any(|decision| {
        matches!(decision.gate, ActivationGate::G01 | ActivationGate::G07)
            && decision.evidence.iter().any(|reference| {
                reference.id == value.rights_retention_policy.id
                    && reference.sha256 == value.rights_retention_policy.sha256
            })
    }) {
        return invalid(
            "control.rights_retention_policy",
            "exact policy reference must appear in activation G01 or G07 evidence",
        );
    }
    require_reference(
        "control.metrics_contract",
        &activation_record.operations.metrics_contract,
        &value.metrics_contract,
    )?;
    require_reference(
        "control.logging_contract",
        &activation_record.operations.logging_contract,
        &value.logging_contract,
    )?;
    require_reference(
        "control.incident_procedure",
        &activation_record.operations.incident_procedure,
        &value.incident_procedure,
    )?;
    require_reference(
        "control.revocation_procedure",
        &activation_record.operations.revocation_procedure,
        &value.revocation_procedure,
    )?;
    require_reference(
        "control.deletion_procedure",
        &activation_record.retention.deletion_procedure,
        &value.deletion_procedure,
    )?;

    require_exact(
        "control.output_root_identity_sha256",
        &activation_record.operations.output_root_identity_sha256,
        &canonical_hash(
            "control.output_root_identity_sha256",
            &value.output_root_identity_sha256,
        )?,
    )?;
    let retention_root = canonical_hash(
        "control.retention_root_identity_sha256",
        &value.retention_root_identity_sha256,
    )?;
    if [
        &activation_record.host.capture_root_identity_sha256,
        &activation_record.host.ledger_root_identity_sha256,
        &activation_record.operations.output_root_identity_sha256,
    ]
    .contains(&&retention_root)
    {
        return invalid(
            "control.retention_root_identity_sha256",
            "retention evidence root must differ from raw, ledger, and result roots",
        );
    }

    for (field, expected, observed) in [
        (
            "control.result_schema",
            RT0_RESULT_SCHEMA,
            &value.result_schema,
        ),
        (
            "control.metrics_schema",
            RT0_METRICS_SCHEMA,
            &value.metrics_schema,
        ),
        (
            "control.revocation_schema",
            RT0_REVOCATION_SCHEMA,
            &value.revocation_schema,
        ),
        (
            "control.deletion_registration_schema",
            RT0_DELETION_REGISTRATION_SCHEMA,
            &value.deletion_registration_schema,
        ),
        (
            "control.deletion_intent_schema",
            RT0_DELETION_INTENT_SCHEMA,
            &value.deletion_intent_schema,
        ),
        (
            "control.tombstone_schema",
            RT0_RETENTION_TOMBSTONE_SCHEMA,
            &value.tombstone_schema,
        ),
        (
            "control.reader_schema",
            RT0_CONTROL_READER_SCHEMA,
            &value.reader_schema,
        ),
    ] {
        require_exact(field, expected, observed)?;
    }
    require_exact(
        "control.result_schema",
        &activation_record.operations.result_schema,
        &value.result_schema,
    )?;
    require_exact(
        "control.metrics_schema",
        &activation_record.operations.metrics_schema,
        &value.metrics_schema,
    )?;
    require_exact(
        "control.tombstone_schema",
        &activation_record.retention.tombstone_schema,
        &value.tombstone_schema,
    )?;

    let file_names = [
        (
            "control.machine_result_file_name",
            &value.machine_result_file_name,
        ),
        (
            "control.human_result_file_name",
            &value.human_result_file_name,
        ),
        ("control.revocation_file_name", &value.revocation_file_name),
    ];
    let mut unique_names = BTreeSet::new();
    for (field, file_name) in file_names {
        validate_file_name(field, file_name)?;
        if looks_like_content_addressed_control_file(file_name) {
            return invalid(
                field,
                "fixed control name collides with a content-addressed artifact namespace",
            );
        }
        if !unique_names.insert(file_name.to_ascii_lowercase()) {
            return invalid("control.file_names", "all control file names must differ");
        }
    }
    require_exact(
        "control.machine_result_file_name",
        &activation_record.operations.machine_report_file_name,
        &value.machine_result_file_name,
    )?;
    require_exact(
        "control.human_result_file_name",
        &activation_record.operations.human_report_file_name,
        &value.human_result_file_name,
    )?;
    if !value.machine_result_file_name.ends_with(".json")
        || !value.human_result_file_name.ends_with(".md")
        || !value.revocation_file_name.ends_with(".json")
    {
        return invalid(
            "control.file_names",
            "machine/revocation outputs require .json and the human report requires .md",
        );
    }
    for (field, expected, observed) in [
        (
            "control.result_revision_file_suffix",
            RT0_RESULT_REVISION_FILE_SUFFIX,
            &value.result_revision_file_suffix,
        ),
        (
            "control.deletion_registration_file_suffix",
            RT0_DELETION_REGISTRATION_FILE_SUFFIX,
            &value.deletion_registration_file_suffix,
        ),
        (
            "control.deletion_intent_file_suffix",
            RT0_DELETION_INTENT_FILE_SUFFIX,
            &value.deletion_intent_file_suffix,
        ),
        (
            "control.tombstone_file_suffix",
            RT0_RETENTION_TOMBSTONE_FILE_SUFFIX,
            &value.tombstone_file_suffix,
        ),
    ] {
        require_exact(field, expected, observed)?;
    }
    compare_u64(
        "control.maximum_artifact_bytes",
        u64::try_from(MAX_RT0_CONTROL_ARTIFACT_BYTES).unwrap_or(u64::MAX),
        value.maximum_artifact_bytes,
    )?;
    if !value.manual_deletion_required
        || value.automatic_retry_permitted
        || value.same_activation_reuse_permitted
        || value.in_place_scope_change_permitted
        || value.provider_construction_enabled
        || value.claims != Rt0ClaimLimits::conservative()
    {
        return invalid(
            "control.safety",
            "manual single-use no-retry control and conservative claims are required",
        );
    }
    validate_activation_for_rt0(activation_record)
}

fn validate_activation_for_rt0(value: &crate::RawCaptureActivation) -> Result<(), Rt0ControlError> {
    if value.identity.release_stage != ActivationReleaseStage::R1LiveCaptureInternalShadow
        || value.identity.readiness_level != ActivationReadinessLevel::Rt0RawAcquisitionShadow
    {
        return invalid(
            "activation.identity",
            "RT0 control requires the R1 internal live-capture / RT0 readiness pair",
        );
    }
    let rights = &value.rights;
    if rights.license_spdx != EXPECTED_LICENSE
        || rights.network_doi != EXPECTED_DOI
        || rights.attribution_text != EXPECTED_ATTRIBUTION
        || !rights.open_data_only
        || !rights.restricted_data_prohibited
        || !rights.provider_contact_permitted
        || !rights.raw_waveform_request_permitted
        || !rights.local_retention_permitted
        || !rights.derived_statistics_permitted
        || !rights.fair_use_single_connection
    {
        return invalid(
            "activation.rights",
            "exact open-only EPOS-France RT0 rights and attribution are required",
        );
    }
    let feed = &value.feed;
    if feed.region_id != EXPECTED_REGION
        || feed.provider_id != EXPECTED_PROVIDER
        || feed.endpoint_host != EXPECTED_ENDPOINT
        || feed.endpoint_port != EXPECTED_ENDPOINT_PORT
        || feed.protocol != ActivationSeedLinkProtocol::SeedLink31
        || feed.transport_security != ActivationTransportSecurity::Plaintext
        || feed.credential_permitted
        || feed.network != EXPECTED_NETWORK
        || !feed.permanent_open_network_only
        || feed.failover_permitted
    {
        return invalid(
            "activation.feed",
            "exact direct EPOS-France permanent-FR plaintext SeedLink 3.1 scope is required",
        );
    }
    for (field, expected, observed) in [
        (
            "activation.formats.capture_envelope_schema",
            CAPTURE_ENVELOPE_SCHEMA_V2,
            &value.formats.capture_envelope_schema,
        ),
        (
            "activation.formats.chunk_schema",
            CAPTURE_CHUNK_SCHEMA_V2,
            &value.formats.chunk_schema,
        ),
        (
            "activation.formats.manifest_schema",
            CAPTURE_MANIFEST_SCHEMA_V2,
            &value.formats.manifest_schema,
        ),
        (
            "activation.formats.compression",
            CAPTURE_COMPRESSION_PROFILE_V2,
            &value.formats.compression,
        ),
        (
            "activation.formats.reader_schema",
            CAPTURE_READER_SCHEMA_V2,
            &value.formats.reader_schema,
        ),
        (
            "activation.formats.capture_run_ledger_schema",
            RT0_CAPTURE_RUN_LEDGER_SCHEMA,
            &value.formats.capture_run_ledger_schema,
        ),
        (
            "activation.formats.acquisition_exposure_schema",
            RT0_ACQUISITION_EXPOSURE_SCHEMA,
            &value.formats.acquisition_exposure_schema,
        ),
        (
            "activation.formats.application_diagnostic_schema",
            ACQUISITION_APPLICATION_DIAGNOSTIC_SCHEMA,
            &value.formats.application_diagnostic_schema,
        ),
        (
            "activation.formats.tombstone_schema",
            RT0_RETENTION_TOMBSTONE_SCHEMA,
            &value.formats.tombstone_schema,
        ),
        (
            "activation.formats.checksum",
            "sha256",
            &value.formats.checksum,
        ),
        (
            "activation.operations.result_schema",
            RT0_RESULT_SCHEMA,
            &value.operations.result_schema,
        ),
        (
            "activation.operations.metrics_schema",
            RT0_METRICS_SCHEMA,
            &value.operations.metrics_schema,
        ),
    ] {
        require_exact(field, expected, observed)?;
    }
    validate_policy_limits(value)?;
    if value.retention.initial_tier != ActivationRetentionTier::HotLocal
        || value.retention.maximum_local_retention_seconds > POLICY_RETENTION_SECONDS
        || value.retention.encryption != ActivationEncryptionDisposition::NotRequiredApproved
        || value.retention.backup != ActivationBackupRule::Prohibited
        || value.retention.automatic_deletion
        || value.retention.secure_erasure_claimed
        || value.retention.unregistered_sync_or_upload_permitted
    {
        return invalid(
            "activation.retention",
            "exact short hot-local, no-backup, manual-deletion policy is required",
        );
    }
    Ok(())
}

fn validate_policy_limits(value: &crate::RawCaptureActivation) -> Result<(), Rt0ControlError> {
    let limits = &value.limits;
    for (field, observed, maximum) in [
        (
            "limits.maximum_run_duration_millis",
            limits.maximum_run_duration_millis,
            POLICY_RUN_DURATION_MILLIS,
        ),
        (
            "limits.maximum_records",
            limits.maximum_records,
            POLICY_RECORDS,
        ),
        (
            "limits.maximum_original_payload_bytes",
            limits.maximum_original_payload_bytes,
            POLICY_ORIGINAL_BYTES,
        ),
        (
            "limits.maximum_finalized_bytes",
            limits.maximum_finalized_bytes,
            POLICY_FINALIZED_BYTES,
        ),
        (
            "limits.maximum_temporary_bytes",
            limits.maximum_temporary_bytes,
            POLICY_TEMPORARY_BYTES,
        ),
        (
            "limits.maximum_file_count",
            limits.maximum_file_count,
            POLICY_FILE_COUNT,
        ),
        (
            "limits.maximum_payload_bytes",
            limits.maximum_payload_bytes,
            POLICY_PAYLOAD_BYTES,
        ),
        (
            "limits.maximum_in_flight_records",
            limits.maximum_in_flight_records,
            POLICY_IN_FLIGHT,
        ),
        (
            "limits.priority_queue_capacity",
            limits.priority_queue_capacity,
            POLICY_QUEUE_CAPACITY,
        ),
        (
            "limits.persistence_queue_capacity",
            limits.persistence_queue_capacity,
            POLICY_QUEUE_CAPACITY,
        ),
        (
            "limits.priority_wait_millis",
            limits.priority_wait_millis,
            POLICY_QUEUE_WAIT_MILLIS,
        ),
        (
            "limits.persistence_wait_millis",
            limits.persistence_wait_millis,
            POLICY_QUEUE_WAIT_MILLIS,
        ),
        (
            "limits.shutdown_drain_millis",
            limits.shutdown_drain_millis,
            POLICY_SHUTDOWN_DRAIN_MILLIS,
        ),
        (
            "limits.maximum_exposure_events",
            limits.maximum_exposure_events,
            POLICY_EXPOSURE_EVENTS,
        ),
        (
            "limits.maximum_exposure_object_bytes",
            limits.maximum_exposure_object_bytes,
            POLICY_EXPOSURE_OBJECT_BYTES,
        ),
        (
            "limits.capacity_check_interval_millis",
            limits.capacity_check_interval_millis,
            POLICY_CAPACITY_INTERVAL_MILLIS,
        ),
        (
            "limits.maximum_staging_bytes",
            limits.maximum_staging_bytes,
            POLICY_STAGING_BYTES,
        ),
        (
            "limits.warning_free_bytes",
            limits.warning_free_bytes,
            POLICY_WARNING_FREE_BYTES,
        ),
        (
            "limits.stop_free_bytes",
            limits.stop_free_bytes,
            POLICY_STOP_FREE_BYTES,
        ),
        (
            "limits.reserved_operator_bytes",
            limits.reserved_operator_bytes,
            POLICY_OPERATOR_RESERVE_BYTES,
        ),
        ("limits.available_bytes", limits.available_bytes, u64::MAX),
    ] {
        if observed == 0 || observed > maximum {
            return invalid(field, "activation limit exceeds the ADR-0065 ceiling");
        }
    }
    if limits.maximum_reconnects > POLICY_RECONNECTS
        || limits.maximum_retries != 0
        || limits.available_bytes < POLICY_REQUIRED_AVAILABLE_BYTES
        || limits.warning_free_bytes <= limits.stop_free_bytes
    {
        return invalid(
            "activation.limits",
            "zero retries, required available space, and ordered thresholds are mandatory",
        );
    }
    Ok(())
}

fn validate_runtime_binding(
    value: &Rt0RuntimeBinding,
    activation: &ValidatedRawCaptureActivation,
    control: &ValidatedRt0ControlRegistration,
) -> Result<(), Rt0ControlError> {
    let record = activation.record();
    for (field, expected, observed) in [
        (
            "runtime.source_commit",
            &record.software.source_commit,
            &value.source_commit,
        ),
        (
            "runtime.source_tree",
            &record.software.source_tree,
            &value.source_tree,
        ),
        (
            "runtime.cargo_lock_sha256",
            &record.software.cargo_lock_sha256,
            &value.cargo_lock_sha256,
        ),
        (
            "runtime.fuzz_cargo_lock_sha256",
            &record.software.fuzz_cargo_lock_sha256,
            &value.fuzz_cargo_lock_sha256,
        ),
        (
            "runtime.executable_name",
            &record.software.executable_name,
            &value.executable_name,
        ),
        (
            "runtime.executable_sha256",
            &record.software.executable_sha256,
            &value.executable_sha256,
        ),
        (
            "runtime.configuration_sha256",
            &record.software.configuration_sha256,
            &value.configuration_sha256,
        ),
        (
            "runtime.rust_toolchain",
            &record.software.rust_toolchain,
            &value.rust_toolchain,
        ),
        (
            "runtime.host_profile_sha256",
            &record.host.profile.sha256,
            &value.host_profile_sha256,
        ),
        (
            "runtime.clock_profile_sha256",
            &record.clock.profile.sha256,
            &value.clock_profile_sha256,
        ),
        (
            "runtime.capture_root_identity_sha256",
            &record.host.capture_root_identity_sha256,
            &value.capture_root_identity_sha256,
        ),
        (
            "runtime.ledger_root_identity_sha256",
            &record.host.ledger_root_identity_sha256,
            &value.ledger_root_identity_sha256,
        ),
        (
            "runtime.output_root_identity_sha256",
            &record.operations.output_root_identity_sha256,
            &value.output_root_identity_sha256,
        ),
        (
            "runtime.retention_root_identity_sha256",
            &control.record.retention_root_identity_sha256,
            &value.retention_root_identity_sha256,
        ),
    ] {
        require_exact(field, expected, observed)?;
    }
    if value.command_argv.len() > MAX_COMMAND_ARGUMENTS
        || value.command_argv != record.software.command_argv
    {
        return invalid(
            "runtime.command_argv",
            "runtime command must exactly match the bounded activation command",
        );
    }
    Ok(())
}

/// Stable metric units; strings are never caller-defined.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Rt0MetricUnit {
    UnixNanoseconds,
    Nanoseconds,
    Microseconds,
    Bytes,
    Records,
    Objects,
}

/// One exact counter metric.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rt0CounterMetric {
    pub id: String,
    pub value: u64,
}

/// One exact optional scalar observation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rt0ScalarMetric {
    pub id: String,
    pub unit: Rt0MetricUnit,
    pub value: Option<u64>,
}

/// Fixed-bucket histogram with explicit missing-sample accounting.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rt0HistogramMetric {
    pub id: String,
    pub unit: Rt0MetricUnit,
    pub upper_bounds_inclusive: Vec<u64>,
    pub bucket_counts_with_overflow: Vec<u64>,
    pub sample_count: u64,
    pub missing_samples: u64,
}

/// One exact clock-state interval/sample count.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rt0ClockStateMetric {
    pub state: String,
    pub count: u64,
}

/// Integer-only observed clock offset/uncertainty accounting. State counts
/// partition observed and missing monitor samples without inventing averages.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rt0ClockObservationMetric {
    pub unit: Rt0MetricUnit,
    pub observed_samples: u64,
    pub missing_samples: u64,
    pub maximum_absolute_offset_micros: Option<u64>,
    pub maximum_uncertainty_micros: Option<u64>,
}

/// Conditional provider-record-end to local-receipt age. It is explicitly not
/// a one-way network-latency metric.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rt0ConditionalDataAgeMetric {
    pub id: String,
    pub unit: Rt0MetricUnit,
    pub upper_bounds_inclusive: Vec<u64>,
    pub bucket_counts_with_overflow: Vec<u64>,
    pub sample_count: u64,
    pub missing_samples: u64,
    pub suppressed_negative_or_uncertain_samples: u64,
    pub called_network_latency: bool,
}

/// Complete fixed metrics object.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rt0Metrics {
    pub schema_version: String,
    pub counters: Vec<Rt0CounterMetric>,
    pub scalars: Vec<Rt0ScalarMetric>,
    pub histograms: Vec<Rt0HistogramMetric>,
    pub clock_states: Vec<Rt0ClockStateMetric>,
    pub clock_observation: Rt0ClockObservationMetric,
    pub data_age: Rt0ConditionalDataAgeMetric,
    pub percentiles_reported: bool,
    pub floating_point_means_reported: bool,
}

impl Rt0Metrics {
    /// Builds the complete fixed metric shape with zero counters and buckets.
    /// The caller then fills observed values before result validation.
    #[must_use]
    pub fn zeroed(actual_stop_utc_unix_nanos: u64, raw_objects_remaining: u64) -> Self {
        let counters = RT0_COUNTER_IDS
            .iter()
            .map(|id| Rt0CounterMetric {
                id: (*id).to_owned(),
                value: 0,
            })
            .collect();
        let scalars = RT0_SCALAR_IDS
            .iter()
            .map(|(id, unit)| Rt0ScalarMetric {
                id: (*id).to_owned(),
                unit: *unit,
                value: match *id {
                    "actual_stop_utc_unix_nanos" => Some(actual_stop_utc_unix_nanos),
                    "maximum_observed_queue_depth" => Some(0),
                    "raw_objects_remaining_at_report" => Some(raw_objects_remaining),
                    _ => None,
                },
            })
            .collect();
        let mut histograms =
            Vec::with_capacity(RT0_DURATION_HISTOGRAM_IDS.len() + RT0_BYTE_HISTOGRAM_IDS.len());
        for id in RT0_DURATION_HISTOGRAM_IDS {
            histograms.push(Rt0HistogramMetric {
                id: id.to_owned(),
                unit: Rt0MetricUnit::Microseconds,
                upper_bounds_inclusive: RT0_DURATION_HISTOGRAM_BOUNDS.to_vec(),
                bucket_counts_with_overflow: vec![0; RT0_DURATION_HISTOGRAM_BOUNDS.len() + 1],
                sample_count: 0,
                missing_samples: 0,
            });
        }
        for id in RT0_BYTE_HISTOGRAM_IDS {
            histograms.push(Rt0HistogramMetric {
                id: id.to_owned(),
                unit: Rt0MetricUnit::Bytes,
                upper_bounds_inclusive: RT0_BYTE_HISTOGRAM_BOUNDS.to_vec(),
                bucket_counts_with_overflow: vec![0; RT0_BYTE_HISTOGRAM_BOUNDS.len() + 1],
                sample_count: 0,
                missing_samples: 0,
            });
        }
        Self {
            schema_version: RT0_METRICS_SCHEMA.to_owned(),
            counters,
            scalars,
            histograms,
            clock_states: RT0_CLOCK_STATE_IDS
                .iter()
                .map(|state| Rt0ClockStateMetric {
                    state: (*state).to_owned(),
                    count: 0,
                })
                .collect(),
            clock_observation: Rt0ClockObservationMetric {
                unit: Rt0MetricUnit::Microseconds,
                observed_samples: 0,
                missing_samples: 0,
                maximum_absolute_offset_micros: None,
                maximum_uncertainty_micros: None,
            },
            data_age: Rt0ConditionalDataAgeMetric {
                id: "provider_record_end_to_local_receipt_age_micros".to_owned(),
                unit: Rt0MetricUnit::Microseconds,
                upper_bounds_inclusive: RT0_DURATION_HISTOGRAM_BOUNDS.to_vec(),
                bucket_counts_with_overflow: vec![0; RT0_DURATION_HISTOGRAM_BOUNDS.len() + 1],
                sample_count: 0,
                missing_samples: 0,
                suppressed_negative_or_uncertain_samples: 0,
                called_network_latency: false,
            },
            percentiles_reported: false,
            floating_point_means_reported: false,
        }
    }
}

/// Final raw-object kind; temporary or unknown objects have no representation.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Rt0RawObjectKind {
    Chunk,
    Manifest,
}

/// Redacted exact reference to one finalized raw chunk or manifest.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rt0RawObjectReference {
    pub kind: Rt0RawObjectKind,
    pub file_name: String,
    pub sha256: String,
    pub bytes: u64,
}

/// Exact contact accounting; these booleans cannot be inferred from counters.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rt0ContactAccounting {
    pub provider_contacted: bool,
    pub connection_attempted: bool,
    pub info_command_sent: bool,
    pub data_command_sent: bool,
    pub waveform_payload_requested: bool,
    pub waveform_payload_received: bool,
    pub credential_used_or_transmitted: bool,
}

/// Terminal result class.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Rt0ResultStatus {
    CompletedBounded,
    Stopped,
    RecoveryRequired,
    FailedBeforeContact,
}

/// Stable stop/revocation reason; free-form provider errors are prohibited.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Rt0StopReason {
    CompletedSingleRun,
    TermsOrRightsChange,
    EndpointOrSelectorMismatch,
    ClockInvalid,
    RegisteredLimitReached,
    FramingOrIntegrityFailure,
    CredentialPayloadOrPathLeak,
    ProviderStopOrRateLimit,
    AccountingOrFinalizationFailure,
    PrecontactValidationFailure,
}

/// One immutable redacted RT0 result revision.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rt0Result {
    pub schema_version: String,
    pub revision: u64,
    pub previous_result_sha256: Option<String>,
    pub activation_registration_id: String,
    pub activation_sha256: String,
    pub control_registration_id: String,
    pub control_registration_sha256: String,
    pub run_id: String,
    pub status: Rt0ResultStatus,
    pub stop_reason: Rt0StopReason,
    pub metrics: Rt0Metrics,
    pub contact: Rt0ContactAccounting,
    pub evidence: Vec<ActivationEvidenceReference>,
    pub raw_objects: Vec<Rt0RawObjectReference>,
    pub revocation_sha256: Option<String>,
    pub retention_tombstone_sha256: Option<String>,
    pub attribution_text: String,
    pub claims: Rt0ClaimLimits,
}

/// Validated canonical RT0 artifact.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidatedRt0Artifact<T> {
    record: T,
    canonical_bytes: Vec<u8>,
    canonical_sha256: ContentHash,
}

impl<T> ValidatedRt0Artifact<T> {
    #[must_use]
    pub const fn record(&self) -> &T {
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

pub type ValidatedRt0Result = ValidatedRt0Artifact<Rt0Result>;

/// Canonically validates a result before immutable storage.
pub fn prepare_rt0_result(
    record: Rt0Result,
    activation: &ValidatedRawCaptureActivation,
    control: &ValidatedRt0ControlRegistration,
    previous_result: Option<&ValidatedRt0Result>,
    revocation: Option<&ValidatedRt0Revocation>,
    tombstone: Option<&ValidatedRt0RetentionTombstone>,
) -> Result<ValidatedRt0Result, Rt0ControlError> {
    let canonical_bytes = canonical_json(&record, "RT0 result")?;
    validate_result(
        &record,
        activation,
        control,
        previous_result,
        revocation,
        tombstone,
    )?;
    Ok(ValidatedRt0Artifact {
        canonical_sha256: sha256(&canonical_bytes),
        canonical_bytes,
        record,
    })
}

/// Reads one untrusted canonical result against its exact activation and
/// control registration.
pub fn verify_rt0_result_bytes(
    bytes: &[u8],
    activation: &ValidatedRawCaptureActivation,
    control: &ValidatedRt0ControlRegistration,
    previous_result: Option<&ValidatedRt0Result>,
    revocation: Option<&ValidatedRt0Revocation>,
    tombstone: Option<&ValidatedRt0RetentionTombstone>,
) -> Result<ValidatedRt0Result, Rt0ControlError> {
    let record: Rt0Result = parse_canonical(bytes, "RT0 result")?;
    validate_result(
        &record,
        activation,
        control,
        previous_result,
        revocation,
        tombstone,
    )?;
    Ok(ValidatedRt0Artifact {
        record,
        canonical_bytes: bytes.to_vec(),
        canonical_sha256: sha256(bytes),
    })
}

fn validate_result(
    value: &Rt0Result,
    activation: &ValidatedRawCaptureActivation,
    control: &ValidatedRt0ControlRegistration,
    previous_result: Option<&ValidatedRt0Result>,
    revocation: Option<&ValidatedRt0Revocation>,
    tombstone: Option<&ValidatedRt0RetentionTombstone>,
) -> Result<(), Rt0ControlError> {
    require_exact(
        "result.schema_version",
        RT0_RESULT_SCHEMA,
        &value.schema_version,
    )?;
    validate_artifact_bindings(
        "result",
        &value.activation_registration_id,
        &value.activation_sha256,
        &value.control_registration_id,
        &value.control_registration_sha256,
        activation,
        control,
    )?;
    validate_registration_id("result.run_id", &value.run_id)?;
    if value.revision == 0 {
        return invalid("result.revision", "result revision must be nonzero");
    }
    validate_result_revision(
        value,
        previous_result,
        revocation,
        tombstone,
        activation,
        control,
    )?;
    match (value.status, value.stop_reason) {
        (Rt0ResultStatus::CompletedBounded, Rt0StopReason::CompletedSingleRun)
        | (Rt0ResultStatus::FailedBeforeContact, Rt0StopReason::PrecontactValidationFailure) => {}
        (Rt0ResultStatus::Stopped | Rt0ResultStatus::RecoveryRequired, reason)
            if !matches!(reason, Rt0StopReason::CompletedSingleRun) => {}
        _ => {
            return invalid(
                "result.stop_reason",
                "terminal status and stable stop reason are inconsistent",
            );
        }
    }
    validate_metrics(&value.metrics)?;
    validate_contact_accounting(&value.contact, &value.metrics, value.status)?;
    validate_references_sorted(
        "result.evidence",
        &value.evidence,
        1,
        MAX_RT0_RESULT_EVIDENCE_REFERENCES,
    )?;
    validate_raw_objects(&value.raw_objects, true)?;
    if value.raw_objects.len() > MAX_RT0_RAW_OBJECTS {
        return invalid(
            "result.raw_objects",
            "raw object inventory exceeds 64 objects",
        );
    }
    let finalized_files = counter_value(&value.metrics, "finalized_files")?;
    compare_u64(
        "result.metrics.finalized_files",
        u64::try_from(value.raw_objects.len()).unwrap_or(u64::MAX),
        finalized_files,
    )?;
    let remaining =
        scalar_value(&value.metrics, "raw_objects_remaining_at_report")?.ok_or_else(|| {
            Rt0ControlError::InvalidField {
                field: "result.metrics.raw_objects_remaining_at_report".to_owned(),
                reason: "remaining raw objects must always be observed".to_owned(),
            }
        })?;
    if remaining > u64::try_from(value.raw_objects.len()).unwrap_or(u64::MAX) {
        return invalid(
            "result.metrics.raw_objects_remaining_at_report",
            "remaining objects cannot exceed the exact finalized inventory",
        );
    }
    if value.retention_tombstone_sha256.is_none()
        && remaining != u64::try_from(value.raw_objects.len()).unwrap_or(u64::MAX)
    {
        return invalid(
            "result.retention_tombstone_sha256",
            "a reduced remaining-object count requires a bound tombstone",
        );
    }
    if let Some(hash) = &value.revocation_sha256 {
        canonical_hash("result.revocation_sha256", hash)?;
        if value.revision == 1 {
            return invalid(
                "result.revocation_sha256",
                "initial result precedes its single-use revocation",
            );
        }
    }
    if let Some(hash) = &value.retention_tombstone_sha256 {
        canonical_hash("result.retention_tombstone_sha256", hash)?;
        if value.revision == 1 {
            return invalid(
                "result.retention_tombstone_sha256",
                "initial result cannot claim a later deletion outcome",
            );
        }
        if value.revocation_sha256.is_none() {
            return invalid(
                "result.revocation_sha256",
                "a retention tombstone requires the activation revocation chain head",
            );
        }
    }
    require_exact(
        "result.attribution_text",
        &activation.record().rights.attribution_text,
        &value.attribution_text,
    )?;
    if value.claims != Rt0ClaimLimits::conservative() {
        return invalid(
            "result.claims",
            "RT0 result claims must remain conservative",
        );
    }
    validate_result_against_activation(value, activation)?;
    validate_result_accounting(value)
}

fn validate_result_against_activation(
    value: &Rt0Result,
    activation: &ValidatedRawCaptureActivation,
) -> Result<(), Rt0ControlError> {
    let limits = &activation.record().limits;
    for (field, observed, maximum) in [
        (
            "result.metrics.complete_frames",
            counter_value(&value.metrics, "complete_frames")?,
            limits.maximum_records,
        ),
        (
            "result.metrics.accepted_records",
            counter_value(&value.metrics, "accepted_records")?,
            limits.maximum_records,
        ),
        (
            "result.metrics.original_payload_bytes",
            counter_value(&value.metrics, "original_payload_bytes")?,
            limits.maximum_original_payload_bytes,
        ),
        (
            "result.metrics.finalized_files",
            counter_value(&value.metrics, "finalized_files")?,
            limits.maximum_file_count,
        ),
        (
            "result.metrics.exposure_events",
            counter_value(&value.metrics, "exposure_events")?,
            limits.maximum_exposure_events,
        ),
        (
            "result.metrics.reconnects",
            counter_value(&value.metrics, "reconnects")?,
            limits.maximum_reconnects,
        ),
        (
            "result.metrics.requested_streams",
            counter_value(&value.metrics, "requested_streams")?,
            activation.record().feed.maximum_sources,
        ),
        (
            "result.metrics.temporary_peak_bytes",
            counter_value(&value.metrics, "temporary_peak_bytes")?,
            limits.maximum_temporary_bytes,
        ),
    ] {
        if observed > maximum {
            return invalid(field, "result accounting exceeds its activation limit");
        }
    }
    let raw_bytes = value.raw_objects.iter().try_fold(0_u64, |sum, object| {
        sum.checked_add(object.bytes)
            .ok_or_else(|| Rt0ControlError::InvalidField {
                field: "result.raw_objects.bytes".to_owned(),
                reason: "raw object byte total overflowed u64".to_owned(),
            })
    })?;
    if raw_bytes > limits.maximum_finalized_bytes {
        return invalid(
            "result.raw_objects.bytes",
            "raw finalized bytes exceed the activation limit",
        );
    }
    let queue_depth =
        scalar_value(&value.metrics, "maximum_observed_queue_depth")?.ok_or_else(|| {
            Rt0ControlError::InvalidField {
                field: "result.metrics.maximum_observed_queue_depth".to_owned(),
                reason: "queue depth must always be observed".to_owned(),
            }
        })?;
    if queue_depth > limits.priority_queue_capacity
        || queue_depth > limits.persistence_queue_capacity
    {
        return invalid(
            "result.metrics.maximum_observed_queue_depth",
            "observed queue depth exceeds activation capacity",
        );
    }
    if let Some(duration) = scalar_value(&value.metrics, "monotonic_run_duration_nanos")? {
        let maximum_millis = limits
            .maximum_run_duration_millis
            .checked_add(limits.shutdown_drain_millis)
            .ok_or_else(|| Rt0ControlError::InvalidField {
                field: "result.metrics.monotonic_run_duration_nanos".to_owned(),
                reason: "duration limit overflowed u64".to_owned(),
            })?;
        let maximum_nanos =
            maximum_millis
                .checked_mul(1_000_000)
                .ok_or_else(|| Rt0ControlError::InvalidField {
                    field: "result.metrics.monotonic_run_duration_nanos".to_owned(),
                    reason: "duration nanoseconds overflowed u64".to_owned(),
                })?;
        if duration > maximum_nanos {
            return invalid(
                "result.metrics.monotonic_run_duration_nanos",
                "observed run plus drain exceeds the activation limit",
            );
        }
    }
    for id in ["actual_start_utc_unix_nanos", "actual_stop_utc_unix_nanos"] {
        if let Some(value) = scalar_value(&value.metrics, id)?
            && (value == 0 || value > i64::MAX as u64)
        {
            return invalid(
                &format!("result.metrics.{id}"),
                "UTC nanoseconds are outside the positive i64 range",
            );
        }
    }
    Ok(())
}

fn validate_result_revision(
    value: &Rt0Result,
    previous: Option<&ValidatedRt0Result>,
    revocation: Option<&ValidatedRt0Revocation>,
    tombstone: Option<&ValidatedRt0RetentionTombstone>,
    activation: &ValidatedRawCaptureActivation,
    control: &ValidatedRt0ControlRegistration,
) -> Result<(), Rt0ControlError> {
    match (value.revision, previous, &value.previous_result_sha256) {
        (1, None, None) => {
            if revocation.is_some() || tombstone.is_some() {
                return invalid(
                    "result.revision",
                    "initial result cannot consume later lifecycle artifacts",
                );
            }
            Ok(())
        }
        (1, _, _) => invalid(
            "result.previous_result_sha256",
            "revision 1 has no predecessor",
        ),
        (_, Some(previous), Some(hash)) => {
            validate_artifact_bindings(
                "result.previous",
                &previous.record.activation_registration_id,
                &previous.record.activation_sha256,
                &previous.record.control_registration_id,
                &previous.record.control_registration_sha256,
                activation,
                control,
            )?;
            let expected_revision = previous.record.revision.checked_add(1).ok_or_else(|| {
                Rt0ControlError::InvalidField {
                    field: "result.revision".to_owned(),
                    reason: "result revision overflowed u64".to_owned(),
                }
            })?;
            compare_u64("result.revision", expected_revision, value.revision)?;
            require_exact(
                "result.previous_result_sha256",
                &previous.canonical_sha256().to_hex(),
                &canonical_hash("result.previous_result_sha256", hash)?,
            )?;
            validate_successor_result_immutability(
                value, previous, revocation, tombstone, activation, control,
            )?;
            Ok(())
        }
        (_, None, Some(_)) => invalid(
            "result.previous_result_sha256",
            "successor result requires the validated prior result, not only its hash",
        ),
        (_, _, None) => invalid(
            "result.previous_result_sha256",
            "successor result revisions require the prior exact hash",
        ),
    }
}

fn validate_successor_result_immutability(
    value: &Rt0Result,
    previous: &ValidatedRt0Result,
    revocation: Option<&ValidatedRt0Revocation>,
    tombstone: Option<&ValidatedRt0RetentionTombstone>,
    activation: &ValidatedRawCaptureActivation,
    control: &ValidatedRt0ControlRegistration,
) -> Result<(), Rt0ControlError> {
    let previous_record = previous.record();
    if value.activation_registration_id != previous_record.activation_registration_id
        || value.activation_sha256 != previous_record.activation_sha256
        || value.control_registration_id != previous_record.control_registration_id
        || value.control_registration_sha256 != previous_record.control_registration_sha256
        || value.run_id != previous_record.run_id
        || value.status != previous_record.status
        || value.stop_reason != previous_record.stop_reason
        || value.contact != previous_record.contact
        || value.evidence != previous_record.evidence
        || value.raw_objects != previous_record.raw_objects
        || value.attribution_text != previous_record.attribution_text
        || value.claims != previous_record.claims
        || value.metrics.schema_version != previous_record.metrics.schema_version
        || value.metrics.counters != previous_record.metrics.counters
        || value.metrics.histograms != previous_record.metrics.histograms
        || value.metrics.clock_states != previous_record.metrics.clock_states
        || value.metrics.clock_observation != previous_record.metrics.clock_observation
        || value.metrics.data_age != previous_record.metrics.data_age
        || value.metrics.percentiles_reported != previous_record.metrics.percentiles_reported
        || value.metrics.floating_point_means_reported
            != previous_record.metrics.floating_point_means_reported
    {
        return invalid(
            "result.revision",
            "successor result changed terminal evidence instead of only lifecycle state",
        );
    }
    for (current, prior) in value
        .metrics
        .scalars
        .iter()
        .zip(&previous_record.metrics.scalars)
    {
        if current.id != prior.id
            || current.unit != prior.unit
            || (current.id != "raw_objects_remaining_at_report" && current.value != prior.value)
        {
            return invalid(
                "result.metrics.scalars",
                "successor result changed a non-lifecycle scalar",
            );
        }
    }
    let current_remaining = scalar_value(&value.metrics, "raw_objects_remaining_at_report")?
        .ok_or_else(|| Rt0ControlError::InvalidField {
            field: "result.metrics.raw_objects_remaining_at_report".to_owned(),
            reason: "remaining-object count is absent".to_owned(),
        })?;
    let prior_remaining =
        scalar_value(&previous_record.metrics, "raw_objects_remaining_at_report")?.ok_or_else(
            || Rt0ControlError::InvalidField {
                field: "result.metrics.raw_objects_remaining_at_report".to_owned(),
                reason: "prior remaining-object count is absent".to_owned(),
            },
        )?;
    if current_remaining > prior_remaining {
        return invalid(
            "result.metrics.raw_objects_remaining_at_report",
            "remaining raw objects cannot increase in a successor result",
        );
    }
    validate_monotonic_optional_hash(
        "result.revocation_sha256",
        previous_record.revocation_sha256.as_deref(),
        value.revocation_sha256.as_deref(),
    )?;
    validate_advancing_tombstone_hash(
        "result.retention_tombstone_sha256",
        previous_record.retention_tombstone_sha256.as_deref(),
        value.retention_tombstone_sha256.as_deref(),
    )?;
    let tombstone_advanced =
        previous_record.retention_tombstone_sha256 != value.retention_tombstone_sha256;
    validate_new_lifecycle_artifacts(value, previous, revocation, tombstone, activation, control)?;
    if current_remaining != prior_remaining && !tombstone_advanced {
        return invalid(
            "result.retention_tombstone_sha256",
            "remaining-object changes require a newly validated tombstone-chain head",
        );
    }
    Ok(())
}

fn validate_new_lifecycle_artifacts(
    value: &Rt0Result,
    previous: &ValidatedRt0Result,
    revocation: Option<&ValidatedRt0Revocation>,
    tombstone: Option<&ValidatedRt0RetentionTombstone>,
    activation: &ValidatedRawCaptureActivation,
    control: &ValidatedRt0ControlRegistration,
) -> Result<(), Rt0ControlError> {
    let previous_record = previous.record();
    let adds_revocation =
        previous_record.revocation_sha256.is_none() && value.revocation_sha256.is_some();
    match (adds_revocation, revocation) {
        (true, Some(revocation)) => {
            validate_artifact_bindings(
                "result.revocation",
                &revocation.record.activation_registration_id,
                &revocation.record.activation_sha256,
                &revocation.record.control_registration_id,
                &revocation.record.control_registration_sha256,
                activation,
                control,
            )?;
            require_exact(
                "result.revocation_sha256",
                &revocation.canonical_sha256().to_hex(),
                value.revocation_sha256.as_deref().unwrap_or_default(),
            )?;
            require_exact(
                "result.revocation.result_sha256",
                &previous.canonical_sha256().to_hex(),
                &revocation.record.result_sha256,
            )?;
        }
        (true, None) => {
            return invalid(
                "result.revocation_sha256",
                "new revocation hash requires the validated revocation artifact",
            );
        }
        (false, Some(_)) => {
            return invalid(
                "result.revocation_sha256",
                "no new revocation artifact is expected for this revision",
            );
        }
        (false, None) => {}
    }
    let adds_tombstone = previous_record.retention_tombstone_sha256.is_none()
        || previous_record.retention_tombstone_sha256 != value.retention_tombstone_sha256;
    match (
        adds_tombstone && value.retention_tombstone_sha256.is_some(),
        tombstone,
    ) {
        (true, Some(tombstone)) => {
            validate_artifact_bindings(
                "result.tombstone",
                &tombstone.record.activation_registration_id,
                &tombstone.record.activation_sha256,
                &tombstone.record.control_registration_id,
                &tombstone.record.control_registration_sha256,
                activation,
                control,
            )?;
            require_exact(
                "result.retention_tombstone_sha256",
                &tombstone.canonical_sha256().to_hex(),
                value
                    .retention_tombstone_sha256
                    .as_deref()
                    .unwrap_or_default(),
            )?;
            require_exact(
                "result.tombstone.prior_result_sha256",
                &previous.canonical_sha256().to_hex(),
                &tombstone.record.prior_result_sha256,
            )?;
            compare_u64(
                "result.metrics.raw_objects_remaining_at_report",
                tombstone.record.raw_objects_remaining,
                scalar_value(&value.metrics, "raw_objects_remaining_at_report")?.ok_or_else(
                    || Rt0ControlError::InvalidField {
                        field: "result.metrics.raw_objects_remaining_at_report".to_owned(),
                        reason: "remaining-object count is absent".to_owned(),
                    },
                )?,
            )?;
        }
        (true, None) => {
            return invalid(
                "result.retention_tombstone_sha256",
                "new tombstone hash requires the validated tombstone artifact",
            );
        }
        (false, Some(_)) => {
            return invalid(
                "result.retention_tombstone_sha256",
                "no new tombstone artifact is expected for this revision",
            );
        }
        (false, None) => {}
    }
    Ok(())
}

fn validate_monotonic_optional_hash(
    field: &str,
    previous: Option<&str>,
    current: Option<&str>,
) -> Result<(), Rt0ControlError> {
    match (previous, current) {
        (Some(previous), Some(current)) => require_exact(field, previous, current),
        (Some(_), None) => invalid(
            field,
            "successor result removed an immutable lifecycle hash",
        ),
        (None, Some(current)) => {
            canonical_hash(field, current)?;
            Ok(())
        }
        (None, None) => Ok(()),
    }
}

fn validate_advancing_tombstone_hash(
    field: &str,
    previous: Option<&str>,
    current: Option<&str>,
) -> Result<(), Rt0ControlError> {
    match (previous, current) {
        (Some(_), None) => invalid(
            field,
            "successor result removed an immutable tombstone-chain head",
        ),
        (Some(previous), Some(current)) => {
            canonical_hash(field, previous)?;
            canonical_hash(field, current)?;
            Ok(())
        }
        (None, Some(current)) => {
            canonical_hash(field, current)?;
            Ok(())
        }
        (None, None) => Ok(()),
    }
}

fn validate_result_accounting(value: &Rt0Result) -> Result<(), Rt0ControlError> {
    let accepted = counter_value(&value.metrics, "accepted_records")?;
    let complete = counter_value(&value.metrics, "complete_frames")?;
    let persisted = counter_value(&value.metrics, "persisted_records")?;
    let forwarded = counter_value(&value.metrics, "forwarded_records")?;
    let verified = counter_value(&value.metrics, "verified_records")?;
    if accepted > complete || persisted > accepted || forwarded > accepted || verified > persisted {
        return invalid(
            "result.metrics.counters",
            "complete/accepted/persisted/forwarded/verified accounting is inconsistent",
        );
    }
    if !value.contact.provider_contacted
        && (complete != 0 || accepted != 0 || persisted != 0 || !value.raw_objects.is_empty())
    {
        return invalid(
            "result.contact.provider_contacted",
            "a non-contact result cannot contain provider frames or raw objects",
        );
    }
    Ok(())
}

fn validate_contact_accounting(
    value: &Rt0ContactAccounting,
    metrics: &Rt0Metrics,
    status: Rt0ResultStatus,
) -> Result<(), Rt0ControlError> {
    if value.credential_used_or_transmitted
        || value.connection_attempted != value.provider_contacted
        || value.info_command_sent && !value.connection_attempted
        || value.data_command_sent && !value.connection_attempted
        || value.waveform_payload_requested != value.data_command_sent
        || value.waveform_payload_received && !value.waveform_payload_requested
    {
        return invalid(
            "result.contact",
            "contact/request/receipt ordering is inconsistent or a credential was used",
        );
    }
    if matches!(status, Rt0ResultStatus::FailedBeforeContact) && value.provider_contacted {
        return invalid(
            "result.status",
            "failed-before-contact cannot report provider contact",
        );
    }
    if matches!(status, Rt0ResultStatus::CompletedBounded)
        && (!value.provider_contacted || !value.waveform_payload_requested)
    {
        return invalid(
            "result.status",
            "completed-bounded requires provider contact and one waveform payload request",
        );
    }
    let attempts = counter_value(metrics, "connection_attempts")?;
    if (attempts > 0) != value.connection_attempted {
        return invalid(
            "result.metrics.connection_attempts",
            "connection-attempt counter disagrees with contact accounting",
        );
    }
    let start = scalar_value(metrics, "actual_start_utc_unix_nanos")?;
    let stop = scalar_value(metrics, "actual_stop_utc_unix_nanos")?;
    let duration = scalar_value(metrics, "monotonic_run_duration_nanos")?;
    if stop.is_none()
        || start.is_some() != value.connection_attempted
        || duration.is_some() != start.is_some()
    {
        return invalid(
            "result.metrics.scalars",
            "start/stop/duration availability disagrees with contact accounting",
        );
    }
    if let (Some(start), Some(stop)) = (start, stop)
        && stop < start
    {
        return invalid(
            "result.metrics.actual_stop_utc_unix_nanos",
            "stop precedes start",
        );
    }
    Ok(())
}

fn validate_metrics(value: &Rt0Metrics) -> Result<(), Rt0ControlError> {
    require_exact(
        "metrics.schema_version",
        RT0_METRICS_SCHEMA,
        &value.schema_version,
    )?;
    if value.counters.len() != RT0_COUNTER_IDS.len() {
        return invalid("metrics.counters", "complete fixed counter set is required");
    }
    for (index, (metric, expected)) in value.counters.iter().zip(RT0_COUNTER_IDS).enumerate() {
        require_exact(
            &format!("metrics.counters[{index}].id"),
            expected,
            &metric.id,
        )?;
    }
    if value.scalars.len() != RT0_SCALAR_IDS.len() {
        return invalid("metrics.scalars", "complete fixed scalar set is required");
    }
    for (index, (metric, (expected_id, expected_unit))) in
        value.scalars.iter().zip(RT0_SCALAR_IDS).enumerate()
    {
        require_exact(
            &format!("metrics.scalars[{index}].id"),
            expected_id,
            &metric.id,
        )?;
        if metric.unit != expected_unit {
            return invalid(
                &format!("metrics.scalars[{index}].unit"),
                "scalar unit mismatch",
            );
        }
    }
    if value.histograms.len() != RT0_DURATION_HISTOGRAM_IDS.len() + RT0_BYTE_HISTOGRAM_IDS.len() {
        return invalid(
            "metrics.histograms",
            "complete fixed histogram set is required",
        );
    }
    for (index, expected) in RT0_DURATION_HISTOGRAM_IDS.iter().enumerate() {
        validate_histogram(
            &value.histograms[index],
            expected,
            Rt0MetricUnit::Microseconds,
            &RT0_DURATION_HISTOGRAM_BOUNDS,
            &format!("metrics.histograms[{index}]"),
        )?;
    }
    for (offset, expected) in RT0_BYTE_HISTOGRAM_IDS.iter().enumerate() {
        let index = RT0_DURATION_HISTOGRAM_IDS.len() + offset;
        validate_histogram(
            &value.histograms[index],
            expected,
            Rt0MetricUnit::Bytes,
            &RT0_BYTE_HISTOGRAM_BOUNDS,
            &format!("metrics.histograms[{index}]"),
        )?;
    }
    if value.clock_states.len() != RT0_CLOCK_STATE_IDS.len() {
        return invalid(
            "metrics.clock_states",
            "complete fixed clock-state set is required",
        );
    }
    for (index, (metric, expected)) in value
        .clock_states
        .iter()
        .zip(RT0_CLOCK_STATE_IDS)
        .enumerate()
    {
        require_exact(
            &format!("metrics.clock_states[{index}].state"),
            expected,
            &metric.state,
        )?;
    }
    validate_clock_observation(value)?;
    require_exact(
        "metrics.data_age.id",
        "provider_record_end_to_local_receipt_age_micros",
        &value.data_age.id,
    )?;
    if value.data_age.unit != Rt0MetricUnit::Microseconds
        || value.data_age.upper_bounds_inclusive != RT0_DURATION_HISTOGRAM_BOUNDS
        || value.data_age.bucket_counts_with_overflow.len()
            != RT0_DURATION_HISTOGRAM_BOUNDS.len() + 1
        || value.data_age.called_network_latency
    {
        return invalid(
            "metrics.data_age",
            "conditional data-age buckets/unit/claim are invalid",
        );
    }
    let sample_count = checked_sum(
        "metrics.data_age.bucket_counts_with_overflow",
        &value.data_age.bucket_counts_with_overflow,
    )?;
    compare_u64(
        "metrics.data_age.sample_count",
        sample_count,
        value.data_age.sample_count,
    )?;
    checked_sum(
        "metrics.data_age.total_classified_samples",
        &[
            value.data_age.sample_count,
            value.data_age.missing_samples,
            value.data_age.suppressed_negative_or_uncertain_samples,
        ],
    )?;
    if value.percentiles_reported || value.floating_point_means_reported {
        return invalid(
            "metrics.derived_statistics",
            "RT0 fixed metrics do not report percentiles or floating-point means",
        );
    }
    Ok(())
}

fn validate_clock_observation(value: &Rt0Metrics) -> Result<(), Rt0ControlError> {
    let observation = &value.clock_observation;
    let has_observation = observation.observed_samples > 0;
    if observation.unit != Rt0MetricUnit::Microseconds
        || observation.maximum_absolute_offset_micros.is_some() != has_observation
        || observation.maximum_uncertainty_micros.is_some() != has_observation
    {
        return invalid(
            "metrics.clock_observation",
            "clock unit or observed offset/uncertainty availability is inconsistent",
        );
    }
    let classified = value.clock_states.iter().try_fold(0_u64, |sum, metric| {
        sum.checked_add(metric.count)
            .ok_or_else(|| Rt0ControlError::InvalidField {
                field: "metrics.clock_states.count".to_owned(),
                reason: "metric count overflowed u64".to_owned(),
            })
    })?;
    let accounted = checked_sum(
        "metrics.clock_observation.samples",
        &[observation.observed_samples, observation.missing_samples],
    )?;
    compare_u64("metrics.clock_observation.samples", classified, accounted)
}

fn validate_histogram(
    value: &Rt0HistogramMetric,
    expected_id: &str,
    expected_unit: Rt0MetricUnit,
    expected_bounds: &[u64],
    field: &str,
) -> Result<(), Rt0ControlError> {
    require_exact(&format!("{field}.id"), expected_id, &value.id)?;
    if value.unit != expected_unit
        || value.upper_bounds_inclusive != expected_bounds
        || value.bucket_counts_with_overflow.len() != expected_bounds.len() + 1
    {
        return invalid(
            field,
            "histogram unit, bounds, or overflow bucket is invalid",
        );
    }
    let sample_count = checked_sum(
        &format!("{field}.bucket_counts_with_overflow"),
        &value.bucket_counts_with_overflow,
    )?;
    compare_u64(
        &format!("{field}.sample_count"),
        sample_count,
        value.sample_count,
    )?;
    checked_sum(
        &format!("{field}.total_classified_samples"),
        &[value.sample_count, value.missing_samples],
    )?;
    Ok(())
}

fn counter_value(value: &Rt0Metrics, id: &str) -> Result<u64, Rt0ControlError> {
    value
        .counters
        .iter()
        .find(|metric| metric.id == id)
        .map(|metric| metric.value)
        .ok_or_else(|| Rt0ControlError::InvalidField {
            field: format!("metrics.counter.{id}"),
            reason: "required counter is absent".to_owned(),
        })
}

fn scalar_value(value: &Rt0Metrics, id: &str) -> Result<Option<u64>, Rt0ControlError> {
    value
        .scalars
        .iter()
        .find(|metric| metric.id == id)
        .map(|metric| metric.value)
        .ok_or_else(|| Rt0ControlError::InvalidField {
            field: format!("metrics.scalar.{id}"),
            reason: "required scalar is absent".to_owned(),
        })
}

/// Actor role copied from the activation's named assignments.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Rt0RevocationActorRole {
    OperationsOwner,
    IncidentOwner,
    DataProvenanceOwner,
}

/// Immutable single-use activation revocation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rt0Revocation {
    pub schema_version: String,
    pub activation_registration_id: String,
    pub activation_sha256: String,
    pub control_registration_id: String,
    pub control_registration_sha256: String,
    pub result_sha256: String,
    pub actor_role: Rt0RevocationActorRole,
    pub actor_named_identity: String,
    pub effective_utc_unix_nanos: i64,
    pub reason: Rt0StopReason,
    pub last_durable_event_sha256: Option<String>,
    pub last_durable_record_sha256: Option<String>,
    pub automatic_retry_permitted: bool,
    pub same_activation_reuse_permitted: bool,
    pub new_contact_requires_new_activation_and_all_approvals: bool,
    pub claims: Rt0ClaimLimits,
}

pub type ValidatedRt0Revocation = ValidatedRt0Artifact<Rt0Revocation>;

pub fn prepare_rt0_revocation(
    record: Rt0Revocation,
    activation: &ValidatedRawCaptureActivation,
    control: &ValidatedRt0ControlRegistration,
    result: &ValidatedRt0Result,
) -> Result<ValidatedRt0Revocation, Rt0ControlError> {
    let canonical_bytes = canonical_json(&record, "RT0 revocation")?;
    validate_revocation(&record, activation, control, result)?;
    Ok(ValidatedRt0Artifact {
        canonical_sha256: sha256(&canonical_bytes),
        canonical_bytes,
        record,
    })
}

pub fn verify_rt0_revocation_bytes(
    bytes: &[u8],
    activation: &ValidatedRawCaptureActivation,
    control: &ValidatedRt0ControlRegistration,
    result: &ValidatedRt0Result,
) -> Result<ValidatedRt0Revocation, Rt0ControlError> {
    let record: Rt0Revocation = parse_canonical(bytes, "RT0 revocation")?;
    validate_revocation(&record, activation, control, result)?;
    Ok(ValidatedRt0Artifact {
        record,
        canonical_bytes: bytes.to_vec(),
        canonical_sha256: sha256(bytes),
    })
}

fn validate_revocation(
    value: &Rt0Revocation,
    activation: &ValidatedRawCaptureActivation,
    control: &ValidatedRt0ControlRegistration,
    result: &ValidatedRt0Result,
) -> Result<(), Rt0ControlError> {
    require_exact(
        "revocation.schema_version",
        RT0_REVOCATION_SCHEMA,
        &value.schema_version,
    )?;
    validate_artifact_bindings(
        "revocation",
        &value.activation_registration_id,
        &value.activation_sha256,
        &value.control_registration_id,
        &value.control_registration_sha256,
        activation,
        control,
    )?;
    require_exact(
        "revocation.result_sha256",
        &result.canonical_sha256().to_hex(),
        &canonical_hash("revocation.result_sha256", &value.result_sha256)?,
    )?;
    let expected_actor = match value.actor_role {
        Rt0RevocationActorRole::OperationsOwner => &activation.record().operations.stop_owner,
        Rt0RevocationActorRole::IncidentOwner => &activation.record().operations.incident_owner,
        Rt0RevocationActorRole::DataProvenanceOwner => {
            &activation
                .record()
                .identity
                .reviews
                .data_provenance
                .reviewer
        }
    };
    validate_text(
        "revocation.actor_named_identity",
        &value.actor_named_identity,
    )?;
    require_exact(
        "revocation.actor_named_identity",
        expected_actor,
        &value.actor_named_identity,
    )?;
    validate_utc(
        "revocation.effective_utc_unix_nanos",
        value.effective_utc_unix_nanos,
    )?;
    if let Some(stop) = scalar_value(&result.record.metrics, "actual_stop_utc_unix_nanos")?
        && u64::try_from(value.effective_utc_unix_nanos).unwrap_or(0) < stop
    {
        return invalid(
            "revocation.effective_utc_unix_nanos",
            "revocation precedes the terminal result observation",
        );
    }
    if value.reason != result.record.stop_reason {
        return invalid(
            "revocation.reason",
            "revocation reason differs from the result",
        );
    }
    for (field, hash) in [
        (
            "revocation.last_durable_event_sha256",
            &value.last_durable_event_sha256,
        ),
        (
            "revocation.last_durable_record_sha256",
            &value.last_durable_record_sha256,
        ),
    ] {
        if let Some(hash) = hash {
            canonical_hash(field, hash)?;
        }
    }
    if value.automatic_retry_permitted
        || value.same_activation_reuse_permitted
        || !value.new_contact_requires_new_activation_and_all_approvals
        || value.claims != Rt0ClaimLimits::conservative()
    {
        return invalid(
            "revocation.safety",
            "single-use no-retry revocation and conservative claims are required",
        );
    }
    Ok(())
}

/// Why a separately approved manual deletion may begin.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Rt0DeletionReason {
    ExpiryReached,
    ApprovedEarlyDeletion,
}

/// Whether the deletion registration met the activation deadline. A late
/// registration remains readable so cleanup can proceed, but is an incident.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Rt0DeletionDeadlineState {
    OnTime,
    LateIncident,
}

/// Immutable registration for one exact manual whole-object deletion attempt.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rt0DeletionRegistration {
    pub schema_version: String,
    pub deletion_registration_id: String,
    pub attempt_ordinal: u64,
    pub previous_tombstone_sha256: Option<String>,
    pub activation_registration_id: String,
    pub activation_sha256: String,
    pub control_registration_id: String,
    pub control_registration_sha256: String,
    pub result_sha256: String,
    pub revocation_sha256: String,
    pub registered_utc_unix_nanos: i64,
    pub operations_actor_named_identity: String,
    pub data_provenance_actor_named_identity: String,
    pub reason: Rt0DeletionReason,
    pub deadline_state: Rt0DeletionDeadlineState,
    pub early_deletion_approval: Option<ActivationEvidenceReference>,
    pub retention_expiry_utc_unix_nanos: i64,
    pub deletion_deadline_utc_unix_nanos: i64,
    pub capture_root_identity_sha256: String,
    pub ledger_root_identity_sha256: String,
    pub output_root_identity_sha256: String,
    pub retention_root_identity_sha256: String,
    pub raw_inventory: Vec<Rt0RawObjectReference>,
    pub raw_inventory_sha256: String,
    pub automatic_deletion: bool,
    pub secure_erasure_claimed: bool,
    pub claims: Rt0ClaimLimits,
}

pub type ValidatedRt0DeletionRegistration = ValidatedRt0Artifact<Rt0DeletionRegistration>;

pub fn prepare_rt0_deletion_registration(
    record: Rt0DeletionRegistration,
    activation: &ValidatedRawCaptureActivation,
    control: &ValidatedRt0ControlRegistration,
    result: &ValidatedRt0Result,
    revocation: &ValidatedRt0Revocation,
    previous_tombstone: Option<&ValidatedRt0RetentionTombstone>,
) -> Result<ValidatedRt0DeletionRegistration, Rt0ControlError> {
    let canonical_bytes = canonical_json(&record, "RT0 deletion registration")?;
    validate_deletion_registration(
        &record,
        activation,
        control,
        result,
        revocation,
        previous_tombstone,
    )?;
    Ok(ValidatedRt0Artifact {
        canonical_sha256: sha256(&canonical_bytes),
        canonical_bytes,
        record,
    })
}

pub fn verify_rt0_deletion_registration_bytes(
    bytes: &[u8],
    activation: &ValidatedRawCaptureActivation,
    control: &ValidatedRt0ControlRegistration,
    result: &ValidatedRt0Result,
    revocation: &ValidatedRt0Revocation,
    previous_tombstone: Option<&ValidatedRt0RetentionTombstone>,
) -> Result<ValidatedRt0DeletionRegistration, Rt0ControlError> {
    let record: Rt0DeletionRegistration = parse_canonical(bytes, "RT0 deletion registration")?;
    validate_deletion_registration(
        &record,
        activation,
        control,
        result,
        revocation,
        previous_tombstone,
    )?;
    Ok(ValidatedRt0Artifact {
        record,
        canonical_bytes: bytes.to_vec(),
        canonical_sha256: sha256(bytes),
    })
}

fn validate_deletion_registration(
    value: &Rt0DeletionRegistration,
    activation: &ValidatedRawCaptureActivation,
    control: &ValidatedRt0ControlRegistration,
    result: &ValidatedRt0Result,
    revocation: &ValidatedRt0Revocation,
    previous_tombstone: Option<&ValidatedRt0RetentionTombstone>,
) -> Result<(), Rt0ControlError> {
    require_exact(
        "deletion_registration.schema_version",
        RT0_DELETION_REGISTRATION_SCHEMA,
        &value.schema_version,
    )?;
    validate_registration_id(
        "deletion_registration.deletion_registration_id",
        &value.deletion_registration_id,
    )?;
    if value.deletion_registration_id == activation.registration_id()
        || value.deletion_registration_id == control.record.control_registration_id
    {
        return invalid(
            "deletion_registration.deletion_registration_id",
            "deletion, activation, and control IDs must differ",
        );
    }
    validate_deletion_attempt(value, result, previous_tombstone)?;
    validate_artifact_bindings(
        "deletion_registration",
        &value.activation_registration_id,
        &value.activation_sha256,
        &value.control_registration_id,
        &value.control_registration_sha256,
        activation,
        control,
    )?;
    require_exact(
        "deletion_registration.result_sha256",
        &result.canonical_sha256().to_hex(),
        &canonical_hash("deletion_registration.result_sha256", &value.result_sha256)?,
    )?;
    require_exact(
        "deletion_registration.revocation_sha256",
        &revocation.canonical_sha256().to_hex(),
        &canonical_hash(
            "deletion_registration.revocation_sha256",
            &value.revocation_sha256,
        )?,
    )?;
    if result.record.revision == 1 {
        require_exact(
            "deletion_registration.revocation.result_sha256",
            &result.canonical_sha256().to_hex(),
            &revocation.record.result_sha256,
        )?;
    } else {
        require_exact(
            "deletion_registration.result.revocation_sha256",
            &revocation.canonical_sha256().to_hex(),
            result.record.revocation_sha256.as_deref().ok_or_else(|| {
                Rt0ControlError::InvalidField {
                    field: "deletion_registration.result.revocation_sha256".to_owned(),
                    reason: "successor result lacks the activation revocation".to_owned(),
                }
            })?,
        )?;
    }
    validate_utc(
        "deletion_registration.registered_utc_unix_nanos",
        value.registered_utc_unix_nanos,
    )?;
    if value.registered_utc_unix_nanos < revocation.record.effective_utc_unix_nanos {
        return invalid(
            "deletion_registration.registered_utc_unix_nanos",
            "deletion registration precedes activation revocation",
        );
    }
    validate_text(
        "deletion_registration.operations_actor_named_identity",
        &value.operations_actor_named_identity,
    )?;
    validate_text(
        "deletion_registration.data_provenance_actor_named_identity",
        &value.data_provenance_actor_named_identity,
    )?;
    require_exact(
        "deletion_registration.operations_actor_named_identity",
        &activation.record().operations.stop_owner,
        &value.operations_actor_named_identity,
    )?;
    require_exact(
        "deletion_registration.data_provenance_actor_named_identity",
        &activation
            .record()
            .identity
            .reviews
            .data_provenance
            .reviewer,
        &value.data_provenance_actor_named_identity,
    )?;
    compare_i64(
        "deletion_registration.retention_expiry_utc_unix_nanos",
        activation
            .record()
            .retention
            .retention_expiry_utc_unix_nanos,
        value.retention_expiry_utc_unix_nanos,
    )?;
    compare_i64(
        "deletion_registration.deletion_deadline_utc_unix_nanos",
        activation
            .record()
            .retention
            .deletion_deadline_utc_unix_nanos,
        value.deletion_deadline_utc_unix_nanos,
    )?;
    match value.reason {
        Rt0DeletionReason::ExpiryReached => {
            if value.registered_utc_unix_nanos < value.retention_expiry_utc_unix_nanos
                || value.early_deletion_approval.is_some()
            {
                return invalid(
                    "deletion_registration.reason",
                    "expiry deletion requires reached expiry and no early approval",
                );
            }
        }
        Rt0DeletionReason::ApprovedEarlyDeletion => {
            if value.registered_utc_unix_nanos >= value.retention_expiry_utc_unix_nanos {
                return invalid(
                    "deletion_registration.reason",
                    "early deletion must be registered before expiry",
                );
            }
            let approval = value.early_deletion_approval.as_ref().ok_or_else(|| {
                Rt0ControlError::InvalidField {
                    field: "deletion_registration.early_deletion_approval".to_owned(),
                    reason: "approved early deletion requires immutable approval".to_owned(),
                }
            })?;
            validate_reference("deletion_registration.early_deletion_approval", approval)?;
        }
    }
    let expected_deadline_state =
        if value.registered_utc_unix_nanos <= value.deletion_deadline_utc_unix_nanos {
            Rt0DeletionDeadlineState::OnTime
        } else {
            Rt0DeletionDeadlineState::LateIncident
        };
    if value.deadline_state != expected_deadline_state {
        return invalid(
            "deletion_registration.deadline_state",
            "deadline state disagrees with registered UTC",
        );
    }
    for (field, expected, observed) in [
        (
            "deletion_registration.capture_root_identity_sha256",
            &activation.record().host.capture_root_identity_sha256,
            &value.capture_root_identity_sha256,
        ),
        (
            "deletion_registration.ledger_root_identity_sha256",
            &activation.record().host.ledger_root_identity_sha256,
            &value.ledger_root_identity_sha256,
        ),
        (
            "deletion_registration.output_root_identity_sha256",
            &activation.record().operations.output_root_identity_sha256,
            &value.output_root_identity_sha256,
        ),
        (
            "deletion_registration.retention_root_identity_sha256",
            &control.record.retention_root_identity_sha256,
            &value.retention_root_identity_sha256,
        ),
    ] {
        require_exact(field, expected, observed)?;
    }
    validate_raw_objects(&value.raw_inventory, false)?;
    let expected_inventory = match previous_tombstone {
        None => result.record.raw_objects.clone(),
        Some(previous) => remaining_inventory(previous.record()),
    };
    if value.raw_inventory != expected_inventory {
        return invalid(
            "deletion_registration.raw_inventory",
            "deletion inventory differs from the exact current remaining inventory",
        );
    }
    require_exact(
        "deletion_registration.raw_inventory_sha256",
        &rt0_raw_inventory_sha256(&value.raw_inventory)?,
        &canonical_hash(
            "deletion_registration.raw_inventory_sha256",
            &value.raw_inventory_sha256,
        )?,
    )?;
    if value.automatic_deletion
        || value.secure_erasure_claimed
        || value.claims != Rt0ClaimLimits::conservative()
    {
        return invalid(
            "deletion_registration.safety",
            "manual whole-object deletion without secure-erasure claims is required",
        );
    }
    Ok(())
}

fn validate_deletion_attempt(
    value: &Rt0DeletionRegistration,
    result: &ValidatedRt0Result,
    previous: Option<&ValidatedRt0RetentionTombstone>,
) -> Result<(), Rt0ControlError> {
    match (
        value.attempt_ordinal,
        &value.previous_tombstone_sha256,
        previous,
    ) {
        (1, None, None) => {
            if result.record.retention_tombstone_sha256.is_some() {
                return invalid(
                    "deletion_registration.previous_tombstone_sha256",
                    "first deletion attempt cannot follow a result that already binds a tombstone",
                );
            }
        }
        (1, _, _) => {
            return invalid(
                "deletion_registration.attempt_ordinal",
                "attempt 1 has no predecessor tombstone",
            );
        }
        (_, Some(hash), Some(previous)) => {
            let expected_ordinal = previous
                .record
                .deletion_attempt_ordinal
                .checked_add(1)
                .ok_or_else(|| Rt0ControlError::InvalidField {
                    field: "deletion_registration.attempt_ordinal".to_owned(),
                    reason: "deletion attempt ordinal overflowed u64".to_owned(),
                })?;
            compare_u64(
                "deletion_registration.attempt_ordinal",
                expected_ordinal,
                value.attempt_ordinal,
            )?;
            require_exact(
                "deletion_registration.previous_tombstone_sha256",
                &previous.canonical_sha256().to_hex(),
                &canonical_hash("deletion_registration.previous_tombstone_sha256", hash)?,
            )?;
            if !previous.record.incident_required
                || !previous.record.new_deletion_registration_required
            {
                return invalid(
                    "deletion_registration.previous_tombstone_sha256",
                    "a successor deletion attempt requires a failed predecessor tombstone",
                );
            }
            require_exact(
                "deletion_registration.result_tombstone_sha256",
                &previous.canonical_sha256().to_hex(),
                result
                    .record
                    .retention_tombstone_sha256
                    .as_deref()
                    .ok_or_else(|| Rt0ControlError::InvalidField {
                        field: "deletion_registration.result_tombstone_sha256".to_owned(),
                        reason: "successor deletion result lacks predecessor tombstone".to_owned(),
                    })?,
            )?;
            let remaining = remaining_inventory(previous.record());
            compare_u64(
                "deletion_registration.result_remaining_objects",
                u64::try_from(remaining.len()).unwrap_or(u64::MAX),
                scalar_value(&result.record.metrics, "raw_objects_remaining_at_report")?
                    .ok_or_else(|| Rt0ControlError::InvalidField {
                        field: "deletion_registration.result_remaining_objects".to_owned(),
                        reason: "result lacks remaining-object count".to_owned(),
                    })?,
            )?;
            if value.registered_utc_unix_nanos < previous.record.finalized_utc_unix_nanos {
                return invalid(
                    "deletion_registration.registered_utc_unix_nanos",
                    "successor deletion registration precedes predecessor tombstone",
                );
            }
        }
        (_, None, Some(_)) | (_, Some(_), None) | (_, None, None) => {
            return invalid(
                "deletion_registration.previous_tombstone_sha256",
                "successor deletion requires the validated predecessor tombstone and exact hash",
            );
        }
    }
    Ok(())
}

/// Create-new evidence written and read back before a destructive call.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rt0DeletionIntent {
    pub schema_version: String,
    pub deletion_registration_id: String,
    pub deletion_attempt_ordinal: u64,
    pub deletion_registration_sha256: String,
    pub activation_registration_id: String,
    pub activation_sha256: String,
    pub control_registration_id: String,
    pub control_registration_sha256: String,
    pub created_utc_unix_nanos: i64,
    pub operations_actor_named_identity: String,
    pub data_provenance_actor_named_identity: String,
    pub raw_inventory: Vec<Rt0RawObjectReference>,
    pub raw_inventory_sha256: String,
    pub destructive_operation_started: bool,
    pub claims: Rt0ClaimLimits,
}

pub type ValidatedRt0DeletionIntent = ValidatedRt0Artifact<Rt0DeletionIntent>;

pub fn prepare_rt0_deletion_intent(
    record: Rt0DeletionIntent,
    activation: &ValidatedRawCaptureActivation,
    control: &ValidatedRt0ControlRegistration,
    deletion: &ValidatedRt0DeletionRegistration,
) -> Result<ValidatedRt0DeletionIntent, Rt0ControlError> {
    let canonical_bytes = canonical_json(&record, "RT0 deletion intent")?;
    validate_deletion_intent(&record, activation, control, deletion)?;
    Ok(ValidatedRt0Artifact {
        canonical_sha256: sha256(&canonical_bytes),
        canonical_bytes,
        record,
    })
}

pub fn verify_rt0_deletion_intent_bytes(
    bytes: &[u8],
    activation: &ValidatedRawCaptureActivation,
    control: &ValidatedRt0ControlRegistration,
    deletion: &ValidatedRt0DeletionRegistration,
) -> Result<ValidatedRt0DeletionIntent, Rt0ControlError> {
    let record: Rt0DeletionIntent = parse_canonical(bytes, "RT0 deletion intent")?;
    validate_deletion_intent(&record, activation, control, deletion)?;
    Ok(ValidatedRt0Artifact {
        record,
        canonical_bytes: bytes.to_vec(),
        canonical_sha256: sha256(bytes),
    })
}

fn validate_deletion_intent(
    value: &Rt0DeletionIntent,
    activation: &ValidatedRawCaptureActivation,
    control: &ValidatedRt0ControlRegistration,
    deletion: &ValidatedRt0DeletionRegistration,
) -> Result<(), Rt0ControlError> {
    require_exact(
        "deletion_intent.schema_version",
        RT0_DELETION_INTENT_SCHEMA,
        &value.schema_version,
    )?;
    validate_artifact_bindings(
        "deletion_intent",
        &value.activation_registration_id,
        &value.activation_sha256,
        &value.control_registration_id,
        &value.control_registration_sha256,
        activation,
        control,
    )?;
    require_exact(
        "deletion_intent.deletion_registration_id",
        &deletion.record.deletion_registration_id,
        &value.deletion_registration_id,
    )?;
    compare_u64(
        "deletion_intent.deletion_attempt_ordinal",
        deletion.record.attempt_ordinal,
        value.deletion_attempt_ordinal,
    )?;
    require_exact(
        "deletion_intent.deletion_registration_sha256",
        &deletion.canonical_sha256().to_hex(),
        &canonical_hash(
            "deletion_intent.deletion_registration_sha256",
            &value.deletion_registration_sha256,
        )?,
    )?;
    validate_utc(
        "deletion_intent.created_utc_unix_nanos",
        value.created_utc_unix_nanos,
    )?;
    if value.created_utc_unix_nanos < deletion.record.registered_utc_unix_nanos {
        return invalid(
            "deletion_intent.created_utc_unix_nanos",
            "intent precedes deletion registration",
        );
    }
    for (field, expected, observed) in [
        (
            "deletion_intent.operations_actor_named_identity",
            &deletion.record.operations_actor_named_identity,
            &value.operations_actor_named_identity,
        ),
        (
            "deletion_intent.data_provenance_actor_named_identity",
            &deletion.record.data_provenance_actor_named_identity,
            &value.data_provenance_actor_named_identity,
        ),
    ] {
        require_exact(field, expected, observed)?;
    }
    if value.raw_inventory != deletion.record.raw_inventory {
        return invalid(
            "deletion_intent.raw_inventory",
            "intent inventory differs from deletion registration",
        );
    }
    require_exact(
        "deletion_intent.raw_inventory_sha256",
        &deletion.record.raw_inventory_sha256,
        &value.raw_inventory_sha256,
    )?;
    if value.destructive_operation_started || value.claims != Rt0ClaimLimits::conservative() {
        return invalid(
            "deletion_intent.safety",
            "intent must precede mutation and retain conservative claims",
        );
    }
    Ok(())
}

/// One registered object deletion outcome.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Rt0DeletionOutcomeDisposition {
    Deleted,
    AlreadyMissing,
    Failed,
    NotAttemptedAfterFailure,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rt0DeletionOutcome {
    pub object: Rt0RawObjectReference,
    pub disposition: Rt0DeletionOutcomeDisposition,
}

/// Final create-new tombstone for one exact deletion intent.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rt0RetentionTombstone {
    pub schema_version: String,
    pub deletion_registration_id: String,
    pub deletion_attempt_ordinal: u64,
    pub deletion_registration_sha256: String,
    pub deletion_intent_sha256: String,
    pub activation_registration_id: String,
    pub activation_sha256: String,
    pub control_registration_id: String,
    pub control_registration_sha256: String,
    pub finalized_utc_unix_nanos: i64,
    pub operations_actor_named_identity: String,
    pub data_provenance_actor_named_identity: String,
    pub reason: Rt0DeletionReason,
    pub outcomes: Vec<Rt0DeletionOutcome>,
    pub raw_objects_remaining: u64,
    pub incident_required: bool,
    pub new_deletion_registration_required: bool,
    pub secure_erasure_claimed: bool,
    pub prior_result_sha256: String,
    pub claims: Rt0ClaimLimits,
}

pub type ValidatedRt0RetentionTombstone = ValidatedRt0Artifact<Rt0RetentionTombstone>;

pub fn prepare_rt0_retention_tombstone(
    record: Rt0RetentionTombstone,
    activation: &ValidatedRawCaptureActivation,
    control: &ValidatedRt0ControlRegistration,
    deletion: &ValidatedRt0DeletionRegistration,
    intent: &ValidatedRt0DeletionIntent,
    result: &ValidatedRt0Result,
) -> Result<ValidatedRt0RetentionTombstone, Rt0ControlError> {
    let canonical_bytes = canonical_json(&record, "RT0 retention tombstone")?;
    validate_tombstone(&record, activation, control, deletion, intent, result)?;
    Ok(ValidatedRt0Artifact {
        canonical_sha256: sha256(&canonical_bytes),
        canonical_bytes,
        record,
    })
}

pub fn verify_rt0_retention_tombstone_bytes(
    bytes: &[u8],
    activation: &ValidatedRawCaptureActivation,
    control: &ValidatedRt0ControlRegistration,
    deletion: &ValidatedRt0DeletionRegistration,
    intent: &ValidatedRt0DeletionIntent,
    result: &ValidatedRt0Result,
) -> Result<ValidatedRt0RetentionTombstone, Rt0ControlError> {
    let record: Rt0RetentionTombstone = parse_canonical(bytes, "RT0 retention tombstone")?;
    validate_tombstone(&record, activation, control, deletion, intent, result)?;
    Ok(ValidatedRt0Artifact {
        record,
        canonical_bytes: bytes.to_vec(),
        canonical_sha256: sha256(bytes),
    })
}

fn validate_tombstone(
    value: &Rt0RetentionTombstone,
    activation: &ValidatedRawCaptureActivation,
    control: &ValidatedRt0ControlRegistration,
    deletion: &ValidatedRt0DeletionRegistration,
    intent: &ValidatedRt0DeletionIntent,
    result: &ValidatedRt0Result,
) -> Result<(), Rt0ControlError> {
    require_exact(
        "tombstone.schema_version",
        RT0_RETENTION_TOMBSTONE_SCHEMA,
        &value.schema_version,
    )?;
    validate_artifact_bindings(
        "tombstone",
        &value.activation_registration_id,
        &value.activation_sha256,
        &value.control_registration_id,
        &value.control_registration_sha256,
        activation,
        control,
    )?;
    require_exact(
        "tombstone.deletion_registration_id",
        &deletion.record.deletion_registration_id,
        &value.deletion_registration_id,
    )?;
    compare_u64(
        "tombstone.deletion_attempt_ordinal",
        deletion.record.attempt_ordinal,
        value.deletion_attempt_ordinal,
    )?;
    require_exact(
        "tombstone.deletion_registration_sha256",
        &deletion.canonical_sha256().to_hex(),
        &canonical_hash(
            "tombstone.deletion_registration_sha256",
            &value.deletion_registration_sha256,
        )?,
    )?;
    require_exact(
        "tombstone.deletion_intent_sha256",
        &intent.canonical_sha256().to_hex(),
        &canonical_hash(
            "tombstone.deletion_intent_sha256",
            &value.deletion_intent_sha256,
        )?,
    )?;
    require_exact(
        "tombstone.deletion_result_sha256",
        &deletion.record.result_sha256,
        &result.canonical_sha256().to_hex(),
    )?;
    validate_utc(
        "tombstone.finalized_utc_unix_nanos",
        value.finalized_utc_unix_nanos,
    )?;
    if value.finalized_utc_unix_nanos < intent.record.created_utc_unix_nanos {
        return invalid(
            "tombstone.finalized_utc_unix_nanos",
            "tombstone precedes intent",
        );
    }
    for (field, expected, observed) in [
        (
            "tombstone.operations_actor_named_identity",
            &deletion.record.operations_actor_named_identity,
            &value.operations_actor_named_identity,
        ),
        (
            "tombstone.data_provenance_actor_named_identity",
            &deletion.record.data_provenance_actor_named_identity,
            &value.data_provenance_actor_named_identity,
        ),
    ] {
        require_exact(field, expected, observed)?;
    }
    if value.reason != deletion.record.reason
        || value.outcomes.len() != intent.record.raw_inventory.len()
    {
        return invalid(
            "tombstone.outcomes",
            "reason or exact one-outcome-per-inventory relation is invalid",
        );
    }
    let mut failure_seen = false;
    let mut remaining = 0_u64;
    for (index, (outcome, expected)) in value
        .outcomes
        .iter()
        .zip(&intent.record.raw_inventory)
        .enumerate()
    {
        if &outcome.object != expected {
            return invalid(
                &format!("tombstone.outcomes[{index}].object"),
                "outcome object differs from the registered inventory",
            );
        }
        match outcome.disposition {
            Rt0DeletionOutcomeDisposition::Deleted if !failure_seen => {}
            Rt0DeletionOutcomeDisposition::AlreadyMissing
            | Rt0DeletionOutcomeDisposition::Failed
                if !failure_seen =>
            {
                failure_seen = true;
                if outcome.disposition == Rt0DeletionOutcomeDisposition::Failed {
                    remaining =
                        remaining
                            .checked_add(1)
                            .ok_or_else(|| Rt0ControlError::InvalidField {
                                field: "tombstone.raw_objects_remaining".to_owned(),
                                reason: "remaining count overflowed u64".to_owned(),
                            })?;
                }
            }
            Rt0DeletionOutcomeDisposition::NotAttemptedAfterFailure if failure_seen => {
                remaining =
                    remaining
                        .checked_add(1)
                        .ok_or_else(|| Rt0ControlError::InvalidField {
                            field: "tombstone.raw_objects_remaining".to_owned(),
                            reason: "remaining count overflowed u64".to_owned(),
                        })?;
            }
            _ => {
                return invalid(
                    &format!("tombstone.outcomes[{index}].disposition"),
                    "deletion must stop after the first missing or failed object",
                );
            }
        }
    }
    compare_u64(
        "tombstone.raw_objects_remaining",
        remaining,
        value.raw_objects_remaining,
    )?;
    let deadline_missed =
        value.finalized_utc_unix_nanos > deletion.record.deletion_deadline_utc_unix_nanos;
    if value.incident_required != (failure_seen || deadline_missed)
        || value.new_deletion_registration_required != (remaining > 0)
        || value.secure_erasure_claimed
        || value.claims != Rt0ClaimLimits::conservative()
    {
        return invalid(
            "tombstone.safety",
            "incident/re-registration/remaining or secure-erasure/claim state is inconsistent",
        );
    }
    require_exact(
        "tombstone.prior_result_sha256",
        &result.canonical_sha256().to_hex(),
        &canonical_hash("tombstone.prior_result_sha256", &value.prior_result_sha256)?,
    )?;
    Ok(())
}

fn validate_artifact_bindings(
    prefix: &str,
    activation_id: &str,
    activation_sha256: &str,
    control_id: &str,
    control_sha256: &str,
    activation: &ValidatedRawCaptureActivation,
    control: &ValidatedRt0ControlRegistration,
) -> Result<(), Rt0ControlError> {
    require_exact(
        &format!("{prefix}.activation_registration_id"),
        activation.registration_id(),
        activation_id,
    )?;
    require_exact(
        &format!("{prefix}.activation_sha256"),
        &activation.canonical_sha256().to_hex(),
        &canonical_hash(&format!("{prefix}.activation_sha256"), activation_sha256)?,
    )?;
    require_exact(
        &format!("{prefix}.control_registration_id"),
        &control.record.control_registration_id,
        control_id,
    )?;
    require_exact(
        &format!("{prefix}.control_registration_sha256"),
        &control.canonical_sha256().to_hex(),
        &canonical_hash(
            &format!("{prefix}.control_registration_sha256"),
            control_sha256,
        )?,
    )
}

fn validate_references_sorted(
    field: &str,
    values: &[ActivationEvidenceReference],
    minimum: usize,
    maximum: usize,
) -> Result<(), Rt0ControlError> {
    if values.len() < minimum || values.len() > maximum {
        return invalid(field, "evidence-reference count is outside its bound");
    }
    for (index, value) in values.iter().enumerate() {
        validate_reference(&format!("{field}[{index}]"), value)?;
    }
    if values.windows(2).any(|pair| pair[0].id >= pair[1].id) {
        return invalid(
            field,
            "evidence references must be strictly ID-sorted and unique",
        );
    }
    Ok(())
}

fn validate_raw_objects(
    values: &[Rt0RawObjectReference],
    allow_empty: bool,
) -> Result<(), Rt0ControlError> {
    if values.len() > MAX_RT0_RAW_OBJECTS || (!allow_empty && values.is_empty()) {
        return invalid(
            "raw_inventory",
            "raw inventory is empty or exceeds 64 objects",
        );
    }
    for (index, value) in values.iter().enumerate() {
        validate_file_name(
            &format!("raw_inventory[{index}].file_name"),
            &value.file_name,
        )?;
        if value.bytes == 0 {
            return invalid(&format!("raw_inventory[{index}].bytes"), "object is empty");
        }
        let hash = canonical_hash(&format!("raw_inventory[{index}].sha256"), &value.sha256)?;
        let expected_name = match value.kind {
            Rt0RawObjectKind::Chunk => format!("{hash}.eewc"),
            Rt0RawObjectKind::Manifest => format!("{hash}.manifest.json"),
        };
        require_exact(
            &format!("raw_inventory[{index}].file_name"),
            &expected_name,
            &value.file_name,
        )?;
    }
    if values
        .windows(2)
        .any(|pair| pair[0].file_name >= pair[1].file_name)
    {
        return invalid(
            "raw_inventory",
            "raw objects must be strictly filename-sorted and unique",
        );
    }
    Ok(())
}

/// Returns SHA-256 over the canonical ordered raw-object inventory only.
pub fn rt0_raw_inventory_sha256(
    values: &[Rt0RawObjectReference],
) -> Result<String, Rt0ControlError> {
    validate_raw_objects(values, false)?;
    Ok(sha256(&canonical_json(values, "raw inventory")?).to_hex())
}

fn checked_sum(field: &str, values: &[u64]) -> Result<u64, Rt0ControlError> {
    values.iter().try_fold(0_u64, |sum, value| {
        sum.checked_add(*value)
            .ok_or_else(|| Rt0ControlError::InvalidField {
                field: field.to_owned(),
                reason: "metric count overflowed u64".to_owned(),
            })
    })
}

fn remaining_inventory(value: &Rt0RetentionTombstone) -> Vec<Rt0RawObjectReference> {
    value
        .outcomes
        .iter()
        .filter(|outcome| {
            matches!(
                outcome.disposition,
                Rt0DeletionOutcomeDisposition::Failed
                    | Rt0DeletionOutcomeDisposition::NotAttemptedAfterFailure
            )
        })
        .map(|outcome| outcome.object.clone())
        .collect()
}

/// Stable control-object kind returned in immutable write receipts.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Rt0ControlArtifactKind {
    Result,
    Revocation,
    DeletionRegistration,
    DeletionIntent,
    RetentionTombstone,
}

/// Receipt returned only after exact immutable write/read-back.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Rt0ControlArtifactReceipt {
    pub schema_version: &'static str,
    pub kind: Rt0ControlArtifactKind,
    pub file_name: String,
    pub sha256: String,
    pub bytes: u64,
}

/// Immutable output/retention writer bound to one prepared pre-contact
/// authority. It has no raw-storage mutation or provider interface.
#[derive(Clone)]
pub struct Rt0ControlArtifactWriter {
    authority: PreparedRt0PrecontactAuthority,
    output: Arc<dyn CaptureStorage>,
    retention: Arc<dyn CaptureStorage>,
}

impl Rt0ControlArtifactWriter {
    pub fn new(
        authority: PreparedRt0PrecontactAuthority,
        output: Arc<dyn CaptureStorage>,
        retention: Arc<dyn CaptureStorage>,
    ) -> Result<Self, Rt0ControlError> {
        require_storage_identity(
            "control_writer.output",
            output.storage_identity(),
            authority.storage_roots.output,
        )?;
        require_storage_identity(
            "control_writer.retention",
            retention.storage_identity(),
            authority.storage_roots.retention,
        )?;
        Ok(Self {
            authority,
            output,
            retention,
        })
    }

    pub fn write_result(
        &self,
        result: &ValidatedRt0Result,
        previous_result: Option<&ValidatedRt0Result>,
        revocation: Option<&ValidatedRt0Revocation>,
        tombstone: Option<&ValidatedRt0RetentionTombstone>,
    ) -> Result<Rt0ControlArtifactReceipt, Rt0ControlError> {
        validate_result(
            result.record(),
            &self.authority.activation,
            &self.authority.control,
            previous_result,
            revocation,
            tombstone,
        )?;
        let file_name = if result.record.revision == 1 {
            self.authority
                .control
                .record
                .machine_result_file_name
                .clone()
        } else {
            content_addressed_control_file(
                result.canonical_sha256(),
                &self.authority.control.record.result_revision_file_suffix,
            )?
        };
        write_and_read_back(
            self.output.as_ref(),
            &file_name,
            Rt0ControlArtifactKind::Result,
            result.canonical_bytes(),
            result.canonical_sha256(),
        )
    }

    pub fn write_revocation(
        &self,
        revocation: &ValidatedRt0Revocation,
        result: &ValidatedRt0Result,
    ) -> Result<Rt0ControlArtifactReceipt, Rt0ControlError> {
        validate_revocation(
            revocation.record(),
            &self.authority.activation,
            &self.authority.control,
            result,
        )?;
        write_and_read_back(
            self.output.as_ref(),
            &self.authority.control.record.revocation_file_name,
            Rt0ControlArtifactKind::Revocation,
            revocation.canonical_bytes(),
            revocation.canonical_sha256(),
        )
    }

    pub fn write_deletion_registration(
        &self,
        deletion: &ValidatedRt0DeletionRegistration,
        result: &ValidatedRt0Result,
        revocation: &ValidatedRt0Revocation,
        previous_tombstone: Option<&ValidatedRt0RetentionTombstone>,
    ) -> Result<Rt0ControlArtifactReceipt, Rt0ControlError> {
        validate_deletion_registration(
            deletion.record(),
            &self.authority.activation,
            &self.authority.control,
            result,
            revocation,
            previous_tombstone,
        )?;
        write_and_read_back(
            self.retention.as_ref(),
            &content_addressed_control_file(
                deletion.canonical_sha256(),
                &self
                    .authority
                    .control
                    .record
                    .deletion_registration_file_suffix,
            )?,
            Rt0ControlArtifactKind::DeletionRegistration,
            deletion.canonical_bytes(),
            deletion.canonical_sha256(),
        )
    }

    pub fn write_deletion_intent(
        &self,
        intent: &ValidatedRt0DeletionIntent,
        deletion: &ValidatedRt0DeletionRegistration,
    ) -> Result<Rt0ControlArtifactReceipt, Rt0ControlError> {
        validate_deletion_intent(
            intent.record(),
            &self.authority.activation,
            &self.authority.control,
            deletion,
        )?;
        write_and_read_back(
            self.retention.as_ref(),
            &content_addressed_control_file(
                intent.canonical_sha256(),
                &self.authority.control.record.deletion_intent_file_suffix,
            )?,
            Rt0ControlArtifactKind::DeletionIntent,
            intent.canonical_bytes(),
            intent.canonical_sha256(),
        )
    }

    pub fn write_retention_tombstone(
        &self,
        tombstone: &ValidatedRt0RetentionTombstone,
        deletion: &ValidatedRt0DeletionRegistration,
        intent: &ValidatedRt0DeletionIntent,
        result: &ValidatedRt0Result,
    ) -> Result<Rt0ControlArtifactReceipt, Rt0ControlError> {
        validate_tombstone(
            tombstone.record(),
            &self.authority.activation,
            &self.authority.control,
            deletion,
            intent,
            result,
        )?;
        write_and_read_back(
            self.retention.as_ref(),
            &content_addressed_control_file(
                tombstone.canonical_sha256(),
                &self.authority.control.record.tombstone_file_suffix,
            )?,
            Rt0ControlArtifactKind::RetentionTombstone,
            tombstone.canonical_bytes(),
            tombstone.canonical_sha256(),
        )
    }
}

fn content_addressed_control_file(
    hash: ContentHash,
    suffix: &str,
) -> Result<String, Rt0ControlError> {
    let file_name = format!("{}{suffix}", hash.to_hex());
    validate_file_name("control_artifact.file_name", &file_name)?;
    Ok(file_name)
}

fn looks_like_content_addressed_control_file(value: &str) -> bool {
    [
        RT0_RESULT_REVISION_FILE_SUFFIX,
        RT0_DELETION_REGISTRATION_FILE_SUFFIX,
        RT0_DELETION_INTENT_FILE_SUFFIX,
        RT0_RETENTION_TOMBSTONE_FILE_SUFFIX,
    ]
    .iter()
    .any(|suffix| {
        value.strip_suffix(suffix).is_some_and(|hash| {
            hash.len() == 64
                && hash
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
        })
    })
}

fn require_storage_identity(
    field: &str,
    observed: Option<CaptureStorageIdentity>,
    expected: CaptureStorageIdentity,
) -> Result<(), Rt0ControlError> {
    match observed {
        Some(observed) if observed == expected => Ok(()),
        Some(_) => invalid(field, "storage identity differs from prepared authority"),
        None => invalid(field, "storage does not expose a stable identity"),
    }
}

fn write_and_read_back(
    storage: &dyn CaptureStorage,
    file_name: &str,
    kind: Rt0ControlArtifactKind,
    bytes: &[u8],
    expected_sha256: ContentHash,
) -> Result<Rt0ControlArtifactReceipt, Rt0ControlError> {
    storage
        .write_immutable(file_name, bytes)
        .map_err(|_| Rt0ControlError::StorageFailure {
            operation: "write_immutable_control_artifact",
        })?;
    let observed = storage
        .read(file_name)
        .map_err(|_| Rt0ControlError::StorageFailure {
            operation: "read_back_control_artifact",
        })?;
    if observed != bytes || sha256(&observed) != expected_sha256 {
        return Err(Rt0ControlError::ReadBackMismatch);
    }
    Ok(Rt0ControlArtifactReceipt {
        schema_version: RT0_CONTROL_RECEIPT_SCHEMA,
        kind,
        file_name: file_name.to_owned(),
        sha256: expected_sha256.to_hex(),
        bytes: u64::try_from(bytes.len()).map_err(|_| Rt0ControlError::InvalidField {
            field: "control_receipt.bytes".to_owned(),
            reason: "artifact length does not fit u64".to_owned(),
        })?,
    })
}

/// Control-artifact validation failure.
#[derive(Debug, Error)]
pub enum Rt0ControlError {
    #[error("RT0 control artifact is empty")]
    Empty,
    #[error("RT0 control artifact exceeds {maximum} bytes: {observed}")]
    TooLarge { observed: usize, maximum: usize },
    #[error("RT0 control JSON parse failed: {0}")]
    Json(#[from] serde_json::Error),
    #[error("RT0 control artifact is not canonical JSON")]
    NonCanonical,
    #[error("invalid RT0 control field {field}: {reason}")]
    InvalidField { field: String, reason: String },
    #[error("RT0 immutable storage operation failed: {operation}")]
    StorageFailure { operation: &'static str },
    #[error("RT0 control artifact read-back differs from prepared canonical bytes")]
    ReadBackMismatch,
}

fn parse_canonical<T: DeserializeOwned + Serialize>(
    bytes: &[u8],
    kind: &'static str,
) -> Result<T, Rt0ControlError> {
    if bytes.is_empty() {
        return Err(Rt0ControlError::Empty);
    }
    if bytes.len() > MAX_RT0_CONTROL_ARTIFACT_BYTES {
        return Err(Rt0ControlError::TooLarge {
            observed: bytes.len(),
            maximum: MAX_RT0_CONTROL_ARTIFACT_BYTES,
        });
    }
    let value: T = serde_json::from_slice(bytes)?;
    let canonical = canonical_json(&value, kind)?;
    if canonical != bytes {
        return Err(Rt0ControlError::NonCanonical);
    }
    Ok(value)
}

fn canonical_json<T: Serialize + ?Sized>(
    value: &T,
    _kind: &'static str,
) -> Result<Vec<u8>, Rt0ControlError> {
    let bytes = serde_json::to_vec(value)?;
    if bytes.len() > MAX_RT0_CONTROL_ARTIFACT_BYTES {
        return Err(Rt0ControlError::TooLarge {
            observed: bytes.len(),
            maximum: MAX_RT0_CONTROL_ARTIFACT_BYTES,
        });
    }
    Ok(bytes)
}

fn sha256(bytes: &[u8]) -> ContentHash {
    ContentHash::from_bytes(Sha256::digest(bytes).into())
}

fn validate_reference(
    field: &str,
    value: &ActivationEvidenceReference,
) -> Result<(), Rt0ControlError> {
    validate_identifier(&format!("{field}.id"), &value.id)?;
    canonical_hash(&format!("{field}.sha256"), &value.sha256)?;
    Ok(())
}

fn require_reference(
    field: &str,
    expected: &ActivationEvidenceReference,
    observed: &ActivationEvidenceReference,
) -> Result<(), Rt0ControlError> {
    if expected != observed {
        return invalid(field, "evidence reference differs from the activation");
    }
    Ok(())
}

fn canonical_hash(field: &str, value: &str) -> Result<String, Rt0ControlError> {
    let canonical = ContentHash::from_hex(value)
        .map_err(|error| Rt0ControlError::InvalidField {
            field: field.to_owned(),
            reason: error.to_string(),
        })?
        .to_hex();
    require_exact(field, &canonical, value)?;
    Ok(canonical)
}

fn validate_identifier(field: &str, value: &str) -> Result<(), Rt0ControlError> {
    if value.is_empty()
        || value.len() > MAX_IDENTIFIER_BYTES
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'/'))
    {
        return invalid(
            field,
            "identifier is empty, over limit, or contains invalid bytes",
        );
    }
    Ok(())
}

fn validate_registration_id(field: &str, value: &str) -> Result<(), Rt0ControlError> {
    if value.is_empty()
        || value.len() > MAX_IDENTIFIER_BYTES
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return invalid(
            field,
            "registration ID is empty, over limit, or contains invalid bytes",
        );
    }
    Ok(())
}

fn validate_text(field: &str, value: &str) -> Result<(), Rt0ControlError> {
    if value.is_empty()
        || value.len() > MAX_TEXT_BYTES
        || value.chars().any(char::is_control)
        || value != value.trim()
    {
        return invalid(
            field,
            "text is empty, over limit, untrimmed, or contains controls",
        );
    }
    Ok(())
}

fn validate_file_name(field: &str, value: &str) -> Result<(), Rt0ControlError> {
    if value.is_empty()
        || value.len() > MAX_FILE_NAME_BYTES
        || value.ends_with('.')
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return invalid(
            field,
            "file name is empty, over limit, has a trailing dot, or contains non-portable bytes",
        );
    }
    let mut components = Path::new(value).components();
    if !matches!(components.next(), Some(Component::Normal(_))) || components.next().is_some() {
        return invalid(field, "file name must be one normal path component");
    }
    let stem = value
        .split('.')
        .next()
        .unwrap_or(value)
        .to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && matches!(stem.as_bytes()[3], b'1'..=b'9'));
    if reserved {
        return invalid(field, "file name uses a reserved Windows device stem");
    }
    Ok(())
}

fn validate_utc(field: &str, value: i64) -> Result<(), Rt0ControlError> {
    if value <= 0 {
        return invalid(field, "UTC nanoseconds must be positive");
    }
    Ok(())
}

fn require_exact(field: &str, expected: &str, observed: &str) -> Result<(), Rt0ControlError> {
    if expected != observed {
        return invalid(field, "value differs from its exact registered binding");
    }
    Ok(())
}

fn compare_u64(field: &str, expected: u64, observed: u64) -> Result<(), Rt0ControlError> {
    if expected != observed {
        return invalid(
            field,
            "numeric value differs from its exact registered binding",
        );
    }
    Ok(())
}

fn compare_i64(field: &str, expected: i64, observed: i64) -> Result<(), Rt0ControlError> {
    if expected != observed {
        return invalid(
            field,
            "numeric value differs from its exact registered binding",
        );
    }
    Ok(())
}

fn invalid<T>(field: &str, reason: &str) -> Result<T, Rt0ControlError> {
    Err(Rt0ControlError::InvalidField {
        field: field.to_owned(),
        reason: reason.to_owned(),
    })
}

#[cfg(test)]
#[path = "rt0_control_tests.rs"]
mod tests;
