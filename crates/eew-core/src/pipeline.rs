use std::sync::{Arc, Mutex};

use eew_capture::{
    CaptureError, CaptureReceipt, CaptureStorage, CaptureStorageMonitor, CaptureStorageSnapshot,
    CaptureWriter, MAX_CAPTURE_PAYLOAD_BYTES,
};
use eew_domain::RawTransportRecord;
use thiserror::Error;
use tokio::sync::{mpsc, oneshot};

use crate::{
    GroundworkHealth, HealthStatus, PreparedRawInput,
    config::{MAX_CHANNEL_CAPACITY, MAX_QUEUED_PAYLOAD_BYTES},
};

/// Stable error classes for bounded pipeline diagnostics.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PipelineErrorCategory {
    /// The configured queue had no remaining capacity.
    Backpressure,
    /// The receiver or response path closed explicitly.
    ChannelClosed,
    /// The record exceeded its configured maximum.
    Validation,
    /// Capture encoding, integrity, duplicate, or storage failure.
    Capture,
    /// A blocking worker failed outside normal typed capture handling.
    Worker,
    /// Accepted work did not resolve by the caller's deadline.
    Deadline,
    /// Health state could not be accessed.
    Internal,
}

impl PipelineErrorCategory {
    /// Returns the machine-readable representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Backpressure => "backpressure",
            Self::ChannelClosed => "channel_closed",
            Self::Validation => "validation",
            Self::Capture => "capture",
            Self::Worker => "worker",
            Self::Deadline => "deadline",
            Self::Internal => "internal",
        }
    }
}

/// Failures from submission, capture, health, and graceful shutdown.
#[derive(Debug, Error)]
pub enum PipelineError {
    /// A caller bypassed configuration validation with an unusable queue capacity.
    #[error("bounded capture queue capacity must be greater than zero, not {capacity}")]
    InvalidCapacity {
        /// Rejected queue capacity.
        capacity: usize,
    },
    /// A caller bypassed configuration validation with too many queue slots.
    #[error("bounded capture queue capacity {capacity} exceeds implementation limit {maximum}")]
    CapacityExceedsLimit {
        /// Rejected queue capacity.
        capacity: usize,
        /// Maximum supported queue capacity.
        maximum: usize,
    },
    /// A caller bypassed configuration validation with an unusable payload limit.
    #[error("configured maximum payload length must be greater than zero")]
    InvalidPayloadLimit,
    /// A caller bypassed configuration validation with a payload limit above format 1.
    #[error("configured maximum payload length {configured} exceeds format limit {maximum}")]
    PayloadLimitExceedsFormat {
        /// Rejected payload limit.
        configured: usize,
        /// Maximum payload length accepted by the capture format.
        maximum: usize,
    },
    /// The queue/payload product cannot be represented on this platform.
    #[error(
        "queue payload capacity overflow for {capacity} slots and {max_payload_bytes} bytes per payload"
    )]
    QueuePayloadCapacityOverflow {
        /// Configured queue slots.
        capacity: usize,
        /// Configured maximum payload length.
        max_payload_bytes: usize,
    },
    /// A caller bypassed the maximum queued-payload admission policy.
    #[error(
        "queue payload capacity {queued_payload_bytes} bytes exceeds limit {maximum} bytes ({capacity} slots at {max_payload_bytes} bytes)"
    )]
    QueuePayloadBudgetExceeded {
        /// Configured queue slots.
        capacity: usize,
        /// Configured maximum payload length.
        max_payload_bytes: usize,
        /// Product of the two configured values.
        queued_payload_bytes: usize,
        /// Maximum admitted product.
        maximum: usize,
    },
    /// `try_send` found the bounded queue full; the record was not accepted.
    #[error("bounded capture queue is full at configured capacity {capacity}")]
    Backpressure {
        /// Configured fixed capacity.
        capacity: usize,
    },
    /// The worker receiver is closed; the record was not accepted.
    #[error("bounded capture channel is closed")]
    ChannelClosed,
    /// The record exceeded the configured payload boundary.
    #[error("payload length {actual} exceeds configured maximum {maximum}")]
    PayloadTooLarge {
        /// Observed byte length.
        actual: usize,
        /// Configured maximum.
        maximum: usize,
    },
    /// The capture component returned a typed failure.
    #[error(transparent)]
    Capture(#[from] CaptureError),
    /// The operating system refused to start the single capture writer.
    #[error("capture writer could not start: {0}")]
    WorkerStart(#[source] std::io::Error),
    /// The submission gate could not be accessed.
    #[error("capture submission lock is poisoned")]
    SubmissionPoisoned,
    /// The capture worker exited without reporting completion.
    #[error("blocking capture worker failed: {message}")]
    WorkerJoin {
        /// Non-payload diagnostic.
        message: String,
    },
    /// The worker dropped a per-record response unexpectedly.
    #[error("capture worker closed the record response channel")]
    ResponseClosed,
    /// An input staged for an ordered write was refused before that write began.
    #[error("staged input did not start persistence: {reason}")]
    StagedInputNotWritten { reason: String },
    /// The caller stopped waiting for this accepted record. The writer may still finish.
    #[error("capture acknowledgement deadline elapsed")]
    AcknowledgementDeadline,
    /// The explicit health handle was poisoned.
    #[error("pipeline health state lock is poisoned")]
    HealthPoisoned,
    /// Graceful shutdown acknowledgement was lost.
    #[error("pipeline shutdown acknowledgement channel closed")]
    ShutdownAcknowledgementClosed,
}

impl PipelineError {
    /// Returns a stable category.
    #[must_use]
    pub const fn category(&self) -> PipelineErrorCategory {
        match self {
            Self::InvalidCapacity { .. }
            | Self::CapacityExceedsLimit { .. }
            | Self::InvalidPayloadLimit
            | Self::PayloadLimitExceedsFormat { .. }
            | Self::QueuePayloadCapacityOverflow { .. }
            | Self::QueuePayloadBudgetExceeded { .. } => PipelineErrorCategory::Validation,
            Self::Backpressure { .. } => PipelineErrorCategory::Backpressure,
            Self::ChannelClosed | Self::ResponseClosed | Self::ShutdownAcknowledgementClosed => {
                PipelineErrorCategory::ChannelClosed
            }
            Self::PayloadTooLarge { .. } => PipelineErrorCategory::Validation,
            Self::Capture(_) | Self::StagedInputNotWritten { .. } => PipelineErrorCategory::Capture,
            Self::WorkerStart(_) | Self::WorkerJoin { .. } => PipelineErrorCategory::Worker,
            Self::SubmissionPoisoned | Self::HealthPoisoned => PipelineErrorCategory::Internal,
            Self::AcknowledgementDeadline => PipelineErrorCategory::Deadline,
        }
    }
}

#[derive(Debug, Error)]
pub(crate) enum StorageObservationError {
    #[error("storage observation deadline expired")]
    Deadline,
    #[error(transparent)]
    Capture(#[from] CaptureError),
}

impl StorageObservationError {
    pub(crate) fn into_capture_error(self) -> CaptureError {
        match self {
            deadline @ Self::Deadline => storage_observation_failure(deadline.to_string()),
            Self::Capture(error) => error,
        }
    }
}

fn storage_observation_failure(message: String) -> CaptureError {
    CaptureError::StorageFailure {
        operation: "capture_storage_observation",
        message,
    }
}

enum StorageWork {
    Capture(CaptureWork),
    Observe {
        monitor: Arc<dyn CaptureStorageMonitor>,
        response: oneshot::Sender<Result<CaptureStorageSnapshot, CaptureError>>,
    },
}

struct CaptureWork {
    record: Arc<RawTransportRecord>,
    response: oneshot::Sender<Result<CaptureReceipt, PipelineError>>,
}

#[derive(Debug)]
struct HealthState {
    status: HealthStatus,
    accepted: u64,
    captured: u64,
    failed: u64,
    last_error_category: Option<String>,
}

/// Observation of one capture attempt. A known refusal before its write is failed.
/// An error after admission leaves the durable outcome unknown. Only a matched worker
/// receipt acknowledges the prepared input.
#[derive(Debug)]
pub enum InputPersistence {
    Pending,
    Committed(Box<CaptureReceipt>),
    Failed(PipelineError),
    OutcomeUnknown(PipelineError),
}

/// A caller-owned, bounded acknowledgement for one prepared input. The plan
/// survives timeout or refusal so later recovery can inspect the exact objects.
#[must_use]
pub struct PreparedCaptureAttempt {
    plan: Arc<eew_capture::CaptureFormatV1ObjectPlan>,
    response: Option<oneshot::Receiver<Result<CaptureReceipt, PipelineError>>>,
    status: InputPersistence,
}

impl PreparedCaptureAttempt {
    #[must_use]
    pub fn plan(&self) -> &eew_capture::CaptureFormatV1ObjectPlan {
        &self.plan
    }

    #[must_use]
    pub const fn status(&self) -> &InputPersistence {
        &self.status
    }

    pub(crate) fn into_outcome(self) -> InputPersistence {
        self.status
    }

    /// Latches the observed outcome. Timing out records an unknown outcome and
    /// leaves the writer free to finish. Dropping the wait future alone permits
    /// a subsequent wait on this attempt.
    pub async fn resolve_by(&mut self, deadline: tokio::time::Instant) -> &InputPersistence {
        if let Some(response) = &mut self.response {
            self.status = match tokio::time::timeout_at(deadline, response).await {
                _ if tokio::time::Instant::now() >= deadline => {
                    InputPersistence::OutcomeUnknown(PipelineError::AcknowledgementDeadline)
                }
                Ok(Ok(Ok(receipt))) if self.plan.matches_receipt(&receipt) => {
                    InputPersistence::Committed(Box::new(receipt))
                }
                Ok(Ok(Ok(receipt))) => InputPersistence::OutcomeUnknown(PipelineError::Capture(
                    CaptureError::FieldMismatch {
                        field: "prepared_capture_receipt",
                        expected: self.plan.record_id().to_owned(),
                        observed: receipt.record_id,
                    },
                )),
                Ok(Ok(Err(error))) => InputPersistence::OutcomeUnknown(error),
                Ok(Err(_)) => InputPersistence::OutcomeUnknown(PipelineError::ResponseClosed),
                Err(_) => InputPersistence::OutcomeUnknown(PipelineError::AcknowledgementDeadline),
            };
            self.response = None;
        }
        &self.status
    }
}

/// Cloneable explicit handle for non-blocking bounded submission.
#[derive(Clone)]
pub struct PipelineClient {
    sender: Arc<Mutex<Option<mpsc::Sender<StorageWork>>>>,
    capacity: usize,
    max_payload_bytes: usize,
    health: Arc<Mutex<HealthState>>,
}

impl PipelineClient {
    /// Offers one record without waiting for a queue slot, then waits for its receipt.
    pub async fn submit(
        &self,
        record: RawTransportRecord,
    ) -> Result<CaptureReceipt, PipelineError> {
        self.offer(Arc::new(record))?
            .await
            .map_err(|_| PipelineError::ResponseClosed)?
    }

    /// Offers the same immutable allocation consumed by shadow DSP. Does not
    /// wait for a slot, a ledger write or capture completion.
    pub fn offer_prepared(&self, input: &PreparedRawInput) -> PreparedCaptureAttempt {
        let (response, status) = match self.offer(Arc::clone(input.record())) {
            Ok(receiver) => (Some(receiver), InputPersistence::Pending),
            Err(error) => (None, InputPersistence::Failed(error)),
        };
        PreparedCaptureAttempt {
            plan: Arc::clone(input.plan()),
            response,
            status,
        }
    }

    fn offer(
        &self,
        record: Arc<RawTransportRecord>,
    ) -> Result<oneshot::Receiver<Result<CaptureReceipt, PipelineError>>, PipelineError> {
        if record.payload().len() > self.max_payload_bytes {
            return Err(PipelineError::PayloadTooLarge {
                actual: record.payload().len(),
                maximum: self.max_payload_bytes,
            });
        }
        let (response, receiver) = oneshot::channel();
        let message = CaptureWork { record, response };
        // A health-lock refusal must precede admission. After try_send succeeds
        // the writer already owns the record, even if it starts immediately.
        let mut health = self
            .health
            .lock()
            .map_err(|_| PipelineError::HealthPoisoned)?;
        self.try_send(StorageWork::Capture(message))?;
        health.accepted = health.accepted.saturating_add(1);
        Ok(receiver)
    }

    fn try_send(&self, work: StorageWork) -> Result<(), PipelineError> {
        let gate = self
            .sender
            .lock()
            .map_err(|_| PipelineError::SubmissionPoisoned)?;
        let sender = gate.as_ref().ok_or(PipelineError::ChannelClosed)?;
        sender.try_send(work).map_err(|error| match error {
            mpsc::error::TrySendError::Full(_) => PipelineError::Backpressure {
                capacity: self.capacity,
            },
            mpsc::error::TrySendError::Closed(_) => PipelineError::ChannelClosed,
        })
    }

    /// Inventory shares the raw writer's ordering, storage authority and
    /// bounded queue. A missed observation cannot authorize a new write.
    pub(crate) async fn snapshot_before(
        &self,
        monitor: Arc<dyn CaptureStorageMonitor>,
        deadline: tokio::time::Instant,
    ) -> Result<CaptureStorageSnapshot, StorageObservationError> {
        if tokio::time::Instant::now() >= deadline {
            return Err(StorageObservationError::Deadline);
        }
        let (response, result) = oneshot::channel();
        self.try_send(StorageWork::Observe { monitor, response })
            .map_err(|error| storage_observation_failure(error.to_string()))?;
        match tokio::time::timeout_at(deadline, result).await {
            Ok(Ok(Ok(snapshot))) if tokio::time::Instant::now() < deadline => Ok(snapshot),
            Ok(Ok(Err(error))) => Err(error.into()),
            Ok(Err(_)) => {
                Err(storage_observation_failure("storage observer closed".to_owned()).into())
            }
            _ => Err(StorageObservationError::Deadline),
        }
    }

    /// Returns a local health snapshot without exposing mutable state.
    pub fn health(&self) -> Result<GroundworkHealth, PipelineError> {
        let state = self
            .health
            .lock()
            .map_err(|_| PipelineError::HealthPoisoned)?;
        Ok(GroundworkHealth {
            schema_version: "eew.groundwork.health/1",
            release_stage: crate::RELEASE_STAGE_ID,
            status: state.status,
            queue_capacity: self.capacity,
            accepted_records: state.accepted,
            captured_records: state.captured,
            failed_records: state.failed,
            last_error_category: state.last_error_category.clone(),
            warning_capability: false,
            qualification: "local software groundwork only; not scientific or operational qualification",
        })
    }
}

/// Owner of the worker lifetime and graceful-shutdown protocol.
pub struct GroundworkPipeline {
    client: PipelineClient,
    worker: oneshot::Receiver<Result<(), PipelineError>>,
}

impl GroundworkPipeline {
    /// Starts one bounded capture writer on its own OS thread. A stalled write
    /// retains its storage handle and never holds Tokio runtime destruction.
    pub fn start(
        storage: Arc<dyn CaptureStorage>,
        capacity: usize,
        max_payload_bytes: usize,
    ) -> Result<Self, PipelineError> {
        if capacity == 0 {
            return Err(PipelineError::InvalidCapacity { capacity });
        }
        if capacity > MAX_CHANNEL_CAPACITY {
            return Err(PipelineError::CapacityExceedsLimit {
                capacity,
                maximum: MAX_CHANNEL_CAPACITY,
            });
        }
        if max_payload_bytes == 0 {
            return Err(PipelineError::InvalidPayloadLimit);
        }
        if max_payload_bytes > MAX_CAPTURE_PAYLOAD_BYTES {
            return Err(PipelineError::PayloadLimitExceedsFormat {
                configured: max_payload_bytes,
                maximum: MAX_CAPTURE_PAYLOAD_BYTES,
            });
        }
        let queued_payload_bytes = capacity.checked_mul(max_payload_bytes).ok_or(
            PipelineError::QueuePayloadCapacityOverflow {
                capacity,
                max_payload_bytes,
            },
        )?;
        if queued_payload_bytes > MAX_QUEUED_PAYLOAD_BYTES {
            return Err(PipelineError::QueuePayloadBudgetExceeded {
                capacity,
                max_payload_bytes,
                queued_payload_bytes,
                maximum: MAX_QUEUED_PAYLOAD_BYTES,
            });
        }
        let (sender, receiver) = mpsc::channel(capacity);
        let health = Arc::new(Mutex::new(HealthState {
            status: HealthStatus::Healthy,
            accepted: 0,
            captured: 0,
            failed: 0,
            last_error_category: None,
        }));
        let client = PipelineClient {
            sender: Arc::new(Mutex::new(Some(sender))),
            capacity,
            max_payload_bytes,
            health: health.clone(),
        };
        let (finished, worker) = oneshot::channel();
        let writer = std::thread::Builder::new()
            .name("eew-raw-capture".to_owned())
            .spawn(move || {
                // run_worker drops its storage authority before completion.
                let result = run_worker(receiver, CaptureWriter::new(storage), health);
                finished.send(result).unwrap_or(());
            })
            .map_err(PipelineError::WorkerStart)?;
        drop(writer);
        Ok(Self { client, worker })
    }

    /// Returns a cloneable submission and health handle.
    #[must_use]
    pub fn client(&self) -> PipelineClient {
        self.client.clone()
    }

    /// Seals all client handles before the first await. The worker drains every
    /// accepted record even when the caller's shutdown deadline later expires.
    pub async fn shutdown(self) -> Result<GroundworkHealth, PipelineError> {
        self.client
            .sender
            .lock()
            .map_err(|_| PipelineError::SubmissionPoisoned)?
            .take();
        self.worker
            .await
            .map_err(|error| PipelineError::WorkerJoin {
                message: error.to_string(),
            })??;
        self.client.health()
    }
}

fn run_worker(
    mut receiver: mpsc::Receiver<StorageWork>,
    writer: CaptureWriter,
    health: Arc<Mutex<HealthState>>,
) -> Result<(), PipelineError> {
    while let Some(work) = receiver.blocking_recv() {
        let CaptureWork { record, response } = match work {
            StorageWork::Capture(work) => work,
            StorageWork::Observe { monitor, response } => {
                if !response.is_closed() {
                    response.send(monitor.snapshot()).unwrap_or(());
                }
                continue;
            }
        };
        let identity = record.metadata().identity();
        let result = writer.capture(&record).map_err(PipelineError::from);
        {
            let mut state = health.lock().map_err(|_| PipelineError::HealthPoisoned)?;
            match &result {
                Ok(_) => state.captured = state.captured.saturating_add(1),
                Err(error) => {
                    state.failed = state.failed.saturating_add(1);
                    state.status = HealthStatus::Degraded;
                    state.last_error_category = Some(error.category().as_str().to_owned());
                }
            }
        }
        if let Err(error) = &result {
            tracing::error!(
                component = "groundwork_pipeline",
                provider = identity.provider().as_str(),
                endpoint = identity.endpoint().as_str(),
                session = identity.session().as_str(),
                source_identifier = identity.source().original(),
                sequence = identity.sequence().get(),
                error_category = error.category().as_str(),
                error = %error,
                "capture work failed"
            );
        }
        if response.send(result).is_err() {
            tracing::warn!(
                component = "groundwork_pipeline",
                provider = identity.provider().as_str(),
                endpoint = identity.endpoint().as_str(),
                session = identity.session().as_str(),
                source_identifier = identity.source().original(),
                sequence = identity.sequence().get(),
                error_category = "response_channel_closed",
                "capture result receiver closed"
            );
        }
    }
    let mut state = health.lock().map_err(|_| PipelineError::HealthPoisoned)?;
    state.status = if state.failed == 0 {
        HealthStatus::Healthy
    } else {
        HealthStatus::Degraded
    };
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::{
        sync::{Arc, Mutex as StdMutex, mpsc},
        time::Duration,
    };

    use tempfile::TempDir;

    use eew_capture::{CaptureError, CaptureStorage, FilesystemCaptureStorage};
    use eew_domain::{
        EndpointId, EvidenceClass, MonotonicTimestamp, ProviderId, RawRecordMetadata,
        RawTransportRecord, RecordIdentity, RecordSequence, ServerReceiptTimestamp, SourceIdentity,
        TransportSessionId, UtcTimestamp,
    };

    use crate::RELEASE_STAGE_ID;

    use super::{GroundworkPipeline, PipelineError};

    pub(crate) struct BlockingStorage {
        inner: FilesystemCaptureStorage,
        first_write_gate: StdMutex<Option<mpsc::Receiver<()>>>,
        entered: tokio::sync::Notify,
    }

    impl BlockingStorage {
        pub(crate) async fn wait_for_first_write(&self) {
            self.entered.notified().await;
        }

        // Dropping the sender releases the writer, including on test failure.
        pub(crate) fn new(inner: FilesystemCaptureStorage) -> (Arc<Self>, mpsc::Sender<()>) {
            let (release, gate) = mpsc::channel();
            let storage = Self {
                inner,
                first_write_gate: StdMutex::new(Some(gate)),
                entered: tokio::sync::Notify::new(),
            };
            (Arc::new(storage), release)
        }
    }

    impl CaptureStorage for BlockingStorage {
        fn write_immutable(&self, file_name: &str, bytes: &[u8]) -> Result<(), CaptureError> {
            let gate = self
                .first_write_gate
                .lock()
                .map_err(|_| test_storage_lock_error())?
                .take();
            if let Some(gate) = gate {
                self.entered.notify_one();
                gate.recv().unwrap_or(());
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

    fn test_storage_lock_error() -> CaptureError {
        CaptureError::StorageFailure {
            operation: "test_lock",
            message: "blocking storage test lock is poisoned".to_owned(),
        }
    }

    fn record(sequence: u64) -> Result<RawTransportRecord, Box<dyn std::error::Error>> {
        let identity = RecordIdentity::new(
            ProviderId::new("fixture-provider")?,
            EndpointId::new("fixture://local")?,
            TransportSessionId::new("fixture-session")?,
            SourceIdentity::new("FDSN:XX_TEST_00_BHZ", "FDSN:XX_TEST_00_BHZ")?,
            RecordSequence::new(sequence)?,
        );
        Ok(RawTransportRecord::new(
            RawRecordMetadata::new(
                identity,
                ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
                    1_800_000_000_000_000_000,
                )?),
                MonotonicTimestamp::from_nanos(sequence),
                EvidenceClass::SyntheticFaultInjection,
            ),
            vec![1, 2, 3],
        )?)
    }

    #[tokio::test]
    async fn accepted_work_finishes_before_clean_shutdown() -> Result<(), Box<dyn std::error::Error>>
    {
        let directory = TempDir::new()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let pipeline = GroundworkPipeline::start(storage, 2, 1024)?;
        let client = pipeline.client();
        let receipt = client.submit(record(1)?).await?;
        let health = pipeline.shutdown().await?;
        assert_eq!(health.release_stage, RELEASE_STAGE_ID);
        assert_eq!(health.accepted_records, 1);
        assert_eq!(health.captured_records, 1);
        assert!(!receipt.chunk_id.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn submission_after_shutdown_detects_channel_closure()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDir::new()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let pipeline = GroundworkPipeline::start(storage, 1, 1024)?;
        let client = pipeline.client();
        pipeline.shutdown().await?;
        let error = client
            .submit(record(1)?)
            .await
            .expect_err("closed channel must fail explicitly");
        assert!(matches!(error, PipelineError::ChannelClosed));
        Ok(())
    }

    #[tokio::test]
    async fn invalid_queue_capacity_returns_a_typed_error() -> Result<(), Box<dyn std::error::Error>>
    {
        let directory = TempDir::new()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let error = GroundworkPipeline::start(storage, 0, 1024)
            .err()
            .ok_or("zero-capacity pipeline unexpectedly started")?;
        assert!(matches!(
            error,
            PipelineError::InvalidCapacity { capacity: 0 }
        ));
        Ok(())
    }

    #[tokio::test]
    async fn direct_start_enforces_queue_payload_admission_boundary()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDir::new()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
        let pipeline = GroundworkPipeline::start(storage.clone(), 16, 16 * 1024 * 1024)?;
        pipeline.shutdown().await?;

        let error = GroundworkPipeline::start(storage, 17, 16 * 1024 * 1024)
            .err()
            .ok_or("over-budget pipeline unexpectedly started")?;
        assert!(matches!(
            error,
            PipelineError::QueuePayloadBudgetExceeded {
                queued_payload_bytes: 285_212_672,
                maximum: 268_435_456,
                ..
            }
        ));
        Ok(())
    }

    #[test]
    fn timed_out_capture_writer_does_not_hold_runtime_shutdown()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::{InputPersistence, PreparedRawInput};
        use std::thread;

        let directory = TempDir::new()?;
        let (storage, release) =
            BlockingStorage::new(FilesystemCaptureStorage::new(directory.path())?);
        let worker_storage = storage.clone();
        let input = PreparedRawInput::new(Arc::new(record(1)?))?;
        let second_input = PreparedRawInput::new(Arc::new(record(2)?))?;
        let (draining, observed) = mpsc::channel();
        let (closed, returned) = mpsc::channel();
        let owner = thread::spawn(move || -> Result<(), String> {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|error| error.to_string())?;
            runtime.block_on(async {
                let entered = worker_storage.entered.notified();
                let lane = GroundworkPipeline::start(worker_storage.clone(), 1, 1024)
                    .map_err(|error| error.to_string())?;
                let client = lane.client();
                let mut attempt = client.offer_prepared(&input);
                tokio::time::timeout(Duration::from_secs(5), entered)
                    .await
                    .map_err(|error| error.to_string())?;
                let second = client.offer_prepared(&second_input);
                let unknown = matches!(
                    attempt
                        .resolve_by(tokio::time::Instant::now() + Duration::from_millis(20))
                        .await,
                    InputPersistence::OutcomeUnknown(PipelineError::AcknowledgementDeadline)
                );
                let drain_expired =
                    tokio::time::timeout(Duration::from_millis(20), lane.shutdown())
                        .await
                        .is_err();
                draining
                    .send((
                        unknown
                            && drain_expired
                            && matches!(
                                client.offer_prepared(&input).status(),
                                InputPersistence::Failed(PipelineError::ChannelClosed)
                            ),
                        second,
                    ))
                    .map_err(|error| error.to_string())
            })?;
            drop(runtime);
            closed.send(()).map_err(|error| error.to_string())
        });
        let observed = observed.recv_timeout(Duration::from_secs(6));
        let bounded = observed.is_ok() && returned.recv_timeout(Duration::from_secs(2)).is_ok();
        drop(release);
        owner.join().map_err(|_| "runtime owner panicked")??;
        let (timed_out, mut second) = observed?;
        let recovery = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        recovery.block_on(async {
            assert!(matches!(
                second
                    .resolve_by(tokio::time::Instant::now() + Duration::from_secs(5))
                    .await,
                InputPersistence::Committed(_)
            ));
        });
        assert!(timed_out, "the blocked write and drain must report unknown");
        assert!(
            bounded,
            "runtime shutdown waited for a timed-out raw capture writer"
        );
        Ok(())
    }

    #[tokio::test]
    async fn prepared_capture_timeout_stays_unknown_after_late_write_and_refusal_stays_failed()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::{InputPersistence, PreparedRawInput};
        use eew_capture::verify_manifest_file;
        use tokio::time::Instant;

        let directory = TempDir::new()?;
        let (storage, release) =
            BlockingStorage::new(FilesystemCaptureStorage::new(directory.path())?);
        let pipeline = GroundworkPipeline::start(storage.clone(), 1, 1024)?;
        let client = pipeline.client();
        let prepared = PreparedRawInput::new(Arc::new(record(1)?))?;
        let entered = storage.entered.notified();
        let mut first = client.offer_prepared(&prepared);
        let entered = tokio::time::timeout(Duration::from_secs(5), entered).await;
        let second_input = PreparedRawInput::new(Arc::new(record(2)?))?;
        let mut second = client.offer_prepared(&second_input);
        let third = client.offer_prepared(&PreparedRawInput::new(Arc::new(record(3)?))?);
        first.resolve_by(Instant::now()).await;
        drop(release);
        entered?;
        assert!(matches!(
            first.status(),
            InputPersistence::OutcomeUnknown(PipelineError::AcknowledgementDeadline)
        ));
        assert!(matches!(
            third.status(),
            InputPersistence::Failed(PipelineError::Backpressure { .. })
        ));
        assert!(matches!(
            second
                .resolve_by(Instant::now() + Duration::from_secs(5))
                .await,
            InputPersistence::Committed(_)
        ));
        let mut duplicate = client.offer_prepared(&prepared);
        assert!(matches!(
            duplicate
                .resolve_by(Instant::now() + Duration::from_secs(5))
                .await,
            InputPersistence::OutcomeUnknown(PipelineError::Capture(_))
        ));
        let health = pipeline.shutdown().await?;
        assert_eq!(health.accepted_records, 3);
        assert_eq!(health.captured_records, 2);
        let verified = verify_manifest_file(storage.as_ref(), prepared.plan().manifest_file())?;
        assert!(first.plan().matches_receipt(verified.receipt()));
        assert!(matches!(
            first.resolve_by(Instant::now()).await,
            InputPersistence::OutcomeUnknown(_)
        ));
        Ok(())
    }

    #[tokio::test]
    async fn saturated_queue_returns_explicit_backpressure_without_waiting()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDir::new()?;
        let (storage, release) =
            BlockingStorage::new(FilesystemCaptureStorage::new(directory.path())?);
        let entered = storage.entered.notified();
        let pipeline = GroundworkPipeline::start(storage.clone(), 1, 1024)?;
        let client = pipeline.client();

        let first_client = client.clone();
        let first_record = record(1)?;
        let first = tokio::spawn(async move { first_client.submit(first_record).await });
        tokio::time::timeout(Duration::from_secs(2), entered).await?;

        let second_client = client.clone();
        let second_record = record(2)?;
        let second = tokio::spawn(async move { second_client.submit(second_record).await });
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if client.health()?.accepted_records == 2 {
                    return Ok::<(), PipelineError>(());
                }
                tokio::task::yield_now().await;
            }
        })
        .await??;

        let error = client
            .submit(record(3)?)
            .await
            .expect_err("a full queue must reject immediately");
        assert!(matches!(error, PipelineError::Backpressure { capacity: 1 }));

        drop(release);
        let _first_receipt = first.await??;
        let _second_receipt = second.await??;
        let health = pipeline.shutdown().await?;
        assert_eq!(health.accepted_records, 2);
        assert_eq!(health.captured_records, 2);
        Ok(())
    }
}
