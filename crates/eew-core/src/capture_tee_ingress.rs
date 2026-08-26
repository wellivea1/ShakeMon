use std::sync::Arc;

use eew_capture::{
    CaptureError, CaptureReceipt, CaptureRunLedgerCrossCheckSummary, CaptureRunLedgerError,
    CaptureRunLedgerRegistration, CaptureRunLedgerStatus, CaptureRunLedgerVerificationSummary,
    CaptureStorage, PersistenceCaptureDisposition, PriorityCaptureDisposition,
    verify_capture_run_ledger_against_capture,
};
use eew_domain::RawTransportRecord;
use serde::Serialize;
use thiserror::Error;

use crate::capture_tee::{
    CAPTURE_TEE_ADMISSION_SCHEMA, CAPTURE_TEE_COMPLETION_SCHEMA, CAPTURE_TEE_SHUTDOWN_SCHEMA,
    CaptureTeeAdmission, CaptureTeeCompletion, CaptureTeeError, CaptureTeePipeline,
    PriorityCaptureVerifier,
};

/// Versioned summary schema for the one-unresolved-record acquisition composition.
pub const SINGLE_UNRESOLVED_CAPTURE_TEE_SHUTDOWN_SCHEMA: &str =
    "eew.capture-tee.single-unresolved-shutdown/1";

const QUALIFICATION: &str = "local single-unresolved capture-tee composition evidence only; not live, scientific, warning, or operational qualification";

/// A durably resolved tee record that acquisition must treat as lost.
#[derive(Clone, Debug, Eq, Error, PartialEq, Serialize)]
#[error("capture-tee branch loss at ingress ordinal {ingress_ordinal}")]
pub struct CaptureTeeBranchLoss {
    /// Ordered run-ledger ordinal of the failed record.
    pub ingress_ordinal: u64,
    /// Durable terminal priority-branch disposition.
    pub priority: PriorityCaptureDisposition,
    /// Durable terminal persistence-branch disposition.
    pub persistence: PersistenceCaptureDisposition,
    /// Strictly reconstructed raw receipt when persistence succeeded but the
    /// record may not advance into acquisition products.
    pub retained_capture: Option<CaptureReceipt>,
}

/// Value-free bounded result of closing and cross-checking the composition.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct SingleUnresolvedCaptureTeeShutdown {
    /// Version of this integration result schema.
    pub schema_version: &'static str,
    /// Records whose durable admission returned to this wrapper.
    pub admitted_records: u64,
    /// Ordered durable resolutions consumed by this wrapper.
    pub resolved_records: u64,
    /// Records released to the acquisition state machine.
    pub acquisition_committed_records: u64,
    /// Records with a durable non-success branch pair.
    pub branch_loss_records: u64,
    /// Persisted records retained only as raw evidence after priority loss.
    pub raw_only_retained_records: u64,
    /// Records resolved during shutdown after their caller future was canceled.
    pub caller_cancelled_after_admission_records: u64,
    /// Durable verified priority outcomes.
    pub priority_verified_records: u64,
    /// Durable persisted raw-capture outcomes.
    pub persistence_persisted_records: u64,
    /// Last consumed ordered resolution object, when any.
    pub last_resolution_file: Option<String>,
    /// SHA-256 of the last consumed ordered resolution object, when any.
    pub last_resolution_sha256: Option<String>,
    /// Strict final run-ledger verification.
    pub ledger: CaptureRunLedgerVerificationSummary,
    /// Exact run-ledger-to-raw-capture cross-check.
    pub capture_cross_check: CaptureRunLedgerCrossCheckSummary,
    /// True only after a normally drained version-1 final was verified.
    pub normal_final_verified: bool,
    /// True only after every persisted reference matched exact raw capture and
    /// no unreferenced raw object remained.
    pub capture_cross_check_passed: bool,
    /// This local component does not contact a provider.
    pub provider_contacted: bool,
    /// Fingerprint verification is not scientific processing.
    pub scientific_processing: bool,
    /// This component cannot issue a warning.
    pub warning_capability: bool,
    /// This component does not claim complete exposure.
    pub complete_exposure: bool,
    /// The composition remains experimental.
    pub experimental: bool,
    /// Explicit claim boundary.
    pub qualification: &'static str,
}

/// Fail-closed construction, admission, resolution, and shutdown errors.
#[derive(Debug, Error)]
pub enum SingleUnresolvedCaptureTeeIngressError {
    /// Raw-capture storage inspection failed.
    #[error(transparent)]
    Capture(#[from] CaptureError),
    /// Strict ledger or receipt validation failed.
    #[error(transparent)]
    Ledger(#[from] CaptureRunLedgerError),
    /// The underlying tee could not be constructed.
    #[error(transparent)]
    Tee(#[from] CaptureTeeError),
    /// The raw root was not empty at construction.
    #[error("single-unresolved capture root must be empty; found {object_count} object(s)")]
    NonEmptyCaptureRoot { object_count: usize },
    /// This composition deliberately refuses a larger unresolved bound.
    #[error("single-unresolved composition requires maximum_in_flight = 1, not {observed}")]
    InvalidMaximumInFlight { observed: u64 },
    /// This first composition deliberately fixes both branch queues at one.
    #[error(
        "single-unresolved composition requires both branch queue capacities to be 1, not priority={priority} persistence={persistence}"
    )]
    InvalidBranchQueueCapacity { priority: u64, persistence: u64 },
    /// A prior loss, failure, or canceled request permanently stopped intake.
    #[error("single-unresolved capture-tee ingress is stopped")]
    IntakeStopped,
    /// The owned tee was unexpectedly absent.
    #[error("single-unresolved capture-tee pipeline is missing")]
    PipelineMissing,
    /// Durable admission failed after intake was closed; explicit shutdown or
    /// ledger recovery is required before the roots can be reused.
    #[error("capture-tee admission failed; shutdown or recovery is required: {source}")]
    AdmissionFailed {
        #[source]
        source: CaptureTeeError,
    },
    /// Completion observation failed after durable admission.
    #[error("capture-tee completion failed; shutdown or recovery is required: {source}")]
    CompletionFailed {
        #[source]
        source: CaptureTeeError,
    },
    /// The completion channel ended while an admission remained unresolved.
    #[error("capture-tee completion channel ended with an unresolved admission")]
    MissingCompletion,
    /// An internal typed object violated the fixed integration shape.
    #[error("invalid single-unresolved {object}: {reason}")]
    InvalidIntegrationObject {
        object: &'static str,
        reason: &'static str,
    },
    /// An ordered completion did not correspond to the one pending admission.
    #[error("capture-tee completion ordinal {observed} did not match pending admission {expected}")]
    CompletionOrdinalMismatch { expected: u64, observed: u64 },
    /// Priority verified a different fingerprint than the admission.
    #[error("capture-tee priority fingerprint disagreed at ordinal {ingress_ordinal}")]
    PriorityFingerprintMismatch { ingress_ordinal: u64 },
    /// Persistence returned a receipt different from the admitted fingerprint.
    #[error("capture-tee persisted receipt disagreed at ordinal {ingress_ordinal}")]
    PersistedReceiptMismatch { ingress_ordinal: u64 },
    /// A durable terminal branch pair prevents acquisition advancement.
    #[error(transparent)]
    BranchLoss(#[from] Box<CaptureTeeBranchLoss>),
    /// Shutdown could not finalize the ledger and requires explicit recovery.
    #[error("capture-tee shutdown did not produce a normal final; recovery is required: {source}")]
    RecoveryRequired {
        #[source]
        source: CaptureTeeError,
    },
    /// Shutdown did not yield the one completion retained by a canceled caller.
    #[error(
        "capture-tee shutdown yielded {observed} completion(s) for {pending} pending admission(s)"
    )]
    ShutdownCompletionCount { pending: usize, observed: usize },
    /// Final wrapper counters disagreed with the verified run ledger.
    #[error("single-unresolved integration accounting disagreed with the verified ledger")]
    AccountingMismatch,
    /// A bounded counter overflowed.
    #[error("single-unresolved integration counter `{field}` overflowed")]
    AccountingOverflow { field: &'static str },
    /// Final verification found a non-normal or incomplete ledger/capture pair.
    #[error("single-unresolved final verification failed: {reason}")]
    FinalVerification { reason: &'static str },
}

enum ResolutionClassification {
    AcquisitionSuccess(CaptureReceipt),
    BranchLoss(Box<CaptureTeeBranchLoss>),
}

/// Serial acquisition adapter over the ADR-0060 priority/persistence tee.
///
/// At most one record can be durably admitted without its ordered resolution.
/// A caller must explicitly invoke [`Self::shutdown`] to verify the normal final
/// and exact capture cross-check, including after a typed branch loss.
pub struct SingleUnresolvedCaptureTeeIngress {
    pipeline: Option<CaptureTeePipeline>,
    capture_storage: Arc<dyn CaptureStorage>,
    ledger_storage: Arc<dyn CaptureStorage>,
    maximum_records: u64,
    pending: Option<CaptureTeeAdmission>,
    stopped: bool,
    admitted_records: u64,
    resolved_records: u64,
    acquisition_committed_records: u64,
    branch_loss_records: u64,
    raw_only_retained_records: u64,
    caller_cancelled_after_admission_records: u64,
    priority_verified_records: u64,
    persistence_persisted_records: u64,
    last_resolution_file: Option<String>,
    last_resolution_sha256: Option<String>,
}

impl SingleUnresolvedCaptureTeeIngress {
    /// Starts a composition over empty, identity-distinct raw and ledger roots.
    pub fn start(
        capture_storage: Arc<dyn CaptureStorage>,
        ledger_storage: Arc<dyn CaptureStorage>,
        registration: CaptureRunLedgerRegistration,
        verifier: Arc<dyn PriorityCaptureVerifier>,
    ) -> Result<Self, SingleUnresolvedCaptureTeeIngressError> {
        let bounds = registration.bounds();
        if bounds.maximum_in_flight() != 1 {
            return Err(
                SingleUnresolvedCaptureTeeIngressError::InvalidMaximumInFlight {
                    observed: bounds.maximum_in_flight(),
                },
            );
        }
        if bounds.priority_queue_capacity() != 1 || bounds.persistence_queue_capacity() != 1 {
            return Err(
                SingleUnresolvedCaptureTeeIngressError::InvalidBranchQueueCapacity {
                    priority: bounds.priority_queue_capacity(),
                    persistence: bounds.persistence_queue_capacity(),
                },
            );
        }
        let capture_objects = capture_storage.list_file_names()?;
        if !capture_objects.is_empty() {
            return Err(
                SingleUnresolvedCaptureTeeIngressError::NonEmptyCaptureRoot {
                    object_count: capture_objects.len(),
                },
            );
        }
        let maximum_records = bounds.max_records();
        let pipeline = CaptureTeePipeline::start(
            capture_storage.clone(),
            ledger_storage.clone(),
            registration,
            verifier,
        )?;
        debug_assert_eq!(pipeline.bounds(), bounds);
        Ok(Self {
            pipeline: Some(pipeline),
            capture_storage,
            ledger_storage,
            maximum_records,
            pending: None,
            stopped: false,
            admitted_records: 0,
            resolved_records: 0,
            acquisition_committed_records: 0,
            branch_loss_records: 0,
            raw_only_retained_records: 0,
            caller_cancelled_after_admission_records: 0,
            priority_verified_records: 0,
            persistence_persisted_records: 0,
            last_resolution_file: None,
            last_resolution_sha256: None,
        })
    }

    /// Returns true only when another record may be admitted.
    #[must_use]
    pub const fn accepting_records(&self) -> bool {
        !self.stopped && self.pending.is_none() && self.pipeline.is_some()
    }

    /// Admits one record and waits for its exact durable ordered resolution.
    ///
    /// Dropping this future after admission leaves the admission owned by this
    /// wrapper. A subsequent shutdown drains and reports it as caller-canceled.
    pub async fn capture_receipt(
        &mut self,
        record: RawTransportRecord,
    ) -> Result<CaptureReceipt, SingleUnresolvedCaptureTeeIngressError> {
        if !self.accepting_records() {
            return Err(SingleUnresolvedCaptureTeeIngressError::IntakeStopped);
        }
        self.stopped = true;
        let admission = self
            .pipeline
            .as_mut()
            .ok_or(SingleUnresolvedCaptureTeeIngressError::PipelineMissing)?
            .submit(record)
            .await
            .map_err(|source| SingleUnresolvedCaptureTeeIngressError::AdmissionFailed { source })?;
        validate_admission(&admission)?;
        self.admitted_records = checked_increment(self.admitted_records, "admitted_records")?;
        self.pending = Some(admission.clone());
        let completion = self
            .pipeline
            .as_mut()
            .ok_or(SingleUnresolvedCaptureTeeIngressError::PipelineMissing)?
            .next_completion()
            .await
            .map_err(|source| SingleUnresolvedCaptureTeeIngressError::CompletionFailed { source })?
            .ok_or(SingleUnresolvedCaptureTeeIngressError::MissingCompletion)?;
        let classification = classify_resolution(&admission, &completion)?;
        self.record_completion(&completion)?;
        self.pending.take();
        match classification {
            ResolutionClassification::AcquisitionSuccess(receipt) => {
                self.acquisition_committed_records = checked_increment(
                    self.acquisition_committed_records,
                    "acquisition_committed_records",
                )?;
                self.stopped = false;
                Ok(receipt)
            }
            ResolutionClassification::BranchLoss(loss) => {
                self.record_branch_loss(&loss)?;
                Err(SingleUnresolvedCaptureTeeIngressError::BranchLoss(loss))
            }
        }
    }

    /// Closes intake, drains branch work, verifies the normal final, and
    /// cross-checks every persisted reference against exact raw capture.
    pub async fn shutdown(
        mut self,
    ) -> Result<SingleUnresolvedCaptureTeeShutdown, SingleUnresolvedCaptureTeeIngressError> {
        self.stopped = true;
        let pipeline = self
            .pipeline
            .take()
            .ok_or(SingleUnresolvedCaptureTeeIngressError::PipelineMissing)?;
        let shutdown = pipeline.shutdown().await.map_err(|source| {
            SingleUnresolvedCaptureTeeIngressError::RecoveryRequired { source }
        })?;
        if shutdown.schema_version != CAPTURE_TEE_SHUTDOWN_SCHEMA
            || !shutdown.normally_drained
            || shutdown.complete_exposure
            || shutdown.provider_contacted
            || shutdown.scientific_processing
            || shutdown.warning_capability
        {
            return Err(SingleUnresolvedCaptureTeeIngressError::FinalVerification {
                reason: "underlying tee shutdown shape or claim limits changed",
            });
        }

        let pending_count = usize::from(self.pending.is_some());
        if shutdown.remaining_completions.len() != pending_count {
            return Err(
                SingleUnresolvedCaptureTeeIngressError::ShutdownCompletionCount {
                    pending: pending_count,
                    observed: shutdown.remaining_completions.len(),
                },
            );
        }
        if let Some(admission) = self.pending.take() {
            let completion = shutdown
                .remaining_completions
                .first()
                .ok_or(SingleUnresolvedCaptureTeeIngressError::MissingCompletion)?;
            let classification = classify_resolution(&admission, completion)?;
            self.record_completion(completion)?;
            self.caller_cancelled_after_admission_records = checked_increment(
                self.caller_cancelled_after_admission_records,
                "caller_cancelled_after_admission_records",
            )?;
            if let ResolutionClassification::BranchLoss(loss) = classification {
                self.record_branch_loss(&loss)?;
            }
        }

        let ledger = shutdown.ledger;
        if ledger.status != CaptureRunLedgerStatus::FinalizedNormal
            || ledger.unresolved_count != 0
            || ledger.admission_count != self.admitted_records
            || ledger.resolution_count != self.resolved_records
            || ledger.priority_verified_count != self.priority_verified_records
            || ledger.persistence_persisted_count != self.persistence_persisted_records
        {
            return Err(SingleUnresolvedCaptureTeeIngressError::AccountingMismatch);
        }
        let capture_cross_check = verify_capture_run_ledger_against_capture(
            self.ledger_storage.as_ref(),
            self.capture_storage.as_ref(),
            self.maximum_records,
        )?;
        if capture_cross_check.ledger_status != CaptureRunLedgerStatus::FinalizedNormal
            || capture_cross_check.ledger_admissions != self.admitted_records
            || capture_cross_check.persisted_resolutions != self.persistence_persisted_records
            || capture_cross_check.verified_capture_records != self.persistence_persisted_records
            || capture_cross_check.referenced_capture_records != self.persistence_persisted_records
            || capture_cross_check.unreferenced_capture_records != 0
            || !capture_cross_check.all_persisted_resolutions_verified
            || capture_cross_check.complete_exposure
            || capture_cross_check.provider_contacted
            || capture_cross_check.scientific_processing
        {
            return Err(SingleUnresolvedCaptureTeeIngressError::FinalVerification {
                reason: "ledger-to-capture cross-check was not exact and complete",
            });
        }
        Ok(SingleUnresolvedCaptureTeeShutdown {
            schema_version: SINGLE_UNRESOLVED_CAPTURE_TEE_SHUTDOWN_SCHEMA,
            admitted_records: self.admitted_records,
            resolved_records: self.resolved_records,
            acquisition_committed_records: self.acquisition_committed_records,
            branch_loss_records: self.branch_loss_records,
            raw_only_retained_records: self.raw_only_retained_records,
            caller_cancelled_after_admission_records: self.caller_cancelled_after_admission_records,
            priority_verified_records: self.priority_verified_records,
            persistence_persisted_records: self.persistence_persisted_records,
            last_resolution_file: self.last_resolution_file,
            last_resolution_sha256: self.last_resolution_sha256,
            ledger,
            capture_cross_check,
            normal_final_verified: true,
            capture_cross_check_passed: true,
            provider_contacted: false,
            scientific_processing: false,
            warning_capability: false,
            complete_exposure: false,
            experimental: true,
            qualification: QUALIFICATION,
        })
    }

    fn record_completion(
        &mut self,
        completion: &CaptureTeeCompletion,
    ) -> Result<(), SingleUnresolvedCaptureTeeIngressError> {
        self.resolved_records = checked_increment(self.resolved_records, "resolved_records")?;
        if matches!(
            &completion.priority,
            PriorityCaptureDisposition::Verified { .. }
        ) {
            self.priority_verified_records =
                checked_increment(self.priority_verified_records, "priority_verified_records")?;
        }
        if matches!(
            &completion.persistence,
            PersistenceCaptureDisposition::Persisted { .. }
        ) {
            self.persistence_persisted_records = checked_increment(
                self.persistence_persisted_records,
                "persistence_persisted_records",
            )?;
        }
        self.last_resolution_file = Some(completion.resolution_file.clone());
        self.last_resolution_sha256 = Some(completion.resolution_sha256.clone());
        Ok(())
    }

    fn record_branch_loss(
        &mut self,
        loss: &CaptureTeeBranchLoss,
    ) -> Result<(), SingleUnresolvedCaptureTeeIngressError> {
        self.branch_loss_records =
            checked_increment(self.branch_loss_records, "branch_loss_records")?;
        if loss.retained_capture.is_some()
            && !matches!(&loss.priority, PriorityCaptureDisposition::Verified { .. })
        {
            self.raw_only_retained_records =
                checked_increment(self.raw_only_retained_records, "raw_only_retained_records")?;
        }
        Ok(())
    }
}

fn validate_admission(
    admission: &CaptureTeeAdmission,
) -> Result<(), SingleUnresolvedCaptureTeeIngressError> {
    if admission.schema_version != CAPTURE_TEE_ADMISSION_SCHEMA {
        return Err(
            SingleUnresolvedCaptureTeeIngressError::InvalidIntegrationObject {
                object: "admission",
                reason: "schema version changed",
            },
        );
    }
    if admission.offer_order != ["priority", "persistence"]
        || !admission.same_stamped_record_allocation
        || admission.provider_contacted
        || admission.scientific_processing
        || admission.warning_capability
    {
        return Err(
            SingleUnresolvedCaptureTeeIngressError::InvalidIntegrationObject {
                object: "admission",
                reason: "branch order, allocation, or claim limits changed",
            },
        );
    }
    Ok(())
}

fn classify_resolution(
    admission: &CaptureTeeAdmission,
    completion: &CaptureTeeCompletion,
) -> Result<ResolutionClassification, SingleUnresolvedCaptureTeeIngressError> {
    if completion.schema_version != CAPTURE_TEE_COMPLETION_SCHEMA
        || !completion.same_stamped_record_allocation_verified
        || completion.complete_exposure
        || completion.provider_contacted
        || completion.scientific_processing
        || completion.warning_capability
    {
        return Err(
            SingleUnresolvedCaptureTeeIngressError::InvalidIntegrationObject {
                object: "completion",
                reason: "schema, allocation proof, or claim limits changed",
            },
        );
    }
    if completion.ingress_ordinal != admission.ingress_ordinal {
        return Err(
            SingleUnresolvedCaptureTeeIngressError::CompletionOrdinalMismatch {
                expected: admission.ingress_ordinal,
                observed: completion.ingress_ordinal,
            },
        );
    }
    let priority_verified = match &completion.priority {
        PriorityCaptureDisposition::Verified { fingerprint } => {
            if fingerprint != &admission.fingerprint {
                return Err(
                    SingleUnresolvedCaptureTeeIngressError::PriorityFingerprintMismatch {
                        ingress_ordinal: admission.ingress_ordinal,
                    },
                );
            }
            true
        }
        PriorityCaptureDisposition::QueueFull
        | PriorityCaptureDisposition::ChannelClosed
        | PriorityCaptureDisposition::VerificationFailed { .. }
        | PriorityCaptureDisposition::ShutdownIncomplete => false,
    };
    let retained_capture = match &completion.persistence {
        PersistenceCaptureDisposition::Persisted { capture } => {
            let receipt = capture.clone().into_capture_receipt()?;
            if receipt.record_id != admission.fingerprint.record_id
                || receipt.payload_sha256 != admission.fingerprint.payload_sha256
                || receipt.payload_size_bytes != admission.fingerprint.payload_size_bytes
            {
                return Err(
                    SingleUnresolvedCaptureTeeIngressError::PersistedReceiptMismatch {
                        ingress_ordinal: admission.ingress_ordinal,
                    },
                );
            }
            Some(receipt)
        }
        PersistenceCaptureDisposition::QueueFull
        | PersistenceCaptureDisposition::ChannelClosed
        | PersistenceCaptureDisposition::CaptureFailed { .. }
        | PersistenceCaptureDisposition::ShutdownIncomplete => None,
    };
    match (priority_verified, retained_capture) {
        (true, Some(receipt)) => Ok(ResolutionClassification::AcquisitionSuccess(receipt)),
        (_, retained_capture) => Ok(ResolutionClassification::BranchLoss(Box::new(
            CaptureTeeBranchLoss {
                ingress_ordinal: completion.ingress_ordinal,
                priority: completion.priority.clone(),
                persistence: completion.persistence.clone(),
                retained_capture,
            },
        ))),
    }
}

fn checked_increment(
    value: u64,
    field: &'static str,
) -> Result<u64, SingleUnresolvedCaptureTeeIngressError> {
    value
        .checked_add(1)
        .ok_or(SingleUnresolvedCaptureTeeIngressError::AccountingOverflow { field })
}

#[cfg(test)]
mod tests {
    use std::sync::{Condvar, Mutex};
    use std::time::Duration;

    use eew_capture::{
        CaptureRunLedgerBounds, CaptureStorageIdentity, FilesystemCaptureStorage,
        recover_capture_run_ledger, verify_capture_directory,
    };
    use eew_domain::{
        EndpointId, EvidenceClass, MonotonicTimestamp, ProviderId, RawRecordMetadata,
        RecordIdentity, RecordSequence, ServerReceiptTimestamp, SourceIdentity, TransportSessionId,
        UtcTimestamp,
    };
    use tempfile::TempDir;
    use tokio::sync::Notify;

    use crate::{ExactPriorityCaptureVerifier, PriorityCaptureVerificationFailure};

    use super::*;

    fn bounds(
        priority: u64,
        persistence: u64,
        maximum_in_flight: u64,
    ) -> Result<CaptureRunLedgerBounds, CaptureRunLedgerError> {
        CaptureRunLedgerBounds::new(8, priority, persistence, maximum_in_flight, 1_000, 2_000)
    }

    fn registration(
        run_id: &str,
        bounds: CaptureRunLedgerBounds,
    ) -> Result<CaptureRunLedgerRegistration, CaptureRunLedgerError> {
        CaptureRunLedgerRegistration::new(run_id, EvidenceClass::SyntheticFaultInjection, bounds)
    }

    fn record(sequence: u64) -> Result<RawTransportRecord, Box<dyn std::error::Error>> {
        Ok(RawTransportRecord::new(
            RawRecordMetadata::new(
                RecordIdentity::new(
                    ProviderId::new("fixture-provider")?,
                    EndpointId::new("fixture://single-unresolved")?,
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

    struct FailingVerifier;

    impl PriorityCaptureVerifier for FailingVerifier {
        fn verify(
            &self,
            _record: &RawTransportRecord,
            _admitted: &eew_capture::CaptureRecordFingerprint,
        ) -> Result<eew_capture::CaptureRecordFingerprint, PriorityCaptureVerificationFailure>
        {
            match PriorityCaptureVerificationFailure::new("fixture_failure") {
                Ok(failure) => Err(failure),
                Err(_) => unreachable!("static verifier category must be valid"),
            }
        }
    }

    #[derive(Default)]
    struct FailingCaptureStorage;

    impl CaptureStorage for FailingCaptureStorage {
        fn storage_identity(&self) -> Option<CaptureStorageIdentity> {
            Some(CaptureStorageIdentity::from_stable_bytes(
                "single-unresolved-test-v1",
                b"failing-capture-storage",
            ))
        }

        fn write_immutable(&self, _file_name: &str, _bytes: &[u8]) -> Result<(), CaptureError> {
            Err(CaptureError::StorageFailure {
                operation: "fixture_write",
                message: "injected persistence failure".to_owned(),
            })
        }

        fn read(&self, _file_name: &str) -> Result<Vec<u8>, CaptureError> {
            Err(CaptureError::StorageFailure {
                operation: "fixture_read",
                message: "fixture object is absent".to_owned(),
            })
        }

        fn read_optional(&self, _file_name: &str) -> Result<Option<Vec<u8>>, CaptureError> {
            Ok(None)
        }

        fn list_file_names(&self) -> Result<Vec<String>, CaptureError> {
            Ok(Vec::new())
        }
    }

    struct BlockingVerifier {
        released: Mutex<bool>,
        release: Condvar,
        entered: Notify,
    }

    impl BlockingVerifier {
        fn new() -> Self {
            Self {
                released: Mutex::new(false),
                release: Condvar::new(),
                entered: Notify::new(),
            }
        }

        fn release(&self) -> Result<(), CaptureTeeError> {
            let mut released = self
                .released
                .lock()
                .map_err(|_| CaptureTeeError::LedgerLockPoisoned)?;
            *released = true;
            self.release.notify_all();
            Ok(())
        }
    }

    impl PriorityCaptureVerifier for BlockingVerifier {
        fn verify(
            &self,
            record: &RawTransportRecord,
            admitted: &eew_capture::CaptureRecordFingerprint,
        ) -> Result<eew_capture::CaptureRecordFingerprint, PriorityCaptureVerificationFailure>
        {
            self.entered.notify_one();
            let mut released =
                self.released
                    .lock()
                    .map_err(
                        |_| match PriorityCaptureVerificationFailure::new("fixture_lock") {
                            Ok(failure) => failure,
                            Err(_) => unreachable!("static verifier category must be valid"),
                        },
                    )?;
            while !*released {
                released = self.release.wait(released).map_err(|_| {
                    match PriorityCaptureVerificationFailure::new("fixture_lock") {
                        Ok(failure) => failure,
                        Err(_) => unreachable!("static verifier category must be valid"),
                    }
                })?;
            }
            ExactPriorityCaptureVerifier.verify(record, admitted)
        }
    }

    struct AdmissionBlockingStorage {
        inner: FilesystemCaptureStorage,
        released: Mutex<bool>,
        release: Condvar,
        entered: Notify,
    }

    impl AdmissionBlockingStorage {
        fn new(inner: FilesystemCaptureStorage) -> Self {
            Self {
                inner,
                released: Mutex::new(false),
                release: Condvar::new(),
                entered: Notify::new(),
            }
        }

        fn release(&self) -> Result<(), CaptureError> {
            let mut released = self
                .released
                .lock()
                .map_err(|_| CaptureError::StorageFailure {
                    operation: "fixture_lock",
                    message: "admission fixture lock poisoned".to_owned(),
                })?;
            *released = true;
            self.release.notify_all();
            Ok(())
        }
    }

    impl CaptureStorage for AdmissionBlockingStorage {
        fn storage_identity(&self) -> Option<CaptureStorageIdentity> {
            self.inner.storage_identity()
        }

        fn write_immutable(&self, file_name: &str, bytes: &[u8]) -> Result<(), CaptureError> {
            if file_name.ends_with(".capture-admission.json") {
                let mut released =
                    self.released
                        .lock()
                        .map_err(|_| CaptureError::StorageFailure {
                            operation: "fixture_lock",
                            message: "admission fixture lock poisoned".to_owned(),
                        })?;
                self.entered.notify_one();
                while !*released {
                    released =
                        self.release
                            .wait(released)
                            .map_err(|_| CaptureError::StorageFailure {
                                operation: "fixture_lock",
                                message: "admission fixture lock poisoned".to_owned(),
                            })?;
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

    #[test]
    fn construction_refuses_more_than_one_unresolved_or_queued_record()
    -> Result<(), Box<dyn std::error::Error>> {
        for (priority, persistence, maximum_in_flight, maximum_error) in
            [(1, 1, 2, true), (2, 1, 1, false), (1, 2, 1, false)]
        {
            let capture_dir = TempDir::new()?;
            let ledger_dir = TempDir::new()?;
            let result = SingleUnresolvedCaptureTeeIngress::start(
                Arc::new(FilesystemCaptureStorage::new(capture_dir.path())?),
                Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?),
                registration(
                    "invalid-single-unresolved",
                    bounds(priority, persistence, maximum_in_flight)?,
                )?,
                Arc::new(ExactPriorityCaptureVerifier),
            );
            if maximum_error {
                assert!(matches!(
                    result,
                    Err(
                        SingleUnresolvedCaptureTeeIngressError::InvalidMaximumInFlight {
                            observed: 2
                        }
                    )
                ));
            } else {
                assert!(matches!(
                    result,
                    Err(SingleUnresolvedCaptureTeeIngressError::InvalidBranchQueueCapacity { .. })
                ));
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn success_returns_released_receipt_then_verifies_normal_exact_shutdown()
    -> Result<(), Box<dyn std::error::Error>> {
        let capture_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let capture = Arc::new(FilesystemCaptureStorage::new(capture_dir.path())?);
        let ledger = Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?);
        let expected = record(1)?;
        let mut ingress = SingleUnresolvedCaptureTeeIngress::start(
            capture.clone(),
            ledger,
            registration("single-unresolved-success", bounds(1, 1, 1)?)?,
            Arc::new(ExactPriorityCaptureVerifier),
        )?;
        let receipt = ingress.capture_receipt(expected.clone()).await?;
        assert!(ingress.accepting_records());
        let verified = verify_capture_directory(capture.as_ref())?;
        assert_eq!(verified.len(), 1);
        assert_eq!(verified[0].record(), &expected);
        assert_eq!(verified[0].receipt(), &receipt);

        let summary = ingress.shutdown().await?;
        assert_eq!(summary.admitted_records, 1);
        assert_eq!(summary.resolved_records, 1);
        assert_eq!(summary.acquisition_committed_records, 1);
        assert_eq!(summary.branch_loss_records, 0);
        assert_eq!(summary.caller_cancelled_after_admission_records, 0);
        assert!(summary.normal_final_verified);
        assert!(summary.capture_cross_check_passed);
        assert!(!summary.provider_contacted);
        assert!(!summary.scientific_processing);
        assert!(!summary.warning_capability);
        assert!(!summary.complete_exposure);
        assert!(summary.experimental);
        Ok(())
    }

    #[tokio::test]
    async fn priority_loss_retains_raw_only_and_permanently_stops_intake()
    -> Result<(), Box<dyn std::error::Error>> {
        let capture_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let capture = Arc::new(FilesystemCaptureStorage::new(capture_dir.path())?);
        let mut ingress = SingleUnresolvedCaptureTeeIngress::start(
            capture.clone(),
            Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?),
            registration("single-unresolved-priority-loss", bounds(1, 1, 1)?)?,
            Arc::new(FailingVerifier),
        )?;
        let error = ingress.capture_receipt(record(1)?).await;
        let Err(SingleUnresolvedCaptureTeeIngressError::BranchLoss(loss)) = error else {
            return Err("priority loss did not return the typed branch loss".into());
        };
        assert!(matches!(
            loss.priority,
            PriorityCaptureDisposition::VerificationFailed { .. }
        ));
        assert!(matches!(
            loss.persistence,
            PersistenceCaptureDisposition::Persisted { .. }
        ));
        assert!(loss.retained_capture.is_some());
        assert!(!ingress.accepting_records());
        assert!(matches!(
            ingress.capture_receipt(record(2)?).await,
            Err(SingleUnresolvedCaptureTeeIngressError::IntakeStopped)
        ));
        assert_eq!(verify_capture_directory(capture.as_ref())?.len(), 1);

        let summary = ingress.shutdown().await?;
        assert_eq!(summary.acquisition_committed_records, 0);
        assert_eq!(summary.branch_loss_records, 1);
        assert_eq!(summary.raw_only_retained_records, 1);
        assert_eq!(summary.persistence_persisted_records, 1);
        assert!(summary.capture_cross_check_passed);
        Ok(())
    }

    #[tokio::test]
    async fn persistence_loss_has_no_raw_capture_and_permanently_stops_intake()
    -> Result<(), Box<dyn std::error::Error>> {
        let ledger_dir = TempDir::new()?;
        let mut ingress = SingleUnresolvedCaptureTeeIngress::start(
            Arc::new(FailingCaptureStorage),
            Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?),
            registration("single-unresolved-persistence-loss", bounds(1, 1, 1)?)?,
            Arc::new(ExactPriorityCaptureVerifier),
        )?;
        let error = ingress.capture_receipt(record(1)?).await;
        let Err(SingleUnresolvedCaptureTeeIngressError::BranchLoss(loss)) = error else {
            return Err("persistence loss did not return the typed branch loss".into());
        };
        assert!(matches!(
            loss.priority,
            PriorityCaptureDisposition::Verified { .. }
        ));
        assert!(matches!(
            loss.persistence,
            PersistenceCaptureDisposition::CaptureFailed { .. }
        ));
        assert!(loss.retained_capture.is_none());
        assert!(!ingress.accepting_records());

        let summary = ingress.shutdown().await?;
        assert_eq!(summary.acquisition_committed_records, 0);
        assert_eq!(summary.branch_loss_records, 1);
        assert_eq!(summary.raw_only_retained_records, 0);
        assert_eq!(summary.persistence_persisted_records, 0);
        assert_eq!(summary.capture_cross_check.verified_capture_records, 0);
        Ok(())
    }

    #[tokio::test]
    async fn cancellation_after_admission_is_durably_resolved_only_during_shutdown()
    -> Result<(), Box<dyn std::error::Error>> {
        let capture_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let capture = Arc::new(FilesystemCaptureStorage::new(capture_dir.path())?);
        let verifier = Arc::new(BlockingVerifier::new());
        let mut ingress = SingleUnresolvedCaptureTeeIngress::start(
            capture,
            Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?),
            registration("single-unresolved-cancel-completion", bounds(1, 1, 1)?)?,
            verifier.clone(),
        )?;
        let mut pending_capture = Box::pin(ingress.capture_receipt(record(1)?));
        tokio::time::timeout(Duration::from_secs(1), async {
            tokio::select! {
                () = verifier.entered.notified() => {}
                result = &mut pending_capture => panic!("capture unexpectedly completed: {result:?}"),
            }
        })
        .await?;
        drop(pending_capture);
        assert!(!ingress.accepting_records());
        verifier.release()?;

        let summary = ingress.shutdown().await?;
        assert_eq!(summary.admitted_records, 1);
        assert_eq!(summary.resolved_records, 1);
        assert_eq!(summary.acquisition_committed_records, 0);
        assert_eq!(summary.caller_cancelled_after_admission_records, 1);
        assert_eq!(summary.priority_verified_records, 1);
        assert_eq!(summary.persistence_persisted_records, 1);
        assert!(summary.capture_cross_check_passed);
        Ok(())
    }

    #[tokio::test]
    async fn cancellation_during_admission_requires_non_guessing_ledger_recovery()
    -> Result<(), Box<dyn std::error::Error>> {
        let capture_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let capture = Arc::new(FilesystemCaptureStorage::new(capture_dir.path())?);
        let ledger = Arc::new(AdmissionBlockingStorage::new(
            FilesystemCaptureStorage::new(ledger_dir.path())?,
        ));
        let mut ingress = SingleUnresolvedCaptureTeeIngress::start(
            capture.clone(),
            ledger.clone(),
            registration("single-unresolved-cancel-admission", bounds(1, 1, 1)?)?,
            Arc::new(ExactPriorityCaptureVerifier),
        )?;
        let mut pending_capture = Box::pin(ingress.capture_receipt(record(1)?));
        tokio::time::timeout(Duration::from_secs(1), async {
            tokio::select! {
                () = ledger.entered.notified() => {}
                result = &mut pending_capture => panic!("admission unexpectedly completed: {result:?}"),
            }
        })
        .await?;
        drop(pending_capture);
        ledger.release()?;
        assert!(matches!(
            ingress.shutdown().await,
            Err(SingleUnresolvedCaptureTeeIngressError::RecoveryRequired { .. })
        ));

        let recovered = recover_capture_run_ledger(ledger.clone(), 8)?;
        assert_eq!(recovered.status, CaptureRunLedgerStatus::FinalizedRecovered);
        assert_eq!(recovered.admission_count, 1);
        assert_eq!(recovered.unresolved_count, 1);
        let cross =
            verify_capture_run_ledger_against_capture(ledger.as_ref(), capture.as_ref(), 8)?;
        assert_eq!(cross.persisted_resolutions, 0);
        assert_eq!(cross.unreferenced_capture_records, 0);
        Ok(())
    }
}
