//! Authored regional engineering coverage through production SeedLink interfaces.
//! These signals, clocks and station coordinates are not natural-event evidence.

use std::{error::Error, path::Path, sync::Arc};

use eew_capture::{CaptureWriter, FilesystemCaptureStorage, VerifiedCapture, verify_manifest_file};
use eew_core::{ClockReading, ManualClock};
use eew_domain::{
    EndpointId, EvidenceClass, MonotonicTimestamp, ProviderId, RawRecordMetadata,
    RawTransportRecord, RecordIdentity, RecordSequence, ServerReceiptTimestamp, SourceIdentity,
    TransportSessionId, UtcTimestamp,
};
use eew_ingest::{
    SeedLinkStationKey, StationXmlLimits, StationXmlSnapshotProvenance, admit_stationxml,
    negotiate_seedlink_stream,
};
use eew_protocol::{BuildIdentity, OpaqueId, ProducerIdentity, Sha256Hex};
use eewd::{
    recorded_regional::{Connection, RECORDED_REGIONAL_SCHEMA},
    regional_station::{RegionalDeliveryDisposition, RegionalStationRuntime},
};
use miniseed_rs::{EncodingFormat, MseedRecord, NanoTime, Samples, encode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const ORIGIN: i64 = 1_484_006_400_000_000_000;
#[path = "common/regional.rs"]
mod regional_fixture;
#[path = "common/recorded_series.rs"]
mod series;
use regional_fixture::{CHANNELS, STATIONS, frame, metadata};

fn clock(nanos: u64) -> Result<ClockReading, Box<dyn Error>> {
    Ok(ClockReading {
        utc: ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
            ORIGIN + i64::try_from(nanos)?,
        )?),
        monotonic: MonotonicTimestamp::from_nanos(nanos),
    })
}
fn producer() -> Result<ProducerIdentity, Box<dyn Error>> {
    Ok(ProducerIdentity {
        component: "recorded-regional-test".to_owned(),
        build: BuildIdentity {
            build_id: OpaqueId::new("build_id", "regional-test")?,
            commit_sha: "0".repeat(40),
            version: "test".to_owned(),
            target: "authored".to_owned(),
            dirty: true,
        },
        configuration_sha256: Sha256Hex::parse(&"0".repeat(64))?,
    })
}
fn connection(id: &str, root: &Path) -> Result<Connection, Box<dyn Error>> {
    Ok(serde_json::from_value(connection_json(id, root))?)
}
fn connection_json(id: &str, root: &Path) -> Value {
    json!({"id":id, "provider_id":format!("provider-{id}"), "host":format!("{id}.invalid"), "port":18000, "protocol":"v4", "security":"plaintext", "capture_directory":root, "subscriptions":STATIONS.iter().map(|s|json!({"network":"XF", "station":s, "selectors":["00_H_H_Z.3D", "00_H_H_N.3D", "00_H_H_E.3D"]})).collect::<Vec<_>>()})
}
fn capture(
    storage: &Arc<FilesystemCaptureStorage>,
    id: &str,
    station: &str,
    sequence: u64,
    bytes: Vec<u8>,
    session: &str,
) -> Result<VerifiedCapture, Box<dyn Error>> {
    capture_at(storage, id, station, sequence, bytes, session, 1)
}

fn capture_at(
    storage: &Arc<FilesystemCaptureStorage>,
    id: &str,
    station: &str,
    sequence: u64,
    bytes: Vec<u8>,
    session: &str,
    receipt_nanos: u64,
) -> Result<VerifiedCapture, Box<dyn Error>> {
    let source = format!("SEEDLINK:XF_{station}:00_H_H_Z.3D,00_H_H_N.3D,00_H_H_E.3D");
    let raw = RawTransportRecord::new(
        RawRecordMetadata::new(
            RecordIdentity::new(
                ProviderId::new(format!("provider-{id}"))?,
                EndpointId::new(format!("seedlink4+plaintext://{id}.invalid:18000"))?,
                TransportSessionId::new(session)?,
                SourceIdentity::new(&source, &source)?,
                RecordSequence::new(sequence)?,
            ),
            clock(receipt_nanos)?.utc,
            clock(receipt_nanos)?.monotonic,
            EvidenceClass::SyntheticFaultInjection,
        ),
        bytes,
    )?;
    let writer = CaptureWriter::new(storage.clone());
    let receipt = writer.capture(&raw)?;
    Ok(verify_manifest_file(
        storage.as_ref(),
        &receipt.manifest_file,
    )?)
}
fn snapshot(xml: &str) -> Result<eew_ingest::AdmittedStationXmlSnapshot, Box<dyn Error>> {
    Ok(admit_stationxml(
        xml.as_bytes(),
        StationXmlSnapshotProvenance::new(
            ProviderId::new("metadata")?,
            EndpointId::new("metadata-endpoint")?,
            TransportSessionId::new("metadata-session")?,
            clock(0)?.utc,
            "https://metadata.invalid/station.xml",
        )?,
        StationXmlLimits::default(),
    )?)
}

#[test]
fn six_stations_two_connections_keep_native_state_and_original_evidence()
-> Result<(), Box<dyn Error>> {
    let root = TempDir::new()?;
    let a = Arc::new(FilesystemCaptureStorage::new(root.path().join("a"))?);
    let b = Arc::new(FilesystemCaptureStorage::new(root.path().join("b"))?);
    let xml = metadata("2000", "authored-primary");
    let metadata_path = root.path().join("station.xml");
    std::fs::write(&metadata_path, &xml)?;
    let mut deliveries = Vec::new();
    let mut first_receipt = None;
    for second in 0..30_u8 {
        for (station_index, station) in STATIONS.iter().enumerate() {
            let (id, storage) = if station_index < 3 {
                ("a", &a)
            } else {
                ("b", &b)
            };
            for (channel_index, channel) in CHANNELS.iter().enumerate() {
                let seq = u64::from(second) * 3 + u64::try_from(channel_index)? + 1;
                let verified = capture(
                    storage,
                    id,
                    station,
                    seq,
                    frame(station, channel, second, seq, 0)?,
                    "session-original",
                )?;
                if first_receipt.is_none() {
                    first_receipt = Some(verified.receipt().clone());
                }
                deliveries.push(json!({"connection":id, "manifest_file":verified.receipt().manifest_file, "manifest_sha256":verified.receipt().manifest_sha256, "metadata_index":0, "processing_clock":clock(u64::from(second)*1_000_000_000)?}));
            }
        }
    }
    let config = json!({"schema_version":RECORDED_REGIONAL_SCHEMA, "connections":[connection_json("a", a.root()), connection_json("b", b.root())], "stations":STATIONS.iter().enumerate().map(|(i,s)|json!({"network":"XF","station":s,"selected_connection":if i<3 {"a"} else {"b"}})).collect::<Vec<_>>(), "metadata":[{"path":metadata_path,"sha256":format!("{:x}",Sha256::digest(xml.as_bytes())),"provider_id":"metadata","endpoint_id":"metadata-endpoint","session_id":"metadata-session","retrieved_at":clock(0)?.utc,"source_url":"https://metadata.invalid/station.xml","parser_identity":StationXmlSnapshotProvenance::new(ProviderId::new("m")?,EndpointId::new("m")?,TransportSessionId::new("m")?,clock(0)?.utc,"https://metadata.invalid/s")?.parser_identity()}], "deliveries":deliveries,"finish_clock":clock(40_000_000_000)?});
    let descriptor = root.path().join("regional.json");
    std::fs::write(&descriptor, serde_json::to_vec(&config)?)?;
    let output = root.path().join("output.jsonl");
    let result = eewd::recorded_regional::run(&descriptor, &output, producer()?)?;
    assert_eq!(result["deliveries"], 540);
    assert_eq!(result["refused"], 0);
    let summaries = result["stations"].as_array().ok_or("station summaries")?;
    assert_eq!(summaries.len(), 6);
    for summary in summaries {
        assert_eq!(summary["processing"]["records_consumed"], 90);
        assert!(
            summary["processing"]["frames_available"]
                .as_u64()
                .ok_or("frames")?
                > 0
        );
        assert!(
            summary["processing"]["candidates"]
                .as_u64()
                .ok_or("candidates")?
                > 0
        );
    }
    let rows = std::fs::read_to_string(&output)?
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    let first = rows.get(1).ok_or("first delivery")?;
    assert_eq!(
        first["capture"],
        serde_json::to_value(first_receipt.ok_or("receipt")?)?
    );
    assert_eq!(
        first["normalization"]["transport_arrival_monotonic"],
        serde_json::to_value(clock(1)?.monotonic)?
    );
    assert_eq!(first["processing_clock"], serde_json::to_value(clock(0)?)?);
    assert_eq!(
        rows.last().ok_or("finalization")?["record_type"],
        "finalization"
    );
    let before = std::fs::read(&output)?;
    assert!(eewd::recorded_regional::run(&descriptor, &output, producer()?).is_err());
    assert_eq!(std::fs::read(&output)?, before);
    Ok(())
}

#[test]
fn redundant_equivalence_conflicts_and_provider_faults_are_explicit() -> Result<(), Box<dyn Error>>
{
    let root = TempDir::new()?;
    let a = Arc::new(FilesystemCaptureStorage::new(root.path().join("a"))?);
    let b = Arc::new(FilesystemCaptureStorage::new(root.path().join("b"))?);
    let mut ingress_a = connection("a", a.root())?.ingress()?;
    let mut ingress_b = connection("b", b.root())?.ingress()?;
    let original = snapshot(&metadata("2000", "original-document"))?;
    let repackaged = snapshot(&metadata("2000", "other-document"))?;
    let conflict = snapshot(&metadata("3000", "other-document"))?;
    assert_ne!(original.raw_sha256(), repackaged.raw_sha256());
    let mut runtime = RegionalStationRuntime::new(
        STATIONS
            .iter()
            .enumerate()
            .map(|(i, s)| {
                Ok((
                    SeedLinkStationKey::new("XF", *s)?,
                    if i < 3 { "a" } else { "b" }.to_owned(),
                ))
            })
            .collect::<Result<Vec<_>, Box<dyn Error>>>()?,
        producer()?,
    )?;
    let now = ManualClock::new(clock(10)?.utc, clock(10)?.monotonic);
    let first = capture(
        &a,
        "a",
        "REG01",
        10,
        frame("REG01", "HHZ", 0, 10, 0)?,
        "a-1",
    )?;
    let original_record = ingress_a.admit_verified(&first, &[&original])?.record;
    assert_eq!(
        runtime
            .ingest("a", Arc::new(original_record), &now)?
            .disposition,
        RegionalDeliveryDisposition::Processed
    );
    let second = capture(
        &b,
        "b",
        "REG01",
        1000,
        frame("REG01", "HHZ", 0, 1000, 0)?,
        "b-1",
    )?;
    let redundant = ingress_b.admit_verified(&second, &[&repackaged])?.record;
    assert_ne!(
        redundant
            .capture()
            .ok_or("redundant input lost its real capture receipt")?,
        first.receipt()
    );
    let update = runtime.ingest("b", Arc::new(redundant), &now)?;
    assert_eq!(
        update.disposition,
        RegionalDeliveryDisposition::EquivalentRedundant
    );
    assert!(update.products.is_empty());
    let changed = ingress_b.admit_verified(&second, &[&conflict])?.record;
    assert_eq!(
        runtime.ingest("b", Arc::new(changed), &now)?.disposition,
        RegionalDeliveryDisposition::ConflictingRedundant
    );
    let altered = capture(
        &b,
        "b",
        "REG01",
        1001,
        frame("REG01", "HHZ", 0, 1001, 1)?,
        "b-1",
    )?;
    let changed = ingress_b.admit_verified(&altered, &[&repackaged])?.record;
    assert_eq!(
        runtime.ingest("b", Arc::new(changed), &now)?.disposition,
        RegionalDeliveryDisposition::ConflictingRedundant
    );
    let other = capture(&b, "b", "REG04", 1, frame("REG04", "HHZ", 0, 1, 0)?, "b-1")?;
    runtime.ingest(
        "b",
        Arc::new(ingress_b.admit_verified(&other, &[&original])?.record),
        &now,
    )?;
    runtime.invalidate_connection("a")?;
    let summaries = runtime.summaries();
    assert_eq!(summaries[0].processing.continuity_resets, 1);
    assert_eq!(summaries[3].processing.continuity_resets, 0);
    assert_eq!(summaries[3].processing.records_consumed, 1);
    assert_eq!(
        ingress_a
            .resume()
            .cursor(&SeedLinkStationKey::new("XF", "REG01")?),
        Some(10)
    );
    assert_eq!(
        ingress_b
            .resume()
            .cursor(&SeedLinkStationKey::new("XF", "REG01")?),
        Some(1001)
    );
    Ok(())
}

#[test]
fn metadata_retirement_exceeds_the_original_cap_without_resetting_an_independent_station()
-> Result<(), Box<dyn Error>> {
    let root = TempDir::new()?;
    let a = Arc::new(FilesystemCaptureStorage::new(root.path().join("a"))?);
    let b = Arc::new(FilesystemCaptureStorage::new(root.path().join("b"))?);
    let snapshots = (0..40)
        .map(|i| snapshot(&metadata("2000", &format!("authored-document-{i}"))))
        .collect::<Result<Vec<_>, _>>()?;
    let a_key = SeedLinkStationKey::new("XF", "REG01")?;
    let b_key = SeedLinkStationKey::new("XF", "REG02")?;
    let assignments = vec![
        (a_key.clone(), "a".to_owned()),
        (b_key.clone(), "b".to_owned()),
    ];
    let mut finite = RegionalStationRuntime::new(assignments.clone(), producer()?)?;
    let mut working =
        RegionalStationRuntime::new_with_working_retirement(assignments, producer()?)?;
    let mut baseline = RegionalStationRuntime::new_with_working_retirement(
        vec![(b_key.clone(), "b".to_owned())],
        producer()?,
    )?;
    let mut a_ingress = connection("a", a.root())?.ingress()?;
    let mut b_ingress = connection("b", b.root())?.ingress()?;
    let mut finite_failed_at = None;
    let mut control_expected = Vec::new();
    let mut control_actual = Vec::new();
    let mut retirements = 0;
    for second in 0..40_u8 {
        let reading = clock(u64::from(second) * 1_000_000_000)?;
        let now = ManualClock::new(reading.utc, reading.monotonic);
        for (id, station, storage, ingress, metadata_index) in [
            ("a", "REG01", &a, &mut a_ingress, usize::from(second)),
            ("b", "REG02", &b, &mut b_ingress, 0),
        ] {
            for (index, channel) in CHANNELS.iter().enumerate() {
                let sequence = u64::from(second) * 3 + index as u64 + 1;
                let captured = capture(
                    storage,
                    id,
                    station,
                    sequence,
                    frame(station, channel, second, sequence, 0)?,
                    "original-session",
                )?;
                let record = Arc::new(
                    ingress
                        .admit_verified(&captured, &[&snapshots[metadata_index]])?
                        .record,
                );
                if finite_failed_at.is_none() {
                    let update = finite.ingest(id, record.clone(), &now)?;
                    if update.disposition == RegionalDeliveryDisposition::StationFailed {
                        assert_eq!(id, "a");
                        finite_failed_at = Some(second);
                    }
                }
                if id == "b" {
                    control_expected.extend(baseline.ingest(id, record.clone(), &now)?.products);
                }
                let update = working.ingest(id, record, &now)?;
                assert!(update.failure.is_none(), "{:?}", update.failure);
                retirements += update.retired_groups.len();
                if id == "b" {
                    control_actual.extend(update.products);
                }
            }
        }
        let reading = clock(u64::from(second) * 1_000_000_000 + 500_000_000)?;
        let now = ManualClock::new(reading.utc, reading.monotonic);
        for (key, update) in working.advance(&now, false)? {
            assert!(update.failure.is_none());
            retirements += update.retired_groups.len();
            if key == b_key {
                control_actual.extend(update.products);
            }
        }
        for (_, update) in baseline.advance(&now, false)? {
            control_expected.extend(update.products);
        }
        let summaries = working.summaries();
        let a_summary = summaries
            .iter()
            .find(|s| s.station == "REG01")
            .ok_or("a summary")?;
        let state = a_summary.working_state.as_ref().ok_or("working state")?;
        assert_eq!(state["tracked_component_groups"], 1);
        assert!(state["retained_watermarks"].as_u64().ok_or("watermarks")? <= 1);
        assert!(
            state["tracked_station_groups"]
                .as_u64()
                .ok_or("station groups")?
                <= 1
        );
    }
    assert_eq!(
        finite_failed_at,
        Some(32),
        "exercise the unchanged actual /5 group capacity"
    );
    assert_eq!(retirements, 39);
    let reading = clock(45_000_000_000)?;
    let now = ManualClock::new(reading.utc, reading.monotonic);
    for (key, update) in working.advance(&now, true)? {
        if key == b_key {
            control_actual.extend(update.products);
        }
    }
    for (_, update) in baseline.advance(&now, true)? {
        control_expected.extend(update.products);
    }
    assert!(
        !control_expected.is_empty(),
        "the independent station must produce actual native products"
    );
    assert_eq!(control_actual, control_expected);
    let before = working
        .summaries()
        .into_iter()
        .find(|s| s.station == "REG01")
        .ok_or("before reset")?;
    working.invalidate_connection("a")?;
    let old = capture(
        &a,
        "a",
        "REG01",
        1000,
        frame("REG01", "HHZ", 0, 1000, 0)?,
        "after-loss-session",
    )?;
    let old = Arc::new(a_ingress.admit_verified(&old, &[&snapshots[0]])?.record);
    let update = working.ingest("a", old, &now)?;
    assert!(update.failure.is_none());
    assert!(update.products.is_empty());
    assert!(matches!(
        update.input_observation.as_ref().map(|o| &o.disposition),
        Some(eew_core::ComponentInputDisposition::Late { .. })
    ));
    let after = working.summaries();
    let a_after = after
        .iter()
        .find(|s| s.station == "REG01")
        .ok_or("after reset")?;
    let b_after = after
        .iter()
        .find(|s| s.station == "REG02")
        .ok_or("control after reset")?;
    assert_eq!(
        a_after.processing.frames_consumed,
        before.processing.frames_consumed
    );
    assert_eq!(
        a_after.working_state.as_ref().ok_or("working state")?["tracked_component_groups"],
        0
    );
    assert_eq!(a_after.processing.continuity_resets, 1);
    assert_eq!(
        a_after.working_state.as_ref().ok_or("working state")?["late_or_duplicate_inputs_withheld"],
        1
    );
    assert_eq!(b_after.processing, baseline.summaries()[0].processing);
    assert_eq!(b_after.processing.continuity_resets, 0);
    Ok(())
}

#[test]
#[ignore = "explicit authored source receiver retirement beyond the original epoch limit"]
fn source_receiver_epochs_follow_closed_native_metadata_groups() -> Result<(), Box<dyn Error>> {
    source_receiver_epoch_turnover(false)
}

#[test]
fn source_receiver_epochs_remain_bounded_across_station_resets() -> Result<(), Box<dyn Error>> {
    source_receiver_epoch_turnover(true)
}

fn source_receiver_epoch_turnover(reset_between_documents: bool) -> Result<(), Box<dyn Error>> {
    use eew_backend::source::live::Publisher;

    const DOCUMENTS: u8 = 87;
    let root = TempDir::new()?;
    let a = Arc::new(FilesystemCaptureStorage::new(root.path().join("a"))?);
    let b = Arc::new(FilesystemCaptureStorage::new(root.path().join("b"))?);
    let original = snapshot(&metadata("2000", "independent original document"))?;
    let assignments = vec![
        (SeedLinkStationKey::new("XF", STATIONS[0])?, "a".to_owned()),
        (SeedLinkStationKey::new("XF", STATIONS[1])?, "b".to_owned()),
    ];
    let producer = producer()?;
    let mut native =
        RegionalStationRuntime::new_with_working_retirement(assignments, producer.clone())?;
    let config = serde_json::to_vec(&regional_fixture::source_config())?;
    let origin = clock(0)?.utc.utc();
    let mut source =
        Publisher::new_regional(&producer, &config, "authored.regional.retirement", origin)?;
    let mut legacy = Publisher::new(&producer, &config, "authored.regional.retirement", origin)?;
    let mut a_ingress = connection("a", a.root())?.ingress()?;
    let mut b_ingress = connection("b", b.root())?.ingress()?;
    let mut original_witnesses = Vec::new();
    let mut previous_modes_refused = false;
    let mut retired = 0;
    let resetting_station = SeedLinkStationKey::new("XF", STATIONS[0])?;
    let mut maximum_retained = 0;
    for second in 0..DOCUMENTS {
        if reset_between_documents && second > 0 {
            let cut = clock(u64::from(second) * 1_000_000_000 - 250_000_000)?;
            let reading = ManualClock::new(cut.utc, cut.monotonic);
            native.invalidate_connection("a")?;
            assert!(
                source
                    .reset_stations(std::slice::from_ref(&resetting_station), &reading)?
                    .is_empty()
            );
            assert_eq!(source.summary.registered_epochs, 3);
        }
        let current = snapshot(&metadata("2000", &format!("authored-doc-{second}")))?;
        let cut = clock(u64::from(second) * 1_000_000_000)?;
        let reading = ManualClock::new(cut.utc, cut.monotonic);
        for (id, station, storage, ingress, xml) in [
            ("a", STATIONS[0], &a, &mut a_ingress, &current),
            ("b", STATIONS[1], &b, &mut b_ingress, &original),
        ] {
            if id == "b" && second > 0 {
                continue;
            }
            for (index, channel) in CHANNELS.iter().enumerate() {
                let seq = u64::from(second) * 3 + u64::try_from(index)? + 1;
                let input = capture(
                    storage,
                    id,
                    station,
                    seq,
                    frame(station, channel, second, seq, 0)?,
                    "authored-receiver-epochs",
                )?;
                let record = Arc::new(ingress.admit_verified(&input, &[xml])?.record);
                let update = native.ingest(id, record.clone(), &reading)?;
                assert!(update.failure.is_none());
                assert!(matches!(
                    update.input_observation.as_ref().map(|o| &o.disposition),
                    Some(eew_core::ComponentInputDisposition::AcceptedPending)
                ));
                for (closed, _) in &update.retired_groups {
                    assert_eq!(closed.group.station(), STATIONS[0]);
                    source.retire_regional_receiver_group(closed)?;
                    retired += 1;
                }
                source.register(&record, &reading)?;
                if !previous_modes_refused && let Err(error) = legacy.register(&record, &reading) {
                    assert!(matches!(
                        error,
                        eew_backend::BackendError::DevelopmentSourceCapacity { .. }
                    ));
                    previous_modes_refused = true;
                }
                if id == "b" {
                    original_witnesses.push(record);
                }
            }
        }
        let release = clock(u64::from(second) * 1_000_000_000 + 500_000_000)?;
        let reading = ManualClock::new(release.utc, release.monotonic);
        for (_, update) in native.advance(&reading, false)? {
            assert!(update.failure.is_none());
            for (closed, _) in &update.retired_groups {
                assert_eq!(closed.group.station(), STATIONS[0]);
                source.retire_regional_receiver_group(closed)?;
                retired += 1;
            }
        }
        maximum_retained = maximum_retained.max(source.summary.registered_epochs);
    }
    assert_eq!(maximum_retained, 6);
    assert!(previous_modes_refused);
    assert_eq!(legacy.summary.registered_epochs, 256);
    let expected_retirements = if reset_between_documents {
        0
    } else {
        usize::from(DOCUMENTS) - 1
    };
    assert_eq!(retired, expected_retirements);
    let end = clock(u64::from(DOCUMENTS) * 1_000_000_000)?;
    let end = ManualClock::new(end.utc, end.monotonic);
    for original in original_witnesses {
        source.register(&original, &end)?;
        assert_eq!(source.summary.registered_epochs, 6);
    }
    Ok(())
}

#[test]
fn working_motion_withdraws_only_the_selected_cut_and_reopens_retired_metadata_at_new_time()
-> Result<(), Box<dyn Error>> {
    use eew_protocol::{Lifecycle, ProductKind};
    let root = TempDir::new()?;
    let storage = Arc::new(FilesystemCaptureStorage::new(root.path())?);
    let mut ingress = connection("a", root.path())?.ingress()?;
    let assignments = vec![(SeedLinkStationKey::new("XF", "REG01")?, "a".to_owned())];
    let mut runtime =
        RegionalStationRuntime::new_with_working_retirement(assignments, producer()?)?;
    runtime.enable_recorded_motion("recorded.motion", UtcTimestamp::from_unix_nanos(ORIGIN)?)?;
    let mut history = std::collections::BTreeMap::new();
    // Return to the initial metadata after the finite publisher's 64-group capacity.
    for second in 0..70_u8 {
        let reading = clock((u64::from(second) + 1) * 1_000_000_000)?;
        let now = ManualClock::new(reading.utc, reading.monotonic);
        let document = if second >= 67 { 0 } else { second };
        let snapshot = snapshot(&metadata("2000", &format!("authored-epoch-{document}")))?;
        let mut products = Vec::new();
        for (index, channel) in CHANNELS.iter().enumerate() {
            let sequence = u64::from(second) * 3 + u64::try_from(index)? + 1;
            let captured = capture(
                &storage,
                "a",
                "REG01",
                sequence,
                frame("REG01", channel, second, sequence, 0)?,
                "motion-run",
            )?;
            let record = Arc::new(ingress.admit_verified(&captured, &[&snapshot])?.record);
            let update = runtime.ingest("a", record, &now)?;
            assert!(update.failure.is_none(), "{:?}", update.failure);
            products.extend(update.products);
        }
        let reading = clock((u64::from(second) + 1) * 1_000_000_000 + 500_000_000)?;
        let tick = ManualClock::new(reading.utc, reading.monotonic);
        for (_, update) in runtime.advance(&tick, false)? {
            assert!(update.failure.is_none(), "{:?}", update.failure);
            products.extend(update.products);
        }
        if second == 68 {
            assert!(runtime.invalidate_connection("a").is_err());
            assert!(runtime.withdraw_recorded_motion("b", &tick)?.is_empty());
            let withdrawn = runtime.withdraw_recorded_motion("a", &tick)?;
            assert_eq!(withdrawn.len(), 1);
            assert!(
                withdrawn[0]
                    .status_reason
                    .as_ref()
                    .is_some_and(|s| s.contains("connection loss"))
            );
            products.extend(withdrawn);
            assert!(runtime.withdraw_recorded_motion("a", &tick)?.is_empty());
            runtime.invalidate_connection("a")?;
        }
        if second == 69 {
            for (_, update) in runtime.advance(&tick, true)? {
                assert!(update.failure.is_none());
                products.extend(update.products);
            }
        }
        for p in products
            .into_iter()
            .filter(|p| p.product_kind == ProductKind::StationGroundMotion)
        {
            assert!(p.payload["location"].is_object());
            assert_eq!(p.payload["warning_capability"], false);
            if let Some(prior) = history.insert(p.product_id.clone(), p.clone()) {
                assert_eq!(prior.lifecycle, Lifecycle::Active);
                assert_eq!(prior.revision.next(), Some(p.revision));
                if p.lifecycle == Lifecycle::Expired {
                    assert_eq!(prior.payload, p.payload);
                }
            } else {
                assert_eq!(p.revision.get(), 1);
                assert_eq!(p.lifecycle, Lifecycle::Active);
            }
        }
        assert_eq!(
            history
                .values()
                .filter(|p| p.lifecycle == Lifecycle::Active)
                .count(),
            usize::from(second < 68)
        );
    }
    assert_eq!(
        runtime.summaries()[0]
            .motion
            .as_ref()
            .ok_or("motion summary")?
            .expiry_products,
        69
    );
    assert_eq!(history.len(), 69);
    assert_eq!(
        history
            .values()
            .filter(|p| p.status_reason.as_deref() == Some("superseded station metadata retired"))
            .count(),
        67
    );
    assert_eq!(runtime.summaries()[0].processing.continuity_resets, 1);
    Ok(())
}

#[test]
fn a_refused_motion_batch_withdraws_the_last_returned_revision_and_preserves_the_other_station()
-> Result<(), Box<dyn Error>> {
    use eew_protocol::{Lifecycle, ProductKind};
    let root = TempDir::new()?;
    let snapshot = snapshot(&metadata("2000", "motion-causal-boundary"))?;
    let mut runtime = RegionalStationRuntime::new_with_working_retirement(
        vec![
            (SeedLinkStationKey::new("XF", "REG01")?, "a".to_owned()),
            (SeedLinkStationKey::new("XF", "REG02")?, "b".to_owned()),
        ],
        producer()?,
    )?;
    runtime.enable_recorded_motion("authored.fault", UtcTimestamp::from_unix_nanos(ORIGIN)?)?;
    let mut inputs = Vec::new();
    for (id, station) in [("a", "REG01"), ("b", "REG02")] {
        let storage = Arc::new(FilesystemCaptureStorage::new(root.path().join(id))?);
        let ingress = connection(id, storage.root())?.ingress()?;
        inputs.push((id, station, storage, ingress));
    }
    let mut heads = std::collections::BTreeMap::new();
    let mut refusals = 0;
    for turn in 0..4_u8 {
        let reading = clock((u64::from(turn) + 2) * 1_000_000_000)?;
        let now = ManualClock::new(reading.utc, reading.monotonic);
        for (id, station, storage, ingress) in &mut inputs {
            // An actual future sample makes motion publication causally impossible.
            let second = if *id == "a" && turn == 3 { 40 } else { turn };
            for (index, channel) in CHANNELS.iter().enumerate() {
                let seq = u64::from(turn) * 3 + u64::try_from(index)? + 1;
                let cap = capture(
                    storage,
                    id,
                    station,
                    seq,
                    frame(station, channel, second, seq, 0)?,
                    "original",
                )?;
                let update = runtime.ingest(
                    id,
                    Arc::new(ingress.admit_verified(&cap, &[&snapshot])?.record),
                    &now,
                )?;
                assert!(update.failure.is_none(), "{:?}", update.failure);
            }
        }
        let reading = clock((u64::from(turn) + 2) * 1_000_000_000 + 500_000_000)?;
        let now = ManualClock::new(reading.utc, reading.monotonic);
        for (key, update) in runtime.advance(&now, false)? {
            assert!(update.failure.is_none());
            if let Some(reason) = update.motion_failure {
                assert_eq!(turn, 3);
                assert_eq!(key.station(), "REG01");
                assert!(reason.contains("precede"), "{reason}");
                refusals += 1;
                let terminal = update
                    .products
                    .first()
                    .ok_or("failed cut has no terminal")?;
                let prior: &eew_protocol::ProductEnvelope =
                    heads.get(key.station()).ok_or("missing active head")?;
                assert_eq!(update.products.len(), 1);
                assert_eq!(terminal.product_id, prior.product_id);
                assert_eq!(Some(terminal.revision), prior.revision.next());
                assert_eq!(terminal.payload, prior.payload);
                assert_eq!(terminal.lifecycle, Lifecycle::Expired);
            } else {
                for product in update
                    .products
                    .into_iter()
                    .filter(|p| p.product_kind == ProductKind::StationGroundMotion)
                {
                    assert_eq!(product.lifecycle, Lifecycle::Active);
                    heads.insert(key.station().to_owned(), product);
                }
            }
        }
    }
    assert_eq!(refusals, 1);
    assert!(
        runtime
            .summaries()
            .iter()
            .all(|s| s.processing.frames_consumed == 4 && s.runtime_failure.is_none())
    );
    assert_eq!(heads["REG02"].revision.get(), 4);
    let reading = clock(7_000_000_000)?;
    let now = ManualClock::new(reading.utc, reading.monotonic);
    assert!(runtime.withdraw_recorded_motion("a", &now)?.is_empty());
    runtime.invalidate_connection("a")?;
    let b = runtime.withdraw_recorded_motion("b", &now)?;
    assert_eq!(b.len(), 1);
    assert_eq!(b[0].payload, heads["REG02"].payload);
    Ok(())
}

#[test]
fn actual_pending_overload_recovers_with_closed_progress_and_explicit_discard_count()
-> Result<(), Box<dyn Error>> {
    let root = TempDir::new()?;
    let a = Arc::new(FilesystemCaptureStorage::new(root.path())?);
    let mut ingress = connection("a", a.root())?.ingress()?;
    let key = SeedLinkStationKey::new("XF", "REG01")?;
    let mut runtime = RegionalStationRuntime::new_with_working_retirement(
        vec![(key, "a".to_owned())],
        producer()?,
    )?;
    let reading = clock(0)?;
    let now = ManualClock::new(reading.utc, reading.monotonic);
    let mut failed = false;
    for second in 0..33_u8 {
        let metadata = snapshot(&metadata("2000", &format!("authored-burst-{second}")))?;
        let sequence = u64::from(second) + 1;
        let captured = capture(
            &a,
            "a",
            "REG01",
            sequence,
            frame("REG01", "HHZ", second, sequence, 0)?,
            "burst",
        )?;
        let record = Arc::new(ingress.admit_verified(&captured, &[&metadata])?.record);
        let update = runtime.ingest("a", record, &now)?;
        failed = update.failure.is_some();
        assert_eq!(
            failed,
            second == 32,
            "a full active horizon remains a refusal"
        );
    }
    assert!(failed);
    runtime.invalidate_connection("a")?;
    let after_loss = runtime.summaries();
    let state = after_loss[0]
        .working_state
        .as_ref()
        .ok_or("working state")?;
    assert_eq!(state["discarded_pending_records"], 32);
    assert_eq!(state["tracked_component_groups"], 0);
    assert_eq!(
        state["closed_progress"]
            .as_array()
            .ok_or("closed progress")?
            .len(),
        0
    );
    let metadata = snapshot(&metadata("2000", "authored-after-burst"))?;
    let captured = capture(
        &a,
        "a",
        "REG01",
        100,
        frame("REG01", "HHZ", 33, 100, 0)?,
        "after-burst",
    )?;
    let record = Arc::new(ingress.admit_verified(&captured, &[&metadata])?.record);
    let reading = clock(1_000_000_000)?;
    let now = ManualClock::new(reading.utc, reading.monotonic);
    assert!(runtime.ingest("a", record, &now)?.failure.is_none());
    let reading = clock(2_000_000_000)?;
    let now = ManualClock::new(reading.utc, reading.monotonic);
    assert!(
        runtime
            .advance(&now, false)?
            .iter()
            .all(|(_, update)| update.failure.is_none())
    );
    assert_eq!(runtime.summaries()[0].processing.continuity_resets, 1);
    Ok(())
}

#[test]
fn subscription_identity_and_sequence_refusals_do_not_advance_other_stations()
-> Result<(), Box<dyn Error>> {
    let root = TempDir::new()?;
    let storage = Arc::new(FilesystemCaptureStorage::new(root.path())?);
    let mut ingress = connection("a", root.path())?.ingress()?;
    let metadata = snapshot(&metadata("2000", "admission"))?;
    let first = capture(
        &storage,
        "a",
        "REG01",
        10,
        frame("REG01", "HHZ", 0, 10, 0)?,
        "one",
    )?;
    ingress.admit_verified(&first, &[&metadata])?;
    let conflict = capture(
        &storage,
        "a",
        "REG01",
        10,
        frame("REG01", "HHZ", 0, 10, 1)?,
        "two",
    )?;
    assert!(matches!(
        ingress.admit_verified(&conflict, &[]),
        Err(eew_core::SeedLinkIngressError::SequenceConflict)
    ));
    let wrong_provider = capture(
        &storage,
        "b",
        "REG02",
        20,
        frame("REG02", "HHZ", 0, 20, 0)?,
        "two",
    )?;
    assert!(matches!(
        ingress.admit_verified(&wrong_provider, &[&metadata]),
        Err(eew_core::SeedLinkIngressError::ConnectionIdentity)
    ));
    let wire_disagreement = capture(
        &storage,
        "a",
        "REG02",
        21,
        frame("REG03", "HHZ", 0, 21, 0)?,
        "two",
    )?;
    assert!(
        ingress
            .admit_verified(&wire_disagreement, &[&metadata])
            .is_err()
    );
    let mut selectors = connection("a", root.path())?;
    selectors.subscriptions[0].selectors = vec!["00_H_H_N.3D".to_owned()];
    let mut selected = selectors.ingress()?;
    assert!(matches!(
        selected.admit_verified(&first, &[&metadata]),
        Err(eew_core::SeedLinkIngressError::Selector)
    ));
    selectors.subscriptions[0].selectors = vec!["00_H_H_?.3D".to_owned()];
    assert!(selectors.ingress().is_err());
    assert_eq!(
        ingress
            .resume()
            .cursor(&SeedLinkStationKey::new("XF", "REG01")?),
        Some(10)
    );
    assert_eq!(
        ingress
            .resume()
            .cursor(&SeedLinkStationKey::new("XF", "REG02")?),
        None
    );
    let other = capture(
        &storage,
        "a",
        "REG02",
        10,
        frame("REG02", "HHZ", 0, 10, 0)?,
        "two",
    )?;
    assert!(matches!(
        ingress.admit_verified(&other, &[&metadata])?.sequence,
        eew_ingest::SequenceDisposition::First { current: 10 }
    ));
    let repeated = ingress.admit_verified(&first, &[&metadata])?;
    assert!(matches!(
        repeated.sequence,
        eew_ingest::SequenceDisposition::Duplicate { sequence: 10 }
    ));
    Ok(())
}

#[test]
fn a_refused_raw_receipt_fences_conflicting_reuse_without_advancing_admission()
-> Result<(), Box<dyn Error>> {
    use eew_core::{NormalizationError, SeedLinkIngressError};
    use eew_ingest::SequenceDisposition;

    let root = TempDir::new()?;
    let storage = Arc::new(FilesystemCaptureStorage::new(root.path().join("original"))?);
    let alternate = Arc::new(FilesystemCaptureStorage::new(
        root.path().join("alternate"),
    )?);
    let mut ingress = connection("a", storage.root())?.ingress()?;
    let metadata = snapshot(&metadata("2000", "authored verified transport custody"))?;
    let station = SeedLinkStationKey::new("XF", "REG01")?;
    let admit =
        |sequence, second, change, storage: &Arc<FilesystemCaptureStorage>, session: &str| {
            capture(
                storage,
                "a",
                "REG01",
                sequence,
                frame("REG01", "HHZ", second, sequence, change)?,
                session,
            )
        };

    let first = admit(10, 0, 0, &storage, "predecessor")?;
    ingress.admit_verified(&first, &[&metadata])?;
    let refused = admit(12, 2, 0, &storage, "current")?;
    assert!(matches!(
        ingress.admit_verified(&refused, &[]),
        Err(SeedLinkIngressError::Normalization(
            NormalizationError::MissingEpoch { .. }
        ))
    ));
    assert_eq!(ingress.resume().cursor(&station), Some(10));

    // A late original can still fill the scientific cursor behind the verified
    // wire receipt. It does not replace the newer wire payload on that route.
    let late = admit(11, 1, 0, &storage, "predecessor")?;
    assert!(matches!(
        ingress.admit_verified(&late, &[&metadata])?.sequence,
        SequenceDisposition::Contiguous {
            previous: 10,
            current: 11
        }
    ));
    let other = capture(
        &storage,
        "a",
        "REG02",
        12,
        frame("REG02", "HHZ", 2, 12, 0)?,
        "same-transport-session",
    )?;
    assert!(matches!(
        ingress.admit_verified(&other, &[&metadata])?.sequence,
        SequenceDisposition::First { current: 12 }
    ));
    let conflict = admit(12, 2, 1, &alternate, "current")?;
    assert_eq!(conflict.receipt().record_id, refused.receipt().record_id);
    assert_ne!(
        conflict.receipt().payload_sha256,
        refused.receipt().payload_sha256
    );
    assert!(matches!(
        ingress.admit_verified(&conflict, &[&metadata]),
        Err(SeedLinkIngressError::SequenceConflict)
    ));
    assert_eq!(ingress.resume().cursor(&station), Some(11));

    let retry = ingress.admit_verified(&refused, &[&metadata])?;
    assert!(matches!(
        retry.sequence,
        SequenceDisposition::Contiguous {
            previous: 11,
            current: 12
        }
    ));
    assert_eq!(retry.record.input_record_id(), refused.receipt().record_id);
    assert_eq!(ingress.resume().cursor(&station), Some(12));

    // A separate later session can supply an original below the unresolved
    // raw frontier while still preceding the next scientific admission.
    let ahead = admit(14, 4, 0, &storage, "current")?;
    assert!(matches!(
        ingress.admit_verified(&ahead, &[]),
        Err(SeedLinkIngressError::Normalization(
            NormalizationError::MissingEpoch { .. }
        ))
    ));
    let successor = admit(13, 3, 0, &storage, "successor")?;
    assert!(matches!(
        ingress.admit_verified(&successor, &[]),
        Err(SeedLinkIngressError::Normalization(
            NormalizationError::MissingEpoch { .. }
        ))
    ));
    let changed = admit(13, 3, 1, &alternate, "successor")?;
    assert!(matches!(
        ingress.admit_verified(&changed, &[&metadata]),
        Err(SeedLinkIngressError::SequenceConflict)
    ));
    ingress.admit_verified(&successor, &[&metadata])?;
    let confirmed_new_session = admit(14, 4, 1, &storage, "successor")?;
    assert!(matches!(
        ingress
            .admit_verified(&confirmed_new_session, &[&metadata])?
            .sequence,
        SequenceDisposition::Contiguous {
            previous: 13,
            current: 14
        }
    ));
    Ok(())
}

#[test]
fn authority_clock_failure_remains_global_and_latched() -> Result<(), Box<dyn Error>> {
    let assignments = STATIONS
        .iter()
        .map(|s| Ok((SeedLinkStationKey::new("XF", *s)?, "a".to_owned())))
        .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
    let mut runtime = RegionalStationRuntime::new(assignments, producer()?)?;
    let late = ManualClock::new(clock(20)?.utc, clock(20)?.monotonic);
    runtime.advance(&late, false)?;
    let early = ManualClock::new(clock(10)?.utc, clock(10)?.monotonic);
    assert!(runtime.advance(&early, false).is_err());
    assert!(runtime.advance(&late, false).is_err());
    Ok(())
}

#[test]
fn a_clock_failure_inside_a_station_kernel_is_global() -> Result<(), Box<dyn Error>> {
    struct FailsInside(std::sync::atomic::AtomicU64);
    impl eew_core::Clock for FailsInside {
        fn now(&self) -> Result<ClockReading, eew_core::ClockError> {
            if self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0 {
                Ok(ClockReading {
                    utc: ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(ORIGIN)?),
                    monotonic: MonotonicTimestamp::from_nanos(10),
                })
            } else {
                Err(eew_core::ClockError::Overflow)
            }
        }
    }
    let assignments = STATIONS
        .iter()
        .map(|s| Ok((SeedLinkStationKey::new("XF", *s)?, "a".to_owned())))
        .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
    let mut runtime = RegionalStationRuntime::new(assignments, producer()?)?;
    assert!(
        runtime
            .advance(&FailsInside(std::sync::atomic::AtomicU64::new(0)), false)
            .is_err()
    );
    let now = ManualClock::new(clock(10)?.utc, clock(10)?.monotonic);
    assert!(runtime.advance(&now, false).is_err());
    let mut motion_runtime = RegionalStationRuntime::new_with_working_retirement(
        vec![(SeedLinkStationKey::new("XF", "REG01")?, "a".to_owned())],
        producer()?,
    )?;
    motion_runtime
        .enable_recorded_motion("clock.refusal", UtcTimestamp::from_unix_nanos(ORIGIN)?)?;
    assert!(
        motion_runtime
            .withdraw_recorded_motion("a", &FailsInside(std::sync::atomic::AtomicU64::new(0)))
            .is_err()
    );
    assert!(motion_runtime.advance(&now, false).is_err());
    Ok(())
}

async fn line(
    stream: &mut tokio::io::DuplexStream,
) -> Result<String, Box<dyn Error + Send + Sync>> {
    let mut bytes = Vec::new();
    loop {
        let byte = stream.read_u8().await?;
        if byte == b'\n' {
            break;
        }
        bytes.push(byte);
        if bytes.len() > 512 {
            return Err("oversized command".into());
        }
    }
    Ok(String::from_utf8(bytes)?.trim_end_matches('\r').to_owned())
}

#[tokio::test]
async fn multiplexed_negotiation_and_resume_use_the_actual_transport() -> Result<(), Box<dyn Error>>
{
    let root = TempDir::new()?;
    let storage = Arc::new(FilesystemCaptureStorage::new(root.path())?);
    let mut ingress = connection("a", root.path())?.ingress()?;
    let metadata = snapshot(&metadata("2000", "loopback"))?;
    for (station, seq) in [("REG01", 7), ("REG02", 31)] {
        let verified = capture(
            &storage,
            "a",
            station,
            seq,
            frame(station, "HHZ", 0, seq, 0)?,
            "before-reconnect",
        )?;
        ingress.admit_verified(&verified, &[&metadata])?;
    }
    let (client, mut server) = tokio::io::duplex(16384);
    let next = frame("REG03", "HHZ", 0, 55, 0)?;
    let expected = next.clone();
    let worker = tokio::spawn(async move {
        let mut observed = vec![line(&mut server).await?];
        server
            .write_all(b"SeedLink v4.0 (Authored/1.0) :: SLPROTO:4.0\r\nAuthored regional test\r\n")
            .await?;
        loop {
            let command = line(&mut server).await?;
            let end = command == "END";
            observed.push(command);
            if end {
                server.write_all(&next).await?;
                break;
            }
            server.write_all(b"OK\r\n").await?;
        }
        Ok::<_, Box<dyn Error + Send + Sync>>(observed)
    });
    let mut session =
        negotiate_seedlink_stream(client, ingress.session(), ingress.resume()).await?;
    let received = session.next_frame().await?;
    assert_eq!(received.raw_bytes(), expected);
    let verified = capture(
        &storage,
        "a",
        "REG03",
        55,
        received.raw_bytes().to_vec(),
        "after-reconnect",
    )?;
    let admitted = ingress.admit_verified(&verified, &[&metadata])?;
    assert_eq!(admitted.station, SeedLinkStationKey::new("XF", "REG03")?);
    let observed = worker.await?.map_err(|e| e.to_string())?;
    assert_eq!(observed.first().map(String::as_str), Some("HELLO"));
    assert_eq!(
        observed
            .iter()
            .filter(|s| s.starts_with("STATION "))
            .count(),
        6
    );
    for (station, cursor) in [("REG01", Some(7)), ("REG02", Some(31)), ("REG03", None)] {
        let index = observed
            .iter()
            .position(|s| s == &format!("STATION XF_{station}"))
            .ok_or("station command")?;
        assert_eq!(
            observed.get(index + 4),
            Some(&cursor.map_or("DATA".to_owned(), |n| format!("DATA {n}")))
        );
        assert_eq!(
            &observed[index + 1..index + 4],
            &[
                "SELECT 00_H_H_Z.3D",
                "SELECT 00_H_H_N.3D",
                "SELECT 00_H_H_E.3D"
            ]
        );
    }
    assert_eq!(
        ingress
            .resume()
            .cursor(&SeedLinkStationKey::new("XF", "REG03")?),
        Some(55)
    );
    Ok(())
}

#[test]
fn fdsn_v4_literal_stream_and_format_vectors_are_not_compact_legacy_selectors()
-> Result<(), Box<dyn Error>> {
    // Derived independently from the FDSN protocol's Station ID and stream ID,
    // Pattern matching, reserved-format table, and SELECT sections (2026-11-14):
    // https://docs.fdsn.org/projects/seedlink/en/latest/protocol.html
    let root = TempDir::new()?;
    let storage = Arc::new(FilesystemCaptureStorage::new(root.path())?);
    for (index, (location, mini2, selector)) in [
        ("00", true, "00_H_H_Z.2D"),
        ("", true, "_H_H_Z.2D"),
        ("00", false, "00_H_H_Z.3D"),
        ("", false, "_H_H_Z.3D"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut config = connection("a", root.path())?;
        config.subscriptions.truncate(1);
        config.subscriptions[0].selectors = vec![selector.to_owned()];
        let mut ingress = config.ingress()?;
        let metadata = snapshot(&metadata("2000", "literal-spec-vector").replace(
            "locationCode=\"00\"",
            &format!("locationCode=\"{location}\""),
        ))?;
        let record = if mini2 {
            MseedRecord::new().with_record_length(512)
        } else {
            MseedRecord::new_v3()
        };
        let payload = encode(
            &record
                .with_nslc("XF", "REG01", location, "HHZ")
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
                .with_samples(Samples::Int(vec![1, 2, 3, 4, 5, 6, 7, 8])),
        )?;
        let seq = u64::try_from(index)? + 1;
        let mut bytes = if mini2 {
            b"SE2D".to_vec()
        } else {
            b"SE3D".to_vec()
        };
        bytes.extend_from_slice(&u32::try_from(payload.len())?.to_le_bytes());
        bytes.extend_from_slice(&seq.to_le_bytes());
        bytes.push(8);
        bytes.extend_from_slice(b"XF_REG01");
        bytes.extend_from_slice(&payload);
        let source = format!("SEEDLINK:XF_REG01:{selector}");
        let raw = RawTransportRecord::new(
            RawRecordMetadata::new(
                RecordIdentity::new(
                    ProviderId::new("provider-a")?,
                    EndpointId::new("seedlink4+plaintext://a.invalid:18000")?,
                    TransportSessionId::new(format!("spec-{index}"))?,
                    SourceIdentity::new(&source, &source)?,
                    RecordSequence::new(seq)?,
                ),
                clock(0)?.utc,
                clock(0)?.monotonic,
                EvidenceClass::SyntheticFaultInjection,
            ),
            bytes,
        )?;
        let receipt = CaptureWriter::new(storage.clone()).capture(&raw)?;
        let verified = verify_manifest_file(storage.as_ref(), &receipt.manifest_file)?;
        assert_eq!(
            ingress
                .admit_verified(&verified, &[&metadata])?
                .record
                .admitted_miniseed()
                .source()
                .location(),
            location
        );
        config.subscriptions[0].selectors = vec![selector.replace(
            if mini2 { ".2D" } else { ".3D" },
            if mini2 { ".3D" } else { ".2D" },
        )];
        let mut wrong_format = config.ingress()?;
        assert!(matches!(
            wrong_format.admit_verified(&verified, &[&metadata]),
            Err(eew_core::SeedLinkIngressError::Selector)
        ));
        assert_eq!(
            wrong_format
                .resume()
                .cursor(&SeedLinkStationKey::new("XF", "REG01")?),
            None
        );
    }
    for invalid in [
        "00_HHZ.D",
        "_HHZ.D",
        "00_H_H_Z.D",
        "00_H_H_Z.2",
        "00_H_H_Z.3E",
        "00_H_H_?.3D",
        "00_H_H_Z.3D:3",
    ] {
        let mut config = connection("a", root.path())?;
        config.subscriptions[0].selectors = vec![invalid.to_owned()];
        assert!(
            config.ingress().is_err(),
            "accepted unsupported exact selector {invalid}"
        );
    }
    Ok(())
}

#[test]
#[ignore = "permitted retained development session; set EEW_REGIONAL_NATURAL_SESSION and EEW_REGIONAL_NATURAL_RESULT; no acquisition"]
fn regional_routing_preserves_existing_natural_station_results() -> Result<(), Box<dyn Error>> {
    use eew_backend::live_station::DevelopmentStationProcessor;
    use std::collections::BTreeMap;

    let progress = |stage: &str| -> Result<(), Box<dyn Error>> {
        let output = std::env::var("EEW_REGIONAL_NATURAL_RESULT")?;
        std::fs::write(format!("{output}.progress"), stage)?;
        Ok(())
    };

    progress("verifying pinned session")?;
    let path = std::env::var("EEW_REGIONAL_NATURAL_SESSION")?;
    let mut session = eew_backend::historical::verify_file_path(Path::new(&path))?;
    assert_ne!(
        session.descriptor().evidence_class,
        "synthetic_fault_injection"
    );
    let origin = session.descriptor().start_unix_nanos;
    let descriptor_hash = format!("{:x}", Sha256::digest(std::fs::read(&path)?));
    progress("reading original archive")?;
    let archive = eew_backend::read_session(&mut session)?;
    assert_eq!(archive.records_not_normalized(), 0);
    assert_eq!(archive.records_beyond_detection_limit(), 0);
    let mut selected: Vec<_> = archive
        .normalized()
        .iter()
        .filter(|r| {
            let record = r.admitted_miniseed();
            record.start_time_utc().unix_nanos() >= origin
                && record.expected_next_sample_time_utc().unix_nanos() <= origin + 120_000_000_000
        })
        .cloned()
        .collect();
    selected.sort_by(|a, b| {
        let (a, b) = (a.admitted_miniseed(), b.admitted_miniseed());
        (
            a.expected_next_sample_time_utc(),
            a.source().source().canonical(),
            a.start_time_utc(),
        )
            .cmp(&(
                b.expected_next_sample_time_utc(),
                b.source().source().canonical(),
                b.start_time_utc(),
            ))
    });
    assert!(!selected.is_empty());
    let mut baseline = BTreeMap::new();
    progress("creating independent station baselines")?;
    for record in &selected {
        let source = record.admitted_miniseed().source();
        let key = SeedLinkStationKey::new(source.network(), source.station())?;
        if let std::collections::btree_map::Entry::Vacant(entry) = baseline.entry(key) {
            entry.insert(DevelopmentStationProcessor::new(producer()?)?);
        }
    }
    assert_eq!(baseline.len(), 6);
    let assignments = baseline
        .keys()
        .map(|k| (k.clone(), "retained-archive".to_owned()))
        .collect();
    let mut runtime = RegionalStationRuntime::new(assignments, producer()?)?;
    let mut expected = Vec::new();
    let mut actual = Vec::new();
    let mut original_inputs = Sha256::new();
    let mut last = 0_u64;
    for (index, record) in selected.iter().enumerate() {
        if index % 100 == 0 {
            progress(&format!("processing record {index} of {}", selected.len()))?;
        }
        let source = record.admitted_miniseed().source();
        let key = SeedLinkStationKey::new(source.network(), source.station())?;
        let end = record.admitted_miniseed().expected_next_sample_time_utc();
        let mono = u64::try_from(end.unix_nanos() - origin)?;
        let now = ManualClock::new(
            ServerReceiptTimestamp::new(end),
            MonotonicTimestamp::from_nanos(mono),
        );
        original_inputs.update(serde_json::to_vec(&record.summary())?);
        expected.extend(
            baseline
                .get_mut(&key)
                .ok_or("baseline station")?
                .ingest(record, &now)?,
        );
        let update = runtime.ingest("retained-archive", Arc::clone(record), &now)?;
        assert_eq!(update.disposition, RegionalDeliveryDisposition::Processed);
        assert!(update.failure.is_none());
        actual.extend(update.products);
        last = mono;
    }
    let final_mono = last + 10_000_000_000;
    let now = ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
            origin + i64::try_from(final_mono)?,
        )?),
        MonotonicTimestamp::from_nanos(final_mono),
    );
    progress("finishing station baselines")?;
    for processor in baseline.values_mut() {
        expected.extend(processor.finish(&now)?);
    }
    progress("finishing regional stations")?;
    for (_, update) in runtime.advance(&now, true)? {
        assert!(update.failure.is_none());
        actual.extend(update.products);
    }
    progress("comparing original native products and summaries")?;
    assert_eq!(expected, actual);
    let summaries = runtime.summaries();
    for summary in &summaries {
        assert_eq!(
            &summary.processing,
            baseline
                .get(&SeedLinkStationKey::new(
                    &summary.network,
                    &summary.station
                )?)
                .ok_or("summary baseline")?
                .summary()
        );
    }
    assert!(summaries.iter().any(|s| s.processing.frames_available > 0));
    let result = json!({"schema_version":"eew.recorded-regional-natural-check/1", "evidence_class":"historical_scientific_replay", "availability_clock":"authored sample-end order and processing clocks; original archive receipts unchanged", "descriptor_sha256":descriptor_hash, "records":selected.len(), "stations":summaries, "original_normalization_summaries_sha256":format!("{:x}",original_inputs.finalize()), "native_products":actual.len(), "native_products_sha256":format!("{:x}",Sha256::digest(serde_json::to_vec(&actual)?)), "literal_products_and_station_summaries_equal":true, "provider_contacted":false, "warning_capability":false, "qualification":"station routing equivalence only; does not qualify recorded SeedLink transport, performance, phase truth, source support, or latency"});
    let output = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(std::env::var("EEW_REGIONAL_NATURAL_RESULT")?)?;
    serde_json::to_writer_pretty(output, &result)?;
    progress("complete")?;
    Ok(())
}

#[test]
fn source_receiver_epochs_remain_bounded_inside_one_metadata_document() -> Result<(), Box<dyn Error>>
{
    use eew_backend::source::live::Publisher;

    const SECONDS: u8 = 87;
    let root = TempDir::new()?;
    let storage = Arc::new(FilesystemCaptureStorage::new(root.path())?);
    let mut ingress = connection("a", storage.root())?.ingress()?;
    let station = STATIONS[0];
    let xml = regional_fixture::metadata_with_triplet_epochs(station, SECONDS, false)?;
    let document = snapshot(&xml)?;
    assert_eq!(
        document.catalog().epochs().len(),
        usize::from(SECONDS) * CHANNELS.len()
    );

    let producer = producer()?;
    let mut native = RegionalStationRuntime::new_with_working_retirement(
        vec![(SeedLinkStationKey::new("XF", station)?, "a".to_owned())],
        producer.clone(),
    )?;
    let config = serde_json::to_vec(&regional_fixture::source_config())?;
    let mut source = Publisher::new_regional(
        &producer,
        &config,
        "authored.regional.one_document",
        clock(0)?.utc.utc(),
    )?;
    for second in 0..SECONDS {
        let cut = clock(u64::from(second) * 1_000_000_000)?;
        let reading = ManualClock::new(cut.utc, cut.monotonic);
        let source_utc = match second {
            10 => clock(130_000_000_000)?.utc,
            32 => clock(17_000_000_000)?.utc,
            _ => cut.utc,
        };
        let source_clock = ManualClock::new(source_utc, cut.monotonic);
        for (index, channel) in CHANNELS.iter().enumerate() {
            let sequence = u64::from(second) * 3 + u64::try_from(index)? + 1;
            let input = capture(
                &storage,
                "a",
                station,
                sequence,
                frame(station, channel, second, sequence, 0)?,
                "authored-one-document-epochs",
            )?;
            let record = Arc::new(ingress.admit_verified(&input, &[&document])?.record);
            let update = native.ingest("a", record.clone(), &reading)?;
            assert!(update.failure.is_none(), "{:?}", update.failure);
            assert!(matches!(
                update.input_observation.as_ref().map(|o| &o.disposition),
                Some(eew_core::ComponentInputDisposition::AcceptedPending)
            ));
            assert!(update.retired_groups.is_empty());
            let observation = update
                .input_observation
                .ok_or("accepted sample observation")?;
            let preceding = second
                .checked_sub(1)
                .map(|s| clock(u64::from(s) * 1_000_000_000));
            assert_eq!(
                observation.prior_finalized_start_utc,
                preceding.transpose()?.map(|reading| reading.utc.utc())
            );
            source.register_with_finalized_progress(
                &record,
                observation.prior_finalized_start_utc,
                &source_clock,
            )?;
        }
        // The preceding waveform cut is one second behind the incoming epoch.
        // A forward UTC jump alone keeps the sample horizon intact, and a
        // backward UTC jump defers reclamation until both clocks agree.
        let retained_seconds = if second == 32 {
            33
        } else {
            (second + 1).min(32)
        };
        assert_eq!(
            source.summary.registered_epochs,
            usize::from(retained_seconds) * CHANNELS.len()
        );
    }

    let sequence = u64::from(SECONDS) * 3 + 1;
    let old = capture(
        &storage,
        "a",
        station,
        sequence,
        frame(station, CHANNELS[0], 0, sequence, 0)?,
        "authored-one-document-epochs",
    )?;
    let old = Arc::new(ingress.admit_verified(&old, &[&document])?.record);
    let late_clock = ManualClock::new(
        clock(0)?.utc,
        clock(u64::from(SECONDS) * 1_000_000_000)?.monotonic,
    );
    let update = native.ingest("a", old, &late_clock)?;
    assert!(update.failure.is_none());
    assert!(update.products.is_empty());
    assert!(matches!(
        update
            .input_observation
            .as_ref()
            .map(|observation| &observation.disposition),
        Some(eew_core::ComponentInputDisposition::Late { .. })
    ));
    assert_eq!(source.summary.registered_epochs, 32 * CHANNELS.len());
    Ok(())
}

#[test]
fn regional_source_recovers_after_all_receiver_entries_are_recent() -> Result<(), Box<dyn Error>> {
    use eew_backend::source::live::{FitRetry, FitWorkLimit, FitWorkTransition, Publisher};

    let root = TempDir::new()?;
    let storage = Arc::new(FilesystemCaptureStorage::new(root.path())?);
    let mut ingress = connection("a", storage.root())?.ingress()?;
    let documents = STATIONS
        .iter()
        .map(|station| {
            snapshot(&regional_fixture::metadata_with_triplet_epochs(
                station, 15, true,
            )?)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let assignments = STATIONS
        .iter()
        .map(|station| SeedLinkStationKey::new("XF", *station).map(|key| (key, "a".to_owned())))
        .collect::<Result<Vec<_>, _>>()?;
    let producer = producer()?;
    let mut native =
        RegionalStationRuntime::new_with_working_retirement(assignments, producer.clone())?;
    let config = serde_json::to_vec(&regional_fixture::source_config())?;
    let mut source = Publisher::new_regional(
        &producer,
        &config,
        "authored.regional.receiver-all-recent",
        clock(0)?.utc.utc(),
    )?;

    let mut refused_epoch = None;
    let mut same_epoch_after_cut = 0;
    let mut accepted = 0;
    let expected_retry = FitRetry {
        limit: FitWorkLimit::ReceiverEpochs,
        retry_at_monotonic: MonotonicTimestamp::from_nanos(44_000_000_000),
    };
    for second in (0..15_u8).chain(45..49) {
        if second == 45 {
            let before = clock(43_999_999_999)?;
            let before = ManualClock::new(before.utc, before.monotonic);
            assert!(source.update(&[], &before)?.is_empty());
            assert_eq!(source.take_fit_work_transition(), None);
            assert_eq!(source.fit_retry(), Some(expected_retry));
            assert_eq!(source.summary.registered_epochs, 256);

            let cut = clock(44_000_000_000)?;
            let cut = ManualClock::new(cut.utc, cut.monotonic);
            assert!(source.update(&[], &cut)?.is_empty());
            assert_eq!(
                source.take_fit_work_transition(),
                Some(FitWorkTransition::Resumed)
            );
            assert_eq!(source.summary.registered_epochs, 0);
            assert_eq!(
                source.receiver_reoffer_at(),
                Some(expected_retry.retry_at_monotonic)
            );
        }
        let reading = clock(u64::from(second) * 1_000_000_000)?;
        let clock = ManualClock::new(reading.utc, reading.monotonic);
        for (station, document) in STATIONS.iter().zip(&documents) {
            for (channel_index, channel) in CHANNELS.iter().enumerate() {
                let sequence = u64::from(second) * 3 + u64::try_from(channel_index)? + 1;
                let wire = frame(station, channel, second, sequence, 0)?;
                let captured = capture(
                    &storage,
                    "a",
                    station,
                    sequence,
                    wire,
                    "authored-all-recent",
                )?;
                let record = Arc::new(ingress.admit_verified(&captured, &[document])?.record);
                let update = native.ingest("a", record.clone(), &clock)?;
                assert!(update.failure.is_none());
                let input = update.input_observation.ok_or("station input")?;
                assert!(matches!(
                    input.disposition,
                    eew_core::ComponentInputDisposition::AcceptedPending
                ));
                assert!(update.retired_groups.is_empty());
                accepted += 1;
                let epoch = record.metadata().epoch().epoch_sha256();
                if second >= 45 && refused_epoch == Some(epoch) {
                    same_epoch_after_cut += 1;
                }
                source.register_with_finalized_progress(
                    &record,
                    input.prior_finalized_start_utc,
                    &clock,
                )?;
                assert!(source.update(&[], &clock)?.is_empty());
                match source.take_fit_work_transition() {
                    Some(FitWorkTransition::Deferred(retry)) => {
                        assert_eq!(
                            (second, *station, *channel, accepted),
                            (14, "REG02", "HHN", 257)
                        );
                        assert_eq!(retry, expected_retry);
                        assert!(!source.summary.onsets.scientific_path_available);
                        assert!(refused_epoch.replace(epoch).is_none());
                    }
                    None => {}
                    other => return Err(format!("unexpected receiver transition {other:?}").into()),
                }
            }
        }
    }
    assert_eq!(accepted, 342);
    assert_eq!(same_epoch_after_cut, 4);
    assert_eq!(source.summary.source.receiver_capacity_refusals, Some(14));
    assert_eq!(source.summary.registered_epochs, 18);
    assert!(source.summary.onsets.scientific_path_available);
    Ok(())
}
