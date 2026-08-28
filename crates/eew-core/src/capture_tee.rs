use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use eew_capture::{
    CaptureError, CaptureFormatV1ObjectPlan, CaptureReceiptReference, CaptureRecordFingerprint,
    CaptureRunExecutionMode, CaptureRunLedgerAdmissionReceipt, CaptureRunLedgerBounds,
    CaptureRunLedgerError, CaptureRunLedgerRegistration, CaptureRunLedgerRegistrationV2,
    CaptureRunLedgerResolutionReceipt, CaptureRunLedgerVerificationSummary,
    CaptureRunLedgerVerificationSummaryV2, CaptureRunLedgerWriter, CaptureRunLedgerWriterV2,
    CaptureStorage, CaptureStorageInventory, CaptureStorageInventoryMonitor, CaptureWriter,
    PersistenceCaptureDisposition, PriorityCaptureDisposition, fingerprint_capture_record,
};
use eew_domain::RawTransportRecord;
use serde::Serialize;
use thiserror::Error;
use tokio::{sync::mpsc, task::JoinHandle, time::Instant};

use crate::MAX_CHANNEL_CAPACITY;

pub const CAPTURE_TEE_ADMISSION_SCHEMA: &str = "eew.capture-tee.admission/1";
pub const CAPTURE_TEE_COMPLETION_SCHEMA: &str = "eew.capture-tee.completion/1";
pub const CAPTURE_TEE_SHUTDOWN_SCHEMA: &str = "eew.capture-tee.shutdown/1";

const QUALIFICATION: &str =
    "non-scientific capture-tee component evidence only; not live or operational qualification";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureTeeOfferDisposition {
    Accepted,
    QueueFull,
    ChannelClosed,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CaptureTeeAdmission {
    pub schema_version: &'static str,
    pub ingress_ordinal: u64,
    pub admission_file: String,
    pub admission_sha256: String,
    pub fingerprint: CaptureRecordFingerprint,
    pub priority_offer: CaptureTeeOfferDisposition,
    pub persistence_offer: CaptureTeeOfferDisposition,
    pub offer_order: [&'static str; 2],
    pub same_stamped_record_allocation: bool,
    pub provider_contacted: bool,
    pub scientific_processing: bool,
    pub warning_capability: bool,
    pub qualification: &'static str,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CaptureTeeCompletion {
    pub schema_version: &'static str,
    pub ingress_ordinal: u64,
    pub priority: PriorityCaptureDisposition,
    pub persistence: PersistenceCaptureDisposition,
    pub resolution_file: String,
    pub resolution_sha256: String,
    pub same_stamped_record_allocation_verified: bool,
    pub complete_exposure: bool,
    pub provider_contacted: bool,
    pub scientific_processing: bool,
    pub warning_capability: bool,
    pub qualification: &'static str,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CaptureTeeShutdown {
    pub schema_version: &'static str,
    pub ledger: CaptureRunLedgerVerificationSummary,
    pub remaining_completions: Vec<CaptureTeeCompletion>,
    pub normally_drained: bool,
    pub complete_exposure: bool,
    pub provider_contacted: bool,
    pub scientific_processing: bool,
    pub warning_capability: bool,
    pub qualification: &'static str,
}

/// Claim-aware local-fixture shutdown over a version-2 capture-run ledger.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct CaptureTeeShutdownV2 {
    pub(crate) ledger: CaptureRunLedgerVerificationSummaryV2,
    pub(crate) remaining_completions: Vec<CaptureTeeCompletion>,
    pub(crate) normally_drained: bool,
}

#[derive(Clone, Debug, Error)]
#[error("priority verifier failed in category `{category}`")]
pub struct PriorityCaptureVerificationFailure {
    category: String,
}

impl PriorityCaptureVerificationFailure {
    pub fn new(category: impl Into<String>) -> Result<Self, CaptureTeeError> {
        let category = category.into();
        validate_category(&category)?;
        Ok(Self { category })
    }

    #[must_use]
    pub fn category(&self) -> &str {
        &self.category
    }
}

pub trait PriorityCaptureVerifier: Send + Sync {
    fn verify(
        &self,
        record: &RawTransportRecord,
        admitted: &CaptureRecordFingerprint,
    ) -> Result<CaptureRecordFingerprint, PriorityCaptureVerificationFailure>;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ExactPriorityCaptureVerifier;

impl PriorityCaptureVerifier for ExactPriorityCaptureVerifier {
    fn verify(
        &self,
        record: &RawTransportRecord,
        admitted: &CaptureRecordFingerprint,
    ) -> Result<CaptureRecordFingerprint, PriorityCaptureVerificationFailure> {
        let observed =
            fingerprint_capture_record(record).map_err(|_| PriorityCaptureVerificationFailure {
                category: "fingerprint_error".to_owned(),
            })?;
        if &observed != admitted {
            return Err(PriorityCaptureVerificationFailure {
                category: "fingerprint_mismatch".to_owned(),
            });
        }
        Ok(observed)
    }
}

struct BranchWork {
    record: Arc<RawTransportRecord>,
    admission: CaptureRunLedgerAdmissionReceipt,
    plan: Arc<CaptureFormatV1ObjectPlan>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ActivePersistenceCapture {
    pub ingress_ordinal: u64,
    pub plan: Arc<CaptureFormatV1ObjectPlan>,
}

#[derive(Default)]
struct PersistenceActivityState {
    active: Option<ActivePersistenceCapture>,
    poisoned: bool,
}

#[derive(Clone, Default)]
struct PersistenceActivity {
    state: Arc<Mutex<PersistenceActivityState>>,
}

impl PersistenceActivity {
    fn activate(
        &self,
        ingress_ordinal: u64,
        plan: Arc<CaptureFormatV1ObjectPlan>,
    ) -> Result<PersistenceActivityLease, CaptureTeeError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| CaptureTeeError::PersistenceActivityLockPoisoned)?;
        if state.poisoned {
            return Err(CaptureTeeError::PersistenceActivityPoisoned);
        }
        if let Some(active) = &state.active {
            return Err(CaptureTeeError::PersistenceActivityOverlap {
                active_ordinal: active.ingress_ordinal,
                attempted_ordinal: ingress_ordinal,
            });
        }
        state.active = Some(ActivePersistenceCapture {
            ingress_ordinal,
            plan,
        });
        Ok(PersistenceActivityLease {
            activity: self.clone(),
            ingress_ordinal,
        })
    }

    fn observe_storage(
        &self,
        monitor: &dyn CaptureStorageInventoryMonitor,
        maximum_objects: usize,
    ) -> Result<CaptureTeePersistenceStorageObservation, CaptureTeeError> {
        let state = self
            .state
            .lock()
            .map_err(|_| CaptureTeeError::PersistenceActivityLockPoisoned)?;
        if state.poisoned {
            return Err(CaptureTeeError::PersistenceActivityPoisoned);
        }
        let inventory = monitor.inventory(maximum_objects).map_err(|source| {
            CaptureTeeError::PersistenceStorageObservation {
                source: Box::new(source),
            }
        })?;
        Ok(CaptureTeePersistenceStorageObservation {
            active: state.active.clone(),
            inventory,
        })
    }
}

struct PersistenceActivityLease {
    activity: PersistenceActivity,
    ingress_ordinal: u64,
}

impl Drop for PersistenceActivityLease {
    fn drop(&mut self) {
        if let Ok(mut state) = self.activity.state.lock() {
            if state
                .active
                .as_ref()
                .is_some_and(|active| active.ingress_ordinal == self.ingress_ordinal)
            {
                state.active = None;
            } else {
                state.poisoned = true;
            }
        }
    }
}

pub(crate) struct CaptureTeePersistenceStorageObservation {
    pub active: Option<ActivePersistenceCapture>,
    pub inventory: CaptureStorageInventory,
}

enum BranchResult {
    Priority {
        record: Arc<RawTransportRecord>,
        admission: CaptureRunLedgerAdmissionReceipt,
        disposition: PriorityCaptureDisposition,
    },
    Persistence {
        record: Arc<RawTransportRecord>,
        admission: CaptureRunLedgerAdmissionReceipt,
        disposition: PersistenceCaptureDisposition,
    },
}

impl BranchResult {
    const fn ingress_ordinal(&self) -> u64 {
        match self {
            Self::Priority { admission, .. } | Self::Persistence { admission, .. } => {
                admission.ingress_ordinal
            }
        }
    }
}

struct PendingResolution {
    admission: CaptureRunLedgerAdmissionReceipt,
    priority: Option<(Arc<RawTransportRecord>, PriorityCaptureDisposition)>,
    persistence: Option<(Arc<RawTransportRecord>, PersistenceCaptureDisposition)>,
}

enum CaptureTeeLedgerWriter {
    V1(CaptureRunLedgerWriter),
    V2(CaptureRunLedgerWriterV2),
}

impl CaptureTeeLedgerWriter {
    fn admit(
        &mut self,
        record: &RawTransportRecord,
    ) -> Result<CaptureRunLedgerAdmissionReceipt, CaptureRunLedgerError> {
        match self {
            Self::V1(writer) => writer.admit(record),
            Self::V2(writer) => writer.admit(record),
        }
    }

    fn resolve(
        &mut self,
        ingress_ordinal: u64,
        priority: PriorityCaptureDisposition,
        persistence: PersistenceCaptureDisposition,
    ) -> Result<CaptureRunLedgerResolutionReceipt, CaptureRunLedgerError> {
        match self {
            Self::V1(writer) => writer.resolve(ingress_ordinal, priority, persistence),
            Self::V2(writer) => writer.resolve(ingress_ordinal, priority, persistence),
        }
    }

    fn finalize(&mut self) -> Result<CaptureTeeLedgerSummary, CaptureRunLedgerError> {
        match self {
            Self::V1(writer) => writer.finalize().map(CaptureTeeLedgerSummary::V1),
            Self::V2(writer) => writer.finalize().map(CaptureTeeLedgerSummary::V2),
        }
    }
}

enum CaptureTeeLedgerSummary {
    V1(CaptureRunLedgerVerificationSummary),
    V2(CaptureRunLedgerVerificationSummaryV2),
}

struct CaptureTeeShutdownCore {
    ledger: CaptureTeeLedgerSummary,
    remaining_completions: Vec<CaptureTeeCompletion>,
}

impl PendingResolution {
    fn new(admission: CaptureRunLedgerAdmissionReceipt) -> Self {
        Self {
            admission,
            priority: None,
            persistence: None,
        }
    }

    const fn ready(&self) -> bool {
        self.priority.is_some() && self.persistence.is_some()
    }
}

pub struct CaptureTeePipeline {
    bounds: CaptureRunLedgerBounds,
    ledger: Arc<Mutex<CaptureTeeLedgerWriter>>,
    priority_sender: Option<mpsc::Sender<BranchWork>>,
    persistence_sender: Option<mpsc::Sender<BranchWork>>,
    result_sender: Option<mpsc::Sender<BranchResult>>,
    completion_receiver: mpsc::Receiver<CaptureTeeCompletion>,
    priority_worker: Option<JoinHandle<Result<(), CaptureTeeError>>>,
    persistence_worker: Option<JoinHandle<Result<(), CaptureTeeError>>>,
    coordinator: Option<JoinHandle<Result<CaptureTeeLedgerSummary, CaptureTeeError>>>,
    persistence_activity: PersistenceActivity,
    pending_admission:
        Option<JoinHandle<Result<CaptureRunLedgerAdmissionReceipt, CaptureTeeError>>>,
    in_flight: u64,
    accepting: bool,
}

impl CaptureTeePipeline {
    pub fn start(
        capture_storage: Arc<dyn CaptureStorage>,
        ledger_storage: Arc<dyn CaptureStorage>,
        registration: CaptureRunLedgerRegistration,
        verifier: Arc<dyn PriorityCaptureVerifier>,
    ) -> Result<Self, CaptureTeeError> {
        let bounds = registration.bounds();
        validate_pipeline_start(&capture_storage, &ledger_storage, bounds)?;
        let writer = CaptureTeeLedgerWriter::V1(CaptureRunLedgerWriter::start(
            ledger_storage,
            registration,
        )?);
        Self::start_with_writer(capture_storage, bounds, writer, verifier)
    }

    /// Starts the claim-aware successor under injected local fixtures.
    ///
    /// Registered-live construction remains unavailable until configuration,
    /// application ownership, provider rights, and activation gates exist.
    pub(crate) fn start_v2(
        capture_storage: Arc<dyn CaptureStorage>,
        ledger_storage: Arc<dyn CaptureStorage>,
        registration: CaptureRunLedgerRegistrationV2,
        verifier: Arc<dyn PriorityCaptureVerifier>,
    ) -> Result<Self, CaptureTeeError> {
        if registration.execution_context().mode() != CaptureRunExecutionMode::InjectedLocalFixture
        {
            return Err(CaptureTeeError::RegisteredLiveUnavailable);
        }
        let bounds = registration.bounds();
        validate_pipeline_start(&capture_storage, &ledger_storage, bounds)?;
        let writer = CaptureTeeLedgerWriter::V2(CaptureRunLedgerWriterV2::start(
            ledger_storage,
            registration,
        )?);
        Self::start_with_writer(capture_storage, bounds, writer, verifier)
    }

    fn start_with_writer(
        capture_storage: Arc<dyn CaptureStorage>,
        bounds: CaptureRunLedgerBounds,
        writer: CaptureTeeLedgerWriter,
        verifier: Arc<dyn PriorityCaptureVerifier>,
    ) -> Result<Self, CaptureTeeError> {
        if bounds.maximum_in_flight() > u64::try_from(MAX_CHANNEL_CAPACITY).unwrap_or(u64::MAX) {
            return Err(CaptureTeeError::MaximumInFlightExceedsLimit {
                observed: bounds.maximum_in_flight(),
                maximum: MAX_CHANNEL_CAPACITY,
            });
        }
        let priority_capacity = usize::try_from(bounds.priority_queue_capacity())
            .map_err(|_| CaptureTeeError::CapacityDoesNotFitPlatform)?;
        let persistence_capacity = usize::try_from(bounds.persistence_queue_capacity())
            .map_err(|_| CaptureTeeError::CapacityDoesNotFitPlatform)?;
        let maximum_in_flight = usize::try_from(bounds.maximum_in_flight())
            .map_err(|_| CaptureTeeError::CapacityDoesNotFitPlatform)?;
        let result_capacity = maximum_in_flight
            .checked_mul(2)
            .ok_or(CaptureTeeError::CapacityDoesNotFitPlatform)?;
        let ledger = Arc::new(Mutex::new(writer));
        let (priority_sender, priority_receiver) = mpsc::channel(priority_capacity);
        let (persistence_sender, persistence_receiver) = mpsc::channel(persistence_capacity);
        let (result_sender, result_receiver) = mpsc::channel(result_capacity);
        let (completion_sender, completion_receiver) = mpsc::channel(maximum_in_flight);

        let persistence_activity = PersistenceActivity::default();
        let priority_worker = tokio::spawn(run_priority_worker(
            priority_receiver,
            result_sender.clone(),
            verifier,
        ));
        let persistence_worker = tokio::spawn(run_persistence_worker(
            persistence_receiver,
            result_sender.clone(),
            CaptureWriter::new(capture_storage),
            persistence_activity.clone(),
        ));
        let coordinator = tokio::spawn(run_tee_coordinator(
            result_receiver,
            completion_sender,
            ledger.clone(),
            bounds.maximum_in_flight(),
        ));
        Ok(Self {
            bounds,
            ledger,
            priority_sender: Some(priority_sender),
            persistence_sender: Some(persistence_sender),
            result_sender: Some(result_sender),
            completion_receiver,
            priority_worker: Some(priority_worker),
            persistence_worker: Some(persistence_worker),
            coordinator: Some(coordinator),
            persistence_activity,
            pending_admission: None,
            in_flight: 0,
            accepting: true,
        })
    }

    /// Returns the immutable bounds registered for this pipeline run.
    #[must_use]
    pub const fn bounds(&self) -> CaptureRunLedgerBounds {
        self.bounds
    }

    pub(crate) fn observe_persistence_storage(
        &self,
        monitor: &dyn CaptureStorageInventoryMonitor,
        maximum_objects: usize,
    ) -> Result<CaptureTeePersistenceStorageObservation, CaptureTeeError> {
        self.persistence_activity
            .observe_storage(monitor, maximum_objects)
    }

    pub async fn submit(
        &mut self,
        record: RawTransportRecord,
    ) -> Result<CaptureTeeAdmission, CaptureTeeError> {
        let plan = Arc::new(
            CaptureFormatV1ObjectPlan::for_record(&record).map_err(|source| {
                CaptureTeeError::CapturePlan {
                    source: Box::new(source),
                }
            })?,
        );
        self.submit_with_plan(record, plan).await
    }

    pub(crate) async fn submit_with_plan(
        &mut self,
        record: RawTransportRecord,
        plan: Arc<CaptureFormatV1ObjectPlan>,
    ) -> Result<CaptureTeeAdmission, CaptureTeeError> {
        if !self.accepting {
            return Err(CaptureTeeError::AdmissionClosed);
        }
        if self.in_flight >= self.bounds.maximum_in_flight() {
            return Err(CaptureTeeError::MaximumInFlight {
                maximum: self.bounds.maximum_in_flight(),
            });
        }
        let fingerprint = fingerprint_capture_record(&record)?;
        if fingerprint.record_id != plan.record_id()
            || fingerprint.payload_sha256 != plan.payload_sha256()
            || fingerprint.payload_size_bytes != plan.payload_size_bytes()
        {
            return Err(CaptureTeeError::CapturePlanMismatch);
        }
        self.accepting = false;
        let ledger = self.ledger.clone();
        let record = Arc::new(record);
        let admission_record = record.clone();
        self.pending_admission = Some(tokio::task::spawn_blocking(move || {
            let mut writer = ledger
                .lock()
                .map_err(|_| CaptureTeeError::LedgerLockPoisoned)?;
            writer
                .admit(admission_record.as_ref())
                .map_err(CaptureTeeError::from)
        }));
        let admission_timeout = Duration::from_millis(self.bounds.admission_timeout_millis());
        let admission_result = tokio::time::timeout(
            admission_timeout,
            self.pending_admission
                .as_mut()
                .ok_or(CaptureTeeError::AdmissionTaskMissing)?,
        )
        .await;
        let admission = match admission_result {
            Ok(result) => {
                self.pending_admission.take();
                result.map_err(|error| CaptureTeeError::WorkerJoin {
                    worker: "admission",
                    message: error.to_string(),
                })??
            }
            Err(_) => {
                return Err(CaptureTeeError::AdmissionTimeout {
                    timeout_millis: self.bounds.admission_timeout_millis(),
                });
            }
        };
        self.in_flight = self
            .in_flight
            .checked_add(1)
            .ok_or(CaptureTeeError::AccountingOverflow)?;

        let priority_work = BranchWork {
            record: record.clone(),
            admission: admission.clone(),
            plan: plan.clone(),
        };
        let priority_offer = match self
            .priority_sender
            .as_ref()
            .ok_or(CaptureTeeError::AdmissionClosed)?
            .try_send(priority_work)
        {
            Ok(()) => CaptureTeeOfferDisposition::Accepted,
            Err(mpsc::error::TrySendError::Full(work)) => {
                self.send_immediate(BranchResult::Priority {
                    record: work.record,
                    admission: work.admission,
                    disposition: PriorityCaptureDisposition::QueueFull,
                })?;
                CaptureTeeOfferDisposition::QueueFull
            }
            Err(mpsc::error::TrySendError::Closed(work)) => {
                self.send_immediate(BranchResult::Priority {
                    record: work.record,
                    admission: work.admission,
                    disposition: PriorityCaptureDisposition::ChannelClosed,
                })?;
                CaptureTeeOfferDisposition::ChannelClosed
            }
        };

        let persistence_work = BranchWork {
            record,
            admission: admission.clone(),
            plan,
        };
        let persistence_offer = match self
            .persistence_sender
            .as_ref()
            .ok_or(CaptureTeeError::AdmissionClosed)?
            .try_send(persistence_work)
        {
            Ok(()) => CaptureTeeOfferDisposition::Accepted,
            Err(mpsc::error::TrySendError::Full(work)) => {
                self.send_immediate(BranchResult::Persistence {
                    record: work.record,
                    admission: work.admission,
                    disposition: PersistenceCaptureDisposition::QueueFull,
                })?;
                CaptureTeeOfferDisposition::QueueFull
            }
            Err(mpsc::error::TrySendError::Closed(work)) => {
                self.send_immediate(BranchResult::Persistence {
                    record: work.record,
                    admission: work.admission,
                    disposition: PersistenceCaptureDisposition::ChannelClosed,
                })?;
                CaptureTeeOfferDisposition::ChannelClosed
            }
        };

        self.accepting = true;
        Ok(CaptureTeeAdmission {
            schema_version: CAPTURE_TEE_ADMISSION_SCHEMA,
            ingress_ordinal: admission.ingress_ordinal,
            admission_file: admission.admission_file,
            admission_sha256: admission.admission_sha256,
            fingerprint: admission.fingerprint,
            priority_offer,
            persistence_offer,
            offer_order: ["priority", "persistence"],
            same_stamped_record_allocation: true,
            provider_contacted: false,
            scientific_processing: false,
            warning_capability: false,
            qualification: QUALIFICATION,
        })
    }

    pub async fn next_completion(
        &mut self,
    ) -> Result<Option<CaptureTeeCompletion>, CaptureTeeError> {
        let completion = self.completion_receiver.recv().await;
        if completion.is_some() {
            self.in_flight = self
                .in_flight
                .checked_sub(1)
                .ok_or(CaptureTeeError::AccountingOverflow)?;
        } else {
            self.accepting = false;
        }
        Ok(completion)
    }

    pub async fn shutdown(self) -> Result<CaptureTeeShutdown, CaptureTeeError> {
        let result = self.shutdown_inner().await?;
        let CaptureTeeLedgerSummary::V1(ledger) = result.ledger else {
            return Err(CaptureTeeError::LedgerVersionMismatch);
        };
        Ok(CaptureTeeShutdown {
            schema_version: CAPTURE_TEE_SHUTDOWN_SCHEMA,
            ledger,
            remaining_completions: result.remaining_completions,
            normally_drained: true,
            complete_exposure: false,
            provider_contacted: false,
            scientific_processing: false,
            warning_capability: false,
            qualification: QUALIFICATION,
        })
    }

    pub(crate) async fn shutdown_v2(self) -> Result<CaptureTeeShutdownV2, CaptureTeeError> {
        let result = self.shutdown_inner().await?;
        let CaptureTeeLedgerSummary::V2(ledger) = result.ledger else {
            return Err(CaptureTeeError::LedgerVersionMismatch);
        };
        if ledger.provider_contacted
            || ledger.execution_mode != CaptureRunExecutionMode::InjectedLocalFixture
            || ledger.complete_exposure
            || ledger.scientific_processing
            || ledger.warning_capability
        {
            return Err(CaptureTeeError::InvalidSuccessorClaims);
        }
        Ok(CaptureTeeShutdownV2 {
            ledger,
            remaining_completions: result.remaining_completions,
            normally_drained: true,
        })
    }

    async fn shutdown_inner(mut self) -> Result<CaptureTeeShutdownCore, CaptureTeeError> {
        self.accepting = false;
        self.priority_sender.take();
        self.persistence_sender.take();
        let deadline =
            Instant::now() + Duration::from_millis(self.bounds.shutdown_drain_timeout_millis());
        let drain = async {
            if let Some(handle) = self.pending_admission.as_mut() {
                handle.await.map_err(|error| CaptureTeeError::WorkerJoin {
                    worker: "admission",
                    message: error.to_string(),
                })??;
            }
            if let Some(handle) = self.priority_worker.as_mut() {
                handle.await.map_err(|error| CaptureTeeError::WorkerJoin {
                    worker: "priority",
                    message: error.to_string(),
                })??;
            }
            if let Some(handle) = self.persistence_worker.as_mut() {
                handle.await.map_err(|error| CaptureTeeError::WorkerJoin {
                    worker: "persistence",
                    message: error.to_string(),
                })??;
            }
            self.result_sender.take();
            let ledger = if let Some(handle) = self.coordinator.as_mut() {
                handle.await.map_err(|error| CaptureTeeError::WorkerJoin {
                    worker: "coordinator",
                    message: error.to_string(),
                })??
            } else {
                return Err(CaptureTeeError::CoordinatorMissing);
            };
            let maximum_remaining = usize::try_from(self.in_flight)
                .map_err(|_| CaptureTeeError::CapacityDoesNotFitPlatform)?;
            let mut remaining_completions = Vec::with_capacity(maximum_remaining);
            while let Some(completion) = self.completion_receiver.recv().await {
                if remaining_completions.len() == maximum_remaining {
                    return Err(CaptureTeeError::CompletionCapacity {
                        maximum: self.in_flight,
                    });
                }
                remaining_completions.push(completion);
            }
            Ok(CaptureTeeShutdownCore {
                ledger,
                remaining_completions,
            })
        };
        match tokio::time::timeout_at(deadline, drain).await {
            Ok(Ok(result)) => Ok(result),
            Ok(Err(error)) => {
                abort_handle(&self.pending_admission);
                abort_handle(&self.priority_worker);
                abort_handle(&self.persistence_worker);
                abort_handle(&self.coordinator);
                Err(error)
            }
            Err(_) => {
                abort_handle(&self.pending_admission);
                abort_handle(&self.priority_worker);
                abort_handle(&self.persistence_worker);
                abort_handle(&self.coordinator);
                Err(CaptureTeeError::ShutdownTimeout {
                    timeout_millis: self.bounds.shutdown_drain_timeout_millis(),
                })
            }
        }
    }

    fn send_immediate(&self, result: BranchResult) -> Result<(), CaptureTeeError> {
        self.result_sender
            .as_ref()
            .ok_or(CaptureTeeError::ResultChannelClosed)?
            .try_send(result)
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => CaptureTeeError::ResultQueueFull,
                mpsc::error::TrySendError::Closed(_) => CaptureTeeError::ResultChannelClosed,
            })
    }
}

impl Drop for CaptureTeePipeline {
    fn drop(&mut self) {
        self.accepting = false;
        self.priority_sender.take();
        self.persistence_sender.take();
        self.result_sender.take();
        abort_handle(&self.pending_admission);
        abort_handle(&self.priority_worker);
        abort_handle(&self.persistence_worker);
        abort_handle(&self.coordinator);
    }
}

fn validate_pipeline_start(
    capture_storage: &Arc<dyn CaptureStorage>,
    ledger_storage: &Arc<dyn CaptureStorage>,
    bounds: CaptureRunLedgerBounds,
) -> Result<(), CaptureTeeError> {
    let capture_identity =
        capture_storage
            .storage_identity()
            .ok_or(CaptureTeeError::StorageIdentityUnavailable {
                branch: "raw_capture",
            })?;
    let ledger_identity =
        ledger_storage
            .storage_identity()
            .ok_or(CaptureTeeError::StorageIdentityUnavailable {
                branch: "run_ledger",
            })?;
    if Arc::ptr_eq(capture_storage, ledger_storage) || capture_identity == ledger_identity {
        return Err(CaptureTeeError::SameStorageRoot);
    }
    if bounds.maximum_in_flight() > u64::try_from(MAX_CHANNEL_CAPACITY).unwrap_or(u64::MAX) {
        return Err(CaptureTeeError::MaximumInFlightExceedsLimit {
            observed: bounds.maximum_in_flight(),
            maximum: MAX_CHANNEL_CAPACITY,
        });
    }
    usize::try_from(bounds.priority_queue_capacity())
        .map_err(|_| CaptureTeeError::CapacityDoesNotFitPlatform)?;
    usize::try_from(bounds.persistence_queue_capacity())
        .map_err(|_| CaptureTeeError::CapacityDoesNotFitPlatform)?;
    let maximum_in_flight = usize::try_from(bounds.maximum_in_flight())
        .map_err(|_| CaptureTeeError::CapacityDoesNotFitPlatform)?;
    maximum_in_flight
        .checked_mul(2)
        .ok_or(CaptureTeeError::CapacityDoesNotFitPlatform)?;
    Ok(())
}

async fn run_priority_worker(
    mut receiver: mpsc::Receiver<BranchWork>,
    result_sender: mpsc::Sender<BranchResult>,
    verifier: Arc<dyn PriorityCaptureVerifier>,
) -> Result<(), CaptureTeeError> {
    while let Some(work) = receiver.recv().await {
        let record = work.record.clone();
        let admitted = work.admission.fingerprint.clone();
        let verifier = verifier.clone();
        let disposition =
            match tokio::task::spawn_blocking(move || verifier.verify(record.as_ref(), &admitted))
                .await
            {
                Ok(Ok(fingerprint)) => PriorityCaptureDisposition::Verified { fingerprint },
                Ok(Err(error)) => {
                    PriorityCaptureDisposition::verification_failed(error.category())?
                }
                Err(_) => PriorityCaptureDisposition::verification_failed("worker_join")?,
            };
        result_sender
            .send(BranchResult::Priority {
                record: work.record,
                admission: work.admission,
                disposition,
            })
            .await
            .map_err(|_| CaptureTeeError::ResultChannelClosed)?;
    }
    Ok(())
}

async fn run_persistence_worker(
    mut receiver: mpsc::Receiver<BranchWork>,
    result_sender: mpsc::Sender<BranchResult>,
    writer: CaptureWriter,
    activity: PersistenceActivity,
) -> Result<(), CaptureTeeError> {
    while let Some(work) = receiver.recv().await {
        let record = work.record.clone();
        let writer = writer.clone();
        let lease = activity.activate(work.admission.ingress_ordinal, work.plan.clone())?;
        let disposition = match tokio::task::spawn_blocking(move || {
            let _activity_lease = lease;
            writer.capture(record.as_ref())
        })
        .await
        {
            Ok(Ok(capture)) => PersistenceCaptureDisposition::Persisted {
                capture: CaptureReceiptReference::from(&capture),
            },
            Ok(Err(error)) => {
                PersistenceCaptureDisposition::capture_failed(error.category().as_str())?
            }
            Err(_) => PersistenceCaptureDisposition::capture_failed("worker_join")?,
        };
        result_sender
            .send(BranchResult::Persistence {
                record: work.record,
                admission: work.admission,
                disposition,
            })
            .await
            .map_err(|_| CaptureTeeError::ResultChannelClosed)?;
    }
    Ok(())
}

async fn run_tee_coordinator(
    mut receiver: mpsc::Receiver<BranchResult>,
    completion_sender: mpsc::Sender<CaptureTeeCompletion>,
    ledger: Arc<Mutex<CaptureTeeLedgerWriter>>,
    maximum_in_flight: u64,
) -> Result<CaptureTeeLedgerSummary, CaptureTeeError> {
    let mut pending = BTreeMap::<u64, PendingResolution>::new();
    let mut next_resolution = 1_u64;
    while let Some(result) = receiver.recv().await {
        let ordinal = result.ingress_ordinal();
        let admission = match &result {
            BranchResult::Priority { admission, .. }
            | BranchResult::Persistence { admission, .. } => admission.clone(),
        };
        let entry = pending
            .entry(ordinal)
            .or_insert_with(|| PendingResolution::new(admission.clone()));
        if entry.admission != admission {
            return Err(CaptureTeeError::CoordinatorAdmissionMismatch {
                ingress_ordinal: ordinal,
            });
        }
        match result {
            BranchResult::Priority {
                record,
                disposition,
                ..
            } => {
                if entry.priority.replace((record, disposition)).is_some() {
                    return Err(CaptureTeeError::DuplicateBranchResult {
                        ingress_ordinal: ordinal,
                        branch: "priority",
                    });
                }
            }
            BranchResult::Persistence {
                record,
                disposition,
                ..
            } => {
                if entry.persistence.replace((record, disposition)).is_some() {
                    return Err(CaptureTeeError::DuplicateBranchResult {
                        ingress_ordinal: ordinal,
                        branch: "persistence",
                    });
                }
            }
        }
        if u64::try_from(pending.len()).unwrap_or(u64::MAX) > maximum_in_flight {
            return Err(CaptureTeeError::CoordinatorCapacity {
                maximum: maximum_in_flight,
            });
        }
        flush_ready(
            &mut pending,
            &mut next_resolution,
            &completion_sender,
            &ledger,
        )
        .await?;
    }
    flush_ready(
        &mut pending,
        &mut next_resolution,
        &completion_sender,
        &ledger,
    )
    .await?;
    if !pending.is_empty() {
        return Err(CaptureTeeError::CoordinatorUnresolved {
            unresolved: pending.len(),
        });
    }
    let ledger_for_finalize = ledger;
    tokio::task::spawn_blocking(move || {
        let mut writer = ledger_for_finalize
            .lock()
            .map_err(|_| CaptureTeeError::LedgerLockPoisoned)?;
        writer.finalize().map_err(CaptureTeeError::from)
    })
    .await
    .map_err(|error| CaptureTeeError::WorkerJoin {
        worker: "ledger_finalize",
        message: error.to_string(),
    })?
}

async fn flush_ready(
    pending: &mut BTreeMap<u64, PendingResolution>,
    next_resolution: &mut u64,
    completion_sender: &mpsc::Sender<CaptureTeeCompletion>,
    ledger: &Arc<Mutex<CaptureTeeLedgerWriter>>,
) -> Result<(), CaptureTeeError> {
    loop {
        if !pending
            .get(next_resolution)
            .is_some_and(PendingResolution::ready)
        {
            return Ok(());
        }
        let resolved = pending
            .remove(next_resolution)
            .ok_or(CaptureTeeError::CoordinatorUnresolved { unresolved: 1 })?;
        let (priority_record, priority) = resolved
            .priority
            .ok_or(CaptureTeeError::CoordinatorUnresolved { unresolved: 1 })?;
        let (persistence_record, persistence) = resolved
            .persistence
            .ok_or(CaptureTeeError::CoordinatorUnresolved { unresolved: 1 })?;
        if !Arc::ptr_eq(&priority_record, &persistence_record) {
            return Err(CaptureTeeError::SharedRecordViolation {
                ingress_ordinal: *next_resolution,
            });
        }
        let ledger = ledger.clone();
        let ordinal = *next_resolution;
        let priority_for_ledger = priority.clone();
        let persistence_for_ledger = persistence.clone();
        let receipt: CaptureRunLedgerResolutionReceipt = tokio::task::spawn_blocking(move || {
            let mut writer = ledger
                .lock()
                .map_err(|_| CaptureTeeError::LedgerLockPoisoned)?;
            writer
                .resolve(ordinal, priority_for_ledger, persistence_for_ledger)
                .map_err(CaptureTeeError::from)
        })
        .await
        .map_err(|error| CaptureTeeError::WorkerJoin {
            worker: "ledger_resolution",
            message: error.to_string(),
        })??;
        completion_sender
            .send(CaptureTeeCompletion {
                schema_version: CAPTURE_TEE_COMPLETION_SCHEMA,
                ingress_ordinal: ordinal,
                priority,
                persistence,
                resolution_file: receipt.resolution_file,
                resolution_sha256: receipt.resolution_sha256,
                same_stamped_record_allocation_verified: true,
                complete_exposure: false,
                provider_contacted: false,
                scientific_processing: false,
                warning_capability: false,
                qualification: QUALIFICATION,
            })
            .await
            .map_err(|_| CaptureTeeError::CompletionChannelClosed)?;
        *next_resolution = next_resolution
            .checked_add(1)
            .ok_or(CaptureTeeError::AccountingOverflow)?;
    }
}

fn abort_handle<T>(handle: &Option<JoinHandle<T>>) {
    if let Some(handle) = handle {
        handle.abort();
    }
}

fn validate_category(category: &str) -> Result<(), CaptureTeeError> {
    if category.is_empty()
        || category.len() > 64
        || !category
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    {
        return Err(CaptureTeeError::InvalidVerifierCategory);
    }
    Ok(())
}

#[derive(Debug, Error)]
pub enum CaptureTeeError {
    #[error(transparent)]
    Ledger(#[from] CaptureRunLedgerError),
    #[error(
        "registered-live capture-tee construction is unavailable before application activation gates"
    )]
    RegisteredLiveUnavailable,
    #[error("capture-tee method disagrees with the registered run-ledger version")]
    LedgerVersionMismatch,
    #[error("capture-tee successor returned incompatible execution or claim facts")]
    InvalidSuccessorClaims,
    #[error("capture-tee could not prepare the exact format-1 object plan: {source}")]
    CapturePlan {
        #[source]
        source: Box<CaptureError>,
    },
    #[error("capture-tee exact format-1 object plan disagrees with its record")]
    CapturePlanMismatch,
    #[error("capture-tee could not observe persistence storage: {source}")]
    PersistenceStorageObservation {
        #[source]
        source: Box<CaptureError>,
    },
    #[error("capture and ledger storage must not use the same storage root")]
    SameStorageRoot,
    #[error("capture-tee `{branch}` storage does not expose a stable storage identity")]
    StorageIdentityUnavailable { branch: &'static str },
    #[error("capture-tee maximum in-flight {observed} exceeds implementation limit {maximum}")]
    MaximumInFlightExceedsLimit { observed: u64, maximum: usize },
    #[error("capture-tee capacity does not fit this platform")]
    CapacityDoesNotFitPlatform,
    #[error("capture-tee admission is closed")]
    AdmissionClosed,
    #[error("capture-tee admission task is missing")]
    AdmissionTaskMissing,
    #[error("capture-tee has reached the maximum {maximum} unobserved in-flight records")]
    MaximumInFlight { maximum: u64 },
    #[error("capture-tee admission did not complete within {timeout_millis} ms")]
    AdmissionTimeout { timeout_millis: u64 },
    #[error("capture-tee shutdown did not drain within {timeout_millis} ms")]
    ShutdownTimeout { timeout_millis: u64 },
    #[error("capture-tee `{worker}` worker failed: {message}")]
    WorkerJoin {
        worker: &'static str,
        message: String,
    },
    #[error("capture-tee ledger lock is poisoned")]
    LedgerLockPoisoned,
    #[error("capture-tee persistence-activity lock is poisoned")]
    PersistenceActivityLockPoisoned,
    #[error("capture-tee persistence activity is internally inconsistent")]
    PersistenceActivityPoisoned,
    #[error(
        "capture-tee persistence ordinal {attempted_ordinal} started while ordinal {active_ordinal} was active"
    )]
    PersistenceActivityOverlap {
        active_ordinal: u64,
        attempted_ordinal: u64,
    },
    #[error("capture-tee result queue filled despite the registered in-flight bound")]
    ResultQueueFull,
    #[error("capture-tee result channel is closed")]
    ResultChannelClosed,
    #[error("capture-tee completion channel is closed")]
    CompletionChannelClosed,
    #[error("capture-tee emitted more than {maximum} unobserved completion(s)")]
    CompletionCapacity { maximum: u64 },
    #[error("capture-tee coordinator is missing")]
    CoordinatorMissing,
    #[error("capture-tee coordinator exceeded its {maximum}-record bound")]
    CoordinatorCapacity { maximum: u64 },
    #[error("capture-tee coordinator ended with {unresolved} unresolved record(s)")]
    CoordinatorUnresolved { unresolved: usize },
    #[error("capture-tee coordinator admission disagreed at ordinal {ingress_ordinal}")]
    CoordinatorAdmissionMismatch { ingress_ordinal: u64 },
    #[error("capture-tee received duplicate {branch} result at ordinal {ingress_ordinal}")]
    DuplicateBranchResult {
        ingress_ordinal: u64,
        branch: &'static str,
    },
    #[error(
        "capture-tee branches did not share one record allocation at ordinal {ingress_ordinal}"
    )]
    SharedRecordViolation { ingress_ordinal: u64 },
    #[error("capture-tee accounting overflowed")]
    AccountingOverflow,
    #[error("priority verifier category must be bounded lowercase snake-case ASCII")]
    InvalidVerifierCategory,
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{Condvar, Mutex as StdMutex},
        time::Duration,
    };

    use eew_capture::{
        CaptureError, CaptureRunLedgerStatus, CaptureStorageIdentity, CaptureStorageInventory,
        CaptureStorageInventoryMonitor, CaptureStorageMonitor, FilesystemCaptureStorage,
        recover_capture_run_ledger, verify_capture_run_ledger_against_capture,
    };
    use eew_domain::{
        EndpointId, EvidenceClass, MonotonicTimestamp, ProviderId, RawRecordMetadata,
        RecordIdentity, RecordSequence, ServerReceiptTimestamp, SourceIdentity, TransportSessionId,
        UtcTimestamp,
    };
    use tempfile::TempDir;
    use tokio::sync::Notify;

    use super::*;

    struct BlockingStorage {
        inner: FilesystemCaptureStorage,
        state: StdMutex<BlockingState>,
        release: Condvar,
        entered: Notify,
        finished: Notify,
    }

    struct BlockingState {
        entered: bool,
        released: bool,
    }

    impl BlockingStorage {
        fn new(inner: FilesystemCaptureStorage) -> Self {
            Self {
                inner,
                state: StdMutex::new(BlockingState {
                    entered: false,
                    released: false,
                }),
                release: Condvar::new(),
                entered: Notify::new(),
                finished: Notify::new(),
            }
        }

        fn release(&self) -> Result<(), CaptureError> {
            let mut state = self.state.lock().map_err(|_| storage_lock_error())?;
            state.released = true;
            self.release.notify_all();
            Ok(())
        }
    }

    impl CaptureStorage for BlockingStorage {
        fn storage_identity(&self) -> Option<CaptureStorageIdentity> {
            self.inner.storage_identity()
        }

        fn write_immutable(&self, file_name: &str, bytes: &[u8]) -> Result<(), CaptureError> {
            let mut state = self.state.lock().map_err(|_| storage_lock_error())?;
            if !state.entered {
                state.entered = true;
                self.entered.notify_one();
                while !state.released {
                    state = self.release.wait(state).map_err(|_| storage_lock_error())?;
                }
            }
            drop(state);
            let result = self.inner.write_immutable(file_name, bytes);
            self.finished.notify_one();
            result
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

    impl CaptureStorageMonitor for BlockingStorage {
        fn snapshot(&self) -> Result<eew_capture::CaptureStorageSnapshot, CaptureError> {
            self.inner.snapshot()
        }
    }

    impl CaptureStorageInventoryMonitor for BlockingStorage {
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
            let mut released = self.released.lock().map_err(|_| storage_lock_error())?;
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
                let mut released = self.released.lock().map_err(|_| storage_lock_error())?;
                self.entered.notify_one();
                while !*released {
                    released = self
                        .release
                        .wait(released)
                        .map_err(|_| storage_lock_error())?;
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

    struct NotifyingVerifier {
        entered: Notify,
    }

    impl PriorityCaptureVerifier for NotifyingVerifier {
        fn verify(
            &self,
            record: &RawTransportRecord,
            admitted: &CaptureRecordFingerprint,
        ) -> Result<CaptureRecordFingerprint, PriorityCaptureVerificationFailure> {
            self.entered.notify_one();
            ExactPriorityCaptureVerifier.verify(record, admitted)
        }
    }

    struct BlockingVerifier {
        state: StdMutex<bool>,
        release: Condvar,
        entered: Notify,
    }

    impl BlockingVerifier {
        fn new() -> Self {
            Self {
                state: StdMutex::new(false),
                release: Condvar::new(),
                entered: Notify::new(),
            }
        }

        fn release(&self) -> Result<(), CaptureTeeError> {
            let mut released = self
                .state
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
            admitted: &CaptureRecordFingerprint,
        ) -> Result<CaptureRecordFingerprint, PriorityCaptureVerificationFailure> {
            self.entered.notify_one();
            let mut released =
                self.state
                    .lock()
                    .map_err(|_| PriorityCaptureVerificationFailure {
                        category: "fixture_lock".to_owned(),
                    })?;
            while !*released {
                released = self.release.wait(released).map_err(|_| {
                    PriorityCaptureVerificationFailure {
                        category: "fixture_lock".to_owned(),
                    }
                })?;
            }
            ExactPriorityCaptureVerifier.verify(record, admitted)
        }
    }

    #[derive(Default)]
    struct FailingStorage;

    impl CaptureStorage for FailingStorage {
        fn storage_identity(&self) -> Option<CaptureStorageIdentity> {
            Some(CaptureStorageIdentity::from_stable_bytes(
                "capture-tee-test-v1",
                b"failing-capture-storage",
            ))
        }

        fn write_immutable(&self, _file_name: &str, _bytes: &[u8]) -> Result<(), CaptureError> {
            Err(CaptureError::StorageFailure {
                operation: "fixture_capture_failure",
                message: "registered failure".to_owned(),
            })
        }

        fn read(&self, _file_name: &str) -> Result<Vec<u8>, CaptureError> {
            Err(CaptureError::StorageFailure {
                operation: "fixture_capture_failure",
                message: "registered failure".to_owned(),
            })
        }

        fn read_optional(&self, _file_name: &str) -> Result<Option<Vec<u8>>, CaptureError> {
            Ok(None)
        }

        fn list_file_names(&self) -> Result<Vec<String>, CaptureError> {
            Ok(Vec::new())
        }
    }

    struct FailingVerifier;

    impl PriorityCaptureVerifier for FailingVerifier {
        fn verify(
            &self,
            _record: &RawTransportRecord,
            _admitted: &CaptureRecordFingerprint,
        ) -> Result<CaptureRecordFingerprint, PriorityCaptureVerificationFailure> {
            Err(PriorityCaptureVerificationFailure {
                category: "fixture_failure".to_owned(),
            })
        }
    }

    fn storage_lock_error() -> CaptureError {
        CaptureError::StorageFailure {
            operation: "fixture_storage_lock",
            message: "lock poisoned".to_owned(),
        }
    }

    fn bounds(
        priority: u64,
        persistence: u64,
        maximum_in_flight: u64,
        shutdown_millis: u64,
    ) -> Result<CaptureRunLedgerBounds, CaptureRunLedgerError> {
        CaptureRunLedgerBounds::new(
            16,
            priority,
            persistence,
            maximum_in_flight,
            1_000,
            shutdown_millis,
        )
    }

    fn registration(
        bounds: CaptureRunLedgerBounds,
    ) -> Result<CaptureRunLedgerRegistration, CaptureRunLedgerError> {
        CaptureRunLedgerRegistration::new(
            "capture-tee-fixture",
            EvidenceClass::SyntheticFaultInjection,
            bounds,
        )
    }

    fn record(sequence: u64) -> Result<RawTransportRecord, Box<dyn std::error::Error>> {
        Ok(RawTransportRecord::new(
            RawRecordMetadata::new(
                RecordIdentity::new(
                    ProviderId::new("fixture-provider")?,
                    EndpointId::new("fixture://capture-tee")?,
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

    #[test]
    fn startup_rejects_distinct_handles_that_alias_one_storage_root()
    -> Result<(), Box<dyn std::error::Error>> {
        let shared_dir = TempDir::new()?;
        let capture = Arc::new(FilesystemCaptureStorage::new(shared_dir.path())?);
        let ledger = Arc::new(FilesystemCaptureStorage::new(shared_dir.path())?);
        assert!(matches!(
            CaptureTeePipeline::start(
                capture,
                ledger,
                registration(bounds(2, 2, 2, 2_000)?)?,
                Arc::new(ExactPriorityCaptureVerifier),
            ),
            Err(CaptureTeeError::SameStorageRoot)
        ));
        Ok(())
    }

    #[test]
    fn startup_rejects_storage_without_an_alias_identity() -> Result<(), Box<dyn std::error::Error>>
    {
        #[derive(Default)]
        struct UnidentifiedStorage;

        impl CaptureStorage for UnidentifiedStorage {
            fn write_immutable(&self, _file_name: &str, _bytes: &[u8]) -> Result<(), CaptureError> {
                Ok(())
            }

            fn read(&self, _file_name: &str) -> Result<Vec<u8>, CaptureError> {
                Ok(Vec::new())
            }

            fn read_optional(&self, _file_name: &str) -> Result<Option<Vec<u8>>, CaptureError> {
                Ok(None)
            }

            fn list_file_names(&self) -> Result<Vec<String>, CaptureError> {
                Ok(Vec::new())
            }
        }

        let ledger_dir = TempDir::new()?;
        let ledger = Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?);
        assert!(matches!(
            CaptureTeePipeline::start(
                Arc::new(UnidentifiedStorage),
                ledger,
                registration(bounds(2, 2, 2, 2_000)?)?,
                Arc::new(ExactPriorityCaptureVerifier),
            ),
            Err(CaptureTeeError::StorageIdentityUnavailable {
                branch: "raw_capture"
            })
        ));
        Ok(())
    }

    #[tokio::test]
    async fn caller_supplied_object_plan_must_match_the_submitted_record()
    -> Result<(), Box<dyn std::error::Error>> {
        let capture_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let mut tee = CaptureTeePipeline::start(
            Arc::new(FilesystemCaptureStorage::new(capture_dir.path())?),
            Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?),
            registration(bounds(2, 2, 2, 2_000)?)?,
            Arc::new(ExactPriorityCaptureVerifier),
        )?;
        let plan = Arc::new(CaptureFormatV1ObjectPlan::for_record(&record(1)?)?);
        assert!(matches!(
            tee.submit_with_plan(record(2)?, plan).await,
            Err(CaptureTeeError::CapturePlanMismatch)
        ));
        let shutdown = tee.shutdown().await?;
        assert_eq!(shutdown.ledger.admission_count, 0);
        assert_eq!(shutdown.ledger.resolution_count, 0);
        Ok(())
    }

    #[tokio::test]
    async fn priority_verification_completes_while_persistence_is_blocked()
    -> Result<(), Box<dyn std::error::Error>> {
        let capture_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let capture = Arc::new(BlockingStorage::new(FilesystemCaptureStorage::new(
            capture_dir.path(),
        )?));
        let ledger = Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?);
        let verifier = Arc::new(NotifyingVerifier {
            entered: Notify::new(),
        });
        let mut tee = CaptureTeePipeline::start(
            capture.clone(),
            ledger,
            registration(bounds(2, 2, 4, 2_000)?)?,
            verifier.clone(),
        )?;
        let admission = tee.submit(record(1)?).await?;
        assert_eq!(admission.offer_order, ["priority", "persistence"]);
        assert_eq!(
            admission.priority_offer,
            CaptureTeeOfferDisposition::Accepted
        );
        assert_eq!(
            admission.persistence_offer,
            CaptureTeeOfferDisposition::Accepted
        );
        tokio::time::timeout(Duration::from_secs(1), capture.entered.notified()).await?;
        tokio::time::timeout(Duration::from_secs(1), verifier.entered.notified()).await?;
        capture.release()?;
        let shutdown = tee.shutdown().await?;
        assert_eq!(shutdown.ledger.priority_verified_count, 1);
        assert_eq!(shutdown.ledger.persistence_persisted_count, 1);
        assert_eq!(shutdown.remaining_completions.len(), 1);
        assert!(shutdown.remaining_completions[0].same_stamped_record_allocation_verified);
        Ok(())
    }

    #[tokio::test]
    async fn cancelled_submit_closes_admission_and_leaves_a_recoverable_ledger()
    -> Result<(), Box<dyn std::error::Error>> {
        let capture_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let capture = Arc::new(FilesystemCaptureStorage::new(capture_dir.path())?);
        let ledger = Arc::new(AdmissionBlockingStorage::new(
            FilesystemCaptureStorage::new(ledger_dir.path())?,
        ));
        let mut tee = CaptureTeePipeline::start(
            capture,
            ledger.clone(),
            registration(bounds(2, 2, 2, 2_000)?)?,
            Arc::new(ExactPriorityCaptureVerifier),
        )?;
        let mut pending_submit = Box::pin(tee.submit(record(1)?));
        tokio::time::timeout(Duration::from_secs(1), async {
            tokio::select! {
                () = ledger.entered.notified() => {}
                result = &mut pending_submit => panic!("admission unexpectedly completed: {result:?}"),
            }
        })
        .await?;
        drop(pending_submit);
        assert!(matches!(
            tee.submit(record(2)?).await,
            Err(CaptureTeeError::AdmissionClosed)
        ));
        ledger.release()?;
        assert!(matches!(
            tee.shutdown().await,
            Err(CaptureTeeError::Ledger(
                CaptureRunLedgerError::UnresolvedAdmissions {
                    admissions: 1,
                    resolutions: 0
                }
            ))
        ));
        let recovered = recover_capture_run_ledger(ledger, 16)?;
        assert_eq!(recovered.status, CaptureRunLedgerStatus::FinalizedRecovered);
        assert_eq!(recovered.unresolved_count, 1);
        Ok(())
    }

    #[tokio::test]
    async fn priority_queue_full_is_durable_without_suppressing_persistence()
    -> Result<(), Box<dyn std::error::Error>> {
        let capture_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let capture = Arc::new(FilesystemCaptureStorage::new(capture_dir.path())?);
        let ledger = Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?);
        let verifier = Arc::new(BlockingVerifier::new());
        let mut tee = CaptureTeePipeline::start(
            capture,
            ledger,
            registration(bounds(1, 4, 4, 2_000)?)?,
            verifier.clone(),
        )?;
        tee.submit(record(1)?).await?;
        tokio::time::timeout(Duration::from_secs(1), verifier.entered.notified()).await?;
        tee.submit(record(2)?).await?;
        let third = tee.submit(record(3)?).await?;
        assert_eq!(third.priority_offer, CaptureTeeOfferDisposition::QueueFull);
        verifier.release()?;
        let shutdown = tee.shutdown().await?;
        assert_eq!(shutdown.ledger.admission_count, 3);
        assert_eq!(shutdown.ledger.priority_verified_count, 2);
        assert_eq!(shutdown.ledger.persistence_persisted_count, 3);
        assert!(
            shutdown
                .remaining_completions
                .iter()
                .any(|completion| matches!(
                    completion.priority,
                    PriorityCaptureDisposition::QueueFull
                ))
        );
        Ok(())
    }

    #[tokio::test]
    async fn closed_branch_channels_are_durable_terminal_outcomes()
    -> Result<(), Box<dyn std::error::Error>> {
        for closed_branch in ["priority", "persistence"] {
            let capture_dir = TempDir::new()?;
            let ledger_dir = TempDir::new()?;
            let capture = Arc::new(FilesystemCaptureStorage::new(capture_dir.path())?);
            let ledger = Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?);
            let mut tee = CaptureTeePipeline::start(
                capture,
                ledger,
                registration(bounds(2, 2, 2, 2_000)?)?,
                Arc::new(ExactPriorityCaptureVerifier),
            )?;
            let handle = if closed_branch == "priority" {
                tee.priority_worker
                    .take()
                    .ok_or("priority worker missing")?
            } else {
                tee.persistence_worker
                    .take()
                    .ok_or("persistence worker missing")?
            };
            handle.abort();
            let _cancelled = handle.await;
            let admission = tee.submit(record(1)?).await?;
            if closed_branch == "priority" {
                assert_eq!(
                    admission.priority_offer,
                    CaptureTeeOfferDisposition::ChannelClosed
                );
                assert_eq!(
                    admission.persistence_offer,
                    CaptureTeeOfferDisposition::Accepted
                );
            } else {
                assert_eq!(
                    admission.priority_offer,
                    CaptureTeeOfferDisposition::Accepted
                );
                assert_eq!(
                    admission.persistence_offer,
                    CaptureTeeOfferDisposition::ChannelClosed
                );
            }
            let shutdown = tee.shutdown().await?;
            assert_eq!(shutdown.remaining_completions.len(), 1);
            let completion = &shutdown.remaining_completions[0];
            if closed_branch == "priority" {
                assert!(matches!(
                    completion.priority,
                    PriorityCaptureDisposition::ChannelClosed
                ));
                assert!(matches!(
                    completion.persistence,
                    PersistenceCaptureDisposition::Persisted { .. }
                ));
            } else {
                assert!(matches!(
                    completion.priority,
                    PriorityCaptureDisposition::Verified { .. }
                ));
                assert!(matches!(
                    completion.persistence,
                    PersistenceCaptureDisposition::ChannelClosed
                ));
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn persistence_queue_full_does_not_cancel_priority_verification()
    -> Result<(), Box<dyn std::error::Error>> {
        let capture_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let capture = Arc::new(BlockingStorage::new(FilesystemCaptureStorage::new(
            capture_dir.path(),
        )?));
        let ledger = Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?);
        let mut tee = CaptureTeePipeline::start(
            capture.clone(),
            ledger,
            registration(bounds(4, 1, 4, 2_000)?)?,
            Arc::new(ExactPriorityCaptureVerifier),
        )?;
        tee.submit(record(1)?).await?;
        tokio::time::timeout(Duration::from_secs(1), capture.entered.notified()).await?;
        tee.submit(record(2)?).await?;
        let third = tee.submit(record(3)?).await?;
        assert_eq!(
            third.persistence_offer,
            CaptureTeeOfferDisposition::QueueFull
        );
        capture.release()?;
        let shutdown = tee.shutdown().await?;
        assert_eq!(shutdown.ledger.priority_verified_count, 3);
        assert_eq!(shutdown.ledger.persistence_persisted_count, 2);
        assert!(
            shutdown
                .remaining_completions
                .iter()
                .any(|completion| matches!(
                    completion.persistence,
                    PersistenceCaptureDisposition::QueueFull
                ))
        );
        Ok(())
    }

    #[tokio::test]
    async fn branch_failures_and_inflight_overload_are_explicit()
    -> Result<(), Box<dyn std::error::Error>> {
        let ledger_dir = TempDir::new()?;
        let ledger = Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?);
        let mut tee = CaptureTeePipeline::start(
            Arc::new(FailingStorage),
            ledger,
            registration(bounds(2, 2, 1, 2_000)?)?,
            Arc::new(FailingVerifier),
        )?;
        tee.submit(record(1)?).await?;
        assert!(matches!(
            tee.submit(record(2)?).await,
            Err(CaptureTeeError::MaximumInFlight { maximum: 1 })
        ));
        let shutdown = tee.shutdown().await?;
        let completion = &shutdown.remaining_completions[0];
        assert!(matches!(
            completion.priority,
            PriorityCaptureDisposition::VerificationFailed { .. }
        ));
        assert!(matches!(
            completion.persistence,
            PersistenceCaptureDisposition::CaptureFailed { .. }
        ));
        Ok(())
    }

    #[tokio::test]
    async fn shutdown_timeout_leaves_open_ledger_for_explicit_recovery()
    -> Result<(), Box<dyn std::error::Error>> {
        let capture_dir = TempDir::new()?;
        let ledger_dir = TempDir::new()?;
        let capture = Arc::new(BlockingStorage::new(FilesystemCaptureStorage::new(
            capture_dir.path(),
        )?));
        let ledger = Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?);
        let mut tee = CaptureTeePipeline::start(
            capture.clone(),
            ledger.clone(),
            registration(bounds(2, 2, 2, 10)?)?,
            Arc::new(ExactPriorityCaptureVerifier),
        )?;
        let persistence_activity = tee.persistence_activity.clone();
        tee.submit(record(1)?).await?;
        tokio::time::timeout(Duration::from_secs(1), capture.entered.notified()).await?;
        let active_before_timeout = persistence_activity.observe_storage(capture.as_ref(), 3)?;
        assert_eq!(
            active_before_timeout
                .active
                .as_ref()
                .map(|active| active.ingress_ordinal),
            Some(1)
        );
        assert!(matches!(
            tee.shutdown().await,
            Err(CaptureTeeError::ShutdownTimeout { .. })
        ));
        let active_after_async_abort = persistence_activity.observe_storage(capture.as_ref(), 3)?;
        assert_eq!(
            active_after_async_abort
                .active
                .as_ref()
                .map(|active| active.ingress_ordinal),
            Some(1)
        );
        capture.release()?;
        tokio::time::timeout(Duration::from_secs(1), capture.finished.notified()).await?;
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if persistence_activity
                    .observe_storage(capture.as_ref(), 3)?
                    .active
                    .is_none()
                {
                    return Ok::<(), CaptureTeeError>(());
                }
                tokio::task::yield_now().await;
            }
        })
        .await??;
        let recovered = recover_capture_run_ledger(ledger.clone(), 16)?;
        assert_eq!(recovered.status, CaptureRunLedgerStatus::FinalizedRecovered);
        assert_eq!(recovered.unresolved_count, 1);
        let cross =
            verify_capture_run_ledger_against_capture(ledger.as_ref(), capture.as_ref(), 16)?;
        assert_eq!(cross.persisted_resolutions, 0);
        assert_eq!(cross.unreferenced_capture_records, 1);
        assert!(!cross.complete_exposure);
        Ok(())
    }
}
