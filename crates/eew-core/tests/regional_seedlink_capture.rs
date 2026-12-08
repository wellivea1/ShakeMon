//! Production connector/capture coverage using only an authored loopback peer.
//! Provider execution remains the development mode; no synthetic network bypass.

use std::{error::Error, path::Path, sync::Arc};

use eew_capture::{FilesystemCaptureStorage, verify_capture_directory};
use eew_core::{
    ConfigValidationContext, DevelopmentSeedLinkFormat, GroundworkPipeline, ManualClock,
    SeedLinkCaptureEvent, SeedLinkCaptureTermination, SeedLinkCarryover, ValidatedConfig,
    ValidatedSeedLinkProvider, WaveformObservation, run_development_regional_seedlink_capture,
    run_development_regional_seedlink_capture_buffered,
    run_development_regional_seedlink_capture_buffered_with_carryover,
};
use eew_domain::{MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp};
use miniseed_rs::{EncodingFormat, MseedRecord, NanoTime, Samples, encode};
use sha2::Digest;
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::watch,
};

const STATIONS: [&str; 6] = ["REG01", "REG02", "REG03", "REG04", "REG05", "REG06"];

fn config(
    root: &Path,
    station: &str,
    port: u16,
    enabled: bool,
) -> Result<ValidatedConfig, Box<dyn Error>> {
    config_with_run_duration(root, station, port, enabled, 5_000)
}

fn config_with_run_duration(
    root: &Path,
    station: &str,
    port: u16,
    enabled: bool,
    duration_millis: u64,
) -> Result<ValidatedConfig, Box<dyn Error>> {
    let text = include_str!("../../../config/development_capture.example.toml")
        .replacen(
            "enabled = false",
            if enabled {
                "enabled = true"
            } else {
                "enabled = false"
            },
            1,
        )
        .replace(
            "protocol = \"v3\"",
            "protocol = \"v4\"\nuser_agent = \"authored-regional/1\"",
        )
        .replace("host = \"provider.invalid\"", "host = \"127.0.0.1\"")
        .replace("port = 18000", &format!("port = {port}"))
        .replace("network = \"FR\"", "network = \"XF\"")
        .replace("station = \"ABJF\"", &format!("station = \"{station}\""))
        .replace("selectors = [\"00HHZ.D\"]", "selectors = [\"00_HHZ.D\"]")
        .replace("max_records = 8", "max_records = 13")
        .replace("max_file_count = 16", "max_file_count = 32")
        .replace(
            "max_duration_millis = 60000",
            &format!("max_duration_millis = {duration_millis}"),
        )
        .replace("reconnect_initial_ms = 1000", "reconnect_initial_ms = 10")
        .replace("reconnect_maximum_ms = 2000", "reconnect_maximum_ms = 20");
    Ok(ValidatedConfig::from_toml_bytes(
        text.as_bytes(),
        &ConfigValidationContext::new(None, root.join(station)),
    )?)
}
fn frame(station: &str, wire_station: &str, sequence: u64) -> Result<Vec<u8>, Box<dyn Error>> {
    frame_with_change(station, wire_station, sequence, 0)
}

fn frame_with_change(
    station: &str,
    wire_station: &str,
    sequence: u64,
    change: i32,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let payload = encode(
        &MseedRecord::new_v3()
            .with_nslc("XF", station, "00", "HHZ")
            .with_start_time(NanoTime {
                year: 2017,
                day: 10,
                hour: 0,
                minute: 0,
                second: 0,
                nanosecond: 0,
            })
            .with_sample_rate(100.0)
            .with_encoding(EncodingFormat::Int32)
            .with_samples(Samples::Int(vec![1 + change, 2, 3, 4])),
    )?;
    let mut raw = b"SE3D".to_vec();
    raw.extend_from_slice(&u32::try_from(payload.len())?.to_le_bytes());
    raw.extend_from_slice(&sequence.to_le_bytes());
    raw.push(u8::try_from(wire_station.len())?);
    raw.extend_from_slice(wire_station.as_bytes());
    raw.extend_from_slice(&payload);
    Ok(raw)
}
async fn line(stream: &mut TcpStream) -> Result<String, Box<dyn Error + Send + Sync>> {
    let mut bytes = Vec::new();
    loop {
        let byte = stream.read_u8().await?;
        if byte == b'\n' {
            break;
        }
        bytes.push(byte);
        if bytes.len() > 512 {
            return Err("command bound".into());
        }
    }
    Ok(String::from_utf8(bytes)?.trim_end_matches('\r').to_owned())
}
async fn negotiate(stream: &mut TcpStream) -> Result<Vec<String>, Box<dyn Error + Send + Sync>> {
    let hello = line(stream).await?;
    if hello != "HELLO" {
        return Err("not HELLO".into());
    }
    stream
        .write_all(
            b"SeedLink v4.0 (Authored/1.0) :: SLPROTO:4.0\r\nAuthored loopback regional peer\r\n",
        )
        .await?;
    let mut commands = vec![hello];
    loop {
        let command = line(stream).await?;
        let end = command == "END";
        commands.push(command);
        if end {
            break;
        }
        stream.write_all(b"OK\r\n").await?;
    }
    Ok(commands)
}

async fn capture_fixture(
    buffered: bool,
    configs: &[ValidatedConfig],
    pipeline: &GroundworkPipeline,
    clock: &ManualClock,
    storage: Arc<FilesystemCaptureStorage>,
    shutdown: watch::Receiver<bool>,
    observe: impl FnMut(&SeedLinkCaptureEvent),
) -> Result<eew_core::SeedLinkCaptureSummary, eew_core::AcquisitionError> {
    let client = pipeline.client();
    if buffered {
        eew_core::run_development_regional_seedlink_capture_with_shadow(
            configs,
            DevelopmentSeedLinkFormat::MiniSeed3,
            &client,
            clock,
            storage,
            shutdown,
            observe,
            |_, _, _, _| {},
        )
        .await
    } else {
        run_development_regional_seedlink_capture(
            configs,
            DevelopmentSeedLinkFormat::MiniSeed3,
            &client,
            clock,
            storage,
            shutdown,
            observe,
        )
        .await
    }
}

#[tokio::test]
async fn buffered_ingress_preserves_multiplexed_reconnect_and_unrouted_input()
-> Result<(), Box<dyn Error>> {
    check_multiplexed_reconnect(true).await
}

#[tokio::test]
async fn buffered_ingress_preserves_conflicting_overlaps_and_the_durable_cursor()
-> Result<(), Box<dyn Error>> {
    check_changed_overlap(true).await?;
    check_identity_collision(true).await
}

#[tokio::test]
async fn production_multiplex_capture_routes_six_stations_and_resumes_each_durable_cursor()
-> Result<(), Box<dyn Error>> {
    check_multiplexed_reconnect(false).await
}

async fn check_multiplexed_reconnect(buffered: bool) -> Result<(), Box<dyn Error>> {
    // Budget both sessions and 13 durable writes separately from the
    // production acknowledgement deadline for an individual capture.
    const RUN_DURATION_MILLIS: u64 = 20_000;
    let root = TempDir::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let configs = STATIONS
        .iter()
        .map(|s| {
            config_with_run_duration(
                root.path(),
                s,
                listener.local_addr().map(|a| a.port()).unwrap_or(0),
                true,
                RUN_DURATION_MILLIS,
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    let first: Vec<_> = STATIONS
        .iter()
        .map(|s| frame(s, &format!("XF_{s}"), 10))
        .collect::<Result<_, _>>()?;
    let second: Vec<_> = STATIONS
        .iter()
        .flat_map(|s| {
            [
                frame(s, &format!("XF_{s}"), 10),
                frame(s, &format!("XF_{s}"), 11),
            ]
        })
        .collect::<Result<_, _>>()?;
    let unknown = frame("REG01", "XF_UNSUBSCRIBED", 77)?;
    let peer = tokio::spawn(async move {
        let (mut first_stream, _) = listener.accept().await?;
        let first_commands = negotiate(&mut first_stream).await?;
        for frame in first {
            first_stream.write_all(&frame).await?;
        }
        first_stream.shutdown().await?;
        drop(first_stream);
        let (mut second_stream, _) = listener.accept().await?;
        let second_commands = negotiate(&mut second_stream).await?;
        second_stream.write_all(&unknown).await?;
        for frame in second {
            second_stream.write_all(&frame).await?;
        }
        Ok::<_, Box<dyn Error + Send + Sync>>((first_commands, second_commands))
    });
    let storage = Arc::new(FilesystemCaptureStorage::new(
        configs[0].capture_directory(),
    )?);
    let pipeline = GroundworkPipeline::start(storage.clone(), 4, 4096)?;
    let clock = ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000)?),
        MonotonicTimestamp::from_nanos(10),
    );
    let (_stop, shutdown) = watch::channel(false);
    let mut events = Vec::new();
    let summary = capture_fixture(
        buffered,
        &configs,
        &pipeline,
        &clock,
        storage.clone(),
        shutdown,
        |event| events.push(event.clone()),
    )
    .await?;
    pipeline.shutdown().await?;
    let (first, second) = peer.await?.map_err(|e| e.to_string())?;
    assert_eq!(
        summary.schema_version,
        if buffered {
            "eew.seedlink.capture.summary/5"
        } else {
            "eew.seedlink.capture.summary/4"
        }
    );
    assert_eq!(
        summary.termination,
        SeedLinkCaptureTermination::RegisteredRecordLimit
    );
    assert_eq!(summary.reconnects_scheduled, 1);
    assert_eq!(summary.captured_frames, 13);
    assert_eq!(summary.unrouted_captured_frames, 1);
    assert_eq!(summary.skipped_overlaps, 6);
    assert_eq!(summary.durable_resume_sequence, None);
    assert_eq!(summary.durable_resume_sequences.len(), 6);
    assert_eq!(summary.received_frames, 19);
    for station in STATIONS {
        assert_eq!(
            summary
                .durable_resume_sequences
                .get(&format!("XF_{station}")),
            Some(&11)
        );
        for (commands, cursor) in [(&first, "DATA"), (&second, "DATA 10")] {
            let index = commands
                .iter()
                .position(|c| c == &format!("STATION XF_{station}"))
                .ok_or("station command")?;
            assert_eq!(
                commands.get(index + 1).map(String::as_str),
                Some("SELECT 00_H_H_Z.3D")
            );
            assert_eq!(commands.get(index + 2).map(String::as_str), Some(cursor));
        }
    }
    let captured = events
        .iter()
        .filter_map(|e| {
            if let SeedLinkCaptureEvent::Captured {
                configured_subscription,
                waveform,
                ..
            } = e
            {
                Some((configured_subscription, waveform))
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    assert_eq!(captured.len(), 12);
    assert!(
        captured
            .iter()
            .all(|(source, waveform)| source.ends_with(":00_H_H_Z.3D")
                && matches!(
                    waveform,
                    WaveformObservation::AdmittedUnqualifiedClock { .. }
                ))
    );
    let records = verify_capture_directory(storage.as_ref())?;
    assert_eq!(records.len(), 13);
    assert_eq!(
        records
            .iter()
            .filter(|r| r
                .record()
                .metadata()
                .identity()
                .source()
                .original()
                .starts_with("SEEDLINK_UNROUTED:"))
            .count(),
        1
    );
    assert!(
        records
            .iter()
            .all(|r| r.record().metadata().arrival_monotonic().nanos() == 10)
    );
    assert!(!summary.complete_exposure && !summary.warning_capability);
    Ok(())
}

#[test]
fn pooling_rejects_disabled_duplicate_or_incompatible_profiles_before_contact()
-> Result<(), Box<dyn Error>> {
    let root = TempDir::new()?;
    let valid = config(root.path(), "REG01", 18000, true)?;
    let second = config(root.path(), "REG02", 18000, true)?;
    let pooled = ValidatedSeedLinkProvider::multiplexed_development(
        &[valid.clone(), second],
        DevelopmentSeedLinkFormat::MiniSeed2,
    )?;
    assert_eq!(pooled.session().subscriptions().len(), 2);
    assert!(
        pooled
            .session()
            .subscriptions()
            .iter()
            .all(|s| s.selectors() == ["00_H_H_Z.2D"])
    );
    assert_eq!(
        valid
            .provider()
            .seedlink()
            .ok_or("legacy provider")?
            .session()
            .subscriptions()[0]
            .selectors(),
        ["00_HHZ.D"]
    );
    let disabled = config(root.path(), "REG02", 18000, false)?;
    assert!(
        ValidatedSeedLinkProvider::multiplexed_development(
            &[valid.clone(), disabled],
            DevelopmentSeedLinkFormat::MiniSeed3
        )
        .is_err()
    );
    assert!(
        ValidatedSeedLinkProvider::multiplexed_development(
            &[valid.clone(), valid.clone()],
            DevelopmentSeedLinkFormat::MiniSeed3
        )
        .is_err()
    );
    let other_endpoint = config(root.path(), "REG02", 18001, true)?;
    assert!(
        ValidatedSeedLinkProvider::multiplexed_development(
            &[valid, other_endpoint],
            DevelopmentSeedLinkFormat::MiniSeed3
        )
        .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn changed_resume_overlap_is_retained_with_its_real_session_and_never_rewinds_the_cursor()
-> Result<(), Box<dyn Error>> {
    check_changed_overlap(false).await
}

async fn check_changed_overlap(buffered: bool) -> Result<(), Box<dyn Error>> {
    let root = TempDir::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let configs = vec![config(
        root.path(),
        "REG01",
        listener.local_addr()?.port(),
        true,
    )?];
    let first = frame("REG01", "XF_REG01", 10)?;
    let mut second = vec![
        frame_with_change("REG01", "XF_REG01", 10, 5)?,
        frame("REG01", "XF_REG01", 9)?,
    ];
    for sequence in 11..=20 {
        second.push(frame("REG01", "XF_REG01", sequence)?);
    }
    let peer = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        let _first_commands = negotiate(&mut stream).await?;
        stream.write_all(&first).await?;
        stream.shutdown().await?;
        drop(stream);
        let (mut stream, _) = listener.accept().await?;
        let commands = negotiate(&mut stream).await?;
        for frame in second {
            stream.write_all(&frame).await?;
        }
        Ok::<_, Box<dyn Error + Send + Sync>>(commands)
    });
    let storage = Arc::new(FilesystemCaptureStorage::new(
        configs[0].capture_directory(),
    )?);
    let pipeline = GroundworkPipeline::start(storage.clone(), 4, 4096)?;
    let clock = ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000)?),
        MonotonicTimestamp::from_nanos(10),
    );
    let (_stop, shutdown) = watch::channel(false);
    let mut events = Vec::new();
    let summary = capture_fixture(
        buffered,
        &configs,
        &pipeline,
        &clock,
        storage.clone(),
        shutdown,
        |event| events.push(event.clone()),
    )
    .await?;
    pipeline.shutdown().await?;
    let commands = tokio::time::timeout(std::time::Duration::from_secs(5), peer)
        .await??
        .map_err(|e| e.to_string())?;
    assert!(commands.iter().any(|c| c == "DATA 10"));
    assert_eq!(summary.captured_frames, 13);
    assert_eq!(summary.retained_unproved_overlap_frames, 2);
    assert_eq!(summary.skipped_overlaps, 0);
    assert_eq!(summary.durable_resume_sequences.get("XF_REG01"), Some(&20));
    let verified = verify_capture_directory(storage.as_ref())?;
    let reused: Vec<_> = verified
        .iter()
        .filter(|r| r.record().metadata().identity().sequence().get() == 10)
        .collect();
    assert_eq!(reused.len(), 2);
    assert_ne!(
        reused[0].record().metadata().identity().session(),
        reused[1].record().metadata().identity().session()
    );
    assert_ne!(
        reused[0].receipt().payload_sha256,
        reused[1].receipt().payload_sha256
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(
                e,
                SeedLinkCaptureEvent::Captured {
                    sequence: eew_ingest::SequenceDisposition::Duplicate { .. },
                    ..
                }
            ))
            .count(),
        1
    );
    Ok(())
}

#[tokio::test]
async fn same_session_identity_conflict_stops_without_overwrite_or_duplicate_success()
-> Result<(), Box<dyn Error>> {
    check_identity_collision(false).await
}

async fn check_identity_collision(buffered: bool) -> Result<(), Box<dyn Error>> {
    let root = TempDir::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let configs = vec![config(
        root.path(),
        "REG01",
        listener.local_addr()?.port(),
        true,
    )?];
    let first = frame("REG01", "XF_REG01", 10)?;
    let original_hash = format!("{:x}", sha2::Sha256::digest(&first));
    let conflict = frame_with_change("REG01", "XF_REG01", 10, 7)?;
    let peer = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        let _commands = negotiate(&mut stream).await?;
        stream.write_all(&first).await?;
        stream.write_all(&conflict).await?;
        Ok::<_, Box<dyn Error + Send + Sync>>(())
    });
    let storage = Arc::new(FilesystemCaptureStorage::new(
        configs[0].capture_directory(),
    )?);
    let pipeline = GroundworkPipeline::start(storage.clone(), 4, 4096)?;
    let clock = ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000)?),
        MonotonicTimestamp::from_nanos(10),
    );
    let (_stop, shutdown) = watch::channel(false);
    let mut observations = eew_core::DevelopmentCaptureObservations::default();
    let result = capture_fixture(
        buffered,
        &configs,
        &pipeline,
        &clock,
        storage.clone(),
        shutdown,
        |event| observations.observe(event),
    )
    .await;
    assert!(result.is_err());
    let _shutdown_outcome = pipeline.shutdown().await;
    peer.await?.map_err(|e| e.to_string())?;
    assert_eq!(observations.received_frames, 2);
    assert_eq!(observations.captured_frames, 1);
    assert_eq!(observations.skipped_overlaps, 0);
    assert_eq!(
        observations.received_frames - observations.captured_frames,
        1
    );
    let verified = verify_capture_directory(storage.as_ref())?;
    assert_eq!(verified.len(), 1);
    assert_eq!(verified[0].receipt().payload_sha256, original_hash);
    Ok(())
}

/// The peer withholds subsequent frames until the raw writer is actually in
/// its first write. The test controls when the writer can confirm that head.
#[derive(Clone, Copy)]
enum HeldScenario {
    Drain,
    CapacityStop,
    WriterFailure,
    Repeat,
    RepeatThenFailure,
    LateWrite,
    ClockFailure,
    VerifiedCapacityStop,
}

async fn held_capture_write(scenario: HeldScenario) -> Result<(), Box<dyn Error>> {
    let clock_fault = matches!(scenario, HeldScenario::ClockFailure);
    let late = matches!(scenario, HeldScenario::LateWrite);
    let stop_after_first = matches!(
        scenario,
        HeldScenario::CapacityStop | HeldScenario::VerifiedCapacityStop
    );
    let fail_write = matches!(
        scenario,
        HeldScenario::WriterFailure | HeldScenario::RepeatThenFailure
    );
    let repeat = matches!(
        scenario,
        HeldScenario::Repeat | HeldScenario::RepeatThenFailure
    );
    use eew_capture::{
        CaptureError, CaptureStorage, CaptureStorageMonitor, CaptureStorageSnapshot,
    };
    use eew_core::{InputPersistence, run_development_regional_seedlink_capture_with_shadow};
    use std::{
        sync::{Mutex, mpsc},
        time::Duration,
    };

    struct RawMonitor {
        raw: Arc<FilesystemCaptureStorage>,
        stop_after_first: bool,
    }
    impl CaptureStorageMonitor for RawMonitor {
        fn snapshot(&self) -> Result<CaptureStorageSnapshot, CaptureError> {
            let actual = self.raw.snapshot()?;
            if self.stop_after_first && actual.finalized_file_count() > 0 {
                return Ok(CaptureStorageSnapshot::new(
                    0,
                    actual.finalized_bytes(),
                    actual.temporary_bytes(),
                    actual.finalized_file_count(),
                    actual.temporary_file_count(),
                ));
            }
            Ok(actual)
        }
    }
    struct HeldWrite {
        raw: Arc<FilesystemCaptureStorage>,
        entered: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
        release: Mutex<mpsc::Receiver<()>>,
        fail_write: bool,
        hold_timeout: Duration,
    }
    impl CaptureStorage for HeldWrite {
        fn write_immutable(&self, name: &str, bytes: &[u8]) -> Result<(), CaptureError> {
            if let Some(entered) = self
                .entered
                .lock()
                .map_err(|_| CaptureError::StorageFailure {
                    operation: "authored_handshake",
                    message: "gate lock poisoned".to_owned(),
                })?
                .take()
            {
                entered.send(()).unwrap_or(());
                self.release
                    .lock()
                    .map_err(|_| CaptureError::StorageFailure {
                        operation: "authored_gate",
                        message: "release lock poisoned".to_owned(),
                    })?
                    .recv_timeout(self.hold_timeout)
                    .map_err(|err| CaptureError::StorageFailure {
                        operation: "authored_hold",
                        message: err.to_string(),
                    })?;
            }
            if self.fail_write {
                return Err(CaptureError::StorageFailure {
                    operation: "authored_write",
                    message: "unacknowledged write".to_owned(),
                });
            }
            self.raw.write_immutable(name, bytes)
        }
        fn read(&self, n: &str) -> Result<Vec<u8>, CaptureError> {
            self.raw.read(n)
        }
        fn read_optional(&self, n: &str) -> Result<Option<Vec<u8>>, CaptureError> {
            self.raw.read_optional(n)
        }
        fn list_file_names(&self) -> Result<Vec<String>, CaptureError> {
            self.raw.list_file_names()
        }
    }

    let root = TempDir::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let profiles = [config(
        root.path(),
        "REG01",
        listener.local_addr()?.port(),
        true,
    )?];
    let frames: Vec<_> = (1..=13)
        .map(|n| frame("REG01", "XF_REG01", n))
        .collect::<Result<_, _>>()?;
    let raw = Arc::new(FilesystemCaptureStorage::new(
        profiles[0].capture_directory(),
    )?);
    let (entered, writing) = tokio::sync::oneshot::channel();
    let (release, gate) = mpsc::channel();
    let writer = Arc::new(HeldWrite {
        raw: raw.clone(),
        entered: Mutex::new(Some(entered)),
        release: Mutex::new(gate),
        fail_write,
        hold_timeout: Duration::from_secs(if late { 8 } else { 3 }),
    });
    let lane = GroundworkPipeline::start(writer, 4, 4096)?;
    let peer = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        negotiate(&mut stream).await?;
        stream.write_all(&frames[0]).await?;
        writing.await?;
        if repeat {
            stream.write_all(&frames[0]).await?;
        }
        for frame in &frames[1..] {
            stream.write_all(frame).await?;
        }
        Ok::<_, Box<dyn Error + Send + Sync>>(())
    });
    let healthy_clock = ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000)?),
        MonotonicTimestamp::from_nanos(10),
    );
    struct SharedClock {
        base: ManualClock,
        failed: std::sync::atomic::AtomicBool,
    }
    impl eew_core::Clock for SharedClock {
        fn now(&self) -> Result<eew_core::ClockReading, eew_core::ClockError> {
            if self.failed.load(std::sync::atomic::Ordering::Acquire) {
                return Err(eew_core::ClockError::Poisoned);
            }
            self.base.now()
        }
    }
    let clock = SharedClock {
        base: healthy_clock,
        failed: std::sync::atomic::AtomicBool::new(false),
    };
    let (_stop, shutdown) = watch::channel(false);
    let monitor = Arc::new(RawMonitor {
        raw: raw.clone(),
        stop_after_first,
    });
    if matches!(scenario, HeldScenario::VerifiedCapacityStop) {
        let mut release = Some(release);
        let mut captured = Vec::new();
        let mut excluded = Vec::new();
        let mut provisional_events = 0;
        let summary = run_development_regional_seedlink_capture_buffered(
            &profiles,
            DevelopmentSeedLinkFormat::MiniSeed3,
            &lane.client(),
            &clock,
            monitor,
            shutdown,
            |event| match event {
                SeedLinkCaptureEvent::VerifiedIntakeWaiting {
                    reason: "pending_input_limit",
                    pending_inputs: 4,
                    ..
                } if release.is_some() => {
                    assert!(captured.is_empty());
                    assert!(raw.list_file_names().is_ok_and(|names| names.is_empty()));
                    assert!(release.take().is_some_and(|gate| gate.send(()).is_ok()));
                }
                SeedLinkCaptureEvent::Captured { wire_sequence, .. } => {
                    captured.push(*wire_sequence);
                }
                SeedLinkCaptureEvent::ExposureExcluded { wire_sequence, .. } => {
                    excluded.push(*wire_sequence);
                }
                SeedLinkCaptureEvent::ShadowIntakeWaiting { .. } => {
                    provisional_events += 1;
                }
                _ => {}
            },
        )
        .await?;
        peer.await?.map_err(|e| e.to_string())?;
        lane.shutdown().await?;
        assert!(release.is_none());
        assert_eq!(provisional_events, 0);
        assert_eq!(summary.schema_version, "eew.seedlink.capture.summary/6");
        assert_eq!(summary.shadow_pending_limit, None);
        let intake = summary
            .verified_intake
            .ok_or("missing verified intake metrics")?;
        assert_eq!(intake.pending_limit, 4);
        assert_eq!(intake.maximum_pending, 4);
        assert!(intake.maximum_ack_wait_nanos > 0);
        assert_eq!(
            summary.stop_reason,
            Some(eew_core::CaptureRunStopReason::CapacityThreshold)
        );
        assert_eq!(captured, [1]);
        // The confirmed head can release one slot before the post-write
        // capacity check completes.
        assert!((4..=5).contains(&summary.received_frames));
        assert_eq!(excluded, (2..=summary.received_frames).collect::<Vec<_>>());
        assert_eq!(
            summary.received_frames,
            summary.captured_frames + summary.excluded_frames
        );
        assert_eq!(summary.durable_resume_sequences.get("XF_REG01"), Some(&1));
        assert_eq!(verify_capture_directory(raw.as_ref())?.len(), 1);
        return Ok(());
    }
    let mut pending = Vec::new();
    let mut committed = Vec::new();
    let release = std::cell::RefCell::new(Some(release));
    let mut known_unwritten = Vec::new();
    let mut unknown = Vec::new();
    let mut unexpected = None;
    let mut events = Vec::new();
    let result = run_development_regional_seedlink_capture_with_shadow(
        &profiles,
        DevelopmentSeedLinkFormat::MiniSeed3,
        &lane.client(),
        &clock,
        monitor,
        shutdown,
        |event| {
            if clock_fault
                && matches!(
                    event,
                    SeedLinkCaptureEvent::FrameReceived {
                        wire_sequence: 4,
                        ..
                    }
                )
            {
                assert!(
                    release
                        .borrow_mut()
                        .take()
                        .is_some_and(|gate| gate.send(()).is_ok())
                );
            }
            if repeat
                && matches!(
                    event,
                    SeedLinkCaptureEvent::ShadowIntakeWaiting {
                        reason: "awaiting_overlap_confirmation",
                        ..
                    }
                )
                && release.borrow().is_some()
            {
                assert!(
                    !events
                        .iter()
                        .any(|e| matches!(e, SeedLinkCaptureEvent::OverlapSkipped { .. }))
                );
                assert!(raw.list_file_names().is_ok_and(|names| names.is_empty()));
                assert!(
                    release
                        .borrow_mut()
                        .take()
                        .is_some_and(|gate| gate.send(()).is_ok())
                );
            }
            events.push(event.clone());
        },
        |_, _, input, status| match status {
            InputPersistence::Pending => {
                pending.push(input.record().metadata().identity().sequence().get());
                if clock_fault && pending.len() == 3 {
                    clock
                        .failed
                        .store(true, std::sync::atomic::Ordering::Release);
                }
                if !repeat && !late && !clock_fault && pending.len() == 4 {
                    assert!(committed.is_empty());
                    assert!(raw.list_file_names().is_ok_and(|names| names.is_empty()));
                    assert!(
                        release
                            .borrow_mut()
                            .take()
                            .is_some_and(|gate| gate.send(()).is_ok())
                    );
                }
            }
            InputPersistence::Committed(receipt) => {
                assert!(input.plan().matches_receipt(receipt));
                committed.push(input.record().metadata().identity().sequence().get());
            }
            InputPersistence::Failed(eew_core::PipelineError::StagedInputNotWritten { .. }) => {
                known_unwritten.push(input.record().metadata().identity().sequence().get())
            }
            InputPersistence::OutcomeUnknown(error) => {
                if late {
                    assert!(matches!(
                        error,
                        eew_core::PipelineError::AcknowledgementDeadline
                    ));
                    assert!(
                        release
                            .borrow_mut()
                            .take()
                            .is_some_and(|gate| gate.send(()).is_ok())
                    );
                }
                unknown.push(input.record().metadata().identity().sequence().get())
            }
            InputPersistence::Failed(error) => unexpected = Some(error.to_string()),
        },
    )
    .await;
    drop(release);
    assert!(
        unexpected.is_none(),
        "unexpected pre-offer failure: {unexpected:?}"
    );
    peer.await?.map_err(|e| e.to_string())?;
    lane.shutdown().await?;
    if clock_fault {
        assert!(matches!(
            result,
            Err(eew_core::AcquisitionError::Clock(
                eew_core::ClockError::Poisoned
            ))
        ));
        assert_eq!(committed, [1]);
        assert_eq!(known_unwritten, [2, 3]);
        assert!(unknown.is_empty());
        assert_eq!(verify_capture_directory(raw.as_ref())?.len(), 1);
        return Ok(());
    }
    assert!(events.iter().any(
        |event| matches!(event, SeedLinkCaptureEvent::ShadowIntakeWaiting {reason,..}
        if *reason == if repeat {"awaiting_overlap_confirmation"} else {"pending_input_limit"})
    ));
    let skipped = events
        .iter()
        .filter(|event| {
            matches!(
                event,
                SeedLinkCaptureEvent::OverlapSkipped {
                    wire_sequence: 1,
                    ..
                }
            )
        })
        .count();
    assert_eq!(skipped, usize::from(repeat && !fail_write));
    if late {
        assert!(matches!(
            result,
            Err(eew_core::AcquisitionError::PersistenceDeadline)
        ));
        assert_eq!(unknown, [1]);
        assert!(committed.is_empty());
        assert_eq!(known_unwritten, pending[1..]);
        assert_eq!(verify_capture_directory(raw.as_ref())?.len(), 1);
        return Ok(());
    }
    if fail_write {
        assert!(result.is_err());
        assert_eq!(unknown, [1]);
        assert!(committed.is_empty());
        assert_eq!(known_unwritten, pending[1..]);
        if repeat {
            assert_eq!(pending, [1]);
            assert!(events.iter().any(|e| matches!(
                e,
                SeedLinkCaptureEvent::ExposureExcluded {
                    wire_sequence: 1,
                    ..
                }
            )));
        }
        assert_eq!(verify_capture_directory(raw.as_ref())?.len(), 0);
        return Ok(());
    }
    let summary = result?;
    assert_eq!(summary.shadow_pending_limit, Some(4));
    assert!(summary.maximum_shadow_pending <= 4);
    if !repeat {
        assert_eq!(summary.maximum_shadow_pending, 4);
    }
    assert!(summary.maximum_shadow_ack_wait_nanos > 0);
    assert!(unknown.is_empty());
    if stop_after_first {
        assert_eq!(
            summary.stop_reason,
            Some(eew_core::CaptureRunStopReason::CapacityThreshold)
        );
        assert_eq!(committed, [1]);
        assert_eq!(known_unwritten, pending[1..]);
        assert_eq!(
            summary.received_frames,
            summary.captured_frames + summary.excluded_frames
        );
    } else {
        assert_eq!(pending, (1..=13).collect::<Vec<_>>());
        assert_eq!(committed, pending);
        assert!(known_unwritten.is_empty());
    }
    assert_eq!(summary.captured_frames, committed.len() as u64);
    assert_eq!(
        summary.durable_resume_sequences.get("XF_REG01"),
        committed.last()
    );
    assert_eq!(
        verify_capture_directory(raw.as_ref())?.len(),
        committed.len()
    );
    Ok(())
}

#[tokio::test]
async fn regional_shadow_admits_later_packets_while_the_first_write_is_blocked()
-> Result<(), Box<dyn Error>> {
    held_capture_write(HeldScenario::Drain).await
}

#[tokio::test]
async fn verified_read_ahead_holds_station_admission_until_the_ordered_receipt()
-> Result<(), Box<dyn Error>> {
    held_capture_write(HeldScenario::VerifiedCapacityStop).await
}

#[tokio::test]
async fn storage_stop_with_pending_input_commits_only_the_confirmed_prefix()
-> Result<(), Box<dyn Error>> {
    held_capture_write(HeldScenario::CapacityStop).await
}

#[tokio::test]
async fn a_failed_writer_withholds_the_staged_suffix_and_preserves_unknown_head()
-> Result<(), Box<dyn Error>> {
    held_capture_write(HeldScenario::WriterFailure).await
}

#[tokio::test]
async fn staged_repetition_waits_for_a_real_receipt_before_skipping() -> Result<(), Box<dyn Error>>
{
    held_capture_write(HeldScenario::Repeat).await
}

#[tokio::test]
async fn an_unknown_head_never_converts_a_held_repetition_into_a_durable_duplicate()
-> Result<(), Box<dyn Error>> {
    held_capture_write(HeldScenario::RepeatThenFailure).await
}

#[tokio::test]
async fn pending_head_deadline_survives_late_durability_and_excludes_unwritten_suffix()
-> Result<(), Box<dyn Error>> {
    held_capture_write(HeldScenario::LateWrite).await
}

#[tokio::test]
async fn a_clock_fault_stops_new_writes_and_survives_head_settlement() -> Result<(), Box<dyn Error>>
{
    held_capture_write(HeldScenario::ClockFailure).await
}

#[tokio::test]
async fn seedlink_carryover_reuses_single_connection_across_two_finite_runs()
-> Result<(), Box<dyn Error>> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let accepts = Arc::new(AtomicUsize::new(0));
    let server_accepts = Arc::clone(&accepts);
    // Stream 26 frames over ONE TCP connection (13 per finite run).
    let mut frames = Vec::with_capacity(26);
    for seq in 1_u64..=26 {
        frames.push(frame_with_change(
            "REG01",
            "XF_REG01",
            seq,
            i32::try_from(seq)?,
        )?);
    }
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        server_accepts.fetch_add(1, Ordering::SeqCst);
        let _commands = negotiate(&mut stream).await?;
        for bytes in &frames {
            stream.write_all(bytes).await?;
        }
        stream.flush().await?;
        // Keep the connection open briefly until the client drops carryover.
        let mut sink = [0_u8; 16];
        drop(stream.read(&mut sink).await);
        Ok::<(), Box<dyn Error + Send + Sync>>(())
    });

    let root = TempDir::new()?;
    let run1_root = root.path().join("run1");
    let run2_root = root.path().join("run2");
    std::fs::create_dir_all(&run1_root)?;
    std::fs::create_dir_all(&run2_root)?;

    let cfg1 = config(&run1_root, "REG01", port, true)?;
    let cfg2 = config(&run2_root, "REG01", port, true)?;
    let clock = ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_700_000_000_000_000_000)?),
        MonotonicTimestamp::from_nanos(1_000),
    );
    let (_stop, shutdown) = watch::channel(false);
    let mut carryover: Option<SeedLinkCarryover> = None;

    // Run 1: opens the TCP connection, captures 13 records, hands off carryover.
    let raw1 = run1_root.join("raw");
    let storage1 = Arc::new(FilesystemCaptureStorage::new(&raw1)?);
    let pipeline1 = GroundworkPipeline::start(storage1.clone(), 4, 64 * 1024)?;
    let mut session_id_1 = None;
    let summary1 = run_development_regional_seedlink_capture_buffered_with_carryover(
        &[cfg1],
        DevelopmentSeedLinkFormat::MiniSeed3,
        &pipeline1.client(),
        &clock,
        storage1.clone(),
        shutdown.clone(),
        Some(&mut carryover),
        |event| {
            if let SeedLinkCaptureEvent::Connected { session_id, .. } = event {
                session_id_1 = Some(session_id.clone());
            }
        },
    )
    .await?;
    let _ = pipeline1.shutdown().await?;
    assert_eq!(
        summary1.termination,
        SeedLinkCaptureTermination::RegisteredRecordLimit
    );
    assert_eq!(summary1.captured_frames, 13);
    assert!(!summary1.reused_transport_session);
    assert!(summary1.handed_off_transport_session);
    assert!(carryover.is_some());
    assert_eq!(accepts.load(Ordering::SeqCst), 1);

    // Run 2: reuses the exact same TCP connection with zero reconnects!
    let raw2 = run2_root.join("raw");
    let storage2 = Arc::new(FilesystemCaptureStorage::new(&raw2)?);
    let pipeline2 = GroundworkPipeline::start(storage2.clone(), 4, 64 * 1024)?;
    let mut session_id_2 = None;
    let summary2 = run_development_regional_seedlink_capture_buffered_with_carryover(
        &[cfg2],
        DevelopmentSeedLinkFormat::MiniSeed3,
        &pipeline2.client(),
        &clock,
        storage2.clone(),
        shutdown,
        Some(&mut carryover),
        |event| {
            if let SeedLinkCaptureEvent::Connected { session_id, .. } = event {
                session_id_2 = Some(session_id.clone());
            }
        },
    )
    .await?;
    let _ = pipeline2.shutdown().await?;
    assert_eq!(
        summary2.termination,
        SeedLinkCaptureTermination::RegisteredRecordLimit
    );
    assert_eq!(summary2.captured_frames, 13);
    assert!(summary2.reused_transport_session);
    assert!(summary2.handed_off_transport_session);
    assert_eq!(session_id_1, session_id_2);
    assert_eq!(summary2.durable_resume_sequences.get("XF_REG01"), Some(&26));
    assert_eq!(accepts.load(Ordering::SeqCst), 1, "must not reconnect TCP");
    assert_eq!(verify_capture_directory(storage1.as_ref())?.len(), 13);
    assert_eq!(verify_capture_directory(storage2.as_ref())?.len(), 13);

    drop(carryover);
    server.await?.map_err(|error| error.to_string())?;
    Ok(())
}
