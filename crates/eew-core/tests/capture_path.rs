use std::{
    future::{Future, poll_fn},
    path::PathBuf,
    sync::{Arc, Condvar, Mutex, mpsc},
    task::Poll,
};

use eew_capture::{
    CaptureError, CaptureStorage, FilesystemCaptureStorage, verify_capture_directory,
};
use eew_core::{
    AppConfig, ConfigValidationContext, GroundworkPipeline, ManualClock, PipelineError,
    ValidatedConfig, run_fixture_capture,
};
use eew_domain::{
    EndpointId, EvidenceClass, MonotonicTimestamp, ProviderId, RawRecordMetadata,
    RawTransportRecord, RecordIdentity, RecordSequence, ServerReceiptTimestamp, SourceIdentity,
    TransportSessionId, UtcTimestamp,
};
use tempfile::TempDir;

const PAYLOAD: &[u8] = b"synthetic\0capture\xfffixture";

fn validated_config(directory: &TempDir) -> Result<ValidatedConfig, Box<dyn std::error::Error>> {
    let path = directory.path().to_string_lossy().replace('\\', "/");
    let raw: AppConfig = toml::from_str(&format!(
        r#"
            schema_version = 1
            [runtime]
            channel_capacity = 2
            [capture]
            max_payload_bytes = 1024
            [capture.data_directory]
            kind = "absolute"
            path = "{path}"
            [provider]
            enabled = false
        "#
    ))?;
    Ok(ValidatedConfig::validate(
        raw,
        &ConfigValidationContext::new(None, PathBuf::from("unused")),
    )?)
}

fn clock() -> Result<ManualClock, eew_domain::DomainError> {
    Ok(ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000)?),
        MonotonicTimestamp::from_nanos(123_456_789),
    ))
}

fn record(sequence: u64) -> Result<RawTransportRecord, Box<dyn std::error::Error>> {
    let identity = RecordIdentity::new(
        ProviderId::new("integration-fixture-provider")?,
        EndpointId::new("fixture://integration/transport")?,
        TransportSessionId::new("integration-session")?,
        SourceIdentity::new("FDSN:XX_TEST_00_BHZ", "FDSN:XX_TEST_00_BHZ")?,
        RecordSequence::new(sequence)?,
    );
    Ok(RawTransportRecord::new(
        RawRecordMetadata::new(
            identity,
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000)?),
            MonotonicTimestamp::from_nanos(sequence),
            EvidenceClass::SyntheticFaultInjection,
        ),
        PAYLOAD.to_vec(),
    )?)
}

#[tokio::test]
async fn fixture_to_manifest_to_readback_is_exact() -> Result<(), Box<dyn std::error::Error>> {
    let directory = TempDir::new()?;
    let result = run_fixture_capture(&validated_config(&directory)?, &clock()?, PAYLOAD).await?;
    assert!(result.payload_bytes_equal);
    let storage = FilesystemCaptureStorage::new(directory.path())?;
    let verified = verify_capture_directory(&storage)?;
    assert_eq!(verified.len(), 1);
    assert_eq!(verified[0].record().payload(), PAYLOAD);
    assert_eq!(verified[0].receipt(), &result.capture);
    Ok(())
}

#[tokio::test]
async fn corrupted_chunk_and_manifest_fail_explicitly() -> Result<(), Box<dyn std::error::Error>> {
    let chunk_directory = TempDir::new()?;
    let chunk_result =
        run_fixture_capture(&validated_config(&chunk_directory)?, &clock()?, PAYLOAD).await?;
    let chunk_path = chunk_directory
        .path()
        .join(&chunk_result.capture.chunk_file);
    let mut chunk_bytes = std::fs::read(&chunk_path)?;
    if let Some(last) = chunk_bytes.last_mut() {
        *last ^= 0xff;
    }
    std::fs::write(&chunk_path, chunk_bytes)?;
    let chunk_storage = FilesystemCaptureStorage::new(chunk_directory.path())?;
    let chunk_error =
        verify_capture_directory(&chunk_storage).expect_err("corrupt chunk must fail");
    assert_eq!(chunk_error.category().as_str(), "integrity");

    let manifest_directory = TempDir::new()?;
    let manifest_result =
        run_fixture_capture(&validated_config(&manifest_directory)?, &clock()?, PAYLOAD).await?;
    let manifest_path = manifest_directory
        .path()
        .join(&manifest_result.capture.manifest_file);
    std::fs::write(&manifest_path, b"{not-json")?;
    let manifest_storage = FilesystemCaptureStorage::new(manifest_directory.path())?;
    let manifest_error =
        verify_capture_directory(&manifest_storage).expect_err("corrupt manifest must fail");
    assert_eq!(manifest_error.category().as_str(), "integrity");
    Ok(())
}

struct BlockingStorage {
    inner: FilesystemCaptureStorage,
    started: Mutex<Option<mpsc::SyncSender<()>>>,
    release: (Mutex<bool>, Condvar),
}

impl BlockingStorage {
    fn new(inner: FilesystemCaptureStorage, started: mpsc::SyncSender<()>) -> Self {
        Self {
            inner,
            started: Mutex::new(Some(started)),
            release: (Mutex::new(false), Condvar::new()),
        }
    }

    fn release(&self) -> Result<(), CaptureError> {
        let (lock, condition) = &self.release;
        let mut released = lock.lock().map_err(|_| CaptureError::StorageFailure {
            operation: "integration_release_lock",
            message: "release lock poisoned".to_owned(),
        })?;
        *released = true;
        condition.notify_all();
        Ok(())
    }
}

impl CaptureStorage for BlockingStorage {
    fn write_immutable(&self, file_name: &str, bytes: &[u8]) -> Result<(), CaptureError> {
        let signal = self
            .started
            .lock()
            .map_err(|_| CaptureError::StorageFailure {
                operation: "integration_started_lock",
                message: "started lock poisoned".to_owned(),
            })?
            .take();
        if let Some(signal) = signal {
            signal.send(()).map_err(|_| CaptureError::StorageFailure {
                operation: "integration_started_signal",
                message: "test receiver closed".to_owned(),
            })?;
            let (lock, condition) = &self.release;
            let released = lock.lock().map_err(|_| CaptureError::StorageFailure {
                operation: "integration_release_lock",
                message: "release lock poisoned".to_owned(),
            })?;
            let _released = condition
                .wait_while(released, |released| !*released)
                .map_err(|_| CaptureError::StorageFailure {
                    operation: "integration_release_wait",
                    message: "release lock poisoned during wait".to_owned(),
                })?;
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_drains_work_in_flight_without_wall_clock_sleep()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = TempDir::new()?;
    let inner = FilesystemCaptureStorage::new(directory.path())?;
    let (started_sender, started_receiver) = mpsc::sync_channel(1);
    let storage = Arc::new(BlockingStorage::new(inner, started_sender));
    let pipeline = GroundworkPipeline::start(storage.clone(), 2, 1024)?;
    let client = pipeline.client();
    let first_record = record(1)?;
    let submission = tokio::spawn(async move { client.submit(first_record).await });

    started_receiver.recv()?;
    let shutdown = tokio::spawn(async move { pipeline.shutdown().await });
    tokio::task::yield_now().await;
    storage.release()?;

    let receipt = submission.await??;
    let health = shutdown.await??;
    assert!(!receipt.chunk_id.is_empty());
    assert_eq!(health.accepted_records, 1);
    assert_eq!(health.captured_records, 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn full_bounded_channel_rejects_without_silent_wait_or_drop()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = TempDir::new()?;
    let inner = FilesystemCaptureStorage::new(directory.path())?;
    let (started_sender, started_receiver) = mpsc::sync_channel(1);
    let storage = Arc::new(BlockingStorage::new(inner, started_sender));
    let pipeline = GroundworkPipeline::start(storage.clone(), 1, 1024)?;
    let first_client = pipeline.client();
    let first_record = record(1)?;
    let first = tokio::spawn(async move { first_client.submit(first_record).await });
    started_receiver.recv()?;

    let second_client = pipeline.client();
    let second_record = record(2)?;
    let mut second = Box::pin(second_client.submit(second_record));
    let second_is_pending =
        poll_fn(|context| Poll::Ready(matches!(second.as_mut().poll(context), Poll::Pending)))
            .await;
    assert!(
        second_is_pending,
        "second record should occupy the bounded queue"
    );
    let error = pipeline
        .client()
        .submit(record(3)?)
        .await
        .expect_err("third record must encounter explicit backpressure");
    assert!(matches!(error, PipelineError::Backpressure { capacity: 1 }));

    storage.release()?;
    let _first_receipt = first.await??;
    let _second_receipt = second.await?;
    let health = pipeline.shutdown().await?;
    assert_eq!(health.accepted_records, 2);
    assert_eq!(health.captured_records, 2);
    Ok(())
}
