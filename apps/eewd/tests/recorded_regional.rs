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
const STATIONS: [&str; 6] = ["REG01", "REG02", "REG03", "REG04", "REG05", "REG06"];
const CHANNELS: [&str; 3] = ["HHZ", "HHN", "HHE"];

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
#[allow(
    clippy::cast_possible_truncation,
    reason = "the authored bounded waveform is intentionally quantized to digital i32 counts"
)]
fn frame(
    station: &str,
    channel: &str,
    second: u8,
    sequence: u64,
    change: i32,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let values = (0..100_u32)
        .map(|index| {
            let age = u32::from(second) * 100 + index;
            let noise = match index % 5 {
                0 => 2,
                1 => -1,
                2 => 1,
                3 => -2,
                _ => 0,
            };
            if age < 1600 {
                noise + change
            } else {
                let elapsed = f64::from(age - 1600);
                (400.0 * (-elapsed / 60.0).exp() * (elapsed * 0.7).sin()) as i32 + noise + change
            }
        })
        .collect();
    let payload = encode(
        &MseedRecord::new_v3()
            .with_nslc("XF", station, "00", channel)
            .with_start_time(NanoTime {
                year: 2017,
                day: 10,
                hour: 0,
                minute: 0,
                second,
                nanosecond: 0,
            })
            .with_sample_rate(100.0)
            .with_encoding(EncodingFormat::Int32)
            .with_samples(Samples::Int(values)),
    )?;
    let station_id = format!("XF_{station}");
    let mut bytes = b"SE3D".to_vec();
    bytes.extend_from_slice(&u32::try_from(payload.len())?.to_le_bytes());
    bytes.extend_from_slice(&sequence.to_le_bytes());
    bytes.push(u8::try_from(station_id.len())?);
    bytes.extend_from_slice(station_id.as_bytes());
    bytes.extend_from_slice(&payload);
    Ok(bytes)
}
fn capture(
    storage: &Arc<FilesystemCaptureStorage>,
    id: &str,
    station: &str,
    sequence: u64,
    bytes: Vec<u8>,
    session: &str,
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
            clock(1)?.utc,
            clock(1)?.monotonic,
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
fn metadata(sensitivity: &str, source: &str) -> String {
    let stations = STATIONS.iter().zip([34.0,34.01,34.02,34.03,34.04,34.05]).map(|(station, latitude)| {
        let channels = CHANNELS.iter().map(|channel| {
            let (azimuth,dip) = match *channel { "HHZ" => (0,-90), "HHN" => (0,0), _ => (90,0) };
            format!(r#"<Channel code="{channel}" locationCode="00" startDate="2016-01-01T00:00:00Z"><Latitude>{latitude}</Latitude><Longitude>-118</Longitude><Elevation>100</Elevation><Depth>1</Depth><Azimuth>{azimuth}</Azimuth><Dip>{dip}</Dip><SampleRate>100</SampleRate><Response>
<InstrumentSensitivity><Value>{sensitivity}</Value><Frequency>10</Frequency><InputUnits><Name>M/S</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits></InstrumentSensitivity>
<Stage number="1"><PolesZeros><InputUnits><Name>M/S</Name></InputUnits><OutputUnits><Name>V</Name></OutputUnits><PzTransferFunctionType>LAPLACE (RADIANS/SECOND)</PzTransferFunctionType><NormalizationFactor>1.0007860909905932</NormalizationFactor><NormalizationFrequency>10</NormalizationFrequency><Zero number="0"><Real>0</Real><Imaginary>0</Imaginary></Zero><Zero number="1"><Real>0</Real><Imaginary>0</Imaginary></Zero><Pole number="2"><Real>-8.884</Real><Imaginary>-8.887</Imaginary></Pole><Pole number="3"><Real>-8.884</Real><Imaginary>8.887</Imaginary></Pole></PolesZeros><StageGain><Value>2</Value><Frequency>10</Frequency></StageGain></Stage>
<Stage number="2"><PolesZeros><InputUnits><Name>V</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits><PzTransferFunctionType>LAPLACE (RADIANS/SECOND)</PzTransferFunctionType><NormalizationFactor>1</NormalizationFactor><NormalizationFrequency>1</NormalizationFrequency></PolesZeros><StageGain><Value>1000</Value><Frequency>10</Frequency></StageGain></Stage>
</Response></Channel>"#)
        }).collect::<String>();
        format!(r#"<Station code="{station}" startDate="2016-01-01T00:00:00Z"><Latitude>{latitude}</Latitude><Longitude>-118</Longitude><Elevation>100</Elevation><Site><Name>Authored regional fixture</Name></Site>{channels}</Station>"#)
    }).collect::<String>();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2"><Source>{source}</Source><Created>2017-01-01T00:00:00Z</Created><Network code="XF" startDate="2016-01-01T00:00:00Z">{stations}</Network></FDSNStationXML>"#
    )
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
    assert_ne!(redundant.capture(), first.receipt());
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
        ingress.admit_verified(&conflict, &[&metadata]),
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
