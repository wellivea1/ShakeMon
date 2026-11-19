//! Authored component conformance: DSP can precede actual capture, while the
//! ordinary pipeline/picker and receipt readers retain their durable boundary.

use std::{error::Error, path::PathBuf, sync::Arc, time::Duration};

use eew_capture::{CaptureStorage, FilesystemCaptureStorage, verify_capture_directory};
use eew_domain::{
    EndpointId, EvidenceClass, MonotonicTimestamp, ProviderId, RawRecordMetadata,
    RawTransportRecord, RecordIdentity, RecordSequence, ServerReceiptTimestamp, SourceIdentity,
    TransportSessionId, UtcTimestamp,
};
use eew_ingest::SeedLinkProtocol;
use miniseed_rs::{EncodingFormat, MseedRecord, NanoTime, Samples, encode};
use tempfile::TempDir;

use crate::{
    CanonicalOrientationConfig, CaptureStateAtNormalization, CausalResamplingConfig,
    ComponentAssemblyConfig, ComponentCoherenceConfig, DetectorInputFrame, DetectorInputPipeline,
    DetectorInputPipelineConfig, DetectorInputPipelineError, GroundworkPipeline, InputPersistence,
    ManualClock, PreparedRawInput, ShadowDetectorInputFrame, ShadowDetectorInputPipeline,
    chain_invariance_tests::{CHANNELS, filter_config, snapshot, source_waveform},
    normalization::normalize_uncommitted_seedlink_input,
    normalize_verified_seedlink_capture,
};

const ORIGIN: i64 = 1_786_669_323_000_000_000;

fn config() -> Result<DetectorInputPipelineConfig, Box<dyn Error>> {
    Ok(DetectorInputPipelineConfig::new(
        ComponentAssemblyConfig::new(250_000_000, 64, 256, 64, 32, 128, 512)?,
        crate::WaveformHealthConfig::default(),
        filter_config()?,
        CausalResamplingConfig::new(50, 64, 32, 4_096, 4_096)?,
        CanonicalOrientationConfig::bounded(),
        ComponentCoherenceConfig::new(2, 32, 32, 4_096)?,
    ))
}

fn clock(second: u64) -> Result<ManualClock, Box<dyn Error>> {
    Ok(ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
            ORIGIN + i64::try_from(second)? * 1_000_000_000,
        )?),
        MonotonicTimestamp::from_nanos(second * 1_000_000_000),
    ))
}

/// Build the real exact-selector ingress. These tests never connect.
fn ingress(
    protocol: SeedLinkProtocol,
    provider: &str,
    host: &str,
    station: (&str, &str),
    selectors: &[&str],
) -> Result<crate::SeedLinkIngressConnection, Box<dyn Error>> {
    use eew_ingest::{
        FrameLimits, SeedLinkEndpoint, SeedLinkSessionConfig, SeedLinkStationKey,
        SeedLinkStationSubscription, SeedLinkTransportSecurity,
    };
    let key = SeedLinkStationKey::new(station.0, station.1)?;
    let subscription =
        SeedLinkStationSubscription::new(key, selectors.iter().map(|s| (*s).to_owned()).collect())?;
    let session = SeedLinkSessionConfig::new(
        SeedLinkEndpoint::new(host, 18000, SeedLinkTransportSecurity::Plaintext)?,
        protocol,
        vec![subscription],
        (protocol == SeedLinkProtocol::V4).then(|| "shadow-test/1".to_owned()),
        Duration::from_secs(1),
        Duration::from_secs(1),
        FrameLimits::default(),
    )?;
    Ok(crate::SeedLinkIngressConnection::new(
        ProviderId::new(provider)?,
        EndpointId::new(format!(
            "seedlink{}+plaintext://{host}:18000",
            protocol.as_str()
        ))?,
        session,
    )?)
}

fn input(
    second: u8,
    channel_index: usize,
    samples: &[i32],
) -> Result<PreparedRawInput, Box<dyn Error>> {
    let sequence = u64::from(second) * 3 + u64::try_from(channel_index)? + 1;
    let payload = encode(
        &MseedRecord::new_v3()
            .with_nslc("XF", "PRE01", "00", CHANNELS[channel_index])
            .with_start_time(NanoTime {
                year: 2026,
                day: 226,
                hour: 1,
                minute: 2,
                second: second + 3,
                nanosecond: 0,
            })
            .with_sample_rate(100.0)
            .with_encoding(EncodingFormat::Int32)
            .with_samples(Samples::Int(samples.to_vec())),
    )?;
    let station = b"XF_PRE01";
    let mut frame = b"SE3D".to_vec();
    frame.extend_from_slice(&u32::try_from(payload.len())?.to_le_bytes());
    frame.extend_from_slice(&sequence.to_le_bytes());
    frame.push(u8::try_from(station.len())?);
    frame.extend_from_slice(station);
    frame.extend_from_slice(&payload);
    let source = "SEEDLINK:XF_PRE01:00HH?.D";
    let metadata = RawRecordMetadata::new(
        RecordIdentity::new(
            ProviderId::new("prepared-provider")?,
            EndpointId::new("seedlink4+plaintext://prepared.invalid:18000")?,
            TransportSessionId::new("prepared-session")?,
            SourceIdentity::new(source, source)?,
            RecordSequence::new(sequence)?,
        ),
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
            ORIGIN + (i64::from(second) + 1) * 1_000_000_000,
        )?),
        MonotonicTimestamp::from_nanos((u64::from(second) + 1) * 1_000_000_000),
        EvidenceClass::SyntheticFaultInjection,
    );
    Ok(PreparedRawInput::new(Arc::new(RawTransportRecord::new(
        metadata, frame,
    )?))?)
}

fn compare_values(
    expected: &[DetectorInputFrame],
    actual: &[ShadowDetectorInputFrame],
) -> Result<usize, Box<dyn Error>> {
    assert_eq!(expected.len(), actual.len());
    let mut canonical = 0;
    for (expected, actual) in expected.iter().zip(actual) {
        assert_eq!(
            expected.timing_breakdown()?,
            actual.summary().timing_breakdown()?
        );
        assert_eq!(
            actual.summary().schema_version,
            "eew.shadow-detector-input-frame.summary/1"
        );
        assert_eq!(
            expected.response_correction().channels().len(),
            actual.response_correction().channels().len()
        );
        for (left, right) in expected
            .response_correction()
            .channels()
            .iter()
            .zip(actual.response_correction().channels())
        {
            assert_eq!(left.summary(), right.summary());
            match (left.corrected(), right.corrected()) {
                (Some(left), Some(right)) => {
                    assert_eq!(left.unit(), right.unit());
                    assert_eq!(
                        left.values()
                            .iter()
                            .map(|v| v.to_bits())
                            .collect::<Vec<_>>(),
                        right
                            .values()
                            .iter()
                            .map(|v| v.to_bits())
                            .collect::<Vec<_>>()
                    );
                }
                (None, None) => {}
                _ => return Err("capture status changed correction availability".into()),
            }
        }
        match (expected.canonical(), actual.canonical()) {
            (Some(left), Some(right)) => {
                assert_eq!(left.unit(), right.unit());
                assert_eq!(left.validity(), right.validity());
                assert_eq!(left.basis(), right.basis());
                assert_eq!(left.output_start_utc(), right.output_start_utc());
                assert_eq!(
                    left.output_end_exclusive_utc(),
                    right.output_end_exclusive_utc()
                );
                let bits = |values: &crate::CanonicalZneSamples| {
                    values
                        .values()
                        .iter()
                        .map(|v| (v.z_up.to_bits(), v.north.to_bits(), v.east.to_bits()))
                        .collect::<Vec<_>>()
                };
                assert_eq!(bits(left), bits(right));
                canonical += 1;
            }
            (None, None) => {}
            _ => return Err("capture status changed canonical availability".into()),
        }
    }
    Ok(canonical)
}

#[test]
fn planned_input_has_no_receipt_and_default_dsp_refusal_preserves_state()
-> Result<(), Box<dyn Error>> {
    let prepared = input(0, 0, &[1; 100])?;
    let cloned = prepared.clone();
    assert!(Arc::ptr_eq(prepared.record(), cloned.record()));
    assert!(Arc::ptr_eq(prepared.plan(), cloned.plan()));
    let metadata = snapshot("PRE01")?;
    let normalized = Arc::new(normalize_uncommitted_seedlink_input(
        &prepared,
        SeedLinkProtocol::V4,
        &[&metadata],
    )?);
    assert!(normalized.capture().is_none());
    assert_eq!(
        normalized.capture_state(),
        CaptureStateAtNormalization::UncommittedInputPlan
    );
    assert_eq!(normalized.input_record_id(), prepared.plan().record_id());
    assert_eq!(
        normalized.input_payload_sha256(),
        prepared.plan().payload_sha256()
    );
    let summary = serde_json::to_value(normalized.summary())?;
    assert_eq!(
        summary["schema_version"],
        "eew.waveform-normalization.summary/4"
    );
    assert_eq!(
        summary["capture_state_at_normalization"],
        "uncommitted_input_plan"
    );
    let config = config()?;
    let mut ordinary = DetectorInputPipeline::new(config);
    let before = ordinary.statistics();
    assert!(matches!(
        ordinary.ingest(&normalized, &clock(1)?),
        Err(DetectorInputPipelineError::UncommittedInputNotEnabled)
    ));
    assert_eq!(ordinary.statistics(), before);
    assert!(!ordinary.is_poisoned());
    Ok(())
}

#[tokio::test]
async fn shadow_dsp_before_any_capture_matches_later_verified_values_and_stays_uncommitted()
-> Result<(), Box<dyn Error>> {
    let root = TempDir::new()?;
    // Hold the first real disk write while the independent DSP lane advances.
    let (storage, release) = crate::pipeline::tests::BlockingStorage::new(
        FilesystemCaptureStorage::new(root.path().join("raw"))?,
    );
    let capture_lane = GroundworkPipeline::start(storage.clone(), 96, 2048)?;
    let client = capture_lane.client();
    let mut attempts = Vec::new();
    let metadata = snapshot("PRE01")?;
    let ingress = ingress(
        SeedLinkProtocol::V4,
        "prepared-provider",
        "prepared.invalid",
        ("XF", "PRE01"),
        &["00_H_H_Z.3D", "00_H_H_N.3D", "00_H_H_E.3D"],
    )?;
    let values = source_waveform(3200);
    let mut prepared = Vec::new();
    let mut uncommitted = Vec::new();
    let mut shadow = ShadowDetectorInputPipeline::new(config()?);
    let mut actual = Vec::new();
    for second in 0..32_u8 {
        for channel in 0..3 {
            let input = input(
                second,
                channel,
                &values[usize::from(second) * 100..(usize::from(second) + 1) * 100],
            )?;
            let attempt = client.offer_prepared(&input);
            assert!(matches!(attempt.status(), InputPersistence::Pending));
            attempts.push(attempt);
            let record = Arc::new(normalize_uncommitted_seedlink_input(
                &input,
                SeedLinkProtocol::V4,
                &[&metadata],
            )?);
            let (_, frames) = ingress.ingest_shadow(
                &mut shadow,
                &input,
                &[&metadata],
                &clock(u64::from(second) + 1)?,
            )?;
            actual.extend(frames);
            prepared.push(input);
            uncommitted.push(record);
        }
    }
    actual.extend(shadow.finish(&clock(40)?)?);
    assert!(
        !actual.is_empty(),
        "the pre-capture path must produce real frames"
    );
    assert!(
        actual.iter().any(|frame| frame.canonical().is_some()),
        "the pre-capture path must produce usable canonical values"
    );
    assert!(
        storage.list_file_names()?.is_empty(),
        "no capture may precede the shadow DSP result"
    );
    drop(release);
    for attempt in &mut attempts {
        let plan = attempt.plan().clone();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let InputPersistence::Committed(receipt) = attempt.resolve_by(deadline).await else {
            return Err("expected actual capture acknowledgement".into());
        };
        assert!(plan.matches_receipt(receipt));
    }
    let health = capture_lane.shutdown().await?;
    assert_eq!(health.captured_records, 96);
    let verified = verify_capture_directory(storage.as_ref())?;
    let mut ordinary = DetectorInputPipeline::new(config()?);
    let mut expected = Vec::new();
    for (index, input) in prepared.iter().enumerate() {
        let capture = verified
            .iter()
            .find(|capture| capture.receipt().record_id == input.plan().record_id())
            .ok_or("real capture missing")?;
        let record = Arc::new(normalize_verified_seedlink_capture(
            capture,
            SeedLinkProtocol::V4,
            &[&metadata],
        )?);
        assert_eq!(
            record.original_samples(),
            uncommitted[index].original_samples()
        );
        assert_eq!(record.physical(), uncommitted[index].physical());
        assert!(
            serde_json::to_value(record.summary())?
                .get("capture_state_at_normalization")
                .is_none()
        );
        expected.extend(
            ordinary
                .ingest(&record, &clock(u64::try_from(index / 3)? + 1)?)?
                .into_frames(),
        );
        assert!(
            uncommitted[index].capture().is_none(),
            "late capture must not rewrite an earlier normalization result"
        );
    }
    expected.extend(ordinary.finish(&clock(40)?)?);
    let canonical = compare_values(&expected, &actual)?;
    assert_eq!((prepared.len(), actual.len(), canonical), (96, 32, 32));
    Ok(())
}

#[tokio::test]
#[ignore = "retained three-record ABJF run: set EEW_SHADOW_CAPTURE_RUN and EEW_SHADOW_SNAPSHOT_SHA256"]
async fn retained_v3_capture_matches_shadow_normalization_and_frames() -> Result<(), Box<dyn Error>>
{
    let root = PathBuf::from(std::env::var("EEW_SHADOW_CAPTURE_RUN")?);
    let hash =
        eew_domain::ContentHash::from_hex(&std::env::var("EEW_SHADOW_SNAPSHOT_SHA256")?)?.to_hex();
    let manifest = format!("{hash}.stationxml-manifest.json");
    let xml = root.join("stationxml");
    let pinned = crate::verify_stationxml_snapshot_bytes(
        &manifest,
        &std::fs::read(xml.join(&manifest))?,
        &std::fs::read(xml.join(format!("{hash}.stationxml")))?,
        eew_ingest::StationXmlLimits::default(),
    )?;
    let metadata = pinned.snapshot();
    let ingress = ingress(
        SeedLinkProtocol::V3,
        "epos-france",
        "rtserve.resif.fr",
        ("FR", "ABJF"),
        &["00HHZ.D"],
    )?;
    // Local authored handshake and packet fragmentation; preserve every real
    // captured receipt stamp and wire byte in both science paths.
    use tokio::io::AsyncWriteExt;
    let (client, mut peer) = tokio::io::duplex(4096);
    peer.write_all(
        b"SeedLink v3.1 (fixture) :: SLPROTO:3.1 EXTREPLY\r\nOffline fixture\r\nOK\r\nOK\r\nOK\r\n",
    )
    .await?;
    let mut session = eew_ingest::negotiate_seedlink_stream(
        client,
        ingress.session(),
        &eew_ingest::ResumeState::new(ingress.session()),
    )
    .await?;
    let storage = FilesystemCaptureStorage::new(root.join("raw"))?;
    let mut captures = verify_capture_directory(&storage)?;
    captures.sort_by_key(|capture| capture.record().metadata().arrival_monotonic());
    let mut ordinary = DetectorInputPipeline::new(config()?);
    let mut shadow = ShadowDetectorInputPipeline::new(config()?);
    let mut expected = Vec::new();
    let mut actual = Vec::new();
    let mut samples = 0;
    let mut last = None;
    for capture in &captures {
        let raw = capture.record();
        assert_eq!(
            raw.metadata().evidence_class(),
            EvidenceClass::ComponentOnly
        );
        let (prefix, suffix) = raw.payload().split_at(raw.payload().len() / 2);
        peer.write_all(prefix).await?;
        tokio::select! { biased;
            result = session.next_frame() => panic!("partial retained frame returned {result:?}"),
            () = std::future::ready(()) => {}
        }
        peer.write_all(suffix).await?;
        let recovered = session.next_frame().await?;
        assert_eq!(recovered.raw_bytes(), raw.payload());
        let input = PreparedRawInput::new(Arc::new(RawTransportRecord::new(
            raw.metadata().clone(),
            recovered.raw_bytes().to_vec(),
        )?))?;
        assert!(input.plan().matches_receipt(capture.receipt()));
        let record = Arc::new(normalize_verified_seedlink_capture(
            capture,
            SeedLinkProtocol::V3,
            &[metadata],
        )?);
        let pending =
            normalize_uncommitted_seedlink_input(&input, SeedLinkProtocol::V3, &[metadata])?;
        let mut reference = serde_json::to_value(record.summary())?;
        let mut result = serde_json::to_value(pending.summary())?;
        assert_eq!(
            result["capture_state_at_normalization"],
            "uncommitted_input_plan"
        );
        result
            .as_object_mut()
            .ok_or("summary object")?
            .remove("capture_state_at_normalization");
        reference["schema_version"] = result["schema_version"].clone();
        assert_eq!(result, reference);
        assert_eq!(record.original_samples(), pending.original_samples());
        samples += record.original_samples().len();
        let clock = ManualClock::new(
            raw.metadata().arrival_utc(),
            raw.metadata().arrival_monotonic(),
        );
        let observation = ordinary.ingest(&record, &clock)?;
        let (shadow_observation, frames) =
            ingress.ingest_shadow(&mut shadow, &input, &[metadata], &clock)?;
        assert_eq!(&shadow_observation, observation.observation());
        expected.extend(observation.into_frames());
        actual.extend(frames);
        last = Some(clock);
    }
    let last = last.ok_or("missing capture clock")?;
    expected.extend(ordinary.finish(&last)?);
    actual.extend(shadow.finish(&last)?);
    let canonical = compare_values(&expected, &actual)?;
    // Pinned ABJF single-channel capture with unsupported calibration.
    assert_eq!(
        (captures.len(), samples, actual.len(), canonical),
        (3, 1236, 14, 0)
    );
    Ok(())
}

#[test]
fn shadow_subscription_refusals_leave_causal_state_and_durable_resume_intact()
-> Result<(), Box<dyn Error>> {
    let station = eew_ingest::SeedLinkStationKey::new("XF", "PRE01")?;
    let bound = ingress(
        SeedLinkProtocol::V4,
        "prepared-provider",
        "prepared.invalid",
        ("XF", "PRE01"),
        &["00_H_H_Z.3D"],
    )?;
    let wrong_provider = ingress(
        SeedLinkProtocol::V4,
        "different",
        "prepared.invalid",
        ("XF", "PRE01"),
        &["00_H_H_Z.3D"],
    )?;
    let wrong_format = ingress(
        SeedLinkProtocol::V4,
        "prepared-provider",
        "prepared.invalid",
        ("XF", "PRE01"),
        &["00_H_H_Z.2D"],
    )?;
    let correct = input(0, 0, &[0; 100])?;
    let other_channel = input(0, 1, &[0; 100])?;
    let metadata = snapshot("PRE01")?;
    let mut shadow = ShadowDetectorInputPipeline::new(config()?);
    let now = clock(1)?;
    assert!(matches!(
        wrong_provider.ingest_shadow(&mut shadow, &correct, &[&metadata], &now),
        Err(crate::SeedLinkIngressError::ConnectionIdentity)
    ));
    assert!(matches!(
        wrong_format.ingest_shadow(&mut shadow, &correct, &[&metadata], &now),
        Err(crate::SeedLinkIngressError::Selector)
    ));
    assert!(matches!(
        bound.ingest_shadow(&mut shadow, &other_channel, &[&metadata], &now),
        Err(crate::SeedLinkIngressError::Selector)
    ));
    assert!(matches!(
        bound.ingest_shadow(&mut shadow, &correct, &[], &now),
        Err(crate::SeedLinkIngressError::Normalization(_))
    ));
    assert!(shadow.finish(&now)?.is_empty());
    let (first, _) = bound.ingest_shadow(&mut shadow, &correct, &[&metadata], &now)?;
    assert_eq!(
        first.disposition,
        crate::ComponentInputDisposition::AcceptedPending
    );
    assert!(!shadow.finish(&now)?.is_empty());
    shadow.reset_preserving_closed_progress()?;
    let (old, _) = bound.ingest_shadow(&mut shadow, &correct, &[&metadata], &now)?;
    assert!(matches!(
        old.disposition,
        crate::ComponentInputDisposition::Late { .. } | crate::ComponentInputDisposition::Duplicate
    ));
    assert_eq!(bound.resume().cursor(&station), None);
    Ok(())
}

#[test]
fn changed_payload_under_the_same_transport_identity_is_never_an_exact_duplicate()
-> Result<(), Box<dyn Error>> {
    let first = input(0, 0, &[1; 100])?;
    let conflicting = input(0, 0, &[2; 100])?;
    assert_eq!(first.plan().record_id(), conflicting.plan().record_id());
    assert_ne!(
        first.plan().payload_sha256(),
        conflicting.plan().payload_sha256()
    );
    let metadata = snapshot("PRE01")?;
    let normalize = |input| {
        normalize_uncommitted_seedlink_input(input, SeedLinkProtocol::V4, &[&metadata])
            .map(Arc::new)
    };
    let original = normalize(&first)?;
    let changed = normalize(&conflicting)?;
    for closed in [false, true] {
        let mut assembler = crate::ComponentAssembler::new(config()?.component_assembly());
        let observed_at = MonotonicTimestamp::from_nanos(1);
        assembler.ingest(&original, observed_at)?;
        if closed {
            assembler.finish()?;
        }
        let before = assembler.statistics();
        assert!(matches!(assembler.ingest(&changed, observed_at),
            Err(crate::ComponentAssemblyError::ConflictingPayload { record_id, .. }) if record_id == first.plan().record_id()));
        assert_eq!(assembler.statistics(), before);
        let repeated = assembler.ingest(&original, observed_at)?;
        assert_eq!(
            repeated.observation().disposition,
            crate::ComponentInputDisposition::Duplicate
        );
    }
    Ok(())
}

#[tokio::test]
async fn negotiated_station_emits_canonical_samples_before_the_first_blocked_write_completes()
-> Result<(), Box<dyn Error>> {
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
        sync::{mpsc, watch},
    };

    let root = TempDir::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let original = include_str!("../../../config/development_capture.example.toml")
        .replacen("enabled = false", "enabled = true", 1)
        .replace("provider.invalid", "127.0.0.1")
        .replace(
            "port = 18000",
            &format!("port = {}", listener.local_addr()?.port()),
        )
        .replace(
            r#"protocol = "v3""#,
            concat!(
                r#"protocol = "v4""#,
                "\n",
                r#"user_agent = "authored-shadow/1""#
            ),
        )
        .replace(r#"network = "FR""#, r#"network = "XF""#)
        .replace(r#"station = "ABJF""#, r#"station = "PRE01""#)
        .replace(r#"["00HHZ.D"]"#, r#"["00_HHZ.D", "00_HHN.D", "00_HHE.D"]"#)
        .replace("max_records = 8", "max_records = 3")
        .replace("max_duration_millis = 60000", "max_duration_millis = 5000");
    let configs = [crate::ValidatedConfig::from_toml_bytes(
        original.as_bytes(),
        &crate::ConfigValidationContext::new(None, root.path().to_owned()),
    )?];
    let format = crate::DevelopmentSeedLinkFormat::MiniSeed3;
    let profile = crate::ValidatedSeedLinkProvider::multiplexed_development(&configs, format)?;
    let ingress = crate::SeedLinkIngressConnection::new(
        profile.provider_id().clone(),
        profile.endpoint_id().clone(),
        profile.session().clone(),
    )?;
    let raw = Arc::new(FilesystemCaptureStorage::new(
        configs[0].capture_directory(),
    )?);
    let (blocked, release) = crate::pipeline::tests::BlockingStorage::new(
        FilesystemCaptureStorage::new(configs[0].capture_directory())?,
    );
    let lane = GroundworkPipeline::start(blocked.clone(), 4, 2048)?;
    let values = source_waveform(100);
    let wires: Vec<_> = (0..3)
        .map(|channel| input(0, channel, &values).map(|packet| packet.record().payload().to_vec()))
        .collect::<Result<_, _>>()?;
    let peer = tokio::spawn(async move {
        let (stream, _) = listener.accept().await?;
        let mut stream = BufReader::new(stream);
        loop {
            let mut line = String::new();
            if stream.read_line(&mut line).await? == 0 {
                return Err("peer closed during negotiation".into());
            }
            match line.trim_end() {
                "HELLO" => stream.get_mut().write_all(b"SeedLink v4.0 (fixture) :: SLPROTO:4.0 SLPROTO:3.1\r\nFixture network\r\n").await?,
                "END" => break,
                _ => stream.get_mut().write_all(b"OK\r\n").await?,
            }
        }
        stream.get_mut().write_all(&wires[0]).await?;
        tokio::time::timeout(Duration::from_secs(4), blocked.wait_for_first_write()).await?;
        for bytes in &wires[1..] {
            stream.get_mut().write_all(bytes).await?;
        }
        Ok::<_, Box<dyn Error + Send + Sync>>(())
    });
    let metadata = snapshot("PRE01")?;
    let mut science = ShadowDetectorInputPipeline::new(config()?);
    let (tx, mut rx) = mpsc::channel::<PreparedRawInput>(3);
    let mut dispatch_error = None;
    let (_stop, shutdown) = watch::channel(false);
    let client = lane.client();
    let receipt_clock = clock(1)?;
    let producer = crate::run_development_regional_seedlink_capture_with_shadow(
        &configs,
        format,
        &client,
        &receipt_clock,
        raw.clone(),
        shutdown,
        |_| {},
        |_, _, item, truth| {
            if matches!(truth, InputPersistence::Pending)
                && let Err(error) = tx.try_send(item.clone())
            {
                dispatch_error = Some(error.to_string());
            }
        },
    );
    let station = async {
        let mut frames = Vec::new();
        for _ in 0..3 {
            let item = tokio::time::timeout(Duration::from_secs(3), rx.recv())
                .await?
                .ok_or("missing pending station input")?;
            frames.extend(
                ingress
                    .ingest_shadow(&mut science, &item, &[&metadata], &clock(1)?)?
                    .1,
            );
        }
        frames.extend(science.advance(&clock(2)?)?);
        assert_eq!(frames.len(), 1);
        let samples = frames[0]
            .canonical()
            .ok_or("physical shadow frame unavailable")?;
        assert!(!samples.values().is_empty());
        assert!(
            raw.list_file_names()?.is_empty(),
            "station must finish before first raw write"
        );
        drop(release);
        Ok::<_, Box<dyn Error>>(frames)
    };
    let (summary, frames) = tokio::join!(producer, station);
    let frames = frames?;
    let summary = summary?;
    assert!(dispatch_error.is_none());
    assert_eq!(summary.maximum_shadow_pending, 3);
    assert_eq!(summary.durable_resume_sequences.get("XF_PRE01"), Some(&3));
    peer.await?.map_err(|e| e.to_string())?;
    lane.shutdown().await?;
    let mut captures = verify_capture_directory(raw.as_ref())?;
    captures.sort_by_key(|c| c.record().metadata().identity().sequence().get());
    assert_eq!(captures.len(), 3);
    let mut durable = DetectorInputPipeline::new(config()?);
    for capture in captures {
        let record = Arc::new(normalize_verified_seedlink_capture(
            &capture,
            SeedLinkProtocol::V4,
            &[&metadata],
        )?);
        assert!(durable.ingest(&record, &clock(1)?)?.frames().is_empty());
    }
    assert_eq!(compare_values(&durable.advance(&clock(2)?)?, &frames)?, 1);
    Ok(())
}
