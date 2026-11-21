use std::{error::Error, fs, path::Path, sync::Arc};

use eew_capture::{
    CaptureError, CaptureStorageMonitor, CaptureStorageSnapshot, FilesystemCaptureStorage,
    verify_capture_directory,
};
use eew_core::{
    ConfigValidationContext, GroundworkPipeline, SeedLinkCaptureTermination, SystemClock,
    ValidatedConfig, run_development_capture, run_development_seedlink_capture,
};
use miniseed_rs::{EncodingFormat, MseedRecord, NanoTime, Samples, encode};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::watch,
};

const EXAMPLE: &str = include_str!("../../../config/development_capture.example.toml");

fn config(parent: &Path, port: u16, records: u64) -> Result<ValidatedConfig, Box<dyn Error>> {
    let source = EXAMPLE
        .replace("enabled = false\nid", "enabled = true\nid")
        .replace("provider.invalid", "127.0.0.1")
        .replace("port = 18000", &format!("port = {port}"))
        .replace(
            "protocol = \"v3\"",
            "protocol = \"v4\"\nuser_agent = \"experimental-eew-test/0.1\"",
        )
        .replace("00HHZ.D", "00_HHZ.D")
        .replace("experimental-eew/development-run", "run")
        .replace("max_records = 8", &format!("max_records = {records}"))
        .replace("reconnect_initial_ms = 1000", "reconnect_initial_ms = 1")
        .replace("reconnect_maximum_ms = 2000", "reconnect_maximum_ms = 2");
    Ok(ValidatedConfig::from_toml_bytes(
        source.as_bytes(),
        &ConfigValidationContext::new(None, parent.to_path_buf()),
    )?)
}

fn payload(station: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    payload_channel(station, "HHZ")
}

fn payload_channel(station: &str, channel: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    Ok(encode(
        &MseedRecord::new_v3()
            .with_nslc("FR", station, "00", channel)
            .with_start_time(NanoTime {
                year: 2026,
                day: 226,
                hour: 1,
                minute: 2,
                second: 3,
                nanosecond: 0,
            })
            .with_sample_rate(100.0)
            .with_encoding(EncodingFormat::Int32)
            .with_samples(Samples::Int(vec![1, -2, 3, -4])),
    )?)
}

fn frame(sequence: u64, payload: &[u8]) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut bytes = b"SE3D".to_vec();
    bytes.extend_from_slice(&u32::try_from(payload.len())?.to_le_bytes());
    bytes.extend_from_slice(&sequence.to_le_bytes());
    bytes.push(7);
    bytes.extend_from_slice(b"FR_ABJF");
    bytes.extend_from_slice(payload);
    Ok(bytes)
}

async fn negotiate(stream: &mut TcpStream, data: &str) -> std::io::Result<()> {
    for expected in [
        "HELLO",
        "SLPROTO 4.0",
        "USERAGENT experimental-eew-test/0.1",
        "STATION FR_ABJF",
        "SELECT 00_HHZ.D",
        data,
        "END",
    ] {
        let mut line = Vec::new();
        while !line.ends_with(b"\r\n") {
            line.push(stream.read_u8().await?);
            assert!(line.len() <= 1024);
        }
        assert_eq!(&line[..line.len() - 2], expected.as_bytes());
        if expected == "HELLO" {
            stream
                .write_all(b"SeedLink v4.0 SLPROTO:4.0\r\nLocal authored development test\r\n")
                .await?;
        } else if expected != "END" {
            stream.write_all(b"OK\r\n").await?;
        }
    }
    Ok(())
}

#[test]
fn development_configuration_is_explicit_bounded_and_schema_isolated() -> Result<(), Box<dyn Error>>
{
    let parent = TempDir::new()?;
    let context = ConfigValidationContext::new(None, parent.path().to_path_buf());
    let disabled = ValidatedConfig::from_toml_bytes(EXAMPLE.as_bytes(), &context)?;
    assert!(!disabled.provider_execution_ready());
    assert!(disabled.development_capture().is_some());
    for invalid in [
        EXAMPLE.replace("schema_version = 4", "schema_version = 3"),
        EXAMPLE.replace("schema_version = 4", "schema_version = 2"),
        EXAMPLE.replace(
            "max_duration_millis = 60000",
            "max_duration_millis = 300001",
        ),
        EXAMPLE.replace("retention_days = 7", "retention_days = 0"),
        EXAMPLE.replace("example-only-not-provider-permission", ""),
        EXAMPLE.replace("max_records = 8", "max_records = 4097"),
    ] {
        assert!(ValidatedConfig::from_toml_bytes(invalid.as_bytes(), &context).is_err());
    }
    let enabled = config(parent.path(), 18000, 3)?;
    assert!(enabled.provider_execution_ready());
    let doctor = eew_core::run_doctor(Ok(&enabled));
    assert!(
        doctor
            .checks
            .iter()
            .any(|check| check.name == "development_run_directory"
                && check.status == eew_core::CheckStatus::Pass)
    );
    assert!(!parent.path().join("run").exists());
    assert!(enabled.reserved_multi_inflight().is_none());
    assert!(enabled.clone().with_development_record_limit(4).is_err());
    assert!(enabled.with_development_record_limit(2).is_ok());
    assert!(!parent.path().join("run").exists());
    Ok(())
}

#[tokio::test]
async fn real_socket_composition_reconnects_resumes_and_preserves_unqualified_time()
-> Result<(), Box<dyn Error>> {
    let parent = TempDir::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let config = config(parent.path(), listener.local_addr()?.port(), 3)?;
    let first = frame(1, &payload("ABJF")?)?;
    let third = frame(3, &payload("ABJF")?)?;
    let fourth = frame(4, &payload("ABJF")?)?;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        negotiate(&mut stream, "DATA").await?;
        stream.write_all(&first).await?;
        stream.shutdown().await?;
        drop(stream);
        let (mut stream, _) = listener.accept().await?;
        // The existing resume contract requests the durable cursor inclusively;
        // duplicate classification prevents recapturing the overlap.
        negotiate(&mut stream, "DATA 1").await?;
        for bytes in [&first, &third, &fourth] {
            stream.write_all(bytes).await?;
        }
        Ok::<_, std::io::Error>(())
    });
    let (_stop, receiver) = watch::channel(false);
    let result = run_development_capture(&config, &SystemClock::new(), receiver).await?;
    server.await??;
    assert_eq!(result.failure_category, None);
    assert_eq!(result.read_back_verified_records, Some(3));
    assert_eq!(result.observations.received_frames, 4);
    assert_eq!(result.observations.skipped_overlaps, 1);
    assert_eq!(result.observations.decoded_frames, 3);
    let stream_evidence = result
        .stream_admission
        .as_ref()
        .ok_or("missing stream admission")?;
    assert_eq!(stream_evidence.streams.len(), 1);
    let stream = &stream_evidence.streams[0];
    assert_eq!(stream.canonical_source, "FDSN:FR_ABJF_00_H_H_Z");
    assert_eq!(stream.configured_selector, "00_HHZ.D");
    assert_eq!(stream.admitted_waveform_frames, 3);
    assert_eq!(stream.unavailable_waveform_frames, 0);
    let last = stream
        .last_admitted
        .as_ref()
        .ok_or("missing last frame witness")?;
    assert!(last.sample_start_utc.is_some());
    assert!(result.provider_contact_attempted);
    assert!(!result.data_age_qualified && !result.complete_exposure);
    let summary = result.acquisition.as_ref().ok_or("missing acquisition")?;
    assert_eq!(
        summary.termination,
        SeedLinkCaptureTermination::RegisteredRecordLimit
    );
    assert_eq!(summary.sequence_discontinuities, 1);
    assert!(summary.latest_data_age_nanos_by_stream.is_empty());
    assert_eq!(
        summary
            .development
            .as_ref()
            .ok_or("context")?
            .clock_uncertainty_nanos,
        None
    );
    let raw = FilesystemCaptureStorage::open_existing(config.capture_directory())?;
    let records = verify_capture_directory(&raw)?;
    assert!(records.iter().any(
        |record| record.receipt().record_id == last.capture_record_id
            && record.receipt().payload_sha256 == last.payload_sha256
            && record.record().metadata().identity().session().as_str()
                == last.transport_session_id
    ));
    assert!(records.iter().all(
        |record| record.record().metadata().identity().source().canonical()
            == "SEEDLINK:FR_ABJF:00_HHZ.D"
    ));
    let before = fs::read(parent.path().join("run/result.json"))?;
    let (_stop, receiver) = watch::channel(false);
    assert!(
        run_development_capture(&config, &SystemClock::new(), receiver)
            .await
            .is_err()
    );
    assert_eq!(before, fs::read(parent.path().join("run/result.json"))?);
    Ok(())
}

#[tokio::test]
async fn malformed_payload_and_identity_disagreement_are_captured_but_not_admitted()
-> Result<(), Box<dyn Error>> {
    let parent = TempDir::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let config = config(parent.path(), listener.local_addr()?.port(), 3)?;
    let invalid = frame(1, b"invalid miniseed")?;
    let wrong_source = frame(2, &payload("OTHER")?)?;
    let wrong_channel = frame(3, &payload_channel("ABJF", "HHN")?)?;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        negotiate(&mut stream, "DATA").await?;
        stream.write_all(&invalid).await?;
        stream.write_all(&wrong_source).await?;
        stream.write_all(&wrong_channel).await?;
        Ok::<_, std::io::Error>(())
    });
    let (_stop, receiver) = watch::channel(false);
    let result = run_development_capture(&config, &SystemClock::new(), receiver).await?;
    server.await??;
    assert_eq!(result.read_back_verified_records, Some(3));
    assert_eq!(result.observations.waveform_unavailable_frames, 3);
    assert_eq!(result.observations.decoded_frames, 0);
    let stream_evidence = result
        .stream_admission
        .as_ref()
        .ok_or("missing stream admission")?;
    assert_eq!(stream_evidence.streams[0].admitted_waveform_frames, 0);
    assert_eq!(stream_evidence.streams[0].unavailable_waveform_frames, 0);
    assert!(stream_evidence.streams[0].last_admitted.is_none());
    assert_eq!(stream_evidence.undecodable_source_frames, 1);
    assert_eq!(stream_evidence.outside_configured_stream_frames, 2);
    assert_eq!(result.unresolved_complete_frames, 0);
    Ok(())
}

#[tokio::test]
async fn operator_stop_before_contact_is_recorded_without_empty_success_claim()
-> Result<(), Box<dyn Error>> {
    let parent = TempDir::new()?;
    let config = config(parent.path(), 18000, 1)?;
    let (_stop, receiver) = watch::channel(true);
    let result = run_development_capture(&config, &SystemClock::new(), receiver).await?;
    assert!(!result.provider_contact_attempted);
    assert_eq!(result.read_back_verified_records, Some(0));
    assert_eq!(
        result.acquisition.ok_or("summary")?.termination,
        SeedLinkCaptureTermination::Shutdown
    );
    Ok(())
}

struct NoSpace;
impl CaptureStorageMonitor for NoSpace {
    fn snapshot(&self) -> Result<CaptureStorageSnapshot, CaptureError> {
        Ok(CaptureStorageSnapshot::new(0, 0, 0, 0, 0))
    }
}

#[tokio::test]
async fn malformed_transport_exhausts_retries_without_claiming_complete_exposure()
-> Result<(), Box<dyn Error>> {
    let parent = TempDir::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let config = config(parent.path(), listener.local_addr()?.port(), 1)?;
    let server = tokio::spawn(async move {
        for _ in 0..3 {
            let (mut stream, _) = listener.accept().await?;
            negotiate(&mut stream, "DATA").await?;
            stream.write_all(b"BAD FRAME").await?;
        }
        Ok::<_, std::io::Error>(())
    });
    let (_stop, receiver) = watch::channel(false);
    let result = run_development_capture(&config, &SystemClock::new(), receiver).await?;
    server.await??;
    assert_eq!(result.observations.connection_attempts, 3);
    assert_eq!(result.observations.transport_failures, 3);
    assert_eq!(result.observations.received_frames, 0);
    assert_eq!(
        result.acquisition.ok_or("summary")?.termination,
        SeedLinkCaptureTermination::ReconnectLimit
    );
    assert!(!result.complete_exposure);
    Ok(())
}

#[tokio::test]
async fn repeated_overlaps_are_bounded_by_total_receive_count() -> Result<(), Box<dyn Error>> {
    let parent = TempDir::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let config = config(parent.path(), listener.local_addr()?.port(), 2)?;
    let first = frame(1, &payload("ABJF")?)?;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        negotiate(&mut stream, "DATA").await?;
        for _ in 0..8 {
            stream.write_all(&first).await?;
        }
        Ok::<_, std::io::Error>(())
    });
    let (_stop, receiver) = watch::channel(false);
    let result = run_development_capture(&config, &SystemClock::new(), receiver).await?;
    server.await??;
    assert_eq!(result.observations.received_frames, 8);
    assert_eq!(result.observations.captured_frames, 1);
    assert_eq!(result.observations.skipped_overlaps, 7);
    assert_eq!(
        result.acquisition.ok_or("summary")?.termination,
        SeedLinkCaptureTermination::IngressLimit
    );
    Ok(())
}

struct ReceiptFailureClock {
    system: SystemClock,
    calls: std::sync::atomic::AtomicUsize,
}
impl eew_core::Clock for ReceiptFailureClock {
    fn now(&self) -> Result<eew_core::ClockReading, eew_core::ClockError> {
        if self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 2 {
            return Err(eew_core::ClockError::Overflow);
        }
        self.system.now()
    }
}

#[tokio::test]
async fn receipt_clock_failure_retains_the_received_but_unresolved_count()
-> Result<(), Box<dyn Error>> {
    let parent = TempDir::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let config = config(parent.path(), listener.local_addr()?.port(), 1)?;
    let first = frame(1, &payload("ABJF")?)?;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        negotiate(&mut stream, "DATA").await?;
        stream.write_all(&first).await?;
        Ok::<_, std::io::Error>(())
    });
    let clock = ReceiptFailureClock {
        system: SystemClock::new(),
        calls: std::sync::atomic::AtomicUsize::new(0),
    };
    let (_stop, receiver) = watch::channel(false);
    let result = run_development_capture(&config, &clock, receiver).await?;
    server.await??;
    assert_eq!(result.status, "failed");
    assert_eq!(result.unresolved_complete_frames, 1);
    assert_eq!(result.observations.received_frames, 1);
    assert_eq!(result.read_back_verified_records, Some(0));
    assert!(result.acquisition.is_none());
    Ok(())
}

#[tokio::test]
async fn storage_pressure_refuses_development_contact_before_connecting()
-> Result<(), Box<dyn Error>> {
    let parent = TempDir::new()?;
    let config = config(parent.path(), 18000, 1)?;
    let storage = Arc::new(FilesystemCaptureStorage::new(
        parent.path().join("test-raw"),
    )?);
    let pipeline = GroundworkPipeline::start(storage, 1, 4096)?;
    let (_stop, receiver) = watch::channel(false);
    let mut contacts = 0;
    let result = run_development_seedlink_capture(
        &config,
        &pipeline.client(),
        &SystemClock::new(),
        Arc::new(NoSpace),
        receiver,
        |event| {
            if matches!(
                event,
                eew_core::SeedLinkCaptureEvent::ConnectionAttempted { .. }
            ) {
                contacts += 1;
            }
        },
    )
    .await;
    assert!(result.is_err());
    assert_eq!(contacts, 0);
    pipeline.shutdown().await?;
    Ok(())
}
