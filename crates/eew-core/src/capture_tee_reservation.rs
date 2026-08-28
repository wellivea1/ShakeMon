//! Bounded, reservation-aware, multi-inflight composition over the local
//! priority/capture tee.
//!
//! This component is deliberately not wired to a provider or scientific
//! pipeline. It reserves exact format-1 storage plans before admission,
//! validates a bounded dedicated-root inventory under the blocking writer's
//! activity lease, and releases only contiguous ordered authorizations.

use std::{collections::BTreeMap, sync::Arc};

use eew_capture::{
    CaptureError, CaptureFormatV1ObjectPlan, CaptureFormatV1StorageBudget, CaptureReceipt,
    CaptureRunExecutionContext, CaptureRunExecutionMode, CaptureRunLedgerCrossCheckSummary,
    CaptureRunLedgerCrossCheckSummaryV2, CaptureRunLedgerError, CaptureRunLedgerRegistration,
    CaptureRunLedgerRegistrationV2, CaptureRunLedgerStatus, CaptureRunLedgerVerificationSummary,
    CaptureRunLedgerVerificationSummaryV2, CaptureStorage, CaptureStorageInventory,
    CaptureStorageInventoryMonitor, CaptureStorageInventoryObjectKind, CaptureStorageSnapshot,
    PersistenceCaptureDisposition, PriorityCaptureDisposition, capture_temporary_file_belongs_to,
    verify_capture_run_ledger_against_capture, verify_capture_run_ledger_against_capture_v2,
};
use eew_domain::{EvidenceClass, RawTransportRecord};
use serde::Serialize;
use thiserror::Error;

use crate::{
    CaptureCapacityState, CaptureRunSafetyError, CaptureTeeAdmission, CaptureTeeCompletion,
    CaptureTeeError, CaptureTeePipeline, PriorityCaptureVerifier, ValidatedCaptureRunPolicy,
    capture_tee::CaptureTeeShutdownV2, config::MAX_QUEUED_PAYLOAD_BYTES, preflight_capture_run,
};

/// Schema for one durable reservation-aware admission result.
pub const RESERVED_CAPTURE_TEE_ADMISSION_SCHEMA: &str = "eew.capture-tee.reserved-admission/1";
/// Schema for one ordered reservation-aware resolution result.
pub const RESERVED_CAPTURE_TEE_RESOLUTION_SCHEMA: &str = "eew.capture-tee.reserved-resolution/1";
/// Schema for one bounded storage observation.
pub const RESERVED_CAPTURE_TEE_STORAGE_SCHEMA: &str = "eew.capture-tee.reserved-storage/1";
/// Schema for one verified normal shutdown result.
pub const RESERVED_CAPTURE_TEE_SHUTDOWN_SCHEMA: &str = "eew.capture-tee.reserved-shutdown/1";
/// Claim-aware successor admission result schema.
pub const RESERVED_CAPTURE_TEE_ADMISSION_SCHEMA_V2: &str = "eew.capture-tee.reserved-admission/2";
/// Claim-aware successor ordered resolution result schema.
pub const RESERVED_CAPTURE_TEE_RESOLUTION_SCHEMA_V2: &str = "eew.capture-tee.reserved-resolution/2";
/// Claim-aware successor storage observation schema.
pub const RESERVED_CAPTURE_TEE_STORAGE_SCHEMA_V2: &str = "eew.capture-tee.reserved-storage/2";
/// Claim-aware successor shutdown result schema.
pub const RESERVED_CAPTURE_TEE_SHUTDOWN_SCHEMA_V2: &str = "eew.capture-tee.reserved-shutdown/2";
/// Maximum total records retained by the version-1 reservation component.
pub const MAX_RESERVED_CAPTURE_TEE_RECORDS: u64 = 4_096;

const QUALIFICATION: &str = "local reservation-aware multi-inflight capture-tee component evidence only; not live, scientific, latency, warning, or operational qualification";
const QUALIFICATION_V2: &str = "claim-aware local reservation-aware capture-tee evidence; requires separate acquisition-exposure verification and application gates; not live, scientific, warning, or operational qualification";

/// Whether an ordered durable resolution may advance acquisition state.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReservedCaptureAuthorization {
    /// Both branches succeeded, every earlier ordinal was authorized, and the
    /// observing caller may advance acquisition state.
    AcquisitionCommitted,
    /// At least one durable tee branch did not succeed.
    BranchLoss,
    /// Both branches succeeded, but an earlier branch loss closed the frontier.
    WithheldAfterPriorLoss,
    /// Both branches succeeded, but a pre-return inventory violation made the
    /// raw state unsafe to authorize.
    WithheldAfterStorageViolation,
    /// Both branches succeeded only after the owning caller stopped observing.
    CallerCancelled,
}

/// First persistent reason that closed intake for a reservation-aware run.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReservedCaptureStopReason {
    /// The registered total-record bound was reached.
    RecordLimit,
    /// Caller-available space reached the hard capacity threshold.
    CapacityThreshold,
    /// A new plan would exceed the original-payload budget.
    OriginalPayloadByteLimit,
    /// A new plan would exceed the worst-case finalized-byte budget.
    FinalizedByteLimit,
    /// A new plan would exceed the final-object count budget.
    FileCountLimit,
    /// Pending payload ownership would exceed the existing queue ceiling.
    QueuedPayloadLimit,
    /// Remaining plans plus staging/operator reserves exceed available space.
    AvailableSpaceReservation,
    /// Exact names, sizes, order, ownership, or inventory bounds failed.
    StorageInventoryViolation,
    /// A durable branch pair contained a non-success result.
    BranchLoss,
    /// Durable admission could not be completed or reconciled.
    AdmissionFailure,
    /// Ordered completion could not be consumed or reconciled.
    CompletionFailure,
}

/// Conservative storage ownership reserved for one admitted object plan.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct ReservedCaptureBudget {
    pub original_payload_bytes: u64,
    pub worst_case_finalized_bytes: u64,
    pub finalized_file_count: u64,
    pub worst_case_temporary_bytes: u64,
    pub temporary_file_count: u64,
}

impl ReservedCaptureBudget {
    fn from_plan(plan: &CaptureFormatV1ObjectPlan) -> Self {
        let budget = plan.storage_budget();
        Self {
            original_payload_bytes: budget.original_payload_bytes(),
            worst_case_finalized_bytes: budget.worst_case_finalized_bytes(),
            finalized_file_count: budget.finalized_file_count(),
            worst_case_temporary_bytes: budget.worst_case_temporary_bytes(),
            temporary_file_count: budget.temporary_file_count(),
        }
    }
}

/// Bounded, value-free inventory and reservation state at one observation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ReservedCaptureStorageObservation {
    pub schema_version: &'static str,
    pub available_bytes: u64,
    pub finalized_bytes: u64,
    pub temporary_bytes: u64,
    pub finalized_file_count: u64,
    pub temporary_file_count: u64,
    pub active_persistence_ordinal: Option<u64>,
    pub admitted_plan_count: u64,
    pub pending_resolution_count: u64,
    pub cumulative_reserved_original_bytes: u64,
    pub cumulative_reserved_finalized_bytes: u64,
    pub cumulative_reserved_final_files: u64,
    pub remaining_reserved_finalized_bytes: u64,
    pub required_available_bytes_before_next_admission: u64,
    pub capacity_state: CaptureCapacityState,
    pub stop_reason: Option<ReservedCaptureStopReason>,
    pub provider_contacted: bool,
    pub scientific_processing: bool,
    pub warning_capability: bool,
    pub complete_exposure: bool,
    pub qualification: &'static str,
}

/// Durable admission plus its caller token and conservative reservation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ReservedCaptureTeeAdmission {
    pub schema_version: &'static str,
    pub ingress_ordinal: u64,
    pub caller_token: u64,
    pub tee: CaptureTeeAdmission,
    pub budget: ReservedCaptureBudget,
    pub cumulative_reserved_original_bytes: u64,
    pub cumulative_reserved_finalized_bytes: u64,
    pub cumulative_reserved_final_files: u64,
    pub pending_resolution_count: u64,
    pub pending_payload_bytes: u64,
    pub provider_contacted: bool,
    pub scientific_processing: bool,
    pub warning_capability: bool,
    pub complete_exposure: bool,
    pub qualification: &'static str,
}

/// One ordered durable branch pair and its acquisition authorization.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ReservedCaptureTeeResolution {
    pub schema_version: &'static str,
    pub ingress_ordinal: u64,
    pub caller_token: u64,
    pub authorization: ReservedCaptureAuthorization,
    pub first_loss_ordinal: Option<u64>,
    pub priority: PriorityCaptureDisposition,
    pub persistence: PersistenceCaptureDisposition,
    pub capture: Option<CaptureReceipt>,
    pub resolution_file: String,
    pub resolution_sha256: String,
    pub provider_contacted: bool,
    pub scientific_processing: bool,
    pub warning_capability: bool,
    pub complete_exposure: bool,
    pub qualification: &'static str,
}

/// Exact normal-drain, ledger, raw-capture, and reservation verification.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ReservedCaptureTeeShutdown {
    pub schema_version: &'static str,
    pub admitted_records: u64,
    pub resolved_records: u64,
    pub acquisition_committed_records: u64,
    pub branch_loss_records: u64,
    pub withheld_after_prior_loss_records: u64,
    pub storage_integrity_withheld_records: u64,
    pub caller_cancelled_after_admission_records: u64,
    pub priority_verified_records: u64,
    pub persistence_persisted_records: u64,
    pub first_loss_ordinal: Option<u64>,
    pub stop_reason: Option<ReservedCaptureStopReason>,
    pub maximum_pending_records_observed: u64,
    pub maximum_pending_payload_bytes_observed: u64,
    pub cumulative_reserved_original_bytes: u64,
    pub cumulative_reserved_finalized_bytes: u64,
    pub cumulative_reserved_final_files: u64,
    pub shutdown_resolutions: Vec<ReservedCaptureTeeResolution>,
    pub final_storage: ReservedCaptureStorageObservation,
    pub ledger: CaptureRunLedgerVerificationSummary,
    pub capture_cross_check: CaptureRunLedgerCrossCheckSummary,
    pub normal_final_verified: bool,
    pub capture_cross_check_passed: bool,
    pub provider_contacted: bool,
    pub scientific_processing: bool,
    pub warning_capability: bool,
    pub throughput_improvement: bool,
    pub latency_improvement: bool,
    pub complete_exposure: bool,
    pub experimental: bool,
    pub qualification: &'static str,
}

/// Claim-aware successor storage observation. The execution facts are copied
/// from the validated version-2 run registration rather than caller booleans.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ReservedCaptureStorageObservationV2 {
    pub schema_version: &'static str,
    pub execution_mode: CaptureRunExecutionMode,
    pub evidence_class: EvidenceClass,
    pub activation_registration_id: Option<String>,
    pub activation_registration_sha256: Option<String>,
    pub available_bytes: u64,
    pub finalized_bytes: u64,
    pub temporary_bytes: u64,
    pub finalized_file_count: u64,
    pub temporary_file_count: u64,
    pub active_persistence_ordinal: Option<u64>,
    pub admitted_plan_count: u64,
    pub pending_resolution_count: u64,
    pub cumulative_reserved_original_bytes: u64,
    pub cumulative_reserved_finalized_bytes: u64,
    pub cumulative_reserved_final_files: u64,
    pub remaining_reserved_finalized_bytes: u64,
    pub required_available_bytes_before_next_admission: u64,
    pub capacity_state: CaptureCapacityState,
    pub stop_reason: Option<ReservedCaptureStopReason>,
    pub provider_contacted: bool,
    pub scientific_processing: bool,
    pub warning_capability: bool,
    pub complete_exposure: bool,
    pub qualification: &'static str,
}

/// Claim-aware successor durable admission.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ReservedCaptureTeeAdmissionV2 {
    pub schema_version: &'static str,
    pub execution_mode: CaptureRunExecutionMode,
    pub evidence_class: EvidenceClass,
    pub activation_registration_id: Option<String>,
    pub activation_registration_sha256: Option<String>,
    pub ingress_ordinal: u64,
    pub caller_token: u64,
    pub tee: CaptureTeeAdmission,
    pub budget: ReservedCaptureBudget,
    pub cumulative_reserved_original_bytes: u64,
    pub cumulative_reserved_finalized_bytes: u64,
    pub cumulative_reserved_final_files: u64,
    pub pending_resolution_count: u64,
    pub pending_payload_bytes: u64,
    pub provider_contacted: bool,
    pub scientific_processing: bool,
    pub warning_capability: bool,
    pub complete_exposure: bool,
    pub qualification: &'static str,
}

/// Claim-aware successor ordered durable resolution.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ReservedCaptureTeeResolutionV2 {
    pub schema_version: &'static str,
    pub execution_mode: CaptureRunExecutionMode,
    pub evidence_class: EvidenceClass,
    pub activation_registration_id: Option<String>,
    pub activation_registration_sha256: Option<String>,
    pub ingress_ordinal: u64,
    pub caller_token: u64,
    pub authorization: ReservedCaptureAuthorization,
    pub first_loss_ordinal: Option<u64>,
    pub priority: PriorityCaptureDisposition,
    pub persistence: PersistenceCaptureDisposition,
    pub capture: Option<CaptureReceipt>,
    pub resolution_file: String,
    pub resolution_sha256: String,
    pub provider_contacted: bool,
    pub scientific_processing: bool,
    pub warning_capability: bool,
    pub complete_exposure: bool,
    pub qualification: &'static str,
}

/// Claim-aware successor exact normal shutdown.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ReservedCaptureTeeShutdownV2 {
    pub schema_version: &'static str,
    pub execution_mode: CaptureRunExecutionMode,
    pub evidence_class: EvidenceClass,
    pub activation_registration_id: Option<String>,
    pub activation_registration_sha256: Option<String>,
    pub admitted_records: u64,
    pub resolved_records: u64,
    pub acquisition_committed_records: u64,
    pub branch_loss_records: u64,
    pub withheld_after_prior_loss_records: u64,
    pub storage_integrity_withheld_records: u64,
    pub caller_cancelled_after_admission_records: u64,
    pub priority_verified_records: u64,
    pub persistence_persisted_records: u64,
    pub first_loss_ordinal: Option<u64>,
    pub stop_reason: Option<ReservedCaptureStopReason>,
    pub maximum_pending_records_observed: u64,
    pub maximum_pending_payload_bytes_observed: u64,
    pub cumulative_reserved_original_bytes: u64,
    pub cumulative_reserved_finalized_bytes: u64,
    pub cumulative_reserved_final_files: u64,
    pub shutdown_resolutions: Vec<ReservedCaptureTeeResolutionV2>,
    pub final_storage: ReservedCaptureStorageObservationV2,
    pub ledger: CaptureRunLedgerVerificationSummaryV2,
    pub capture_cross_check: CaptureRunLedgerCrossCheckSummaryV2,
    pub normal_final_verified: bool,
    pub capture_cross_check_passed: bool,
    pub all_observed_boundaries_accounted: bool,
    pub provider_contacted: bool,
    pub scientific_processing: bool,
    pub warning_capability: bool,
    pub throughput_improvement: bool,
    pub latency_improvement: bool,
    pub complete_exposure: bool,
    pub experimental: bool,
    pub qualification: &'static str,
}

/// Typed refusal, integrity, accounting, and recovery failures.
#[derive(Debug, Error)]
pub enum ReservedCaptureTeeError {
    #[error("reservation-aware method disagrees with the registered run-ledger version")]
    LedgerVersionMismatch,
    #[error("reservation-aware successor is restricted to injected local fixtures")]
    RegisteredLiveUnavailable,
    #[error("reservation-aware capture supports at most {maximum} records, not {observed}")]
    RecordBound { observed: u64, maximum: u64 },
    #[error("capture-run policy max_records {policy} disagrees with ledger max_records {ledger}")]
    RecordBoundMismatch { policy: u64, ledger: u64 },
    #[error(
        "reservation-aware capture requires maximum_in_flight between 2 and {maximum}, not {observed}"
    )]
    InvalidMaximumInFlight { observed: u64, maximum: u64 },
    #[error(
        "reservation-aware capture requires both branch queues to equal maximum_in_flight {maximum_in_flight}, not priority={priority} persistence={persistence}"
    )]
    QueueCapacityMismatch {
        maximum_in_flight: u64,
        priority: u64,
        persistence: u64,
    },
    #[error(
        "reservation-aware capture maximum payload must be positive and no greater than format 1, not {observed}"
    )]
    InvalidMaximumPayload { observed: usize },
    #[error("reservation-aware queued payload budget {observed} exceeds {maximum} bytes")]
    QueuedPayloadBudget { observed: usize, maximum: usize },
    #[error(
        "reservation-aware maximum payload requires `{field}` {required}, but policy registers {registered}"
    )]
    MaximumPayloadPolicyMismatch {
        field: &'static str,
        required: u64,
        registered: u64,
    },
    #[error("capture writer and inventory monitor do not identify the same storage root")]
    StorageMonitorIdentityMismatch,
    #[error("capture writer or inventory monitor lacks a stable storage identity")]
    StorageIdentityUnavailable,
    #[error("reservation-aware capture ingress is stopped")]
    IntakeStopped,
    #[error("reservation-aware capture tee is missing")]
    PipelineMissing,
    #[error("reservation-aware capture admission state is missing")]
    AdmissionStateMissing,
    #[error("reservation-aware capture has reached {maximum} pending records")]
    MaximumInFlight { maximum: u64 },
    #[error("payload length {actual} exceeds reservation-aware maximum {maximum}")]
    PayloadTooLarge { actual: usize, maximum: usize },
    #[error("capture reservation counter `{field}` overflowed")]
    AccountingOverflow { field: &'static str },
    #[error("capture reservation would exceed `{field}`: projected {projected}, maximum {maximum}")]
    ReservationLimit {
        field: &'static str,
        projected: u64,
        maximum: u64,
    },
    #[error("capture reservation requires {required} available bytes, observed {available}")]
    InsufficientAvailableReservation { required: u64, available: u64 },
    #[error("capture storage inventory violation for `{file_name}`: {reason}")]
    StorageInventoryViolation {
        file_name: String,
        reason: &'static str,
    },
    #[error("capture storage aggregate violates the reservation contract: {reason}")]
    StorageAggregateViolation { reason: &'static str },
    #[error("tee admission ordinal {observed} disagrees with reserved ordinal {expected}")]
    AdmissionOrdinalMismatch { expected: u64, observed: u64 },
    #[error(
        "tee admission fingerprint disagrees with the reserved object plan at ordinal {ingress_ordinal}"
    )]
    AdmissionPlanMismatch { ingress_ordinal: u64 },
    #[error("tee completion ordinal {observed} disagrees with next pending ordinal {expected}")]
    CompletionOrdinalMismatch { expected: u64, observed: u64 },
    #[error("tee completion channel closed with pending reservations")]
    MissingCompletion,
    #[error("tee completion shape or claim limits changed")]
    InvalidCompletionShape,
    #[error("tee priority fingerprint disagrees with admission at ordinal {ingress_ordinal}")]
    PriorityFingerprintMismatch { ingress_ordinal: u64 },
    #[error("persisted receipt disagrees with the object plan at ordinal {ingress_ordinal}")]
    PersistedReceiptMismatch { ingress_ordinal: u64 },
    #[error("tee admission failed; shutdown or recovery is required: {source}")]
    AdmissionFailed {
        #[source]
        source: Box<CaptureTeeError>,
    },
    #[error("tee completion failed; shutdown or recovery is required: {source}")]
    CompletionFailed {
        #[source]
        source: Box<CaptureTeeError>,
    },
    #[error("tee shutdown did not produce a normal final; recovery is required: {source}")]
    RecoveryRequired {
        #[source]
        source: Box<CaptureTeeError>,
    },
    #[error("tee shutdown returned {observed} completion(s), expected {expected}")]
    ShutdownCompletionCount { expected: usize, observed: usize },
    #[error("reservation accounting disagrees with the verified ledger")]
    AccountingMismatch,
    #[error("reservation-aware final verification failed: {reason}")]
    FinalVerification { reason: &'static str },
    #[error(transparent)]
    Capture(#[from] CaptureError),
    #[error(transparent)]
    Ledger(#[from] CaptureRunLedgerError),
    #[error(transparent)]
    RunSafety(#[from] CaptureRunSafetyError),
    #[error(transparent)]
    Tee(#[from] CaptureTeeError),
}

struct PlannedCapture {
    caller_token: u64,
    admission: CaptureTeeAdmission,
    plan: Arc<CaptureFormatV1ObjectPlan>,
    payload_bytes: u64,
    resolution_observed: bool,
}

struct AdmittingCapture {
    ingress_ordinal: u64,
    caller_token: u64,
    plan: Arc<CaptureFormatV1ObjectPlan>,
    payload_bytes: u64,
}

struct ReservedCaptureStartParts {
    capture_storage: Arc<dyn CaptureStorage>,
    inventory_monitor: Arc<dyn CaptureStorageInventoryMonitor>,
    ledger_storage: Arc<dyn CaptureStorage>,
    policy: ValidatedCaptureRunPolicy,
    maximum_payload_bytes: usize,
    maximum_inventory_objects: usize,
}

fn prepare_reserved_capture_start<S>(
    capture_storage: Arc<S>,
    ledger_storage: Arc<dyn CaptureStorage>,
    bounds: eew_capture::CaptureRunLedgerBounds,
    policy: ValidatedCaptureRunPolicy,
    maximum_payload_bytes: usize,
) -> Result<ReservedCaptureStartParts, ReservedCaptureTeeError>
where
    S: CaptureStorage + CaptureStorageInventoryMonitor + 'static,
{
    if bounds.max_records() > MAX_RESERVED_CAPTURE_TEE_RECORDS {
        return Err(ReservedCaptureTeeError::RecordBound {
            observed: bounds.max_records(),
            maximum: MAX_RESERVED_CAPTURE_TEE_RECORDS,
        });
    }
    if policy.max_records() != bounds.max_records() {
        return Err(ReservedCaptureTeeError::RecordBoundMismatch {
            policy: policy.max_records(),
            ledger: bounds.max_records(),
        });
    }
    if bounds.maximum_in_flight() < 2 || bounds.maximum_in_flight() > bounds.max_records() {
        return Err(ReservedCaptureTeeError::InvalidMaximumInFlight {
            observed: bounds.maximum_in_flight(),
            maximum: bounds.max_records(),
        });
    }
    if bounds.priority_queue_capacity() != bounds.maximum_in_flight()
        || bounds.persistence_queue_capacity() != bounds.maximum_in_flight()
    {
        return Err(ReservedCaptureTeeError::QueueCapacityMismatch {
            maximum_in_flight: bounds.maximum_in_flight(),
            priority: bounds.priority_queue_capacity(),
            persistence: bounds.persistence_queue_capacity(),
        });
    }
    if maximum_payload_bytes == 0 || maximum_payload_bytes > eew_capture::MAX_CAPTURE_PAYLOAD_BYTES
    {
        return Err(ReservedCaptureTeeError::InvalidMaximumPayload {
            observed: maximum_payload_bytes,
        });
    }
    let maximum_in_flight = usize::try_from(bounds.maximum_in_flight()).map_err(|_| {
        ReservedCaptureTeeError::AccountingOverflow {
            field: "maximum_in_flight",
        }
    })?;
    let queued_payload_budget = maximum_in_flight.checked_mul(maximum_payload_bytes).ok_or(
        ReservedCaptureTeeError::AccountingOverflow {
            field: "queued_payload_budget",
        },
    )?;
    if queued_payload_budget > MAX_QUEUED_PAYLOAD_BYTES {
        return Err(ReservedCaptureTeeError::QueuedPayloadBudget {
            observed: queued_payload_budget,
            maximum: MAX_QUEUED_PAYLOAD_BYTES,
        });
    }
    let maximum_payload_budget =
        CaptureFormatV1StorageBudget::for_payload_bytes(maximum_payload_bytes)?;
    for (field, required, registered) in [
        (
            "max_original_payload_bytes",
            maximum_payload_budget.original_payload_bytes(),
            policy.max_original_payload_bytes(),
        ),
        (
            "max_finalized_bytes",
            maximum_payload_budget.worst_case_finalized_bytes(),
            policy.max_finalized_bytes(),
        ),
        (
            "max_temporary_bytes",
            maximum_payload_budget.worst_case_temporary_bytes(),
            policy.max_temporary_bytes(),
        ),
        (
            "max_staging_bytes",
            maximum_payload_budget.worst_case_temporary_bytes(),
            policy.max_staging_bytes(),
        ),
        (
            "max_file_count",
            maximum_payload_budget.finalized_file_count(),
            policy.max_file_count(),
        ),
    ] {
        if registered < required {
            return Err(ReservedCaptureTeeError::MaximumPayloadPolicyMismatch {
                field,
                required,
                registered,
            });
        }
    }
    let writer_identity = CaptureStorage::storage_identity(capture_storage.as_ref())
        .ok_or(ReservedCaptureTeeError::StorageIdentityUnavailable)?;
    let monitor_identity =
        CaptureStorageInventoryMonitor::inventory_storage_identity(capture_storage.as_ref())
            .ok_or(ReservedCaptureTeeError::StorageIdentityUnavailable)?;
    if writer_identity != monitor_identity {
        return Err(ReservedCaptureTeeError::StorageMonitorIdentityMismatch);
    }
    let _preflight = preflight_capture_run(policy, capture_storage.as_ref())?;
    let maximum_inventory_objects = usize::try_from(
        bounds
            .max_records()
            .checked_mul(2)
            .and_then(|value| value.checked_add(1))
            .ok_or(ReservedCaptureTeeError::AccountingOverflow {
                field: "maximum_inventory_objects",
            })?,
    )
    .map_err(|_| ReservedCaptureTeeError::AccountingOverflow {
        field: "maximum_inventory_objects",
    })?;
    let initial_inventory = capture_storage.inventory(maximum_inventory_objects)?;
    if !initial_inventory.objects().is_empty() {
        return Err(ReservedCaptureTeeError::StorageAggregateViolation {
            reason: "capture root became nonempty after preflight",
        });
    }
    let capture_storage_for_tee: Arc<dyn CaptureStorage> = capture_storage.clone();
    let inventory_monitor: Arc<dyn CaptureStorageInventoryMonitor> = capture_storage;
    Ok(ReservedCaptureStartParts {
        capture_storage: capture_storage_for_tee,
        inventory_monitor,
        ledger_storage,
        policy,
        maximum_payload_bytes,
        maximum_inventory_objects,
    })
}

/// Local-fixture-only reservation-aware ingress over a bounded capture tee.
pub struct ReservedCaptureTeeIngress {
    pipeline: Option<CaptureTeePipeline>,
    capture_storage: Arc<dyn CaptureStorage>,
    inventory_monitor: Arc<dyn CaptureStorageInventoryMonitor>,
    ledger_storage: Arc<dyn CaptureStorage>,
    execution_context: Option<CaptureRunExecutionContext>,
    policy: ValidatedCaptureRunPolicy,
    maximum_payload_bytes: usize,
    maximum_in_flight: u64,
    maximum_inventory_objects: usize,
    plans: BTreeMap<u64, PlannedCapture>,
    admitting: Option<AdmittingCapture>,
    stopped: bool,
    stop_reason: Option<ReservedCaptureStopReason>,
    first_loss_ordinal: Option<u64>,
    admitted_records: u64,
    resolved_records: u64,
    acquisition_committed_records: u64,
    branch_loss_records: u64,
    withheld_after_prior_loss_records: u64,
    storage_integrity_withheld_records: u64,
    caller_cancelled_after_admission_records: u64,
    priority_verified_records: u64,
    persistence_persisted_records: u64,
    pending_records: u64,
    pending_payload_bytes: u64,
    maximum_pending_records_observed: u64,
    maximum_pending_payload_bytes_observed: u64,
    cumulative_reserved_original_bytes: u64,
    cumulative_reserved_finalized_bytes: u64,
    cumulative_reserved_final_files: u64,
}

impl ReservedCaptureTeeIngress {
    /// Constructs a dedicated-root local component after validating every
    /// registration, payload, storage-identity, capacity, and empty-root bound.
    pub fn start<S>(
        capture_storage: Arc<S>,
        ledger_storage: Arc<dyn CaptureStorage>,
        registration: CaptureRunLedgerRegistration,
        verifier: Arc<dyn PriorityCaptureVerifier>,
        policy: ValidatedCaptureRunPolicy,
        maximum_payload_bytes: usize,
    ) -> Result<Self, ReservedCaptureTeeError>
    where
        S: CaptureStorage + CaptureStorageInventoryMonitor + 'static,
    {
        let bounds = registration.bounds();
        let parts = prepare_reserved_capture_start(
            capture_storage,
            ledger_storage,
            bounds,
            policy,
            maximum_payload_bytes,
        )?;
        let pipeline = CaptureTeePipeline::start(
            parts.capture_storage.clone(),
            parts.ledger_storage.clone(),
            registration,
            verifier,
        )?;
        Ok(Self::from_start_parts(parts, pipeline, None, bounds))
    }

    /// Constructs the claim-aware successor under an injected local fixture.
    pub fn start_v2<S>(
        capture_storage: Arc<S>,
        ledger_storage: Arc<dyn CaptureStorage>,
        registration: CaptureRunLedgerRegistrationV2,
        verifier: Arc<dyn PriorityCaptureVerifier>,
        policy: ValidatedCaptureRunPolicy,
        maximum_payload_bytes: usize,
    ) -> Result<Self, ReservedCaptureTeeError>
    where
        S: CaptureStorage + CaptureStorageInventoryMonitor + 'static,
    {
        let context = registration.execution_context().clone();
        if context.mode() != CaptureRunExecutionMode::InjectedLocalFixture {
            return Err(ReservedCaptureTeeError::RegisteredLiveUnavailable);
        }
        let bounds = registration.bounds();
        let parts = prepare_reserved_capture_start(
            capture_storage,
            ledger_storage,
            bounds,
            policy,
            maximum_payload_bytes,
        )?;
        let pipeline = CaptureTeePipeline::start_v2(
            parts.capture_storage.clone(),
            parts.ledger_storage.clone(),
            registration,
            verifier,
        )?;
        Ok(Self::from_start_parts(
            parts,
            pipeline,
            Some(context),
            bounds,
        ))
    }

    fn from_start_parts(
        parts: ReservedCaptureStartParts,
        pipeline: CaptureTeePipeline,
        execution_context: Option<CaptureRunExecutionContext>,
        bounds: eew_capture::CaptureRunLedgerBounds,
    ) -> Self {
        Self {
            pipeline: Some(pipeline),
            capture_storage: parts.capture_storage,
            inventory_monitor: parts.inventory_monitor,
            ledger_storage: parts.ledger_storage,
            execution_context,
            policy: parts.policy,
            maximum_payload_bytes: parts.maximum_payload_bytes,
            maximum_in_flight: bounds.maximum_in_flight(),
            maximum_inventory_objects: parts.maximum_inventory_objects,
            plans: BTreeMap::new(),
            admitting: None,
            stopped: false,
            stop_reason: None,
            first_loss_ordinal: None,
            admitted_records: 0,
            resolved_records: 0,
            acquisition_committed_records: 0,
            branch_loss_records: 0,
            withheld_after_prior_loss_records: 0,
            storage_integrity_withheld_records: 0,
            caller_cancelled_after_admission_records: 0,
            priority_verified_records: 0,
            persistence_persisted_records: 0,
            pending_records: 0,
            pending_payload_bytes: 0,
            maximum_pending_records_observed: 0,
            maximum_pending_payload_bytes_observed: 0,
            cumulative_reserved_original_bytes: 0,
            cumulative_reserved_finalized_bytes: 0,
            cumulative_reserved_final_files: 0,
        }
    }

    #[must_use]
    /// Reports whether another record may begin admission without waiting.
    pub const fn accepting_records(&self) -> bool {
        !self.stopped
            && self.admitting.is_none()
            && self.admitted_records < self.policy.max_records()
            && self.pending_records < self.maximum_in_flight
            && self.pipeline.is_some()
    }

    /// Reserves an exact format-1 plan and durably admits one record without
    /// waiting for its two branch results.
    pub async fn submit(
        &mut self,
        record: RawTransportRecord,
        caller_token: u64,
    ) -> Result<ReservedCaptureTeeAdmission, ReservedCaptureTeeError> {
        if self.execution_context.is_some() {
            return Err(ReservedCaptureTeeError::LedgerVersionMismatch);
        }
        self.submit_core(record, caller_token).await
    }

    /// Claim-aware successor admission with the exact validated context.
    pub async fn submit_v2(
        &mut self,
        record: RawTransportRecord,
        caller_token: u64,
    ) -> Result<ReservedCaptureTeeAdmissionV2, ReservedCaptureTeeError> {
        let context = self
            .execution_context
            .clone()
            .ok_or(ReservedCaptureTeeError::LedgerVersionMismatch)?;
        if record.metadata().evidence_class() != context.evidence_class() {
            return Err(ReservedCaptureTeeError::Ledger(
                CaptureRunLedgerError::InvalidField {
                    field: "evidence_class",
                    reason: "record evidence disagrees with the reserved execution context"
                        .to_owned(),
                },
            ));
        }
        let result = self.submit_core(record, caller_token).await?;
        Ok(admission_v2(result, &context))
    }

    async fn submit_core(
        &mut self,
        record: RawTransportRecord,
        caller_token: u64,
    ) -> Result<ReservedCaptureTeeAdmission, ReservedCaptureTeeError> {
        if self.admitted_records >= self.policy.max_records() {
            return self.stop_with(
                ReservedCaptureStopReason::RecordLimit,
                ReservedCaptureTeeError::ReservationLimit {
                    field: "max_records",
                    projected: self.admitted_records.saturating_add(1),
                    maximum: self.policy.max_records(),
                },
            );
        }
        if !self.accepting_records() {
            if self.pending_records >= self.maximum_in_flight && !self.stopped {
                return Err(ReservedCaptureTeeError::MaximumInFlight {
                    maximum: self.maximum_in_flight,
                });
            }
            return Err(ReservedCaptureTeeError::IntakeStopped);
        }
        if record.payload().len() > self.maximum_payload_bytes {
            return Err(ReservedCaptureTeeError::PayloadTooLarge {
                actual: record.payload().len(),
                maximum: self.maximum_payload_bytes,
            });
        }
        self.stopped = true;
        let plan = match CaptureFormatV1ObjectPlan::for_record(&record) {
            Ok(plan) => Arc::new(plan),
            Err(error) => {
                return self.stop_with(
                    ReservedCaptureStopReason::AdmissionFailure,
                    ReservedCaptureTeeError::Capture(error),
                );
            }
        };
        let payload_bytes = match u64::try_from(record.payload().len()) {
            Ok(value) => value,
            Err(_) => {
                return self.stop_with(
                    ReservedCaptureStopReason::AdmissionFailure,
                    ReservedCaptureTeeError::AccountingOverflow {
                        field: "payload_bytes",
                    },
                );
            }
        };
        let ingress_ordinal = match self.admitted_records.checked_add(1) {
            Some(value) => value,
            None => {
                return self.stop_with(
                    ReservedCaptureStopReason::AdmissionFailure,
                    ReservedCaptureTeeError::AccountingOverflow {
                        field: "ingress_ordinal",
                    },
                );
            }
        };
        let observation = match self.inspect_storage(Some(plan.as_ref())) {
            Ok(observation) => observation,
            Err(error) => {
                return self.stop_with(ReservedCaptureStopReason::StorageInventoryViolation, error);
            }
        };
        let budget = ReservedCaptureBudget::from_plan(plan.as_ref());
        let projected_original = match checked_add(
            self.cumulative_reserved_original_bytes,
            budget.original_payload_bytes,
            "cumulative_reserved_original_bytes",
        ) {
            Ok(value) => value,
            Err(error) => {
                return self.stop_with(ReservedCaptureStopReason::AdmissionFailure, error);
            }
        };
        if let Err(error) = enforce_limit(
            "max_original_payload_bytes",
            projected_original,
            self.policy.max_original_payload_bytes(),
        ) {
            return self.stop_with(ReservedCaptureStopReason::OriginalPayloadByteLimit, error);
        }
        let projected_finalized = match checked_add(
            self.cumulative_reserved_finalized_bytes,
            budget.worst_case_finalized_bytes,
            "cumulative_reserved_finalized_bytes",
        ) {
            Ok(value) => value,
            Err(error) => {
                return self.stop_with(ReservedCaptureStopReason::AdmissionFailure, error);
            }
        };
        if let Err(error) = enforce_limit(
            "max_finalized_bytes",
            projected_finalized,
            self.policy.max_finalized_bytes(),
        ) {
            return self.stop_with(ReservedCaptureStopReason::FinalizedByteLimit, error);
        }
        let projected_files = match checked_add(
            self.cumulative_reserved_final_files,
            budget.finalized_file_count,
            "cumulative_reserved_final_files",
        ) {
            Ok(value) => value,
            Err(error) => {
                return self.stop_with(ReservedCaptureStopReason::AdmissionFailure, error);
            }
        };
        if let Err(error) = enforce_limit(
            "max_file_count",
            projected_files,
            self.policy.max_file_count(),
        ) {
            return self.stop_with(ReservedCaptureStopReason::FileCountLimit, error);
        }
        let projected_pending_payload = match checked_add(
            self.pending_payload_bytes,
            payload_bytes,
            "pending_payload_bytes",
        ) {
            Ok(value) => value,
            Err(error) => {
                return self.stop_with(ReservedCaptureStopReason::AdmissionFailure, error);
            }
        };
        let queued_limit = match u64::try_from(MAX_QUEUED_PAYLOAD_BYTES) {
            Ok(value) => value,
            Err(_) => {
                return self.stop_with(
                    ReservedCaptureStopReason::AdmissionFailure,
                    ReservedCaptureTeeError::AccountingOverflow {
                        field: "maximum_queued_payload_bytes",
                    },
                );
            }
        };
        if let Err(error) = enforce_limit(
            "pending_payload_bytes",
            projected_pending_payload,
            queued_limit,
        ) {
            return self.stop_with(ReservedCaptureStopReason::QueuedPayloadLimit, error);
        }
        let remaining_after_admission =
            match projected_finalized.checked_sub(observation.finalized_bytes) {
                Some(value) => value,
                None => {
                    return self.stop_with(
                        ReservedCaptureStopReason::StorageInventoryViolation,
                        ReservedCaptureTeeError::StorageAggregateViolation {
                            reason: "observed finalized bytes exceed cumulative reservations",
                        },
                    );
                }
            };
        let required_available = match remaining_after_admission
            .checked_add(self.policy.max_staging_bytes())
            .and_then(|value| value.checked_add(self.policy.reserved_operator_bytes()))
        {
            Some(value) => value,
            None => {
                return self.stop_with(
                    ReservedCaptureStopReason::AdmissionFailure,
                    ReservedCaptureTeeError::AccountingOverflow {
                        field: "required_available_bytes",
                    },
                );
            }
        };
        if observation.available_bytes < required_available {
            return self.stop_with(
                ReservedCaptureStopReason::AvailableSpaceReservation,
                ReservedCaptureTeeError::InsufficientAvailableReservation {
                    required: required_available,
                    available: observation.available_bytes,
                },
            );
        }
        if observation.capacity_state == CaptureCapacityState::Stop {
            return self.stop_with(
                ReservedCaptureStopReason::CapacityThreshold,
                ReservedCaptureTeeError::ReservationLimit {
                    field: "capacity_stop_threshold",
                    projected: observation.available_bytes,
                    maximum: self.policy.stop_free_bytes(),
                },
            );
        }
        self.admitting = Some(AdmittingCapture {
            ingress_ordinal,
            caller_token,
            plan: plan.clone(),
            payload_bytes,
        });
        let tee_result = match self.pipeline.as_mut() {
            Some(pipeline) => pipeline.submit_with_plan(record, plan.clone()).await,
            None => {
                return self.stop_with(
                    ReservedCaptureStopReason::AdmissionFailure,
                    ReservedCaptureTeeError::PipelineMissing,
                );
            }
        };
        let tee = match tee_result {
            Ok(tee) => tee,
            Err(source) => {
                return self.stop_with(
                    ReservedCaptureStopReason::AdmissionFailure,
                    ReservedCaptureTeeError::AdmissionFailed {
                        source: Box::new(source),
                    },
                );
            }
        };
        let admitting = match self.admitting.take() {
            Some(admitting) => admitting,
            None => {
                return self.stop_with(
                    ReservedCaptureStopReason::AdmissionFailure,
                    ReservedCaptureTeeError::AdmissionStateMissing,
                );
            }
        };
        if tee.ingress_ordinal != admitting.ingress_ordinal {
            return self.stop_with(
                ReservedCaptureStopReason::AdmissionFailure,
                ReservedCaptureTeeError::AdmissionOrdinalMismatch {
                    expected: admitting.ingress_ordinal,
                    observed: tee.ingress_ordinal,
                },
            );
        }
        if tee.fingerprint.record_id != admitting.plan.record_id()
            || tee.fingerprint.payload_sha256 != admitting.plan.payload_sha256()
            || tee.fingerprint.payload_size_bytes != admitting.plan.payload_size_bytes()
        {
            return self.stop_with(
                ReservedCaptureStopReason::AdmissionFailure,
                ReservedCaptureTeeError::AdmissionPlanMismatch {
                    ingress_ordinal: admitting.ingress_ordinal,
                },
            );
        }
        let AdmittingCapture {
            ingress_ordinal,
            caller_token,
            plan,
            payload_bytes,
        } = admitting;
        self.admitted_records = ingress_ordinal;
        self.pending_records = checked_add(self.pending_records, 1, "pending_records")?;
        self.pending_payload_bytes = projected_pending_payload;
        self.maximum_pending_records_observed = self
            .maximum_pending_records_observed
            .max(self.pending_records);
        self.maximum_pending_payload_bytes_observed = self
            .maximum_pending_payload_bytes_observed
            .max(self.pending_payload_bytes);
        self.cumulative_reserved_original_bytes = projected_original;
        self.cumulative_reserved_finalized_bytes = projected_finalized;
        self.cumulative_reserved_final_files = projected_files;
        self.plans.insert(
            ingress_ordinal,
            PlannedCapture {
                caller_token,
                admission: tee.clone(),
                plan,
                payload_bytes,
                resolution_observed: false,
            },
        );
        self.stopped = false;
        Ok(ReservedCaptureTeeAdmission {
            schema_version: RESERVED_CAPTURE_TEE_ADMISSION_SCHEMA,
            ingress_ordinal,
            caller_token,
            tee,
            budget,
            cumulative_reserved_original_bytes: self.cumulative_reserved_original_bytes,
            cumulative_reserved_finalized_bytes: self.cumulative_reserved_finalized_bytes,
            cumulative_reserved_final_files: self.cumulative_reserved_final_files,
            pending_resolution_count: self.pending_records,
            pending_payload_bytes: self.pending_payload_bytes,
            provider_contacted: false,
            scientific_processing: false,
            warning_capability: false,
            complete_exposure: false,
            qualification: QUALIFICATION,
        })
    }

    /// Consumes the next contiguous durable result and authorizes it only after
    /// enforcing the loss frontier and a post-completion storage observation.
    pub async fn next_resolution(
        &mut self,
    ) -> Result<Option<ReservedCaptureTeeResolution>, ReservedCaptureTeeError> {
        if self.execution_context.is_some() {
            return Err(ReservedCaptureTeeError::LedgerVersionMismatch);
        }
        self.next_resolution_core().await
    }

    /// Consumes the next ordered successor resolution with copied execution facts.
    pub async fn next_resolution_v2(
        &mut self,
    ) -> Result<Option<ReservedCaptureTeeResolutionV2>, ReservedCaptureTeeError> {
        let context = self
            .execution_context
            .clone()
            .ok_or(ReservedCaptureTeeError::LedgerVersionMismatch)?;
        self.next_resolution_core()
            .await
            .map(|result| result.map(|value| resolution_v2(value, &context)))
    }

    async fn next_resolution_core(
        &mut self,
    ) -> Result<Option<ReservedCaptureTeeResolution>, ReservedCaptureTeeError> {
        if self.pending_records == 0 {
            return Ok(None);
        }
        let completion_result = match self.pipeline.as_mut() {
            Some(pipeline) => pipeline.next_completion().await,
            None => {
                return self.stop_with(
                    ReservedCaptureStopReason::CompletionFailure,
                    ReservedCaptureTeeError::PipelineMissing,
                );
            }
        };
        let completion = match completion_result {
            Ok(Some(completion)) => completion,
            Ok(None) => {
                return self.stop_with(
                    ReservedCaptureStopReason::CompletionFailure,
                    ReservedCaptureTeeError::MissingCompletion,
                );
            }
            Err(source) => {
                return self.stop_with(
                    ReservedCaptureStopReason::CompletionFailure,
                    ReservedCaptureTeeError::CompletionFailed {
                        source: Box::new(source),
                    },
                );
            }
        };
        let resolution = match self.apply_completion(completion, true) {
            Ok(resolution) => resolution,
            Err(error) => {
                return self.stop_with(ReservedCaptureStopReason::CompletionFailure, error);
            }
        };
        if let Err(error) = self.observe_storage_core() {
            if resolution.authorization == ReservedCaptureAuthorization::AcquisitionCommitted {
                self.acquisition_committed_records = self
                    .acquisition_committed_records
                    .checked_sub(1)
                    .ok_or(ReservedCaptureTeeError::AccountingOverflow {
                        field: "acquisition_committed_records",
                    })?;
                self.storage_integrity_withheld_records = checked_add(
                    self.storage_integrity_withheld_records,
                    1,
                    "storage_integrity_withheld_records",
                )?;
            }
            return Err(error);
        }
        Ok(Some(resolution))
    }

    /// Inventories the capture root while holding the persistence-activity
    /// lock and returns value-free exact reservation state.
    pub fn observe_storage(
        &mut self,
    ) -> Result<ReservedCaptureStorageObservation, ReservedCaptureTeeError> {
        if self.execution_context.is_some() {
            return Err(ReservedCaptureTeeError::LedgerVersionMismatch);
        }
        self.observe_storage_core()
    }

    /// Returns the successor value-free observation with copied execution facts.
    pub fn observe_storage_v2(
        &mut self,
    ) -> Result<ReservedCaptureStorageObservationV2, ReservedCaptureTeeError> {
        let context = self
            .execution_context
            .clone()
            .ok_or(ReservedCaptureTeeError::LedgerVersionMismatch)?;
        self.observe_storage_core()
            .map(|value| storage_observation_v2(value, &context))
    }

    fn observe_storage_core(
        &mut self,
    ) -> Result<ReservedCaptureStorageObservation, ReservedCaptureTeeError> {
        match self.inspect_storage(None) {
            Ok(mut observation) => {
                if let Some(reason) = observation.stop_reason {
                    self.record_stop(reason);
                }
                observation.stop_reason = self.stop_reason;
                Ok(observation)
            }
            Err(error) => {
                self.record_stop(ReservedCaptureStopReason::StorageInventoryViolation);
                Err(error)
            }
        }
    }

    /// Closes intake, drains all admitted records, verifies a normal ledger
    /// final, re-inventories idle storage, and cross-checks every raw receipt.
    pub async fn shutdown(mut self) -> Result<ReservedCaptureTeeShutdown, ReservedCaptureTeeError> {
        if self.execution_context.is_some() {
            return Err(ReservedCaptureTeeError::LedgerVersionMismatch);
        }
        self.stopped = true;
        let pipeline = self
            .pipeline
            .take()
            .ok_or(ReservedCaptureTeeError::PipelineMissing)?;
        let shutdown = pipeline.shutdown().await.map_err(|source| {
            ReservedCaptureTeeError::RecoveryRequired {
                source: Box::new(source),
            }
        })?;
        let expected = usize::try_from(self.pending_records).map_err(|_| {
            ReservedCaptureTeeError::AccountingOverflow {
                field: "pending_records",
            }
        })?;
        if shutdown.remaining_completions.len() != expected {
            return Err(ReservedCaptureTeeError::ShutdownCompletionCount {
                expected,
                observed: shutdown.remaining_completions.len(),
            });
        }
        let mut shutdown_resolutions = Vec::with_capacity(expected);
        for completion in shutdown.remaining_completions {
            let resolution = self.apply_completion(completion, false)?;
            self.caller_cancelled_after_admission_records = checked_add(
                self.caller_cancelled_after_admission_records,
                1,
                "caller_cancelled_after_admission_records",
            )?;
            shutdown_resolutions.push(resolution);
        }
        if self.admitting.is_some() {
            return Err(ReservedCaptureTeeError::FinalVerification {
                reason: "shutdown finalized while an admission remained caller-owned",
            });
        }
        let ledger = shutdown.ledger;
        if !shutdown.normally_drained
            || ledger.status != CaptureRunLedgerStatus::FinalizedNormal
            || ledger.unresolved_count != 0
            || ledger.admission_count != self.admitted_records
            || ledger.resolution_count != self.resolved_records
            || ledger.priority_verified_count != self.priority_verified_records
            || ledger.persistence_persisted_count != self.persistence_persisted_records
            || self.pending_records != 0
        {
            return Err(ReservedCaptureTeeError::AccountingMismatch);
        }
        let final_inventory = self
            .inventory_monitor
            .inventory(self.maximum_inventory_objects)?;
        let final_storage = self.validate_inventory(None, final_inventory, None)?;
        if final_storage.temporary_file_count != 0 {
            return Err(ReservedCaptureTeeError::FinalVerification {
                reason: "normal shutdown retained a temporary capture object",
            });
        }
        let capture_cross_check = verify_capture_run_ledger_against_capture(
            self.ledger_storage.as_ref(),
            self.capture_storage.as_ref(),
            self.policy.max_records(),
        )?;
        if capture_cross_check.ledger_status != CaptureRunLedgerStatus::FinalizedNormal
            || capture_cross_check.ledger_admissions != self.admitted_records
            || capture_cross_check.persisted_resolutions != self.persistence_persisted_records
            || capture_cross_check.verified_capture_records != self.persistence_persisted_records
            || capture_cross_check.referenced_capture_records != self.persistence_persisted_records
            || capture_cross_check.unreferenced_capture_records != 0
            || !capture_cross_check.all_persisted_resolutions_verified
        {
            return Err(ReservedCaptureTeeError::FinalVerification {
                reason: "ledger-to-capture cross-check was not exact and complete",
            });
        }
        Ok(ReservedCaptureTeeShutdown {
            schema_version: RESERVED_CAPTURE_TEE_SHUTDOWN_SCHEMA,
            admitted_records: self.admitted_records,
            resolved_records: self.resolved_records,
            acquisition_committed_records: self.acquisition_committed_records,
            branch_loss_records: self.branch_loss_records,
            withheld_after_prior_loss_records: self.withheld_after_prior_loss_records,
            storage_integrity_withheld_records: self.storage_integrity_withheld_records,
            caller_cancelled_after_admission_records: self.caller_cancelled_after_admission_records,
            priority_verified_records: self.priority_verified_records,
            persistence_persisted_records: self.persistence_persisted_records,
            first_loss_ordinal: self.first_loss_ordinal,
            stop_reason: self.stop_reason,
            maximum_pending_records_observed: self.maximum_pending_records_observed,
            maximum_pending_payload_bytes_observed: self.maximum_pending_payload_bytes_observed,
            cumulative_reserved_original_bytes: self.cumulative_reserved_original_bytes,
            cumulative_reserved_finalized_bytes: self.cumulative_reserved_finalized_bytes,
            cumulative_reserved_final_files: self.cumulative_reserved_final_files,
            shutdown_resolutions,
            final_storage,
            ledger,
            capture_cross_check,
            normal_final_verified: true,
            capture_cross_check_passed: true,
            provider_contacted: false,
            scientific_processing: false,
            warning_capability: false,
            throughput_improvement: false,
            latency_improvement: false,
            complete_exposure: false,
            experimental: true,
            qualification: QUALIFICATION,
        })
    }

    /// Claim-aware successor shutdown with version-2 ledger and raw cross-check.
    pub async fn shutdown_v2(
        mut self,
    ) -> Result<ReservedCaptureTeeShutdownV2, ReservedCaptureTeeError> {
        let context = self
            .execution_context
            .clone()
            .ok_or(ReservedCaptureTeeError::LedgerVersionMismatch)?;
        self.stopped = true;
        let pipeline = self
            .pipeline
            .take()
            .ok_or(ReservedCaptureTeeError::PipelineMissing)?;
        let CaptureTeeShutdownV2 {
            ledger,
            remaining_completions,
            normally_drained,
            ..
        } = pipeline.shutdown_v2().await.map_err(|source| {
            ReservedCaptureTeeError::RecoveryRequired {
                source: Box::new(source),
            }
        })?;
        let expected = usize::try_from(self.pending_records).map_err(|_| {
            ReservedCaptureTeeError::AccountingOverflow {
                field: "pending_records",
            }
        })?;
        if remaining_completions.len() != expected {
            return Err(ReservedCaptureTeeError::ShutdownCompletionCount {
                expected,
                observed: remaining_completions.len(),
            });
        }
        let mut shutdown_resolutions = Vec::with_capacity(expected);
        for completion in remaining_completions {
            let resolution = self.apply_completion(completion, false)?;
            self.caller_cancelled_after_admission_records = checked_add(
                self.caller_cancelled_after_admission_records,
                1,
                "caller_cancelled_after_admission_records",
            )?;
            shutdown_resolutions.push(resolution_v2(resolution, &context));
        }
        if self.admitting.is_some() {
            return Err(ReservedCaptureTeeError::FinalVerification {
                reason: "shutdown finalized while an admission remained caller-owned",
            });
        }
        if !normally_drained
            || ledger.status != CaptureRunLedgerStatus::FinalizedNormal
            || ledger.execution_mode != context.mode()
            || ledger.evidence_class != context.evidence_class()
            || ledger.activation_registration_id.as_deref() != context.activation_registration_id()
            || ledger.activation_registration_sha256.as_deref()
                != context.activation_registration_sha256()
            || ledger.provider_contacted != context.provider_contacted()
            || ledger.unresolved_count != 0
            || ledger.admission_count != self.admitted_records
            || ledger.resolution_count != self.resolved_records
            || ledger.priority_verified_count != self.priority_verified_records
            || ledger.persistence_persisted_count != self.persistence_persisted_records
            || ledger.complete_exposure
            || ledger.scientific_processing
            || ledger.warning_capability
            || self.pending_records != 0
        {
            return Err(ReservedCaptureTeeError::AccountingMismatch);
        }
        let final_inventory = self
            .inventory_monitor
            .inventory(self.maximum_inventory_objects)?;
        let final_storage_v1 = self.validate_inventory(None, final_inventory, None)?;
        if final_storage_v1.temporary_file_count != 0 {
            return Err(ReservedCaptureTeeError::FinalVerification {
                reason: "normal shutdown retained a temporary capture object",
            });
        }
        let capture_cross_check = verify_capture_run_ledger_against_capture_v2(
            self.ledger_storage.as_ref(),
            self.capture_storage.as_ref(),
            self.policy.max_records(),
        )?;
        if capture_cross_check.ledger_status != CaptureRunLedgerStatus::FinalizedNormal
            || capture_cross_check.execution_mode != context.mode()
            || capture_cross_check.evidence_class != context.evidence_class()
            || capture_cross_check.activation_registration_id.as_deref()
                != context.activation_registration_id()
            || capture_cross_check
                .activation_registration_sha256
                .as_deref()
                != context.activation_registration_sha256()
            || capture_cross_check.provider_contacted != context.provider_contacted()
            || capture_cross_check.ledger_admissions != self.admitted_records
            || capture_cross_check.persisted_resolutions != self.persistence_persisted_records
            || capture_cross_check.verified_capture_records != self.persistence_persisted_records
            || capture_cross_check.referenced_capture_records != self.persistence_persisted_records
            || capture_cross_check.unreferenced_capture_records != 0
            || !capture_cross_check.all_persisted_resolutions_verified
            || capture_cross_check.all_observed_boundaries_accounted
            || capture_cross_check.complete_exposure
            || capture_cross_check.scientific_processing
            || capture_cross_check.warning_capability
        {
            return Err(ReservedCaptureTeeError::FinalVerification {
                reason: "version-2 ledger-to-capture cross-check was not exact and claim-safe",
            });
        }
        Ok(ReservedCaptureTeeShutdownV2 {
            schema_version: RESERVED_CAPTURE_TEE_SHUTDOWN_SCHEMA_V2,
            execution_mode: context.mode(),
            evidence_class: context.evidence_class(),
            activation_registration_id: context.activation_registration_id().map(str::to_owned),
            activation_registration_sha256: context
                .activation_registration_sha256()
                .map(str::to_owned),
            admitted_records: self.admitted_records,
            resolved_records: self.resolved_records,
            acquisition_committed_records: self.acquisition_committed_records,
            branch_loss_records: self.branch_loss_records,
            withheld_after_prior_loss_records: self.withheld_after_prior_loss_records,
            storage_integrity_withheld_records: self.storage_integrity_withheld_records,
            caller_cancelled_after_admission_records: self.caller_cancelled_after_admission_records,
            priority_verified_records: self.priority_verified_records,
            persistence_persisted_records: self.persistence_persisted_records,
            first_loss_ordinal: self.first_loss_ordinal,
            stop_reason: self.stop_reason,
            maximum_pending_records_observed: self.maximum_pending_records_observed,
            maximum_pending_payload_bytes_observed: self.maximum_pending_payload_bytes_observed,
            cumulative_reserved_original_bytes: self.cumulative_reserved_original_bytes,
            cumulative_reserved_finalized_bytes: self.cumulative_reserved_finalized_bytes,
            cumulative_reserved_final_files: self.cumulative_reserved_final_files,
            shutdown_resolutions,
            final_storage: storage_observation_v2(final_storage_v1, &context),
            ledger,
            capture_cross_check,
            normal_final_verified: true,
            capture_cross_check_passed: true,
            all_observed_boundaries_accounted: false,
            provider_contacted: context.provider_contacted(),
            scientific_processing: false,
            warning_capability: false,
            throughput_improvement: false,
            latency_improvement: false,
            complete_exposure: false,
            experimental: true,
            qualification: QUALIFICATION_V2,
        })
    }

    fn record_stop(&mut self, reason: ReservedCaptureStopReason) {
        self.stopped = true;
        self.stop_reason.get_or_insert(reason);
    }

    fn stop_with<T>(
        &mut self,
        reason: ReservedCaptureStopReason,
        error: ReservedCaptureTeeError,
    ) -> Result<T, ReservedCaptureTeeError> {
        self.record_stop(reason);
        Err(error)
    }

    fn inspect_storage(
        &self,
        prospective_plan: Option<&CaptureFormatV1ObjectPlan>,
    ) -> Result<ReservedCaptureStorageObservation, ReservedCaptureTeeError> {
        let observed = self
            .pipeline
            .as_ref()
            .ok_or(ReservedCaptureTeeError::PipelineMissing)?
            .observe_persistence_storage(
                self.inventory_monitor.as_ref(),
                self.maximum_inventory_objects,
            )?;
        self.validate_inventory(
            observed.active.as_ref(),
            observed.inventory,
            prospective_plan,
        )
    }

    fn validate_inventory(
        &self,
        active: Option<&crate::capture_tee::ActivePersistenceCapture>,
        inventory: CaptureStorageInventory,
        prospective_plan: Option<&CaptureFormatV1ObjectPlan>,
    ) -> Result<ReservedCaptureStorageObservation, ReservedCaptureTeeError> {
        if inventory.objects().len() > self.maximum_inventory_objects {
            return Err(ReservedCaptureTeeError::StorageAggregateViolation {
                reason: "inventory monitor returned more objects than the registered bound",
            });
        }
        let snapshot = inventory.snapshot();
        if snapshot.finalized_bytes() > self.cumulative_reserved_finalized_bytes {
            return Err(ReservedCaptureTeeError::StorageAggregateViolation {
                reason: "finalized bytes exceed cumulative reservations",
            });
        }
        if snapshot.finalized_file_count() > self.cumulative_reserved_final_files {
            return Err(ReservedCaptureTeeError::StorageAggregateViolation {
                reason: "finalized file count exceeds cumulative reservations",
            });
        }
        if snapshot.finalized_bytes() > self.policy.max_finalized_bytes()
            || snapshot.temporary_bytes() > self.policy.max_temporary_bytes()
            || snapshot
                .finalized_file_count()
                .checked_add(snapshot.temporary_file_count())
                .is_none_or(|count| count > self.policy.max_file_count())
        {
            return Err(ReservedCaptureTeeError::StorageAggregateViolation {
                reason: "observed bytes or files exceed registered policy",
            });
        }
        if let Some(active) = active {
            let planned = self.plans.get(&active.ingress_ordinal).ok_or(
                ReservedCaptureTeeError::StorageAggregateViolation {
                    reason: "persistence activity has no admitted plan",
                },
            )?;
            if !Arc::ptr_eq(&planned.plan, &active.plan) {
                return Err(ReservedCaptureTeeError::StorageAggregateViolation {
                    reason: "persistence activity plan disagrees with admission",
                });
            }
        }

        let mut finalized_by_ordinal = BTreeMap::<u64, (bool, bool)>::new();
        let mut observed_temporary = 0_u64;
        for object in inventory.objects() {
            match object.kind() {
                CaptureStorageInventoryObjectKind::Finalized => {
                    let Some((ordinal, plan, is_chunk)) = self.find_final_plan(object.file_name())
                    else {
                        return Err(ReservedCaptureTeeError::StorageInventoryViolation {
                            file_name: object.file_name().to_owned(),
                            reason: "finalized object is not named by an admitted plan",
                        });
                    };
                    let expected_size = if is_chunk {
                        plan.chunk_size_bytes()
                    } else {
                        plan.manifest_size_bytes()
                    };
                    if object.size_bytes() != expected_size {
                        return Err(ReservedCaptureTeeError::StorageInventoryViolation {
                            file_name: object.file_name().to_owned(),
                            reason: "finalized object size disagrees with its exact plan",
                        });
                    }
                    let state = finalized_by_ordinal
                        .entry(ordinal)
                        .or_insert((false, false));
                    if is_chunk {
                        state.0 = true;
                    } else {
                        state.1 = true;
                    }
                }
                CaptureStorageInventoryObjectKind::Temporary => {
                    observed_temporary =
                        checked_add(observed_temporary, 1, "observed_temporary_files")?;
                    let Some(active) = active else {
                        return Err(ReservedCaptureTeeError::StorageInventoryViolation {
                            file_name: object.file_name().to_owned(),
                            reason: "temporary object has no active blocking-writer lease",
                        });
                    };
                    let chunk_owner = capture_temporary_file_belongs_to(
                        object.file_name(),
                        active.plan.chunk_file(),
                    )?;
                    let manifest_owner = capture_temporary_file_belongs_to(
                        object.file_name(),
                        active.plan.manifest_file(),
                    )?;
                    if chunk_owner == manifest_owner {
                        return Err(ReservedCaptureTeeError::StorageInventoryViolation {
                            file_name: object.file_name().to_owned(),
                            reason: "temporary object does not have exactly one active target",
                        });
                    }
                    let maximum_size = if chunk_owner {
                        active.plan.chunk_size_bytes()
                    } else {
                        active.plan.manifest_size_bytes()
                    };
                    if object.size_bytes() > maximum_size {
                        return Err(ReservedCaptureTeeError::StorageInventoryViolation {
                            file_name: object.file_name().to_owned(),
                            reason: "temporary object exceeds its exact target size",
                        });
                    }
                }
            }
        }
        if observed_temporary > 1 {
            return Err(ReservedCaptureTeeError::StorageAggregateViolation {
                reason: "serial persistence worker owns more than one temporary object",
            });
        }
        for (ordinal, (chunk, manifest)) in finalized_by_ordinal {
            if manifest && !chunk {
                let file_name = self
                    .plans
                    .get(&ordinal)
                    .map(|planned| planned.plan.manifest_file().to_owned())
                    .unwrap_or_else(|| "<missing-plan>".to_owned());
                return Err(ReservedCaptureTeeError::StorageInventoryViolation {
                    file_name,
                    reason: "manifest exists without its planned chunk",
                });
            }
        }
        if let Some(plan) = prospective_plan
            && self.plans.values().any(|planned| {
                planned.plan.chunk_file() == plan.chunk_file()
                    || planned.plan.manifest_file() == plan.manifest_file()
            })
        {
            return Err(ReservedCaptureTeeError::StorageAggregateViolation {
                reason: "prospective plan duplicates an admitted final object name",
            });
        }
        let remaining_reserved_finalized_bytes = self
            .cumulative_reserved_finalized_bytes
            .checked_sub(snapshot.finalized_bytes())
            .ok_or(ReservedCaptureTeeError::StorageAggregateViolation {
                reason: "finalized bytes exceed reservations",
            })?;
        let required_available_bytes_before_next_admission = remaining_reserved_finalized_bytes
            .checked_add(self.policy.max_staging_bytes())
            .and_then(|value| value.checked_add(self.policy.reserved_operator_bytes()))
            .ok_or(ReservedCaptureTeeError::AccountingOverflow {
                field: "required_available_bytes_before_next_admission",
            })?;
        let capacity_state = capacity_state(snapshot, self.policy);
        let observed_stop_reason = if capacity_state == CaptureCapacityState::Stop {
            Some(ReservedCaptureStopReason::CapacityThreshold)
        } else if snapshot.available_bytes() < required_available_bytes_before_next_admission {
            Some(ReservedCaptureStopReason::AvailableSpaceReservation)
        } else {
            None
        };
        let stop_reason = self.stop_reason.or(observed_stop_reason);
        Ok(ReservedCaptureStorageObservation {
            schema_version: RESERVED_CAPTURE_TEE_STORAGE_SCHEMA,
            available_bytes: snapshot.available_bytes(),
            finalized_bytes: snapshot.finalized_bytes(),
            temporary_bytes: snapshot.temporary_bytes(),
            finalized_file_count: snapshot.finalized_file_count(),
            temporary_file_count: snapshot.temporary_file_count(),
            active_persistence_ordinal: active.map(|value| value.ingress_ordinal),
            admitted_plan_count: self.admitted_records,
            pending_resolution_count: self.pending_records,
            cumulative_reserved_original_bytes: self.cumulative_reserved_original_bytes,
            cumulative_reserved_finalized_bytes: self.cumulative_reserved_finalized_bytes,
            cumulative_reserved_final_files: self.cumulative_reserved_final_files,
            remaining_reserved_finalized_bytes,
            required_available_bytes_before_next_admission,
            capacity_state,
            stop_reason,
            provider_contacted: false,
            scientific_processing: false,
            warning_capability: false,
            complete_exposure: false,
            qualification: QUALIFICATION,
        })
    }

    fn find_final_plan(&self, file_name: &str) -> Option<(u64, &CaptureFormatV1ObjectPlan, bool)> {
        self.plans.iter().find_map(|(ordinal, planned)| {
            if planned.plan.chunk_file() == file_name {
                Some((*ordinal, planned.plan.as_ref(), true))
            } else if planned.plan.manifest_file() == file_name {
                Some((*ordinal, planned.plan.as_ref(), false))
            } else {
                None
            }
        })
    }

    fn apply_completion(
        &mut self,
        completion: CaptureTeeCompletion,
        caller_observed: bool,
    ) -> Result<ReservedCaptureTeeResolution, ReservedCaptureTeeError> {
        let expected = self
            .plans
            .iter()
            .find(|(_, planned)| !planned.resolution_observed)
            .map(|(ordinal, _)| *ordinal)
            .ok_or(ReservedCaptureTeeError::MissingCompletion)?;
        if completion.ingress_ordinal != expected {
            return Err(ReservedCaptureTeeError::CompletionOrdinalMismatch {
                expected,
                observed: completion.ingress_ordinal,
            });
        }
        if completion.schema_version != crate::CAPTURE_TEE_COMPLETION_SCHEMA
            || !completion.same_stamped_record_allocation_verified
            || completion.complete_exposure
            || completion.provider_contacted
            || completion.scientific_processing
            || completion.warning_capability
        {
            return Err(ReservedCaptureTeeError::InvalidCompletionShape);
        }
        let planned = self
            .plans
            .get_mut(&expected)
            .ok_or(ReservedCaptureTeeError::MissingCompletion)?;
        let priority_verified = match &completion.priority {
            PriorityCaptureDisposition::Verified { fingerprint } => {
                if fingerprint != &planned.admission.fingerprint {
                    return Err(ReservedCaptureTeeError::PriorityFingerprintMismatch {
                        ingress_ordinal: expected,
                    });
                }
                self.priority_verified_records = checked_add(
                    self.priority_verified_records,
                    1,
                    "priority_verified_records",
                )?;
                true
            }
            PriorityCaptureDisposition::QueueFull
            | PriorityCaptureDisposition::ChannelClosed
            | PriorityCaptureDisposition::VerificationFailed { .. }
            | PriorityCaptureDisposition::ShutdownIncomplete => false,
        };
        let capture = match &completion.persistence {
            PersistenceCaptureDisposition::Persisted { capture } => {
                let receipt = capture.clone().into_capture_receipt()?;
                if !planned.plan.matches_receipt(&receipt) {
                    return Err(ReservedCaptureTeeError::PersistedReceiptMismatch {
                        ingress_ordinal: expected,
                    });
                }
                self.persistence_persisted_records = checked_add(
                    self.persistence_persisted_records,
                    1,
                    "persistence_persisted_records",
                )?;
                Some(receipt)
            }
            PersistenceCaptureDisposition::QueueFull
            | PersistenceCaptureDisposition::ChannelClosed
            | PersistenceCaptureDisposition::CaptureFailed { .. }
            | PersistenceCaptureDisposition::ShutdownIncomplete => None,
        };
        let success = priority_verified && capture.is_some();
        let authorization = if success {
            if self.first_loss_ordinal.is_some() {
                self.withheld_after_prior_loss_records = checked_add(
                    self.withheld_after_prior_loss_records,
                    1,
                    "withheld_after_prior_loss_records",
                )?;
                ReservedCaptureAuthorization::WithheldAfterPriorLoss
            } else if self.stop_reason == Some(ReservedCaptureStopReason::StorageInventoryViolation)
            {
                self.storage_integrity_withheld_records = checked_add(
                    self.storage_integrity_withheld_records,
                    1,
                    "storage_integrity_withheld_records",
                )?;
                ReservedCaptureAuthorization::WithheldAfterStorageViolation
            } else if caller_observed {
                self.acquisition_committed_records = checked_add(
                    self.acquisition_committed_records,
                    1,
                    "acquisition_committed_records",
                )?;
                ReservedCaptureAuthorization::AcquisitionCommitted
            } else {
                ReservedCaptureAuthorization::CallerCancelled
            }
        } else {
            self.first_loss_ordinal.get_or_insert(expected);
            self.branch_loss_records =
                checked_add(self.branch_loss_records, 1, "branch_loss_records")?;
            self.stopped = true;
            self.stop_reason
                .get_or_insert(ReservedCaptureStopReason::BranchLoss);
            ReservedCaptureAuthorization::BranchLoss
        };
        planned.resolution_observed = true;
        self.resolved_records = checked_add(self.resolved_records, 1, "resolved_records")?;
        self.pending_records = self.pending_records.checked_sub(1).ok_or(
            ReservedCaptureTeeError::AccountingOverflow {
                field: "pending_records",
            },
        )?;
        self.pending_payload_bytes = self
            .pending_payload_bytes
            .checked_sub(planned.payload_bytes)
            .ok_or(ReservedCaptureTeeError::AccountingOverflow {
                field: "pending_payload_bytes",
            })?;
        Ok(ReservedCaptureTeeResolution {
            schema_version: RESERVED_CAPTURE_TEE_RESOLUTION_SCHEMA,
            ingress_ordinal: expected,
            caller_token: planned.caller_token,
            authorization,
            first_loss_ordinal: self.first_loss_ordinal,
            priority: completion.priority,
            persistence: completion.persistence,
            capture,
            resolution_file: completion.resolution_file,
            resolution_sha256: completion.resolution_sha256,
            provider_contacted: false,
            scientific_processing: false,
            warning_capability: false,
            complete_exposure: false,
            qualification: QUALIFICATION,
        })
    }
}

fn admission_v2(
    value: ReservedCaptureTeeAdmission,
    context: &CaptureRunExecutionContext,
) -> ReservedCaptureTeeAdmissionV2 {
    ReservedCaptureTeeAdmissionV2 {
        schema_version: RESERVED_CAPTURE_TEE_ADMISSION_SCHEMA_V2,
        execution_mode: context.mode(),
        evidence_class: context.evidence_class(),
        activation_registration_id: context.activation_registration_id().map(str::to_owned),
        activation_registration_sha256: context.activation_registration_sha256().map(str::to_owned),
        ingress_ordinal: value.ingress_ordinal,
        caller_token: value.caller_token,
        tee: value.tee,
        budget: value.budget,
        cumulative_reserved_original_bytes: value.cumulative_reserved_original_bytes,
        cumulative_reserved_finalized_bytes: value.cumulative_reserved_finalized_bytes,
        cumulative_reserved_final_files: value.cumulative_reserved_final_files,
        pending_resolution_count: value.pending_resolution_count,
        pending_payload_bytes: value.pending_payload_bytes,
        provider_contacted: context.provider_contacted(),
        scientific_processing: false,
        warning_capability: false,
        complete_exposure: false,
        qualification: QUALIFICATION_V2,
    }
}

fn resolution_v2(
    value: ReservedCaptureTeeResolution,
    context: &CaptureRunExecutionContext,
) -> ReservedCaptureTeeResolutionV2 {
    ReservedCaptureTeeResolutionV2 {
        schema_version: RESERVED_CAPTURE_TEE_RESOLUTION_SCHEMA_V2,
        execution_mode: context.mode(),
        evidence_class: context.evidence_class(),
        activation_registration_id: context.activation_registration_id().map(str::to_owned),
        activation_registration_sha256: context.activation_registration_sha256().map(str::to_owned),
        ingress_ordinal: value.ingress_ordinal,
        caller_token: value.caller_token,
        authorization: value.authorization,
        first_loss_ordinal: value.first_loss_ordinal,
        priority: value.priority,
        persistence: value.persistence,
        capture: value.capture,
        resolution_file: value.resolution_file,
        resolution_sha256: value.resolution_sha256,
        provider_contacted: context.provider_contacted(),
        scientific_processing: false,
        warning_capability: false,
        complete_exposure: false,
        qualification: QUALIFICATION_V2,
    }
}

fn storage_observation_v2(
    value: ReservedCaptureStorageObservation,
    context: &CaptureRunExecutionContext,
) -> ReservedCaptureStorageObservationV2 {
    ReservedCaptureStorageObservationV2 {
        schema_version: RESERVED_CAPTURE_TEE_STORAGE_SCHEMA_V2,
        execution_mode: context.mode(),
        evidence_class: context.evidence_class(),
        activation_registration_id: context.activation_registration_id().map(str::to_owned),
        activation_registration_sha256: context.activation_registration_sha256().map(str::to_owned),
        available_bytes: value.available_bytes,
        finalized_bytes: value.finalized_bytes,
        temporary_bytes: value.temporary_bytes,
        finalized_file_count: value.finalized_file_count,
        temporary_file_count: value.temporary_file_count,
        active_persistence_ordinal: value.active_persistence_ordinal,
        admitted_plan_count: value.admitted_plan_count,
        pending_resolution_count: value.pending_resolution_count,
        cumulative_reserved_original_bytes: value.cumulative_reserved_original_bytes,
        cumulative_reserved_finalized_bytes: value.cumulative_reserved_finalized_bytes,
        cumulative_reserved_final_files: value.cumulative_reserved_final_files,
        remaining_reserved_finalized_bytes: value.remaining_reserved_finalized_bytes,
        required_available_bytes_before_next_admission: value
            .required_available_bytes_before_next_admission,
        capacity_state: value.capacity_state,
        stop_reason: value.stop_reason,
        provider_contacted: context.provider_contacted(),
        scientific_processing: false,
        warning_capability: false,
        complete_exposure: false,
        qualification: QUALIFICATION_V2,
    }
}

fn checked_add(left: u64, right: u64, field: &'static str) -> Result<u64, ReservedCaptureTeeError> {
    left.checked_add(right)
        .ok_or(ReservedCaptureTeeError::AccountingOverflow { field })
}

fn enforce_limit(
    field: &'static str,
    projected: u64,
    maximum: u64,
) -> Result<(), ReservedCaptureTeeError> {
    if projected > maximum {
        Err(ReservedCaptureTeeError::ReservationLimit {
            field,
            projected,
            maximum,
        })
    } else {
        Ok(())
    }
}

fn capacity_state(
    snapshot: CaptureStorageSnapshot,
    policy: ValidatedCaptureRunPolicy,
) -> CaptureCapacityState {
    if snapshot.available_bytes() <= policy.stop_free_bytes() {
        CaptureCapacityState::Stop
    } else if snapshot.available_bytes() < policy.warning_free_bytes() {
        CaptureCapacityState::Degraded
    } else {
        CaptureCapacityState::Healthy
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeSet,
        fs,
        io::Write,
        path::PathBuf,
        sync::{
            Condvar, Mutex as StdMutex,
            atomic::{AtomicU64, Ordering},
        },
        time::Duration,
    };

    use eew_capture::{
        CaptureFormatV1StorageBudget, CaptureRecordFingerprint, CaptureRunLedgerBounds,
        CaptureStorageIdentity, CaptureStorageMonitor, FilesystemCaptureStorage,
        capture_temporary_file_prefix,
    };
    use eew_domain::{
        EndpointId, EvidenceClass, MonotonicTimestamp, ProviderId, RawRecordMetadata,
        RecordIdentity, RecordSequence, ServerReceiptTimestamp, SourceIdentity, TransportSessionId,
        UtcTimestamp,
    };
    use tempfile::{Builder, TempDir};
    use tokio::sync::Notify;

    use crate::{
        AppConfig, ConfigValidationContext, ExactPriorityCaptureVerifier,
        PriorityCaptureVerificationFailure, ValidatedConfig,
    };

    use super::*;

    struct SelectiveVerifier {
        failing_sequences: BTreeSet<u64>,
    }

    impl SelectiveVerifier {
        fn failing(sequence: u64) -> Self {
            Self {
                failing_sequences: BTreeSet::from([sequence]),
            }
        }
    }

    impl PriorityCaptureVerifier for SelectiveVerifier {
        fn verify(
            &self,
            record: &RawTransportRecord,
            admitted: &CaptureRecordFingerprint,
        ) -> Result<CaptureRecordFingerprint, PriorityCaptureVerificationFailure> {
            let sequence = record.metadata().identity().sequence().get();
            if self.failing_sequences.contains(&sequence) {
                let Ok(failure) =
                    PriorityCaptureVerificationFailure::new("registered_sequence_failure")
                else {
                    unreachable!("the static fixture category is valid");
                };
                return Err(failure);
            }
            ExactPriorityCaptureVerifier.verify(record, admitted)
        }
    }

    struct SelectiveFailStorage {
        inner: FilesystemCaptureStorage,
        failing_file_names: BTreeSet<String>,
    }

    struct MismatchedIdentityStorage {
        inner: FilesystemCaptureStorage,
    }

    impl CaptureStorage for MismatchedIdentityStorage {
        fn storage_identity(&self) -> Option<CaptureStorageIdentity> {
            CaptureStorage::storage_identity(&self.inner)
        }

        fn write_immutable(&self, file_name: &str, bytes: &[u8]) -> Result<(), CaptureError> {
            self.inner.write_immutable(file_name, bytes)
        }

        fn read(&self, file_name: &str) -> Result<Vec<u8>, CaptureError> {
            self.inner.read(file_name)
        }

        fn read_optional(&self, file_name: &str) -> Result<Option<Vec<u8>>, CaptureError> {
            self.inner.read_optional(file_name)
        }

        fn list_file_names(&self) -> Result<Vec<String>, CaptureError> {
            self.inner.list_file_names()
        }
    }

    impl CaptureStorageMonitor for MismatchedIdentityStorage {
        fn snapshot(&self) -> Result<CaptureStorageSnapshot, CaptureError> {
            self.inner.snapshot()
        }
    }

    impl CaptureStorageInventoryMonitor for MismatchedIdentityStorage {
        fn inventory_storage_identity(&self) -> Option<CaptureStorageIdentity> {
            Some(CaptureStorageIdentity::from_stable_bytes(
                "reserved-capture-test-v1",
                b"deliberately-different-monitor-root",
            ))
        }

        fn inventory(
            &self,
            maximum_objects: usize,
        ) -> Result<CaptureStorageInventory, CaptureError> {
            self.inner.inventory(maximum_objects)
        }
    }

    impl SelectiveFailStorage {
        fn new(inner: FilesystemCaptureStorage, failing_file_names: BTreeSet<String>) -> Self {
            Self {
                inner,
                failing_file_names,
            }
        }
    }

    impl CaptureStorage for SelectiveFailStorage {
        fn storage_identity(&self) -> Option<CaptureStorageIdentity> {
            CaptureStorage::storage_identity(&self.inner)
        }

        fn write_immutable(&self, file_name: &str, bytes: &[u8]) -> Result<(), CaptureError> {
            if self.failing_file_names.contains(file_name) {
                return Err(CaptureError::StorageFailure {
                    operation: "registered_selective_capture_failure",
                    message: "registered file-name failure".to_owned(),
                });
            }
            self.inner.write_immutable(file_name, bytes)
        }

        fn read(&self, file_name: &str) -> Result<Vec<u8>, CaptureError> {
            self.inner.read(file_name)
        }

        fn read_optional(&self, file_name: &str) -> Result<Option<Vec<u8>>, CaptureError> {
            self.inner.read_optional(file_name)
        }

        fn list_file_names(&self) -> Result<Vec<String>, CaptureError> {
            self.inner.list_file_names()
        }
    }

    impl CaptureStorageMonitor for SelectiveFailStorage {
        fn snapshot(&self) -> Result<CaptureStorageSnapshot, CaptureError> {
            self.inner.snapshot()
        }
    }

    impl CaptureStorageInventoryMonitor for SelectiveFailStorage {
        fn inventory_storage_identity(&self) -> Option<CaptureStorageIdentity> {
            self.inner.inventory_storage_identity()
        }

        fn inventory(
            &self,
            maximum_objects: usize,
        ) -> Result<CaptureStorageInventory, CaptureError> {
            self.inner.inventory(maximum_objects)
        }
    }

    struct AvailableOverrideStorage {
        inner: FilesystemCaptureStorage,
        available_bytes: AtomicU64,
    }

    impl AvailableOverrideStorage {
        fn new(inner: FilesystemCaptureStorage) -> Self {
            Self {
                inner,
                available_bytes: AtomicU64::new(u64::MAX),
            }
        }

        fn set_available_bytes(&self, available_bytes: u64) {
            self.available_bytes
                .store(available_bytes, Ordering::SeqCst);
        }

        fn observed_available(&self, actual: u64) -> u64 {
            let overridden = self.available_bytes.load(Ordering::SeqCst);
            if overridden == u64::MAX {
                actual
            } else {
                overridden
            }
        }
    }

    impl CaptureStorage for AvailableOverrideStorage {
        fn storage_identity(&self) -> Option<CaptureStorageIdentity> {
            CaptureStorage::storage_identity(&self.inner)
        }

        fn write_immutable(&self, file_name: &str, bytes: &[u8]) -> Result<(), CaptureError> {
            self.inner.write_immutable(file_name, bytes)
        }

        fn read(&self, file_name: &str) -> Result<Vec<u8>, CaptureError> {
            self.inner.read(file_name)
        }

        fn read_optional(&self, file_name: &str) -> Result<Option<Vec<u8>>, CaptureError> {
            self.inner.read_optional(file_name)
        }

        fn list_file_names(&self) -> Result<Vec<String>, CaptureError> {
            self.inner.list_file_names()
        }
    }

    impl CaptureStorageMonitor for AvailableOverrideStorage {
        fn snapshot(&self) -> Result<CaptureStorageSnapshot, CaptureError> {
            let actual = self.inner.snapshot()?;
            Ok(CaptureStorageSnapshot::new(
                self.observed_available(actual.available_bytes()),
                actual.finalized_bytes(),
                actual.temporary_bytes(),
                actual.finalized_file_count(),
                actual.temporary_file_count(),
            ))
        }
    }

    impl CaptureStorageInventoryMonitor for AvailableOverrideStorage {
        fn inventory_storage_identity(&self) -> Option<CaptureStorageIdentity> {
            self.inner.inventory_storage_identity()
        }

        fn inventory(
            &self,
            maximum_objects: usize,
        ) -> Result<CaptureStorageInventory, CaptureError> {
            let actual = self.inner.inventory(maximum_objects)?;
            CaptureStorageInventory::from_objects(
                self.observed_available(actual.available_bytes()),
                actual.objects().to_vec(),
            )
        }
    }

    struct ForeignAfterManifestStorage {
        inner: FilesystemCaptureStorage,
        root: PathBuf,
    }

    impl ForeignAfterManifestStorage {
        fn new(root: PathBuf) -> Result<Self, CaptureError> {
            Ok(Self {
                inner: FilesystemCaptureStorage::new(&root)?,
                root,
            })
        }

        fn foreign_path(&self) -> PathBuf {
            self.root.join(".eew-capture-foreign-after-result.tmp")
        }
    }

    impl CaptureStorage for ForeignAfterManifestStorage {
        fn storage_identity(&self) -> Option<CaptureStorageIdentity> {
            CaptureStorage::storage_identity(&self.inner)
        }

        fn write_immutable(&self, file_name: &str, bytes: &[u8]) -> Result<(), CaptureError> {
            self.inner.write_immutable(file_name, bytes)?;
            if file_name.ends_with(".manifest.json") {
                fs::write(self.foreign_path(), b"foreign").map_err(|source| {
                    CaptureError::io(
                        "inject_registered_foreign_temporary",
                        self.foreign_path(),
                        source,
                    )
                })?;
            }
            Ok(())
        }

        fn read(&self, file_name: &str) -> Result<Vec<u8>, CaptureError> {
            self.inner.read(file_name)
        }

        fn read_optional(&self, file_name: &str) -> Result<Option<Vec<u8>>, CaptureError> {
            self.inner.read_optional(file_name)
        }

        fn list_file_names(&self) -> Result<Vec<String>, CaptureError> {
            self.inner.list_file_names()
        }
    }

    impl CaptureStorageMonitor for ForeignAfterManifestStorage {
        fn snapshot(&self) -> Result<CaptureStorageSnapshot, CaptureError> {
            self.inner.snapshot()
        }
    }

    impl CaptureStorageInventoryMonitor for ForeignAfterManifestStorage {
        fn inventory_storage_identity(&self) -> Option<CaptureStorageIdentity> {
            self.inner.inventory_storage_identity()
        }

        fn inventory(
            &self,
            maximum_objects: usize,
        ) -> Result<CaptureStorageInventory, CaptureError> {
            self.inner.inventory(maximum_objects)
        }
    }

    struct TargetBlockingStorage {
        inner: FilesystemCaptureStorage,
        root: PathBuf,
        state: StdMutex<TargetBlockingState>,
        release: Condvar,
        entered: Notify,
    }

    struct TargetBlockingState {
        entered: bool,
        released: bool,
    }

    impl TargetBlockingStorage {
        fn new(root: PathBuf) -> Result<Self, CaptureError> {
            Ok(Self {
                inner: FilesystemCaptureStorage::new(&root)?,
                root,
                state: StdMutex::new(TargetBlockingState {
                    entered: false,
                    released: false,
                }),
                release: Condvar::new(),
                entered: Notify::new(),
            })
        }

        fn release(&self) -> Result<(), CaptureError> {
            let mut state = self.state.lock().map_err(|_| fixture_lock_error())?;
            state.released = true;
            self.release.notify_all();
            Ok(())
        }
    }

    impl CaptureStorage for TargetBlockingStorage {
        fn storage_identity(&self) -> Option<CaptureStorageIdentity> {
            CaptureStorage::storage_identity(&self.inner)
        }

        fn write_immutable(&self, file_name: &str, bytes: &[u8]) -> Result<(), CaptureError> {
            let should_block = {
                let mut state = self.state.lock().map_err(|_| fixture_lock_error())?;
                if state.entered {
                    false
                } else {
                    state.entered = true;
                    true
                }
            };
            if should_block {
                let prefix = capture_temporary_file_prefix(file_name)?;
                let mut temporary = Builder::new()
                    .prefix(&prefix)
                    .suffix(".tmp")
                    .tempfile_in(&self.root)
                    .map_err(|source| {
                        CaptureError::io("create_registered_target_temporary", &self.root, source)
                    })?;
                temporary.write_all(bytes).map_err(|source| {
                    CaptureError::io(
                        "write_registered_target_temporary",
                        temporary.path(),
                        source,
                    )
                })?;
                temporary.as_file().sync_all().map_err(|source| {
                    CaptureError::io("sync_registered_target_temporary", temporary.path(), source)
                })?;
                self.entered.notify_one();
                let mut state = self.state.lock().map_err(|_| fixture_lock_error())?;
                while !state.released {
                    state = self.release.wait(state).map_err(|_| fixture_lock_error())?;
                }
                drop(state);
                drop(temporary);
            }
            self.inner.write_immutable(file_name, bytes)
        }

        fn read(&self, file_name: &str) -> Result<Vec<u8>, CaptureError> {
            self.inner.read(file_name)
        }

        fn read_optional(&self, file_name: &str) -> Result<Option<Vec<u8>>, CaptureError> {
            self.inner.read_optional(file_name)
        }

        fn list_file_names(&self) -> Result<Vec<String>, CaptureError> {
            self.inner.list_file_names()
        }
    }

    impl CaptureStorageMonitor for TargetBlockingStorage {
        fn snapshot(&self) -> Result<CaptureStorageSnapshot, CaptureError> {
            self.inner.snapshot()
        }
    }

    impl CaptureStorageInventoryMonitor for TargetBlockingStorage {
        fn inventory_storage_identity(&self) -> Option<CaptureStorageIdentity> {
            self.inner.inventory_storage_identity()
        }

        fn inventory(
            &self,
            maximum_objects: usize,
        ) -> Result<CaptureStorageInventory, CaptureError> {
            self.inner.inventory(maximum_objects)
        }
    }

    struct AdmissionBlockingStorage {
        inner: FilesystemCaptureStorage,
        released: StdMutex<bool>,
        release: Condvar,
        entered: Notify,
    }

    impl AdmissionBlockingStorage {
        fn new(inner: FilesystemCaptureStorage) -> Self {
            Self {
                inner,
                released: StdMutex::new(false),
                release: Condvar::new(),
                entered: Notify::new(),
            }
        }

        fn release(&self) -> Result<(), CaptureError> {
            let mut released = self.released.lock().map_err(|_| fixture_lock_error())?;
            *released = true;
            self.release.notify_all();
            Ok(())
        }
    }

    impl CaptureStorage for AdmissionBlockingStorage {
        fn storage_identity(&self) -> Option<CaptureStorageIdentity> {
            CaptureStorage::storage_identity(&self.inner)
        }

        fn write_immutable(&self, file_name: &str, bytes: &[u8]) -> Result<(), CaptureError> {
            if file_name.ends_with(".capture-admission.json") {
                let mut released = self.released.lock().map_err(|_| fixture_lock_error())?;
                self.entered.notify_one();
                while !*released {
                    released = self
                        .release
                        .wait(released)
                        .map_err(|_| fixture_lock_error())?;
                }
            }
            self.inner.write_immutable(file_name, bytes)
        }

        fn read(&self, file_name: &str) -> Result<Vec<u8>, CaptureError> {
            self.inner.read(file_name)
        }

        fn read_optional(&self, file_name: &str) -> Result<Option<Vec<u8>>, CaptureError> {
            self.inner.read_optional(file_name)
        }

        fn list_file_names(&self) -> Result<Vec<String>, CaptureError> {
            self.inner.list_file_names()
        }
    }

    fn fixture_lock_error() -> CaptureError {
        CaptureError::StorageFailure {
            operation: "registered_reservation_fixture_lock",
            message: "fixture lock poisoned".to_owned(),
        }
    }

    fn policy(
        max_records: u64,
        max_payload_bytes: usize,
        max_original_payload_bytes: u64,
        max_finalized_bytes: u64,
        max_file_count: u64,
    ) -> Result<ValidatedCaptureRunPolicy, Box<dyn std::error::Error>> {
        let source = format!(
            r#"
                schema_version = 2
                [runtime]
                channel_capacity = 4
                [capture]
                max_payload_bytes = {max_payload_bytes}
                [capture.run_safety]
                max_duration_millis = 60000
                capacity_check_interval_millis = 1000
                max_records = {max_records}
                max_original_payload_bytes = {max_original_payload_bytes}
                max_finalized_bytes = {max_finalized_bytes}
                max_temporary_bytes = 262144
                max_file_count = {max_file_count}
                max_staging_bytes = 131072
                warning_free_bytes = 524288
                stop_free_bytes = 262144
                reserved_operator_bytes = 131072
                [capture.data_directory]
                kind = "platform_data"
                relative = "experimental-eew/reserved-capture-fixture"
                [provider]
                enabled = false
            "#
        );
        let raw: AppConfig = toml::from_str(&source)?;
        let validated = ValidatedConfig::validate(
            raw,
            &ConfigValidationContext::new(None, PathBuf::from("C:/fixture-data")),
        )?;
        Ok(*validated.capture_run_policy().ok_or("policy missing")?)
    }

    fn registration(
        run_id: &str,
        max_records: u64,
        maximum_in_flight: u64,
    ) -> Result<CaptureRunLedgerRegistration, CaptureRunLedgerError> {
        registration_with_queues(
            run_id,
            max_records,
            maximum_in_flight,
            maximum_in_flight,
            maximum_in_flight,
        )
    }

    fn registration_with_queues(
        run_id: &str,
        max_records: u64,
        priority_queue_capacity: u64,
        persistence_queue_capacity: u64,
        maximum_in_flight: u64,
    ) -> Result<CaptureRunLedgerRegistration, CaptureRunLedgerError> {
        let bounds = CaptureRunLedgerBounds::new(
            max_records,
            priority_queue_capacity,
            persistence_queue_capacity,
            maximum_in_flight,
            1_000,
            2_000,
        )?;
        CaptureRunLedgerRegistration::new(run_id, EvidenceClass::SyntheticFaultInjection, bounds)
    }

    fn record(sequence: u64) -> Result<RawTransportRecord, Box<dyn std::error::Error>> {
        Ok(RawTransportRecord::new(
            RawRecordMetadata::new(
                RecordIdentity::new(
                    ProviderId::new("fixture-provider")?,
                    EndpointId::new("fixture://reserved-capture")?,
                    TransportSessionId::new("fixture-session")?,
                    SourceIdentity::new("FDSN:XX_TEST_00_BHZ", "FDSN:XX_TEST_00_BHZ")?,
                    RecordSequence::new(sequence)?,
                ),
                ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
                    1_800_000_000_000_000_000_i64 + i64::try_from(sequence)?,
                )?),
                MonotonicTimestamp::from_nanos(sequence),
                EvidenceClass::SyntheticFaultInjection,
            ),
            vec![0, 1, u8::try_from(sequence)?, 255],
        )?)
    }

    fn default_policy() -> Result<ValidatedCaptureRunPolicy, Box<dyn std::error::Error>> {
        policy(8, 1_024, 8_192, 2_000_000, 16)
    }

    #[tokio::test]
    async fn multiple_successes_commit_in_exact_ordinal_order()
    -> Result<(), Box<dyn std::error::Error>> {
        let capture_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let capture = Arc::new(FilesystemCaptureStorage::new(capture_dir.path())?);
        let mut ingress = ReservedCaptureTeeIngress::start(
            capture,
            Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?),
            registration("reserved-success-order", 8, 4)?,
            Arc::new(ExactPriorityCaptureVerifier),
            default_policy()?,
            1_024,
        )?;

        for sequence in 1..=3 {
            let admission = ingress.submit(record(sequence)?, sequence * 10).await?;
            assert_eq!(admission.ingress_ordinal, sequence);
            assert_eq!(admission.caller_token, sequence * 10);
            assert_eq!(admission.pending_resolution_count, sequence);
        }
        for sequence in 1..=3 {
            let resolution = ingress
                .next_resolution()
                .await?
                .ok_or("missing resolution")?;
            assert_eq!(resolution.ingress_ordinal, sequence);
            assert_eq!(resolution.caller_token, sequence * 10);
            assert_eq!(
                resolution.authorization,
                ReservedCaptureAuthorization::AcquisitionCommitted
            );
            assert!(resolution.capture.is_some());
        }
        assert!(ingress.next_resolution().await?.is_none());

        let shutdown = ingress.shutdown().await?;
        assert_eq!(shutdown.admitted_records, 3);
        assert_eq!(shutdown.resolved_records, 3);
        assert_eq!(shutdown.acquisition_committed_records, 3);
        assert_eq!(shutdown.branch_loss_records, 0);
        assert_eq!(shutdown.withheld_after_prior_loss_records, 0);
        assert_eq!(shutdown.stop_reason, None);
        assert_eq!(shutdown.maximum_pending_records_observed, 3);
        assert_eq!(shutdown.capture_cross_check.verified_capture_records, 3);
        assert!(shutdown.normal_final_verified);
        assert!(shutdown.capture_cross_check_passed);
        Ok(())
    }

    #[tokio::test]
    async fn inner_priority_loss_blocks_every_later_authorization()
    -> Result<(), Box<dyn std::error::Error>> {
        let capture_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let capture = Arc::new(FilesystemCaptureStorage::new(capture_dir.path())?);
        let mut ingress = ReservedCaptureTeeIngress::start(
            capture,
            Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?),
            registration("reserved-inner-priority-loss", 8, 4)?,
            Arc::new(SelectiveVerifier::failing(2)),
            default_policy()?,
            1_024,
        )?;
        for sequence in 1..=3 {
            ingress.submit(record(sequence)?, sequence).await?;
        }

        let first = ingress.next_resolution().await?.ok_or("missing first")?;
        let second = ingress.next_resolution().await?.ok_or("missing second")?;
        let third = ingress.next_resolution().await?.ok_or("missing third")?;
        assert_eq!(
            first.authorization,
            ReservedCaptureAuthorization::AcquisitionCommitted
        );
        assert_eq!(
            second.authorization,
            ReservedCaptureAuthorization::BranchLoss
        );
        assert_eq!(
            third.authorization,
            ReservedCaptureAuthorization::WithheldAfterPriorLoss
        );
        assert_eq!(second.first_loss_ordinal, Some(2));
        assert_eq!(third.first_loss_ordinal, Some(2));
        assert!(third.capture.is_some());
        assert!(!ingress.accepting_records());

        let shutdown = ingress.shutdown().await?;
        assert_eq!(shutdown.acquisition_committed_records, 1);
        assert_eq!(shutdown.branch_loss_records, 1);
        assert_eq!(shutdown.withheld_after_prior_loss_records, 1);
        assert_eq!(
            shutdown.stop_reason,
            Some(ReservedCaptureStopReason::BranchLoss)
        );
        assert_eq!(shutdown.priority_verified_records, 2);
        assert_eq!(shutdown.persistence_persisted_records, 3);
        assert_eq!(shutdown.capture_cross_check.verified_capture_records, 3);
        Ok(())
    }

    #[tokio::test]
    async fn persistence_loss_before_write_blocks_a_later_raw_success()
    -> Result<(), Box<dyn std::error::Error>> {
        let first_record = record(1)?;
        let first_plan = CaptureFormatV1ObjectPlan::for_record(&first_record)?;
        let capture_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let capture = Arc::new(SelectiveFailStorage::new(
            FilesystemCaptureStorage::new(capture_dir.path())?,
            BTreeSet::from([first_plan.chunk_file().to_owned()]),
        ));
        let mut ingress = ReservedCaptureTeeIngress::start(
            capture,
            Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?),
            registration("reserved-persistence-loss", 8, 4)?,
            Arc::new(ExactPriorityCaptureVerifier),
            default_policy()?,
            1_024,
        )?;
        ingress.submit(first_record, 1).await?;
        ingress.submit(record(2)?, 2).await?;

        let first = ingress.next_resolution().await?.ok_or("missing first")?;
        let second = ingress.next_resolution().await?.ok_or("missing second")?;
        assert_eq!(
            first.authorization,
            ReservedCaptureAuthorization::BranchLoss
        );
        assert!(first.capture.is_none());
        assert_eq!(
            second.authorization,
            ReservedCaptureAuthorization::WithheldAfterPriorLoss
        );
        assert!(second.capture.is_some());

        let shutdown = ingress.shutdown().await?;
        assert_eq!(shutdown.acquisition_committed_records, 0);
        assert_eq!(shutdown.branch_loss_records, 1);
        assert_eq!(shutdown.withheld_after_prior_loss_records, 1);
        assert_eq!(
            shutdown.stop_reason,
            Some(ReservedCaptureStopReason::BranchLoss)
        );
        assert_eq!(shutdown.priority_verified_records, 2);
        assert_eq!(shutdown.persistence_persisted_records, 1);
        assert_eq!(shutdown.capture_cross_check.verified_capture_records, 1);
        Ok(())
    }

    #[tokio::test]
    async fn shutdown_drains_caller_cancelled_successes_without_committing_them()
    -> Result<(), Box<dyn std::error::Error>> {
        let capture_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let capture = Arc::new(FilesystemCaptureStorage::new(capture_dir.path())?);
        let mut ingress = ReservedCaptureTeeIngress::start(
            capture,
            Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?),
            registration("reserved-caller-cancelled", 8, 4)?,
            Arc::new(ExactPriorityCaptureVerifier),
            default_policy()?,
            1_024,
        )?;
        ingress.submit(record(1)?, 101).await?;
        ingress.submit(record(2)?, 102).await?;

        let shutdown = ingress.shutdown().await?;
        assert_eq!(shutdown.admitted_records, 2);
        assert_eq!(shutdown.resolved_records, 2);
        assert_eq!(shutdown.acquisition_committed_records, 0);
        assert_eq!(shutdown.caller_cancelled_after_admission_records, 2);
        assert_eq!(shutdown.withheld_after_prior_loss_records, 0);
        assert_eq!(shutdown.stop_reason, None);
        assert_eq!(shutdown.shutdown_resolutions.len(), 2);
        assert!(shutdown.shutdown_resolutions.iter().all(|resolution| {
            resolution.authorization == ReservedCaptureAuthorization::CallerCancelled
        }));
        assert_eq!(shutdown.capture_cross_check.verified_capture_records, 2);
        Ok(())
    }

    #[tokio::test]
    async fn available_space_reservation_refuses_before_durable_admission()
    -> Result<(), Box<dyn std::error::Error>> {
        let capture_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let capture = Arc::new(AvailableOverrideStorage::new(
            FilesystemCaptureStorage::new(capture_dir.path())?,
        ));
        let mut ingress = ReservedCaptureTeeIngress::start(
            capture.clone(),
            Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?),
            registration("reserved-available-refusal", 8, 4)?,
            Arc::new(ExactPriorityCaptureVerifier),
            default_policy()?,
            1_024,
        )?;
        capture.set_available_bytes(0);
        let error = ingress
            .submit(record(1)?, 1)
            .await
            .expect_err("zero available bytes must refuse admission");
        assert!(matches!(
            error,
            ReservedCaptureTeeError::InsufficientAvailableReservation { available: 0, .. }
        ));
        capture.set_available_bytes(u64::MAX);

        let shutdown = ingress.shutdown().await?;
        assert_eq!(shutdown.admitted_records, 0);
        assert_eq!(shutdown.resolved_records, 0);
        assert_eq!(
            shutdown.stop_reason,
            Some(ReservedCaptureStopReason::AvailableSpaceReservation)
        );
        assert_eq!(shutdown.capture_cross_check.verified_capture_records, 0);
        Ok(())
    }

    #[tokio::test]
    async fn active_target_bound_temporary_is_accepted_and_foreign_temporary_is_rejected()
    -> Result<(), Box<dyn std::error::Error>> {
        let capture_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let original = record(1)?;
        let plan = CaptureFormatV1ObjectPlan::for_record(&original)?;
        let capture = Arc::new(TargetBlockingStorage::new(
            capture_dir.path().to_path_buf(),
        )?);
        let mut ingress = ReservedCaptureTeeIngress::start(
            capture.clone(),
            Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?),
            registration("reserved-target-temporary", 8, 4)?,
            Arc::new(ExactPriorityCaptureVerifier),
            default_policy()?,
            1_024,
        )?;
        ingress.submit(original, 1).await?;
        let entered =
            tokio::time::timeout(Duration::from_secs(1), capture.entered.notified()).await;
        if let Err(error) = entered {
            capture.release()?;
            return Err(error.into());
        }

        let inspection = (|| -> Result<_, Box<dyn std::error::Error>> {
            let accepted = ingress.observe_storage()?;
            fs::write(
                capture_dir.path().join(".eew-capture-foreign.tmp"),
                b"foreign",
            )?;
            let rejected = ingress.observe_storage();
            fs::remove_file(capture_dir.path().join(".eew-capture-foreign.tmp"))?;
            Ok((accepted, rejected))
        })();
        capture.release()?;
        let (accepted, rejected) = inspection?;
        assert_eq!(accepted.active_persistence_ordinal, Some(1));
        assert_eq!(accepted.temporary_file_count, 1);
        assert_eq!(accepted.temporary_bytes, plan.chunk_size_bytes());
        assert!(matches!(
            rejected,
            Err(ReservedCaptureTeeError::StorageInventoryViolation { .. })
        ));

        let resolution = ingress
            .next_resolution()
            .await?
            .ok_or("missing resolution")?;
        assert_eq!(
            resolution.authorization,
            ReservedCaptureAuthorization::WithheldAfterStorageViolation
        );
        let shutdown = ingress.shutdown().await?;
        assert_eq!(shutdown.final_storage.temporary_file_count, 0);
        assert_eq!(shutdown.acquisition_committed_records, 0);
        assert_eq!(shutdown.storage_integrity_withheld_records, 1);
        assert_eq!(
            shutdown.stop_reason,
            Some(ReservedCaptureStopReason::StorageInventoryViolation)
        );
        assert_eq!(shutdown.capture_cross_check.verified_capture_records, 1);
        Ok(())
    }

    #[tokio::test]
    async fn post_completion_inventory_failure_revokes_the_unreturned_commit()
    -> Result<(), Box<dyn std::error::Error>> {
        let capture_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let capture = Arc::new(ForeignAfterManifestStorage::new(
            capture_dir.path().to_path_buf(),
        )?);
        let mut ingress = ReservedCaptureTeeIngress::start(
            capture.clone(),
            Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?),
            registration("reserved-post-completion-inventory", 8, 4)?,
            Arc::new(ExactPriorityCaptureVerifier),
            default_policy()?,
            1_024,
        )?;
        ingress.submit(record(1)?, 1).await?;
        assert!(matches!(
            ingress.next_resolution().await,
            Err(ReservedCaptureTeeError::StorageInventoryViolation { .. })
        ));
        assert!(capture.foreign_path().is_file());
        fs::remove_file(capture.foreign_path())?;

        let shutdown = ingress.shutdown().await?;
        assert_eq!(shutdown.resolved_records, 1);
        assert_eq!(shutdown.acquisition_committed_records, 0);
        assert_eq!(shutdown.storage_integrity_withheld_records, 1);
        assert_eq!(
            shutdown.stop_reason,
            Some(ReservedCaptureStopReason::StorageInventoryViolation)
        );
        assert_eq!(shutdown.capture_cross_check.verified_capture_records, 1);
        Ok(())
    }

    #[tokio::test]
    async fn cancellation_during_durable_admission_requires_recovery()
    -> Result<(), Box<dyn std::error::Error>> {
        let capture_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let capture = Arc::new(FilesystemCaptureStorage::new(capture_dir.path())?);
        let ledger = Arc::new(AdmissionBlockingStorage::new(
            FilesystemCaptureStorage::new(ledger_dir.path())?,
        ));
        let mut ingress = ReservedCaptureTeeIngress::start(
            capture,
            ledger.clone(),
            registration("reserved-cancel-admission", 8, 4)?,
            Arc::new(ExactPriorityCaptureVerifier),
            default_policy()?,
            1_024,
        )?;
        let mut pending = Box::pin(ingress.submit(record(1)?, 1));
        let waiting = tokio::time::timeout(Duration::from_secs(1), async {
            tokio::select! {
                () = ledger.entered.notified() => Ok(()),
                result = &mut pending => Err(format!("admission unexpectedly completed: {result:?}")),
            }
        })
        .await;
        match waiting {
            Ok(Ok(())) => {}
            Ok(Err(message)) => {
                drop(pending);
                ledger.release()?;
                return Err(message.into());
            }
            Err(error) => {
                drop(pending);
                ledger.release()?;
                return Err(error.into());
            }
        }
        drop(pending);
        ledger.release()?;

        assert!(matches!(
            ingress.shutdown().await,
            Err(ReservedCaptureTeeError::RecoveryRequired { .. })
        ));
        Ok(())
    }

    #[tokio::test]
    async fn registered_record_limit_refuses_before_an_extra_admission()
    -> Result<(), Box<dyn std::error::Error>> {
        let capture_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let capture = Arc::new(FilesystemCaptureStorage::new(capture_dir.path())?);
        let mut ingress = ReservedCaptureTeeIngress::start(
            capture,
            Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?),
            registration("reserved-record-limit", 2, 2)?,
            Arc::new(ExactPriorityCaptureVerifier),
            policy(2, 1_024, 2_048, 1_000_000, 4)?,
            1_024,
        )?;
        ingress.submit(record(1)?, 1).await?;
        ingress.submit(record(2)?, 2).await?;
        ingress.next_resolution().await?.ok_or("missing first")?;
        ingress.next_resolution().await?.ok_or("missing second")?;
        assert!(!ingress.accepting_records());
        assert!(matches!(
            ingress.submit(record(3)?, 3).await,
            Err(ReservedCaptureTeeError::ReservationLimit {
                field: "max_records",
                projected: 3,
                maximum: 2
            })
        ));
        let shutdown = ingress.shutdown().await?;
        assert_eq!(shutdown.admitted_records, 2);
        assert_eq!(
            shutdown.stop_reason,
            Some(ReservedCaptureStopReason::RecordLimit)
        );
        Ok(())
    }

    #[tokio::test]
    async fn original_byte_limit_refuses_before_an_extra_admission()
    -> Result<(), Box<dyn std::error::Error>> {
        let capture_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let capture = Arc::new(FilesystemCaptureStorage::new(capture_dir.path())?);
        let mut ingress = ReservedCaptureTeeIngress::start(
            capture,
            Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?),
            registration("reserved-original-limit", 4, 2)?,
            Arc::new(ExactPriorityCaptureVerifier),
            policy(4, 4, 8, 1_000_000, 8)?,
            4,
        )?;
        ingress.submit(record(1)?, 1).await?;
        ingress.submit(record(2)?, 2).await?;
        ingress.next_resolution().await?.ok_or("missing first")?;
        ingress.next_resolution().await?.ok_or("missing second")?;
        assert!(matches!(
            ingress.submit(record(3)?, 3).await,
            Err(ReservedCaptureTeeError::ReservationLimit {
                field: "max_original_payload_bytes",
                projected: 12,
                maximum: 8
            })
        ));
        let shutdown = ingress.shutdown().await?;
        assert_eq!(shutdown.admitted_records, 2);
        assert_eq!(
            shutdown.stop_reason,
            Some(ReservedCaptureStopReason::OriginalPayloadByteLimit)
        );
        Ok(())
    }

    #[tokio::test]
    async fn finalized_byte_limit_refuses_before_an_extra_admission()
    -> Result<(), Box<dyn std::error::Error>> {
        let maximum_finalized =
            CaptureFormatV1StorageBudget::for_payload_bytes(4)?.worst_case_finalized_bytes();
        let capture_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let capture = Arc::new(FilesystemCaptureStorage::new(capture_dir.path())?);
        let mut ingress = ReservedCaptureTeeIngress::start(
            capture,
            Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?),
            registration("reserved-finalized-limit", 4, 2)?,
            Arc::new(ExactPriorityCaptureVerifier),
            policy(4, 4, 16, maximum_finalized, 8)?,
            4,
        )?;
        ingress.submit(record(1)?, 1).await?;
        ingress.next_resolution().await?.ok_or("missing first")?;
        let error = ingress
            .submit(record(2)?, 2)
            .await
            .expect_err("a second worst-case plan must exceed the one-plan byte limit");
        assert!(matches!(
            error,
            ReservedCaptureTeeError::ReservationLimit {
                field: "max_finalized_bytes",
                ..
            }
        ));
        let shutdown = ingress.shutdown().await?;
        assert_eq!(shutdown.admitted_records, 1);
        assert_eq!(
            shutdown.stop_reason,
            Some(ReservedCaptureStopReason::FinalizedByteLimit)
        );
        Ok(())
    }

    #[tokio::test]
    async fn finalized_file_limit_refuses_before_an_extra_admission()
    -> Result<(), Box<dyn std::error::Error>> {
        let capture_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let capture = Arc::new(FilesystemCaptureStorage::new(capture_dir.path())?);
        let mut ingress = ReservedCaptureTeeIngress::start(
            capture,
            Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?),
            registration("reserved-file-limit", 4, 2)?,
            Arc::new(ExactPriorityCaptureVerifier),
            policy(4, 4, 16, 1_000_000, 2)?,
            4,
        )?;
        ingress.submit(record(1)?, 1).await?;
        ingress.next_resolution().await?.ok_or("missing first")?;
        assert!(matches!(
            ingress.submit(record(2)?, 2).await,
            Err(ReservedCaptureTeeError::ReservationLimit {
                field: "max_file_count",
                projected: 4,
                maximum: 2
            })
        ));
        let shutdown = ingress.shutdown().await?;
        assert_eq!(shutdown.admitted_records, 1);
        assert_eq!(
            shutdown.stop_reason,
            Some(ReservedCaptureStopReason::FileCountLimit)
        );
        Ok(())
    }

    #[tokio::test]
    async fn maximum_in_flight_is_enforced_until_ordered_results_are_consumed()
    -> Result<(), Box<dyn std::error::Error>> {
        let capture_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let capture = Arc::new(FilesystemCaptureStorage::new(capture_dir.path())?);
        let mut ingress = ReservedCaptureTeeIngress::start(
            capture,
            Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?),
            registration("reserved-in-flight-limit", 8, 4)?,
            Arc::new(ExactPriorityCaptureVerifier),
            default_policy()?,
            1_024,
        )?;
        for sequence in 1..=4 {
            ingress.submit(record(sequence)?, sequence).await?;
        }
        assert!(matches!(
            ingress.submit(record(5)?, 5).await,
            Err(ReservedCaptureTeeError::MaximumInFlight { maximum: 4 })
        ));
        let first = ingress.next_resolution().await?.ok_or("missing first")?;
        assert_eq!(first.ingress_ordinal, 1);
        ingress.submit(record(5)?, 5).await?;
        for expected in 2..=5 {
            let resolution = ingress
                .next_resolution()
                .await?
                .ok_or("missing resolution")?;
            assert_eq!(resolution.ingress_ordinal, expected);
        }
        let shutdown = ingress.shutdown().await?;
        assert_eq!(shutdown.maximum_pending_records_observed, 4);
        assert_eq!(shutdown.acquisition_committed_records, 5);
        Ok(())
    }

    #[test]
    fn constructor_rejects_a_queued_payload_product_above_the_existing_ceiling()
    -> Result<(), Box<dyn std::error::Error>> {
        let capture_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let capture = Arc::new(FilesystemCaptureStorage::new(capture_dir.path())?);
        let result = ReservedCaptureTeeIngress::start(
            capture,
            Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?),
            registration("reserved-queued-payload-limit", 4_096, 4_096)?,
            Arc::new(ExactPriorityCaptureVerifier),
            policy(4_096, 4, 16_384, 2_000_000, 8_192)?,
            eew_capture::MAX_CAPTURE_PAYLOAD_BYTES,
        );
        assert!(matches!(
            result,
            Err(ReservedCaptureTeeError::QueuedPayloadBudget { .. })
        ));
        Ok(())
    }

    #[test]
    fn constructor_binds_its_maximum_payload_to_the_registered_storage_policy()
    -> Result<(), Box<dyn std::error::Error>> {
        let capture_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let capture = Arc::new(FilesystemCaptureStorage::new(capture_dir.path())?);
        let result = ReservedCaptureTeeIngress::start(
            capture,
            Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?),
            registration("reserved-payload-policy-binding", 8, 4)?,
            Arc::new(ExactPriorityCaptureVerifier),
            default_policy()?,
            1_000_000,
        );
        assert!(matches!(
            result,
            Err(ReservedCaptureTeeError::MaximumPayloadPolicyMismatch {
                field: "max_original_payload_bytes",
                ..
            })
        ));
        Ok(())
    }

    #[test]
    fn constructor_rejects_unbounded_or_asymmetric_registration_shapes()
    -> Result<(), Box<dyn std::error::Error>> {
        let capture_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let capture = Arc::new(FilesystemCaptureStorage::new(capture_dir.path())?);
        let one_in_flight = ReservedCaptureTeeIngress::start(
            capture.clone(),
            Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?),
            registration("reserved-one-in-flight", 8, 1)?,
            Arc::new(ExactPriorityCaptureVerifier),
            default_policy()?,
            1_024,
        );
        assert!(matches!(
            one_in_flight,
            Err(ReservedCaptureTeeError::InvalidMaximumInFlight { observed: 1, .. })
        ));

        let asymmetric = ReservedCaptureTeeIngress::start(
            capture,
            Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?),
            registration_with_queues("reserved-asymmetric-queues", 8, 4, 3, 4)?,
            Arc::new(ExactPriorityCaptureVerifier),
            default_policy()?,
            1_024,
        );
        assert!(matches!(
            asymmetric,
            Err(ReservedCaptureTeeError::QueueCapacityMismatch {
                maximum_in_flight: 4,
                priority: 4,
                persistence: 3
            })
        ));
        Ok(())
    }

    #[test]
    fn constructor_rejects_independent_writer_and_monitor_identities()
    -> Result<(), Box<dyn std::error::Error>> {
        let capture_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let capture = Arc::new(MismatchedIdentityStorage {
            inner: FilesystemCaptureStorage::new(capture_dir.path())?,
        });
        let result = ReservedCaptureTeeIngress::start(
            capture,
            Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?),
            registration("reserved-mismatched-monitor", 8, 4)?,
            Arc::new(ExactPriorityCaptureVerifier),
            default_policy()?,
            1_024,
        );
        assert!(matches!(
            result,
            Err(ReservedCaptureTeeError::StorageMonitorIdentityMismatch)
        ));
        Ok(())
    }

    #[tokio::test]
    async fn exact_inventory_rejects_wrong_size_unknown_name_and_manifest_without_chunk()
    -> Result<(), Box<dyn std::error::Error>> {
        let capture_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let original = record(1)?;
        let plan = CaptureFormatV1ObjectPlan::for_record(&original)?;
        let capture = Arc::new(FilesystemCaptureStorage::new(capture_dir.path())?);
        let mut ingress = ReservedCaptureTeeIngress::start(
            capture.clone(),
            Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?),
            registration("reserved-inventory-faults", 8, 4)?,
            Arc::new(ExactPriorityCaptureVerifier),
            default_policy()?,
            1_024,
        )?;
        ingress.submit(original, 1).await?;
        ingress
            .next_resolution()
            .await?
            .ok_or("missing resolution")?;

        let chunk_path = capture_dir.path().join(plan.chunk_file());
        let manifest_path = capture_dir.path().join(plan.manifest_file());
        let original_chunk = fs::read(&chunk_path)?;
        fs::write(&chunk_path, [])?;
        let wrong_size = ingress.observe_storage();
        fs::write(&chunk_path, &original_chunk)?;
        assert!(matches!(
            wrong_size,
            Err(ReservedCaptureTeeError::StorageInventoryViolation { .. })
        ));

        let foreign_path = capture_dir.path().join("foreign-finalized.json");
        fs::rename(&manifest_path, &foreign_path)?;
        let unknown_name = ingress.observe_storage();
        fs::rename(&foreign_path, &manifest_path)?;
        assert!(matches!(
            unknown_name,
            Err(ReservedCaptureTeeError::StorageInventoryViolation { .. })
        ));

        fs::remove_file(&chunk_path)?;
        let impossible_order = ingress.observe_storage();
        fs::write(&chunk_path, &original_chunk)?;
        assert!(matches!(
            impossible_order,
            Err(ReservedCaptureTeeError::StorageInventoryViolation { .. })
        ));

        let shutdown = ingress.shutdown().await?;
        assert_eq!(shutdown.capture_cross_check.verified_capture_records, 1);
        Ok(())
    }

    #[tokio::test]
    async fn mid_write_orphan_is_retained_and_prevents_successful_shutdown()
    -> Result<(), Box<dyn std::error::Error>> {
        let original = record(1)?;
        let plan = CaptureFormatV1ObjectPlan::for_record(&original)?;
        let capture_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let capture = Arc::new(SelectiveFailStorage::new(
            FilesystemCaptureStorage::new(capture_dir.path())?,
            BTreeSet::from([plan.manifest_file().to_owned()]),
        ));
        let mut ingress = ReservedCaptureTeeIngress::start(
            capture,
            Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?),
            registration("reserved-mid-write-orphan", 8, 4)?,
            Arc::new(ExactPriorityCaptureVerifier),
            default_policy()?,
            1_024,
        )?;
        ingress.submit(original, 1).await?;
        let resolution = ingress
            .next_resolution()
            .await?
            .ok_or("missing resolution")?;
        assert_eq!(
            resolution.authorization,
            ReservedCaptureAuthorization::BranchLoss
        );
        assert!(capture_dir.path().join(plan.chunk_file()).is_file());
        assert!(!capture_dir.path().join(plan.manifest_file()).exists());
        let shutdown = ingress.shutdown().await;
        assert!(
            matches!(
                shutdown,
                Err(ReservedCaptureTeeError::Ledger(
                    CaptureRunLedgerError::Capture(CaptureError::OrphanChunk { .. })
                ))
            ),
            "unexpected shutdown result: {shutdown:?}"
        );
        assert!(capture_dir.path().join(plan.chunk_file()).is_file());
        Ok(())
    }
}
