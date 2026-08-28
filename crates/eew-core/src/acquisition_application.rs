//! ADR-0064 Package-D application finalization and inspect-only restart state.
//!
//! One wrapper owns the injected acquisition lifetime, the downstream drain,
//! and one immutable versioned final diagnostic. Restart inspection opens only
//! existing roots, applies strict released readers, and never appends recovery
//! objects, deletes evidence, or guesses a resolution.

use std::sync::Arc;

use eew_capture::{
    AcquisitionExposureLedgerStatus, CaptureRunExecutionMode, CaptureRunLedgerStatus,
    CaptureStorage, CaptureStorageIdentity, FilesystemCaptureStorage,
    inspect_capture_run_ledger_against_capture_v2, verify_acquisition_exposure_ledger,
    verify_capture_run_ledger_v2,
};
use eew_domain::{ContentHash, EvidenceClass};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::{
    AcquisitionContinuityHub, Clock, ClockReading, InjectedAcquisitionOwner,
    InjectedAcquisitionOwnerError, InjectedAcquisitionOwnerSummary, InjectedAcquisitionProfile,
    InjectedAcquisitionTransport, PreparedCaptureStorageTopology, ValidatedCaptureExecutionMode,
    ValidatedCaptureRunPolicy, ValidatedCaptureStorageTopology,
    ValidatedReservedMultiInflightCapture, capture_exposure_ingress,
    inspect_capture_storage_topology,
};

pub const ACQUISITION_APPLICATION_RESULT_SCHEMA: &str = "eew.acquisition.application-result/1";
pub const ACQUISITION_APPLICATION_DIAGNOSTIC_SCHEMA: &str = "eew.acquisition.application-final/1";
pub const ACQUISITION_APPLICATION_RESTART_INSPECTION_SCHEMA: &str =
    "eew.acquisition.application-restart-inspection/1";
pub const MAX_ACQUISITION_APPLICATION_DIAGNOSTIC_BYTES: usize = 64 * 1024;

const DIAGNOSTIC_SUFFIX: &str = ".application-final.json";
const STORAGE_TOPOLOGY_BINDING_DOMAIN: &str = "eew.acquisition.storage-topology-binding/1";
const QUALIFICATION: &str = "injected application shutdown and inspect-only restart evidence; not provider, complete-exposure, scientific, latency, warning, recovery, or operational qualification";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AcquisitionApplicationFinalStatus {
    CleanShutdown,
    RecoveryRequired,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AcquisitionApplicationFailureCategory {
    Acquisition,
    CaptureOrLedgerFinalization,
    DownstreamContinuity,
    Clock,
    FinalCrossCheck,
    DiagnosticPersistence,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AcquisitionApplicationFinalizationSteps {
    pub transport_intake_stopped: bool,
    pub complete_frame_reconciled: bool,
    pub admitted_records_resolved: bool,
    pub capture_workers_drained: bool,
    pub tee_final_verified: bool,
    pub exposure_final_verified: bool,
    pub raw_cross_check_passed: bool,
    pub downstream_finalized: bool,
}

impl AcquisitionApplicationFinalizationSteps {
    const fn clean() -> Self {
        Self {
            transport_intake_stopped: true,
            complete_frame_reconciled: true,
            admitted_records_resolved: true,
            capture_workers_drained: true,
            tee_final_verified: true,
            exposure_final_verified: true,
            raw_cross_check_passed: true,
            downstream_finalized: true,
        }
    }

    const fn unverified() -> Self {
        Self {
            transport_intake_stopped: false,
            complete_frame_reconciled: false,
            admitted_records_resolved: false,
            capture_workers_drained: false,
            tee_final_verified: false,
            exposure_final_verified: false,
            raw_cross_check_passed: false,
            downstream_finalized: false,
        }
    }

    const fn all_complete(&self) -> bool {
        self.transport_intake_stopped
            && self.complete_frame_reconciled
            && self.admitted_records_resolved
            && self.capture_workers_drained
            && self.tee_final_verified
            && self.exposure_final_verified
            && self.raw_cross_check_passed
            && self.downstream_finalized
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AcquisitionApplicationDiagnostic {
    pub schema_version: String,
    pub run_id_sha256: String,
    pub storage_topology_sha256: String,
    pub execution_mode: CaptureRunExecutionMode,
    pub evidence_class: EvidenceClass,
    pub status: AcquisitionApplicationFinalStatus,
    pub failure_category: Option<AcquisitionApplicationFailureCategory>,
    pub observed_at: Option<ClockReading>,
    pub acquisition_owner_summary_schema: Option<String>,
    pub tee_final_sha256: Option<String>,
    pub exposure_final_sha256: Option<String>,
    pub verified_raw_records: u64,
    pub continuity_generation: u64,
    pub committed_records_acknowledged: u64,
    pub invalidations_acknowledged: u64,
    pub registered_consumers: u64,
    pub finalization_acknowledged_consumers: u64,
    pub steps: AcquisitionApplicationFinalizationSteps,
    pub all_observed_boundaries_accounted: bool,
    pub provider_contacted: bool,
    pub complete_exposure: bool,
    pub scientific_processing: bool,
    pub warning_capability: bool,
    pub operationally_qualified: bool,
    pub experimental: bool,
    pub qualification: String,
}

impl AcquisitionApplicationDiagnostic {
    fn clean(
        run_id_sha256: String,
        storage_topology_sha256: String,
        summary: &InjectedAcquisitionOwnerSummary,
        observed_at: Option<ClockReading>,
    ) -> Result<Self, AcquisitionApplicationError> {
        let registered_consumers =
            u64::try_from(summary.downstream_continuity.registered_consumers.len())
                .map_err(|_| AcquisitionApplicationError::AccountingOverflow)?;
        let diagnostic = Self {
            schema_version: ACQUISITION_APPLICATION_DIAGNOSTIC_SCHEMA.to_owned(),
            run_id_sha256,
            storage_topology_sha256,
            execution_mode: summary.execution_mode,
            evidence_class: summary.evidence_class,
            status: AcquisitionApplicationFinalStatus::CleanShutdown,
            failure_category: None,
            observed_at,
            acquisition_owner_summary_schema: Some(summary.schema_version.to_owned()),
            tee_final_sha256: summary.shutdown.tee.ledger.final_sha256.clone(),
            exposure_final_sha256: summary.shutdown.exposure.final_sha256.clone(),
            verified_raw_records: summary
                .shutdown
                .tee
                .capture_cross_check
                .verified_capture_records,
            continuity_generation: summary.continuity_generation,
            committed_records_acknowledged: summary
                .downstream_continuity
                .committed_records_acknowledged,
            invalidations_acknowledged: summary.downstream_continuity.invalidations_acknowledged,
            registered_consumers,
            finalization_acknowledged_consumers: summary
                .downstream_continuity
                .finalization_acknowledged_consumers,
            steps: AcquisitionApplicationFinalizationSteps::clean(),
            all_observed_boundaries_accounted: summary.all_observed_boundaries_accounted,
            provider_contacted: false,
            complete_exposure: false,
            scientific_processing: false,
            warning_capability: false,
            operationally_qualified: false,
            experimental: true,
            qualification: QUALIFICATION.to_owned(),
        };
        diagnostic.validate()?;
        Ok(diagnostic)
    }

    fn recovery_required(
        run_id_sha256: String,
        storage_topology_sha256: String,
        evidence_class: EvidenceClass,
        failure_category: AcquisitionApplicationFailureCategory,
        observed_at: Option<ClockReading>,
    ) -> Self {
        let diagnostic = Self {
            schema_version: ACQUISITION_APPLICATION_DIAGNOSTIC_SCHEMA.to_owned(),
            run_id_sha256,
            storage_topology_sha256,
            execution_mode: CaptureRunExecutionMode::InjectedLocalFixture,
            evidence_class,
            status: AcquisitionApplicationFinalStatus::RecoveryRequired,
            failure_category: Some(failure_category),
            observed_at,
            acquisition_owner_summary_schema: None,
            tee_final_sha256: None,
            exposure_final_sha256: None,
            verified_raw_records: 0,
            continuity_generation: 0,
            committed_records_acknowledged: 0,
            invalidations_acknowledged: 0,
            registered_consumers: 0,
            finalization_acknowledged_consumers: 0,
            steps: AcquisitionApplicationFinalizationSteps::unverified(),
            all_observed_boundaries_accounted: false,
            provider_contacted: false,
            complete_exposure: false,
            scientific_processing: false,
            warning_capability: false,
            operationally_qualified: false,
            experimental: true,
            qualification: QUALIFICATION.to_owned(),
        };
        debug_assert!(diagnostic.validate().is_ok());
        diagnostic
    }

    fn validate(&self) -> Result<(), AcquisitionApplicationError> {
        if self.schema_version != ACQUISITION_APPLICATION_DIAGNOSTIC_SCHEMA
            || ContentHash::from_hex(&self.run_id_sha256).is_err()
            || ContentHash::from_hex(&self.storage_topology_sha256).is_err()
            || self.execution_mode != CaptureRunExecutionMode::InjectedLocalFixture
            || self.provider_contacted
            || self.complete_exposure
            || self.scientific_processing
            || self.warning_capability
            || self.operationally_qualified
            || !self.experimental
            || self.qualification != QUALIFICATION
        {
            return Err(AcquisitionApplicationError::InvalidDiagnostic);
        }
        for hash in [
            self.tee_final_sha256.as_deref(),
            self.exposure_final_sha256.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            ContentHash::from_hex(hash)
                .map_err(|_| AcquisitionApplicationError::InvalidDiagnostic)?;
        }
        match self.status {
            AcquisitionApplicationFinalStatus::CleanShutdown => {
                if self.failure_category.is_some()
                    || self.observed_at.is_none()
                    || self.acquisition_owner_summary_schema.is_none()
                    || self.tee_final_sha256.is_none()
                    || self.exposure_final_sha256.is_none()
                    || !self.steps.all_complete()
                    || !self.all_observed_boundaries_accounted
                    || self.continuity_generation != self.invalidations_acknowledged
                    || self.registered_consumers == 0
                    || self.finalization_acknowledged_consumers != self.registered_consumers
                {
                    return Err(AcquisitionApplicationError::InvalidDiagnostic);
                }
            }
            AcquisitionApplicationFinalStatus::RecoveryRequired => {
                if self.failure_category.is_none()
                    || self.all_observed_boundaries_accounted
                    || self.steps.all_complete()
                {
                    return Err(AcquisitionApplicationError::InvalidDiagnostic);
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct AcquisitionApplicationDiagnosticReceipt {
    pub file_name: String,
    pub sha256: String,
    pub size_bytes: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum AcquisitionApplicationResult {
    CleanShutdown {
        schema_version: &'static str,
        diagnostic: AcquisitionApplicationDiagnostic,
        diagnostic_receipt: AcquisitionApplicationDiagnosticReceipt,
        acquisition: Box<InjectedAcquisitionOwnerSummary>,
        provider_contacted: bool,
        complete_exposure: bool,
        warning_capability: bool,
        operationally_qualified: bool,
    },
    RecoveryRequired {
        schema_version: &'static str,
        failure_category: AcquisitionApplicationFailureCategory,
        diagnostic: AcquisitionApplicationDiagnostic,
        diagnostic_receipt: Option<AcquisitionApplicationDiagnosticReceipt>,
        diagnostic_persistence_failed: bool,
        provider_contacted: bool,
        complete_exposure: bool,
        warning_capability: bool,
        operationally_qualified: bool,
    },
}

/// One Package-D lifetime owner. Construction remains injected-only.
pub struct InjectedAcquisitionApplicationOwner {
    acquisition: InjectedAcquisitionOwner,
    diagnostic_storage: Arc<FilesystemCaptureStorage>,
    run_id_sha256: String,
    storage_topology_sha256: String,
    evidence_class: EvidenceClass,
}

impl InjectedAcquisitionApplicationOwner {
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        topology: &PreparedCaptureStorageTopology,
        reserved: &ValidatedReservedMultiInflightCapture,
        policy: ValidatedCaptureRunPolicy,
        maximum_payload_bytes: usize,
        run_id: impl Into<String>,
        profile: InjectedAcquisitionProfile,
        transport: Box<dyn InjectedAcquisitionTransport>,
        downstream_continuity: AcquisitionContinuityHub,
    ) -> Result<Self, AcquisitionApplicationError> {
        if reserved.execution_mode() != ValidatedCaptureExecutionMode::InjectedLocalFixture {
            return Err(AcquisitionApplicationError::RegisteredLiveForbidden);
        }
        let diagnostic_storage = Arc::new(FilesystemCaptureStorage::open_existing(
            topology.application_diagnostics_root(),
        )?);
        require_storage_identity(
            diagnostic_storage.as_ref(),
            topology.application_diagnostics_identity(),
        )?;
        let observed = diagnostic_storage.list_file_names()?.len();
        if observed != 0 {
            return Err(AcquisitionApplicationError::NonEmptyDiagnosticRoot { observed });
        }
        let run_id = run_id.into();
        let run_id_sha256 = sha256_hex(run_id.as_bytes());
        let storage_topology_sha256 = storage_topology_sha256(reserved.storage_topology())?;
        let acquisition = InjectedAcquisitionOwner::start(
            topology,
            reserved,
            policy,
            maximum_payload_bytes,
            run_id,
            profile,
            transport,
            downstream_continuity,
        )?;
        Ok(Self {
            acquisition,
            diagnostic_storage,
            run_id_sha256,
            storage_topology_sha256,
            evidence_class: reserved.evidence_class(),
        })
    }

    pub fn request_shutdown(&mut self) {
        self.acquisition.request_shutdown();
    }

    pub async fn run(self, clock: &dyn Clock) -> AcquisitionApplicationResult {
        let Self {
            acquisition,
            diagnostic_storage,
            run_id_sha256,
            storage_topology_sha256,
            evidence_class,
        } = self;
        match acquisition.run(clock).await {
            Ok(summary) => {
                let observed_at = clock.now().ok();
                let diagnostic = match AcquisitionApplicationDiagnostic::clean(
                    run_id_sha256.clone(),
                    storage_topology_sha256.clone(),
                    &summary,
                    observed_at,
                ) {
                    Ok(value) => value,
                    Err(_) => {
                        return Self::recovery_result(
                            diagnostic_storage.as_ref(),
                            &run_id_sha256,
                            &storage_topology_sha256,
                            evidence_class,
                            AcquisitionApplicationFailureCategory::FinalCrossCheck,
                            observed_at,
                        );
                    }
                };
                match persist_diagnostic(diagnostic_storage.as_ref(), &diagnostic) {
                    Ok(diagnostic_receipt) => AcquisitionApplicationResult::CleanShutdown {
                        schema_version: ACQUISITION_APPLICATION_RESULT_SCHEMA,
                        diagnostic,
                        diagnostic_receipt,
                        acquisition: Box::new(summary),
                        provider_contacted: false,
                        complete_exposure: false,
                        warning_capability: false,
                        operationally_qualified: false,
                    },
                    Err(_) => Self::recovery_result(
                        diagnostic_storage.as_ref(),
                        &run_id_sha256,
                        &storage_topology_sha256,
                        evidence_class,
                        AcquisitionApplicationFailureCategory::DiagnosticPersistence,
                        observed_at,
                    ),
                }
            }
            Err(error) => {
                let observed_at = clock.now().ok();
                Self::recovery_result(
                    diagnostic_storage.as_ref(),
                    &run_id_sha256,
                    &storage_topology_sha256,
                    evidence_class,
                    owner_failure_category(&error),
                    observed_at,
                )
            }
        }
    }

    fn recovery_result(
        diagnostic_storage: &dyn CaptureStorage,
        run_id_sha256: &str,
        storage_topology_sha256: &str,
        evidence_class: EvidenceClass,
        failure_category: AcquisitionApplicationFailureCategory,
        observed_at: Option<ClockReading>,
    ) -> AcquisitionApplicationResult {
        let diagnostic = AcquisitionApplicationDiagnostic::recovery_required(
            run_id_sha256.to_owned(),
            storage_topology_sha256.to_owned(),
            evidence_class,
            failure_category,
            observed_at,
        );
        let diagnostic_receipt = persist_diagnostic(diagnostic_storage, &diagnostic).ok();
        AcquisitionApplicationResult::RecoveryRequired {
            schema_version: ACQUISITION_APPLICATION_RESULT_SCHEMA,
            failure_category,
            diagnostic,
            diagnostic_persistence_failed: diagnostic_receipt.is_none(),
            diagnostic_receipt,
            provider_contacted: false,
            complete_exposure: false,
            warning_capability: false,
            operationally_qualified: false,
        }
    }
}

fn owner_failure_category(
    error: &InjectedAcquisitionOwnerError,
) -> AcquisitionApplicationFailureCategory {
    match error {
        InjectedAcquisitionOwnerError::Continuity(_) => {
            AcquisitionApplicationFailureCategory::DownstreamContinuity
        }
        InjectedAcquisitionOwnerError::Clock(_) => AcquisitionApplicationFailureCategory::Clock,
        InjectedAcquisitionOwnerError::FinalCrossCheckMismatch => {
            AcquisitionApplicationFailureCategory::FinalCrossCheck
        }
        InjectedAcquisitionOwnerError::Capture(_)
        | InjectedAcquisitionOwnerError::Ledger(_)
        | InjectedAcquisitionOwnerError::Exposure(_)
        | InjectedAcquisitionOwnerError::Composition(_) => {
            AcquisitionApplicationFailureCategory::CaptureOrLedgerFinalization
        }
        _ => AcquisitionApplicationFailureCategory::Acquisition,
    }
}

fn persist_diagnostic(
    storage: &dyn CaptureStorage,
    diagnostic: &AcquisitionApplicationDiagnostic,
) -> Result<AcquisitionApplicationDiagnosticReceipt, AcquisitionApplicationError> {
    diagnostic.validate()?;
    let bytes = serde_json::to_vec(diagnostic)
        .map_err(|_| AcquisitionApplicationError::DiagnosticEncoding)?;
    if bytes.len() > MAX_ACQUISITION_APPLICATION_DIAGNOSTIC_BYTES {
        return Err(AcquisitionApplicationError::DiagnosticTooLarge {
            observed: bytes.len(),
            maximum: MAX_ACQUISITION_APPLICATION_DIAGNOSTIC_BYTES,
        });
    }
    let file_name = diagnostic_file_name(&diagnostic.run_id_sha256);
    storage.write_immutable(&file_name, &bytes)?;
    let read_back = storage.read(&file_name)?;
    if read_back != bytes {
        return Err(AcquisitionApplicationError::DiagnosticReadbackMismatch);
    }
    let verified = verify_acquisition_application_diagnostic_bytes(&file_name, &read_back)?;
    if &verified != diagnostic {
        return Err(AcquisitionApplicationError::DiagnosticReadbackMismatch);
    }
    Ok(AcquisitionApplicationDiagnosticReceipt {
        file_name,
        sha256: sha256_hex(&bytes),
        size_bytes: u64::try_from(bytes.len())
            .map_err(|_| AcquisitionApplicationError::AccountingOverflow)?,
    })
}

pub fn verify_acquisition_application_diagnostic_bytes(
    file_name: &str,
    bytes: &[u8],
) -> Result<AcquisitionApplicationDiagnostic, AcquisitionApplicationError> {
    if bytes.len() > MAX_ACQUISITION_APPLICATION_DIAGNOSTIC_BYTES {
        return Err(AcquisitionApplicationError::DiagnosticTooLarge {
            observed: bytes.len(),
            maximum: MAX_ACQUISITION_APPLICATION_DIAGNOSTIC_BYTES,
        });
    }
    let diagnostic: AcquisitionApplicationDiagnostic = serde_json::from_slice(bytes)
        .map_err(|_| AcquisitionApplicationError::DiagnosticParsing)?;
    diagnostic.validate()?;
    if file_name != diagnostic_file_name(&diagnostic.run_id_sha256) {
        return Err(AcquisitionApplicationError::InvalidDiagnosticFileName);
    }
    let canonical = serde_json::to_vec(&diagnostic)
        .map_err(|_| AcquisitionApplicationError::DiagnosticEncoding)?;
    if canonical != bytes {
        return Err(AcquisitionApplicationError::NonCanonicalDiagnostic);
    }
    Ok(diagnostic)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AcquisitionApplicationRestartDisposition {
    CleanFinalizedRun,
    RecoverableIncompleteRun,
    ConflictingOrCorruptRun,
    UnknownOrUnregisteredRun,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AcquisitionApplicationInspectionFailure {
    TopologyMissing,
    TopologyInvalid,
    EmptyTopology,
    UnregisteredObjects,
    StorageIdentityMismatch,
    LedgerInvalid,
    ExecutionContextMismatch,
    RawOrCaptureCrossCheckInvalid,
    ExposureTeeCrossCheckInvalid,
    DiagnosticMissing,
    DiagnosticInvalid,
    DiagnosticMismatch,
    RecoveryDiagnostic,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct AcquisitionApplicationRestartInspection {
    pub schema_version: &'static str,
    pub disposition: AcquisitionApplicationRestartDisposition,
    pub failure: Option<AcquisitionApplicationInspectionFailure>,
    pub run_id_sha256: Option<String>,
    pub tee_status: Option<CaptureRunLedgerStatus>,
    pub exposure_status: Option<AcquisitionExposureLedgerStatus>,
    pub diagnostic_status: Option<AcquisitionApplicationFinalStatus>,
    pub verified_raw_records: u64,
    pub continuity_generation: u64,
    pub mutation_performed: bool,
    pub provider_contacted: bool,
    pub complete_exposure: bool,
    pub scientific_processing: bool,
    pub warning_capability: bool,
    pub operationally_qualified: bool,
    pub experimental: bool,
    pub qualification: &'static str,
}

impl AcquisitionApplicationRestartInspection {
    fn classified(
        disposition: AcquisitionApplicationRestartDisposition,
        failure: Option<AcquisitionApplicationInspectionFailure>,
    ) -> Self {
        Self {
            schema_version: ACQUISITION_APPLICATION_RESTART_INSPECTION_SCHEMA,
            disposition,
            failure,
            run_id_sha256: None,
            tee_status: None,
            exposure_status: None,
            diagnostic_status: None,
            verified_raw_records: 0,
            continuity_generation: 0,
            mutation_performed: false,
            provider_contacted: false,
            complete_exposure: false,
            scientific_processing: false,
            warning_capability: false,
            operationally_qualified: false,
            experimental: true,
            qualification: QUALIFICATION,
        }
    }
}

/// Strictly classifies one existing schema-3 run without mutation.
#[must_use]
pub fn inspect_acquisition_application_restart(
    reserved: &ValidatedReservedMultiInflightCapture,
) -> AcquisitionApplicationRestartInspection {
    if reserved.execution_mode() != ValidatedCaptureExecutionMode::InjectedLocalFixture {
        return AcquisitionApplicationRestartInspection::classified(
            AcquisitionApplicationRestartDisposition::UnknownOrUnregisteredRun,
            Some(AcquisitionApplicationInspectionFailure::ExecutionContextMismatch),
        );
    }
    let expected_storage_topology_sha256 =
        match storage_topology_sha256(reserved.storage_topology()) {
            Ok(value) => value,
            Err(_) => {
                return inspection_failure(
                    AcquisitionApplicationInspectionFailure::TopologyInvalid,
                );
            }
        };
    let topology = match inspect_capture_storage_topology(reserved.storage_topology()) {
        Ok(value) => value,
        Err(error) => {
            let missing = matches!(
                &error,
                crate::CaptureStorageTopologyError::Io { source, .. }
                    if source.kind() == std::io::ErrorKind::NotFound
            );
            return AcquisitionApplicationRestartInspection::classified(
                if missing {
                    AcquisitionApplicationRestartDisposition::UnknownOrUnregisteredRun
                } else {
                    AcquisitionApplicationRestartDisposition::ConflictingOrCorruptRun
                },
                Some(if missing {
                    AcquisitionApplicationInspectionFailure::TopologyMissing
                } else {
                    AcquisitionApplicationInspectionFailure::TopologyInvalid
                }),
            );
        }
    };
    let raw = match open_inspected_storage(
        topology.raw_capture_root(),
        topology.raw_capture_identity(),
    ) {
        Ok(value) => value,
        Err(failure) => return inspection_failure(failure),
    };
    let tee = match open_inspected_storage(
        topology.capture_run_ledger_root(),
        topology.capture_run_ledger_identity(),
    ) {
        Ok(value) => value,
        Err(failure) => return inspection_failure(failure),
    };
    let exposure = match open_inspected_storage(
        topology.acquisition_exposure_root(),
        topology.acquisition_exposure_identity(),
    ) {
        Ok(value) => value,
        Err(failure) => return inspection_failure(failure),
    };
    let diagnostics = match open_inspected_storage(
        topology.application_diagnostics_root(),
        topology.application_diagnostics_identity(),
    ) {
        Ok(value) => value,
        Err(failure) => return inspection_failure(failure),
    };
    let raw_names = match raw.list_file_names() {
        Ok(value) => value,
        Err(_) => {
            return inspection_failure(AcquisitionApplicationInspectionFailure::TopologyInvalid);
        }
    };
    let tee_names = match tee.list_file_names() {
        Ok(value) => value,
        Err(_) => {
            return inspection_failure(AcquisitionApplicationInspectionFailure::TopologyInvalid);
        }
    };
    let exposure_names = match exposure.list_file_names() {
        Ok(value) => value,
        Err(_) => {
            return inspection_failure(AcquisitionApplicationInspectionFailure::TopologyInvalid);
        }
    };
    let diagnostic_names = match diagnostics.list_file_names() {
        Ok(value) => value,
        Err(_) => {
            return inspection_failure(AcquisitionApplicationInspectionFailure::TopologyInvalid);
        }
    };
    if raw_names.is_empty()
        && tee_names.is_empty()
        && exposure_names.is_empty()
        && diagnostic_names.is_empty()
    {
        return AcquisitionApplicationRestartInspection::classified(
            AcquisitionApplicationRestartDisposition::UnknownOrUnregisteredRun,
            Some(AcquisitionApplicationInspectionFailure::EmptyTopology),
        );
    }
    if tee_names.is_empty() && exposure_names.is_empty() {
        return AcquisitionApplicationRestartInspection::classified(
            AcquisitionApplicationRestartDisposition::UnknownOrUnregisteredRun,
            Some(AcquisitionApplicationInspectionFailure::UnregisteredObjects),
        );
    }
    let maximum_records = reserved.bounds().max_records();
    let verified_tee = match verify_capture_run_ledger_v2(&tee, maximum_records) {
        Ok(value) => value,
        Err(_) => {
            return inspection_failure(AcquisitionApplicationInspectionFailure::LedgerInvalid);
        }
    };
    let verified_exposure = match verify_acquisition_exposure_ledger(
        &exposure,
        reserved.maximum_exposure_events(),
        reserved.maximum_exposure_object_bytes(),
    ) {
        Ok(value) => value,
        Err(_) => {
            return inspection_failure(AcquisitionApplicationInspectionFailure::LedgerInvalid);
        }
    };
    let tee_summary = verified_tee.summary();
    let exposure_summary = verified_exposure.summary();
    let expected_mode = CaptureRunExecutionMode::InjectedLocalFixture;
    if tee_summary.execution_mode != expected_mode
        || exposure_summary.execution_mode != expected_mode
        || tee_summary.evidence_class != reserved.evidence_class()
        || exposure_summary.evidence_class != reserved.evidence_class()
        || tee_summary.run_id_sha256 != exposure_summary.run_id_sha256
        || tee_summary.activation_registration_id.is_some()
        || tee_summary.activation_registration_sha256.is_some()
        || exposure_summary.activation_registration_id.is_some()
        || exposure_summary.activation_registration_sha256.is_some()
        || tee_summary.provider_contacted
        || exposure_summary.provider_contacted
    {
        return inspection_failure(
            AcquisitionApplicationInspectionFailure::ExecutionContextMismatch,
        );
    }
    let capture_cross_check =
        match inspect_capture_run_ledger_against_capture_v2(&tee, &raw, maximum_records) {
            Ok(value) => value,
            Err(_) => {
                return inspection_failure(
                    AcquisitionApplicationInspectionFailure::RawOrCaptureCrossCheckInvalid,
                );
            }
        };
    if !capture_exposure_ingress::cross_check_verified_exposure_and_tee(
        &verified_exposure,
        &verified_tee,
    ) {
        return inspection_failure(
            AcquisitionApplicationInspectionFailure::ExposureTeeCrossCheckInvalid,
        );
    }
    let mut inspection = AcquisitionApplicationRestartInspection::classified(
        AcquisitionApplicationRestartDisposition::RecoverableIncompleteRun,
        None,
    );
    inspection.run_id_sha256 = Some(tee_summary.run_id_sha256.clone());
    inspection.tee_status = Some(tee_summary.status);
    inspection.exposure_status = Some(exposure_summary.status);
    inspection.verified_raw_records = capture_cross_check.verified_capture_records;
    inspection.continuity_generation = exposure_summary.continuity_generation;
    if diagnostic_names.is_empty() {
        inspection.failure = Some(AcquisitionApplicationInspectionFailure::DiagnosticMissing);
        return inspection;
    }
    if diagnostic_names.len() != 1 {
        return inspection_failure(AcquisitionApplicationInspectionFailure::DiagnosticInvalid);
    }
    let diagnostic_bytes = match diagnostics.read(&diagnostic_names[0]) {
        Ok(value) => value,
        Err(_) => {
            return inspection_failure(AcquisitionApplicationInspectionFailure::DiagnosticInvalid);
        }
    };
    let diagnostic = match verify_acquisition_application_diagnostic_bytes(
        &diagnostic_names[0],
        &diagnostic_bytes,
    ) {
        Ok(value) => value,
        Err(_) => {
            return inspection_failure(AcquisitionApplicationInspectionFailure::DiagnosticInvalid);
        }
    };
    inspection.diagnostic_status = Some(diagnostic.status);
    let final_hashes_match = diagnostic.tee_final_sha256 == tee_summary.final_sha256
        && diagnostic.exposure_final_sha256 == exposure_summary.final_sha256;
    if diagnostic.run_id_sha256 != tee_summary.run_id_sha256
        || diagnostic.storage_topology_sha256 != expected_storage_topology_sha256
        || diagnostic.execution_mode != tee_summary.execution_mode
        || diagnostic.evidence_class != tee_summary.evidence_class
        || (diagnostic.status == AcquisitionApplicationFinalStatus::CleanShutdown
            && (diagnostic.continuity_generation != exposure_summary.continuity_generation
                || diagnostic.committed_records_acknowledged
                    != exposure_summary.acquisition_committed_count
                || diagnostic.invalidations_acknowledged != exposure_summary.continuity_generation
                || !final_hashes_match
                || diagnostic.verified_raw_records != capture_cross_check.verified_capture_records))
    {
        return inspection_failure(AcquisitionApplicationInspectionFailure::DiagnosticMismatch);
    }
    if diagnostic.status == AcquisitionApplicationFinalStatus::RecoveryRequired {
        inspection.failure = Some(AcquisitionApplicationInspectionFailure::RecoveryDiagnostic);
        return inspection;
    }
    let clean = tee_summary.status == CaptureRunLedgerStatus::FinalizedNormal
        && exposure_summary.status == AcquisitionExposureLedgerStatus::FinalizedNormal
        && tee_summary.unresolved_count == 0
        && exposure_summary.unresolved_received_frames == 0
        && exposure_summary.unresolved_tee_admissions == 0
        && exposure_summary.all_observed_boundaries_accounted
        && capture_cross_check.unreferenced_capture_records == 0
        && capture_cross_check.all_persisted_resolutions_verified
        && diagnostic.steps.all_complete()
        && diagnostic.all_observed_boundaries_accounted;
    if !clean {
        return inspection_failure(AcquisitionApplicationInspectionFailure::DiagnosticMismatch);
    }
    inspection.disposition = AcquisitionApplicationRestartDisposition::CleanFinalizedRun;
    inspection.failure = None;
    inspection
}

fn open_inspected_storage(
    root: &std::path::Path,
    expected_identity: CaptureStorageIdentity,
) -> Result<FilesystemCaptureStorage, AcquisitionApplicationInspectionFailure> {
    let storage = FilesystemCaptureStorage::open_existing(root)
        .map_err(|_| AcquisitionApplicationInspectionFailure::TopologyInvalid)?;
    if storage.storage_identity() != Some(expected_identity) {
        return Err(AcquisitionApplicationInspectionFailure::StorageIdentityMismatch);
    }
    Ok(storage)
}

fn inspection_failure(
    failure: AcquisitionApplicationInspectionFailure,
) -> AcquisitionApplicationRestartInspection {
    AcquisitionApplicationRestartInspection::classified(
        AcquisitionApplicationRestartDisposition::ConflictingOrCorruptRun,
        Some(failure),
    )
}

fn require_storage_identity(
    storage: &FilesystemCaptureStorage,
    expected: CaptureStorageIdentity,
) -> Result<(), AcquisitionApplicationError> {
    if storage.storage_identity() != Some(expected) {
        return Err(AcquisitionApplicationError::DiagnosticStorageIdentityMismatch);
    }
    Ok(())
}

fn diagnostic_file_name(run_id_sha256: &str) -> String {
    format!("{run_id_sha256}{DIAGNOSTIC_SUFFIX}")
}

fn storage_topology_sha256(
    topology: &ValidatedCaptureStorageTopology,
) -> Result<String, AcquisitionApplicationError> {
    let mut bytes = Vec::new();
    for (label, root) in [
        (
            "domain",
            std::path::Path::new(STORAGE_TOPOLOGY_BINDING_DOMAIN),
        ),
        ("raw_capture", topology.raw_capture_root()),
        ("ledger_parent", topology.ledger_parent_root()),
        ("capture_run_ledger", topology.capture_run_ledger_root()),
        ("acquisition_exposure", topology.acquisition_exposure_root()),
        (
            "application_diagnostics",
            topology.application_diagnostics_root(),
        ),
    ] {
        let root = root
            .to_str()
            .ok_or(AcquisitionApplicationError::InvalidStorageTopologyBinding)?;
        let label_len = u64::try_from(label.len())
            .map_err(|_| AcquisitionApplicationError::AccountingOverflow)?;
        let root_len = u64::try_from(root.len())
            .map_err(|_| AcquisitionApplicationError::AccountingOverflow)?;
        bytes.extend_from_slice(&label_len.to_le_bytes());
        bytes.extend_from_slice(label.as_bytes());
        bytes.extend_from_slice(&root_len.to_le_bytes());
        bytes.extend_from_slice(root.as_bytes());
    }
    Ok(sha256_hex(&bytes))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest: [u8; 32] = Sha256::digest(bytes).into();
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(64);
    for byte in digest {
        output.push(char::from(HEX[usize::from(byte >> 4)]));
        output.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    output
}

#[derive(Debug, Error)]
pub enum AcquisitionApplicationError {
    #[error(transparent)]
    Storage(#[from] eew_capture::CaptureError),
    #[error(transparent)]
    Owner(#[from] InjectedAcquisitionOwnerError),
    #[error("registered-live execution is forbidden in ADR-0064 Package D")]
    RegisteredLiveForbidden,
    #[error("validated storage topology cannot be bound to stable UTF-8 root identities")]
    InvalidStorageTopologyBinding,
    #[error("prepared application-diagnostics storage identity changed")]
    DiagnosticStorageIdentityMismatch,
    #[error(
        "application-diagnostics root must be empty before a run; observed {observed} object(s)"
    )]
    NonEmptyDiagnosticRoot { observed: usize },
    #[error("application diagnostic is invalid")]
    InvalidDiagnostic,
    #[error("application diagnostic file name is invalid")]
    InvalidDiagnosticFileName,
    #[error("application diagnostic JSON could not be parsed")]
    DiagnosticParsing,
    #[error("application diagnostic JSON could not be encoded")]
    DiagnosticEncoding,
    #[error("application diagnostic JSON is not canonical")]
    NonCanonicalDiagnostic,
    #[error("application diagnostic read-back disagrees with written bytes")]
    DiagnosticReadbackMismatch,
    #[error("application diagnostic has {observed} bytes, maximum {maximum}")]
    DiagnosticTooLarge { observed: usize, maximum: usize },
    #[error("application diagnostic accounting overflowed")]
    AccountingOverflow,
}

#[cfg(test)]
mod tests {
    use std::{collections::VecDeque, error::Error, fs, path::Path, time::Duration};

    use eew_domain::{
        EndpointId, MonotonicTimestamp, ProviderId, ServerReceiptTimestamp, SourceIdentity,
        TransportSessionId, UtcTimestamp,
    };
    use eew_ingest::{
        FrameLimits, ReconnectPolicy, SeedLinkEndpoint, SeedLinkProtocol, SeedLinkSessionConfig,
        SeedLinkStationKey, SeedLinkStationSubscription, SeedLinkTransportSecurity,
    };
    use tempfile::TempDir;

    use crate::{
        AcquisitionContinuityAcknowledgement, AcquisitionContinuityAcknowledgementOutcome,
        AcquisitionContinuityCommand, AcquisitionContinuityConsumer,
        AcquisitionContinuityConsumerFailure, AcquisitionContinuityConsumerKind,
        AcquisitionContinuityFuture, ConfigValidationContext, InjectedAcquisitionConnectOutcome,
        InjectedAcquisitionConnectionRequest, InjectedAcquisitionFrame, InjectedAcquisitionFuture,
        InjectedAcquisitionReadOutcome, InjectedAcquisitionSession,
        InjectedAcquisitionSessionDescriptor, InjectedAcquisitionTransportFailure,
        InjectedAcquisitionTransportKind, ManualClock, ValidatedConfig,
        prepare_capture_storage_topology,
    };

    use super::*;

    struct Fixture {
        _temporary: TempDir,
        config: ValidatedConfig,
        topology: PreparedCaptureStorageTopology,
    }

    impl Fixture {
        fn new() -> Result<Self, Box<dyn Error>> {
            let temporary = TempDir::new()?;
            let raw = temporary.path().join("raw");
            let ledger = temporary.path().join("ledger");
            let config = injected_config(&raw, &ledger, &temporary.path().join("platform"))?;
            let topology = prepare_capture_storage_topology(
                config
                    .reserved_multi_inflight()
                    .ok_or("missing reserved configuration")?
                    .storage_topology(),
            )?;
            Ok(Self {
                _temporary: temporary,
                config,
                topology,
            })
        }

        fn start(
            &self,
            run_id: &str,
            fail_finalization: bool,
            reads: VecDeque<InjectedAcquisitionReadOutcome>,
        ) -> Result<InjectedAcquisitionApplicationOwner, Box<dyn Error>> {
            let profile = profile()?;
            let descriptor = descriptor(&profile, "package-d-session")?;
            let transport = TestTransport {
                descriptor: Some(descriptor),
                reads,
            };
            let continuity = AcquisitionContinuityHub::new(
                vec![Box::new(TestContinuityConsumer { fail_finalization })],
                Duration::from_millis(1_000),
            )?;
            Ok(InjectedAcquisitionApplicationOwner::start(
                &self.topology,
                self.config
                    .reserved_multi_inflight()
                    .ok_or("missing reserved configuration")?,
                *self
                    .config
                    .capture_run_policy()
                    .ok_or("missing capture policy")?,
                self.config.max_payload_bytes(),
                run_id,
                profile,
                Box::new(transport),
                continuity,
            )?)
        }

        fn inspect(&self) -> AcquisitionApplicationRestartInspection {
            inspect_acquisition_application_restart(
                self.config
                    .reserved_multi_inflight()
                    .expect("fixture has reserved configuration"),
            )
        }

        fn object_names(&self) -> Result<Vec<Vec<String>>, Box<dyn Error>> {
            Ok([
                self.topology.raw_capture_root(),
                self.topology.capture_run_ledger_root(),
                self.topology.acquisition_exposure_root(),
                self.topology.application_diagnostics_root(),
            ]
            .into_iter()
            .map(|root| {
                FilesystemCaptureStorage::open_existing(root)
                    .and_then(|storage| storage.list_file_names())
            })
            .collect::<Result<Vec<_>, _>>()?)
        }
    }

    fn injected_config(
        raw: &Path,
        ledger: &Path,
        platform: &Path,
    ) -> Result<ValidatedConfig, Box<dyn Error>> {
        let text = format!(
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
max_finalized_bytes = 4194304
max_temporary_bytes = 1048576
max_file_count = 64
max_staging_bytes = 1048576
warning_free_bytes = 3145728
stop_free_bytes = 2097152
reserved_operator_bytes = 1048576
[capture.data_directory]
kind = "absolute"
path = "{}"
[capture.ledger_parent]
kind = "absolute"
path = "{}"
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
evidence_class = "synthetic_fault_injection"
[provider]
enabled = false
"#,
            toml_path(raw),
            toml_path(ledger),
        );
        Ok(ValidatedConfig::from_toml_bytes(
            text.as_bytes(),
            &ConfigValidationContext::new(None, platform.to_path_buf()),
        )?)
    }

    fn registered_live_config(
        raw: &Path,
        ledger: &Path,
        activation: &Path,
        platform: &Path,
    ) -> Result<ValidatedConfig, Box<dyn Error>> {
        let text = format!(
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
max_finalized_bytes = 4194304
max_temporary_bytes = 1048576
max_file_count = 64
max_staging_bytes = 1048576
warning_free_bytes = 3145728
stop_free_bytes = 2097152
reserved_operator_bytes = 1048576
[capture.data_directory]
kind = "absolute"
path = "{}"
[capture.ledger_parent]
kind = "absolute"
path = "{}"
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
execution_mode = "registered_live"
evidence_class = "prospective"
activation_registration_id = "stale-activation-fixture"
activation_registration_path = "{}"
activation_registration_sha256 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
[provider]
enabled = true
id = "fixture-provider"
[provider.seedlink]
host = "provider.invalid"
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
            toml_path(raw),
            toml_path(ledger),
            toml_path(activation),
        );
        Ok(ValidatedConfig::from_toml_bytes(
            text.as_bytes(),
            &ConfigValidationContext::new(None, platform.to_path_buf()),
        )?)
    }

    struct TestContinuityConsumer {
        fail_finalization: bool,
    }

    impl AcquisitionContinuityConsumer for TestContinuityConsumer {
        fn kind(&self) -> AcquisitionContinuityConsumerKind {
            AcquisitionContinuityConsumerKind::StationXml
        }

        fn apply<'a>(
            &'a mut self,
            command: AcquisitionContinuityCommand,
        ) -> AcquisitionContinuityFuture<
            'a,
            Result<AcquisitionContinuityAcknowledgement, AcquisitionContinuityConsumerFailure>,
        > {
            Box::pin(async move {
                if self.fail_finalization
                    && matches!(command, AcquisitionContinuityCommand::Finalize(_))
                {
                    return Err(AcquisitionContinuityConsumerFailure::WorkerFailed);
                }
                Ok(AcquisitionContinuityAcknowledgement::new(
                    AcquisitionContinuityConsumerKind::StationXml,
                    command,
                    AcquisitionContinuityAcknowledgementOutcome::Applied,
                ))
            })
        }
    }

    struct TestTransport {
        descriptor: Option<InjectedAcquisitionSessionDescriptor>,
        reads: VecDeque<InjectedAcquisitionReadOutcome>,
    }

    struct TestSession {
        descriptor: InjectedAcquisitionSessionDescriptor,
        reads: VecDeque<InjectedAcquisitionReadOutcome>,
    }

    impl InjectedAcquisitionSession for TestSession {
        fn descriptor(&self) -> &InjectedAcquisitionSessionDescriptor {
            &self.descriptor
        }

        fn next_frame<'a>(
            &'a mut self,
        ) -> InjectedAcquisitionFuture<
            'a,
            Result<InjectedAcquisitionReadOutcome, InjectedAcquisitionTransportFailure>,
        > {
            let outcome = self
                .reads
                .pop_front()
                .unwrap_or(InjectedAcquisitionReadOutcome::ShutdownRequested);
            Box::pin(async move { Ok(outcome) })
        }
    }

    impl InjectedAcquisitionTransport for TestTransport {
        fn kind(&self) -> InjectedAcquisitionTransportKind {
            InjectedAcquisitionTransportKind::InjectedLocalFixture
        }

        fn connect<'a>(
            &'a mut self,
            _request: InjectedAcquisitionConnectionRequest,
        ) -> InjectedAcquisitionFuture<
            'a,
            Result<InjectedAcquisitionConnectOutcome, InjectedAcquisitionTransportFailure>,
        > {
            let descriptor = self.descriptor.take();
            let reads = std::mem::take(&mut self.reads);
            Box::pin(async move {
                Ok(match descriptor {
                    Some(descriptor) => {
                        InjectedAcquisitionConnectOutcome::Session(Box::new(TestSession {
                            descriptor,
                            reads,
                        }))
                    }
                    None => InjectedAcquisitionConnectOutcome::ShutdownRequested,
                })
            })
        }
    }

    fn profile() -> Result<InjectedAcquisitionProfile, Box<dyn Error>> {
        let endpoint = SeedLinkEndpoint::new(
            "injected.invalid",
            18_000,
            SeedLinkTransportSecurity::Plaintext,
        )?;
        let station = SeedLinkStationKey::new("FR", "ABJF")?;
        let subscription = SeedLinkStationSubscription::new(station, vec!["00_HH?.D".to_owned()])?;
        let session = SeedLinkSessionConfig::new(
            endpoint,
            SeedLinkProtocol::V4,
            vec![subscription],
            Some("experimental-eew/0.1".to_owned()),
            Duration::from_secs(2),
            Duration::from_secs(2),
            FrameLimits::conservative(),
        )?;
        Ok(InjectedAcquisitionProfile::new(
            ProviderId::new("fixture-provider")?,
            EndpointId::new("fixture://injected.invalid/FR/ABJF")?,
            SourceIdentity::new("FR.ABJF.00.HHZ.D", "FR.ABJF.00.HHZ.D")?,
            session,
            ReconnectPolicy::new(Duration::from_millis(1), Duration::from_millis(4), 3)?,
        )?)
    }

    fn descriptor(
        profile: &InjectedAcquisitionProfile,
        session_id: &str,
    ) -> Result<InjectedAcquisitionSessionDescriptor, Box<dyn Error>> {
        Ok(InjectedAcquisitionSessionDescriptor::new(
            profile.provider_id().clone(),
            profile.endpoint_id().clone(),
            profile.source_identity().clone(),
            profile.station_key().clone(),
            TransportSessionId::new(session_id)?,
        ))
    }

    fn reads() -> Result<VecDeque<InjectedAcquisitionReadOutcome>, Box<dyn Error>> {
        Ok(VecDeque::from([
            InjectedAcquisitionReadOutcome::Frame(InjectedAcquisitionFrame::new(
                10,
                b"package-d-frame".to_vec(),
            )?),
            InjectedAcquisitionReadOutcome::ShutdownRequested,
        ]))
    }

    fn clock() -> Result<ManualClock, Box<dyn Error>> {
        Ok(ManualClock::new(
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_700_000_000_000_000_000)?),
            MonotonicTimestamp::from_nanos(42),
        ))
    }

    fn toml_path(path: &Path) -> String {
        path.display().to_string().replace('\\', "/")
    }

    #[test]
    fn empty_prepared_topology_is_unknown_and_inspection_is_repeatable()
    -> Result<(), Box<dyn Error>> {
        let fixture = Fixture::new()?;
        let before = fixture.object_names()?;
        let first = fixture.inspect();
        let second = fixture.inspect();
        assert_eq!(first, second);
        assert_eq!(
            first.disposition,
            AcquisitionApplicationRestartDisposition::UnknownOrUnregisteredRun
        );
        assert_eq!(
            first.failure,
            Some(AcquisitionApplicationInspectionFailure::EmptyTopology)
        );
        assert!(!first.mutation_performed);
        assert_eq!(before, fixture.object_names()?);
        Ok(())
    }

    #[tokio::test]
    async fn clean_application_finalizes_persists_and_inspects_without_mutation()
    -> Result<(), Box<dyn Error>> {
        let fixture = Fixture::new()?;
        let result = fixture
            .start("package-d-clean", false, reads()?)?
            .run(&clock()?)
            .await;
        let AcquisitionApplicationResult::CleanShutdown {
            diagnostic,
            diagnostic_receipt,
            acquisition,
            ..
        } = result
        else {
            return Err("clean application returned recovery-required".into());
        };
        assert_eq!(
            diagnostic.status,
            AcquisitionApplicationFinalStatus::CleanShutdown
        );
        assert!(diagnostic.steps.all_complete());
        assert!(acquisition.downstream_continuity.finalized);
        assert_eq!(
            acquisition
                .downstream_continuity
                .finalization_acknowledged_consumers,
            1
        );
        let stored = fs::read(
            fixture
                .topology
                .application_diagnostics_root()
                .join(&diagnostic_receipt.file_name),
        )?;
        assert_eq!(sha256_hex(&stored), diagnostic_receipt.sha256);
        assert_eq!(
            verify_acquisition_application_diagnostic_bytes(
                &diagnostic_receipt.file_name,
                &stored,
            )?,
            diagnostic
        );
        let before = fixture.object_names()?;
        let first = fixture.inspect();
        let second = fixture.inspect();
        assert_eq!(first, second);
        assert_eq!(
            first.disposition,
            AcquisitionApplicationRestartDisposition::CleanFinalizedRun
        );
        assert_eq!(first.failure, None);
        assert!(!first.mutation_performed);
        assert_eq!(before, fixture.object_names()?);
        Ok(())
    }

    #[tokio::test]
    async fn abrupt_lifetime_end_with_open_ledgers_is_recoverable_and_unmodified()
    -> Result<(), Box<dyn Error>> {
        let fixture = Fixture::new()?;
        let owner = fixture.start("package-d-abrupt", false, reads()?)?;
        drop(owner);
        let before = fixture.object_names()?;
        let inspection = fixture.inspect();
        assert_eq!(
            inspection.disposition,
            AcquisitionApplicationRestartDisposition::RecoverableIncompleteRun
        );
        assert_eq!(inspection.tee_status, Some(CaptureRunLedgerStatus::Open));
        assert_eq!(
            inspection.exposure_status,
            Some(AcquisitionExposureLedgerStatus::Open)
        );
        assert_eq!(
            inspection.failure,
            Some(AcquisitionApplicationInspectionFailure::DiagnosticMissing)
        );
        assert_eq!(before, fixture.object_names()?);
        Ok(())
    }

    #[tokio::test]
    async fn downstream_worker_loss_returns_and_inspects_recovery_required()
    -> Result<(), Box<dyn Error>> {
        let fixture = Fixture::new()?;
        let result = fixture
            .start("package-d-worker-loss", true, reads()?)?
            .run(&clock()?)
            .await;
        assert!(matches!(
            result,
            AcquisitionApplicationResult::RecoveryRequired {
                failure_category: AcquisitionApplicationFailureCategory::DownstreamContinuity,
                diagnostic_persistence_failed: false,
                ..
            }
        ));
        let inspection = fixture.inspect();
        assert_eq!(
            inspection.disposition,
            AcquisitionApplicationRestartDisposition::RecoverableIncompleteRun
        );
        assert_eq!(
            inspection.failure,
            Some(AcquisitionApplicationInspectionFailure::RecoveryDiagnostic)
        );
        Ok(())
    }

    #[tokio::test]
    async fn missing_final_diagnostic_is_recoverable_but_raw_loss_is_corrupt()
    -> Result<(), Box<dyn Error>> {
        let missing_diagnostic = Fixture::new()?;
        let result = missing_diagnostic
            .start("package-d-missing-diagnostic", false, reads()?)?
            .run(&clock()?)
            .await;
        let AcquisitionApplicationResult::CleanShutdown {
            diagnostic_receipt, ..
        } = result
        else {
            return Err("clean fixture returned recovery-required".into());
        };
        fs::remove_file(
            missing_diagnostic
                .topology
                .application_diagnostics_root()
                .join(diagnostic_receipt.file_name),
        )?;
        let inspection = missing_diagnostic.inspect();
        assert_eq!(
            inspection.disposition,
            AcquisitionApplicationRestartDisposition::RecoverableIncompleteRun
        );
        assert_eq!(
            inspection.failure,
            Some(AcquisitionApplicationInspectionFailure::DiagnosticMissing)
        );

        let raw_loss = Fixture::new()?;
        let result = raw_loss
            .start("package-d-raw-loss", false, reads()?)?
            .run(&clock()?)
            .await;
        let AcquisitionApplicationResult::CleanShutdown { acquisition, .. } = result else {
            return Err("raw-loss fixture returned recovery-required".into());
        };
        let chunk = acquisition
            .commits
            .first()
            .ok_or("missing committed capture")?
            .capture
            .chunk_file
            .clone();
        fs::remove_file(raw_loss.topology.raw_capture_root().join(chunk))?;
        let inspection = raw_loss.inspect();
        assert_eq!(
            inspection.disposition,
            AcquisitionApplicationRestartDisposition::ConflictingOrCorruptRun
        );
        assert_eq!(
            inspection.failure,
            Some(AcquisitionApplicationInspectionFailure::RawOrCaptureCrossCheckInvalid)
        );
        Ok(())
    }

    #[tokio::test]
    async fn tampered_final_diagnostic_is_conflicting_and_never_rewritten()
    -> Result<(), Box<dyn Error>> {
        let fixture = Fixture::new()?;
        let result = fixture
            .start("package-d-diagnostic-tamper", false, reads()?)?
            .run(&clock()?)
            .await;
        let AcquisitionApplicationResult::CleanShutdown {
            diagnostic_receipt, ..
        } = result
        else {
            return Err("tamper fixture returned recovery-required".into());
        };
        let path = fixture
            .topology
            .application_diagnostics_root()
            .join(diagnostic_receipt.file_name);
        let mut bytes = fs::read(&path)?;
        let index = bytes.len() / 2;
        bytes[index] ^= 1;
        fs::write(&path, &bytes)?;
        let before = fs::read(&path)?;
        let inspection = fixture.inspect();
        assert_eq!(
            inspection.disposition,
            AcquisitionApplicationRestartDisposition::ConflictingOrCorruptRun
        );
        assert_eq!(
            inspection.failure,
            Some(AcquisitionApplicationInspectionFailure::DiagnosticInvalid)
        );
        assert_eq!(before, fs::read(path)?);
        Ok(())
    }

    #[tokio::test]
    async fn tampered_capture_run_ledger_is_conflicting_and_never_rewritten()
    -> Result<(), Box<dyn Error>> {
        let fixture = Fixture::new()?;
        let result = fixture
            .start("package-d-ledger-tamper", false, reads()?)?
            .run(&clock()?)
            .await;
        assert!(matches!(
            result,
            AcquisitionApplicationResult::CleanShutdown { .. }
        ));
        let storage =
            FilesystemCaptureStorage::open_existing(fixture.topology.capture_run_ledger_root())?;
        let name = storage
            .list_file_names()?
            .into_iter()
            .next()
            .ok_or("missing capture-run ledger object")?;
        let path = fixture.topology.capture_run_ledger_root().join(name);
        let mut bytes = fs::read(&path)?;
        let first = bytes.first_mut().ok_or("empty capture-run ledger object")?;
        *first ^= 1;
        fs::write(&path, &bytes)?;
        let before = fs::read(&path)?;
        let inspection = fixture.inspect();
        assert_eq!(
            inspection.disposition,
            AcquisitionApplicationRestartDisposition::ConflictingOrCorruptRun
        );
        assert_eq!(
            inspection.failure,
            Some(AcquisitionApplicationInspectionFailure::LedgerInvalid)
        );
        assert_eq!(before, fs::read(path)?);
        Ok(())
    }

    #[tokio::test]
    async fn mismatched_raw_and_ledger_roots_are_conflicting_without_mutation()
    -> Result<(), Box<dyn Error>> {
        let first = Fixture::new()?;
        let second = Fixture::new()?;
        assert!(matches!(
            first
                .start("package-d-root-a", false, reads()?)?
                .run(&clock()?)
                .await,
            AcquisitionApplicationResult::CleanShutdown { .. }
        ));
        assert!(matches!(
            second
                .start("package-d-root-b", false, reads()?)?
                .run(&clock()?)
                .await,
            AcquisitionApplicationResult::CleanShutdown { .. }
        ));
        let before_first = first.object_names()?;
        let before_second = second.object_names()?;
        let mixed = injected_config(
            second.topology.raw_capture_root(),
            first.topology.ledger_parent_root(),
            &first._temporary.path().join("mixed-platform"),
        )?;
        let inspection = inspect_acquisition_application_restart(
            mixed
                .reserved_multi_inflight()
                .ok_or("mixed configuration lost schema-3 reservation")?,
        );
        assert_eq!(
            inspection.disposition,
            AcquisitionApplicationRestartDisposition::ConflictingOrCorruptRun
        );
        assert_eq!(
            inspection.failure,
            Some(AcquisitionApplicationInspectionFailure::DiagnosticMismatch)
        );
        assert!(!inspection.mutation_performed);
        assert_eq!(before_first, first.object_names()?);
        assert_eq!(before_second, second.object_names()?);
        Ok(())
    }

    #[test]
    fn registered_live_stale_activation_is_unknown_without_contact_or_mutation()
    -> Result<(), Box<dyn Error>> {
        let temporary = TempDir::new()?;
        let raw = temporary.path().join("registered-raw");
        let ledger = temporary.path().join("registered-ledger");
        let activation = temporary.path().join("stale-activation.json");
        fs::write(&activation, b"stale activation bytes")?;
        let before = fs::read(&activation)?;
        let config = registered_live_config(
            &raw,
            &ledger,
            &activation,
            &temporary.path().join("platform"),
        )?;
        let inspection = inspect_acquisition_application_restart(
            config
                .reserved_multi_inflight()
                .ok_or("registered-live configuration lost schema-3 reservation")?,
        );
        assert_eq!(
            inspection.disposition,
            AcquisitionApplicationRestartDisposition::UnknownOrUnregisteredRun
        );
        assert_eq!(
            inspection.failure,
            Some(AcquisitionApplicationInspectionFailure::ExecutionContextMismatch)
        );
        assert!(!inspection.mutation_performed);
        assert!(!inspection.provider_contacted);
        assert!(!raw.exists());
        assert!(!ledger.exists());
        assert_eq!(before, fs::read(activation)?);
        Ok(())
    }
}
