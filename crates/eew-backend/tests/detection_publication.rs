//! Detections reaching a client, through the backend a console already speaks to.
//!
//! The console has drawn a healthy station since B1, and the detector path had
//! never run: the archive read produced counts for viewports and discarded the
//! session's StationXML. This drives the whole way through — verify a session,
//! admit its metadata, normalize its records, run the detector-input chain and
//! the station processor, and check that the products appear in the store at
//! the replay position where they happened.
//!
//! The signal is synthetic and the session is written by this test. Planning
//! document 13's rule applies: engineering behaviour, nothing about
//! natural-event accuracy, and no threshold here was selected against data.

use std::{
    error::Error,
    fs,
    path::{Path, PathBuf},
};

use eew_backend::{
    BackendService, FileReference, HISTORICAL_SESSION_SCHEMA, HistoricalSession, ReferenceKind,
};
use eew_protocol::{
    BuildIdentity, COMMAND_SCHEMA, Command, CommandArguments, CommandStatus, CommandType, Limits,
    OpaqueId, PROTOCOL_VERSION, ProducerIdentity, ProductKind, ProtocolTimestamp, Sha256Hex,
};
use miniseed_rs::{EncodingFormat, MseedRecord, NanoTime, Samples, encode};
use sha2::{Digest, Sha256};

const NETWORK: &str = "XF";
const STATION: &str = "DET01";
const LOCATION: &str = "00";
const CHANNELS: [&str; 3] = ["HHZ", "HHN", "HHE"];
const RATE_HZ: f64 = 100.0;
/// 2017-01-10T00:00:00Z, the instant the fixture's records begin.
const ORIGIN_NANOS: i64 = 1_484_006_400_000_000_000;
/// Seconds of quiet before the arrival.
///
/// The detector's unselected configuration warms up for ten seconds, so an
/// arrival inside that can never trigger however large it is.
const QUIET_SECONDS: usize = 16;
const TOTAL_SECONDS: usize = 30;

struct Scratch {
    directory: PathBuf,
}

impl Scratch {
    fn new(name: &str) -> Result<Self, Box<dyn Error>> {
        let directory = std::env::temp_dir().join(name);
        drop(fs::remove_dir_all(&directory));
        fs::create_dir_all(&directory)?;
        Ok(Self { directory })
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.directory));
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Quiet noise, then a steep, linear, impulsive arrival on all three components.
#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    reason = "a synthetic fixture whose counts and amplitudes are small constants"
)]
fn traces() -> [Vec<i32>; 3] {
    let total = TOTAL_SECONDS * 100;
    let onset = QUIET_SECONDS * 100;
    let mut vertical = Vec::with_capacity(total);
    let mut north = Vec::with_capacity(total);
    let mut east = Vec::with_capacity(total);
    for index in 0..total {
        let noise = match index % 5 {
            0 => 2,
            1 => -1,
            2 => 1,
            3 => -2,
            _ => 0,
        };
        if index < onset {
            vertical.push(noise);
            north.push(noise);
            east.push(-noise);
        } else {
            let age = index - onset;
            let envelope = 400.0 * (-(age as f64) / 60.0).exp();
            let swing = envelope * ((age as f64) * 0.7).sin();
            vertical.push(swing as i32 + noise);
            north.push((swing * 0.12) as i32 + noise);
            east.push((swing * 0.09) as i32 - noise);
        }
    }
    [vertical, north, east]
}

/// One second of samples per record, consecutive.
fn channel_object(channel: &str, trace: &[i32]) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut object = Vec::new();
    for second in 0..TOTAL_SECONDS {
        let first = second * 100;
        let record = MseedRecord::new_v3()
            .with_nslc(NETWORK, STATION, LOCATION, channel)
            .with_start_time(NanoTime {
                year: 2017,
                day: 10,
                hour: u8::try_from(second / 3_600)?,
                minute: u8::try_from((second / 60) % 60)?,
                second: u8::try_from(second % 60)?,
                nanosecond: 0,
            })
            .with_sample_rate(RATE_HZ)
            .with_encoding(EncodingFormat::Int32)
            .with_samples(Samples::Int(trace[first..first + 100].to_vec()));
        object.extend_from_slice(&encode(&record)?);
    }
    Ok(object)
}

/// A complete StationXML document with a registered response family.
///
/// The bare `<FDSNStationXML/>` other fixtures use does not admit, and a
/// response with only an instrument sensitivity produces frames with no
/// canonical output: the correction stage refuses an unregistered chain rather
/// than inventing one.
fn metadata_document() -> String {
    let channels: String = CHANNELS
        .iter()
        .map(|channel| {
            let (azimuth, dip) = match *channel {
                "HHZ" => (0.0, -90.0),
                "HHN" => (0.0, 0.0),
                _ => (90.0, 0.0),
            };
            format!(
                r#"<Channel code="{channel}" locationCode="{LOCATION}" startDate="2016-01-01T00:00:00Z">
  <Latitude>34</Latitude><Longitude>-118</Longitude><Elevation>100</Elevation>
  <Depth>1</Depth><Azimuth>{azimuth}</Azimuth><Dip>{dip}</Dip>
  <SampleRate>{RATE_HZ}</SampleRate>
  <Response>
    <InstrumentSensitivity><Value>2000</Value><Frequency>10</Frequency>
      <InputUnits><Name>M/S</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits>
    </InstrumentSensitivity>
    <Stage number="1"><PolesZeros>
      <InputUnits><Name>M/S</Name></InputUnits><OutputUnits><Name>V</Name></OutputUnits>
      <PzTransferFunctionType>LAPLACE (RADIANS/SECOND)</PzTransferFunctionType>
      <NormalizationFactor>1.0007860909905932</NormalizationFactor>
      <NormalizationFrequency>10</NormalizationFrequency>
      <Zero number="0"><Real>0</Real><Imaginary>0</Imaginary></Zero>
      <Zero number="1"><Real>0</Real><Imaginary>0</Imaginary></Zero>
      <Pole number="2"><Real>-8.884</Real><Imaginary>-8.887</Imaginary></Pole>
      <Pole number="3"><Real>-8.884</Real><Imaginary>8.887</Imaginary></Pole>
    </PolesZeros><StageGain><Value>2</Value><Frequency>10</Frequency></StageGain></Stage>
    <Stage number="2"><PolesZeros>
      <InputUnits><Name>V</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits>
      <PzTransferFunctionType>LAPLACE (RADIANS/SECOND)</PzTransferFunctionType>
      <NormalizationFactor>1</NormalizationFactor><NormalizationFrequency>1</NormalizationFrequency>
    </PolesZeros><StageGain><Value>1000</Value><Frequency>10</Frequency></StageGain></Stage>
  </Response>
</Channel>"#
            )
        })
        .collect();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Source>detection-publication</Source>
  <Created>2017-01-01T00:00:00Z</Created>
  <Network code="{NETWORK}" startDate="2016-01-01T00:00:00Z">
    <Station code="{STATION}" startDate="2016-01-01T00:00:00Z">
      <Latitude>34</Latitude><Longitude>-118</Longitude><Elevation>100</Elevation>
      <Site><Name>Detection</Name></Site>{channels}
    </Station>
  </Network>
</FDSNStationXML>"#
    )
}

fn write_session(scratch: &Scratch, declare_metadata_url: bool) -> Result<PathBuf, Box<dyn Error>> {
    let traces = traces();
    let mut files = Vec::new();
    let mut channels = Vec::new();
    for (channel, trace) in CHANNELS.iter().zip(&traces) {
        let bytes = channel_object(channel, trace)?;
        let path = scratch.directory.join(format!("{channel}.ms"));
        fs::write(&path, &bytes)?;
        let canonical = format!("FDSN:{NETWORK}_{STATION}_{LOCATION}_H_H_{}", &channel[2..]);
        channels.push(canonical.clone());
        files.push(FileReference {
            kind: ReferenceKind::WaveformObject,
            path,
            sha256: hex(&Sha256::digest(&bytes)),
            canonical_source: Some(canonical),
        });
    }
    let metadata = metadata_document();
    let metadata_path = scratch.directory.join("station.xml");
    fs::write(&metadata_path, metadata.as_bytes())?;
    files.push(FileReference {
        kind: ReferenceKind::StationMetadata,
        path: metadata_path,
        sha256: hex(&Sha256::digest(metadata.as_bytes())),
        canonical_source: None,
    });

    let descriptor = HistoricalSession {
        schema_version: HISTORICAL_SESSION_SCHEMA.to_owned(),
        session_id: "session.detection.publication".to_owned(),
        evidence_class: "synthetic_fault_injection".to_owned(),
        provider: "test-provider".to_owned(),
        endpoint: "test-endpoint".to_owned(),
        metadata_source_url: declare_metadata_url
            .then(|| "https://example.invalid/test/stationxml".to_owned()),
        start_unix_nanos: ORIGIN_NANOS,
        end_exclusive_unix_nanos: ORIGIN_NANOS + i64::try_from(TOTAL_SECONDS)? * 1_000_000_000,
        channels,
        files,
        external_reference: None,
    };
    let path = scratch.directory.join("session.json");
    fs::write(&path, serde_json::to_vec_pretty(&descriptor)?)?;
    Ok(path)
}

fn id(value: &str) -> Result<OpaqueId, Box<dyn Error>> {
    Ok(OpaqueId::new("test", value)?)
}

const fn limits() -> Limits {
    Limits {
        maximum_message_bytes: 16_777_216,
        maximum_snapshot_products: 10_000,
        maximum_delta_changes: 1_024,
        maximum_waveform_viewport_samples: 262_144,
        journal_capacity: 100_000,
    }
}

fn service() -> Result<BackendService, Box<dyn Error>> {
    Ok(BackendService::new(
        "service.test",
        "epoch.test",
        ProducerIdentity {
            component: "eew-backend".to_owned(),
            build: BuildIdentity {
                build_id: id("build.test")?,
                commit_sha: "0".repeat(40),
                version: "0.1.0-dev".to_owned(),
                target: "test".to_owned(),
                dirty: false,
            },
            configuration_sha256: Sha256Hex::parse(&"0".repeat(64))?,
        },
        ProtocolTimestamp::parse("2026-08-20T00:00:00Z")?,
        limits(),
    )?)
}

/// One command addressed to a named stream epoch.
///
/// Opening a session starts a new epoch, so everything after the open is
/// addressed to the epoch the open handed back.
fn command_in(
    epoch: &str,
    id_text: &str,
    command_type: CommandType,
    arguments: CommandArguments,
) -> Result<Command, Box<dyn Error>> {
    Ok(Command {
        schema_version: COMMAND_SCHEMA.to_owned(),
        protocol_version: PROTOCOL_VERSION.to_owned(),
        message_id: id(&format!("message.{id_text}"))?,
        command_id: id(id_text)?,
        generated_utc: ProtocolTimestamp::parse("2026-08-20T00:00:00Z")?,
        client_instance_id: id("console.1")?,
        expected_service_instance_id: id("service.test")?,
        expected_stream_epoch: id(epoch)?,
        command_type,
        arguments,
    })
}

fn command(
    id_text: &str,
    command_type: CommandType,
    arguments: CommandArguments,
) -> Result<Command, Box<dyn Error>> {
    command_in("epoch.test", id_text, command_type, arguments)
}

/// Opens the session and returns the epoch the backend moved to.
fn open(service: &mut BackendService, descriptor: &Path) -> Result<String, Box<dyn Error>> {
    let outcome = service.handle(&command(
        "c.open",
        CommandType::OpenVerifiedReplay,
        CommandArguments {
            descriptor_path: Some(descriptor.display().to_string()),
            ..CommandArguments::default()
        },
    )?)?;
    if outcome.result.status != CommandStatus::Completed {
        return Err(format!("the session did not open: {:?}", outcome.result).into());
    }
    Ok(outcome
        .snapshot
        .as_ref()
        .ok_or("opening a session must hand back a coherent snapshot")?
        .stream_epoch
        .as_str()
        .to_owned())
}

/// Seeks to the end of the session, so everything scheduled has been reached.
fn seek_to_end(service: &mut BackendService, epoch: &str) -> Result<(), Box<dyn Error>> {
    let outcome = service.handle(&command_in(
        epoch,
        "c.seek",
        CommandType::Seek,
        CommandArguments {
            seek_position_ns: Some(u64::try_from(TOTAL_SECONDS)? * 1_000_000_000),
            ..CommandArguments::default()
        },
    )?)?;
    if outcome.result.status != CommandStatus::Completed {
        return Err(format!("seek was rejected: {:?}", outcome.result).into());
    }
    Ok(())
}

fn products_of_kind(service: &BackendService, kind: ProductKind) -> usize {
    service
        .store()
        .products()
        .into_iter()
        .filter(|product| product.product_kind == kind)
        .count()
}

#[test]
fn a_verified_session_runs_the_detector_and_says_what_it_found() -> Result<(), Box<dyn Error>> {
    let scratch = Scratch::new("eew-detection-publication-runs")?;
    let descriptor = write_session(&scratch, true)?;
    let mut service = service()?;
    open(&mut service, &descriptor)?;

    let summary = service
        .detection_summary()
        .ok_or("the session opened without a detection summary")?;
    assert!(
        summary.metadata_refusals.is_empty(),
        "the session's metadata did not admit: {:?}",
        summary.metadata_refusals
    );
    assert_eq!(
        summary.records_normalized, 90,
        "three channels, thirty seconds"
    );
    assert_eq!(summary.records_not_normalized, 0);
    assert_eq!(summary.records_beyond_limit, 0);
    assert!(
        summary.frames_available > 0,
        "the chain produced {} frames and none a detector could read",
        summary.frames_emitted
    );
    assert!(
        summary.candidates > 0,
        "a clear arrival produced no candidate"
    );
    Ok(())
}

#[test]
fn detections_are_released_where_they_happened_not_when_the_session_opened()
-> Result<(), Box<dyn Error>> {
    // The reason they are scheduled rather than published at open. A replay
    // that showed every arrival at position zero would be a list, not a replay.
    let scratch = Scratch::new("eew-detection-publication-schedule")?;
    let descriptor = write_session(&scratch, true)?;
    let mut service = service()?;
    let epoch = open(&mut service, &descriptor)?;

    let at_open = products_of_kind(&service, ProductKind::DetectionObservation);
    assert_eq!(
        at_open, 0,
        "a detection from second {QUIET_SECONDS} was published at position zero"
    );

    // Seek past the arrival.
    seek_to_end(&mut service, &epoch)?;
    let after_seek = products_of_kind(&service, ProductKind::DetectionObservation);
    assert!(
        after_seek > 0,
        "seeking past the arrival released no detection"
    );
    Ok(())
}

#[test]
fn a_published_detection_carries_its_lineage_and_claims_nothing() -> Result<(), Box<dyn Error>> {
    let scratch = Scratch::new("eew-detection-publication-lineage")?;
    let descriptor = write_session(&scratch, true)?;
    let mut service = service()?;
    let epoch = open(&mut service, &descriptor)?;
    seek_to_end(&mut service, &epoch)?;

    let products = service.store().products();
    let detection = products
        .into_iter()
        .find(|product| product.product_kind == ProductKind::DetectionObservation)
        .ok_or("no detection was published")?;
    detection.validate()?;
    assert!(
        !detection.lineage.is_empty(),
        "a detection reached a client with no lineage"
    );
    let rendered = serde_json::to_string(&detection.payload)?;
    assert!(rendered.contains(STATION), "the station did not travel");
    assert!(rendered.contains("\"warning_capability\":false"));
    assert!(rendered.contains("\"declares_event\":false"));
    assert!(
        rendered.contains("unselected/1"),
        "the unselected threshold basis did not travel with the product"
    );
    Ok(())
}

#[test]
fn a_session_without_declared_metadata_provenance_opens_and_says_why_it_detected_nothing()
-> Result<(), Box<dyn Error>> {
    // The behaviour that matters more than the detections. A session whose
    // metadata cannot be read still has counts to draw, so it opens -- and the
    // summary says why there are no detections, rather than leaving a console
    // to imply the detector looked and found nothing.
    let scratch = Scratch::new("eew-detection-publication-nometa")?;
    let descriptor = write_session(&scratch, false)?;
    let mut service = service()?;
    open(&mut service, &descriptor)?;

    let summary = service
        .detection_summary()
        .ok_or("the session opened without a detection summary")?;
    assert_eq!(summary.candidates, 0);
    assert_eq!(summary.frames_emitted, 0);
    assert!(
        !summary.metadata_refusals.is_empty(),
        "no detections and no stated reason"
    );
    assert!(
        summary.records_not_normalized > 0,
        "records were counted as normalized without any metadata"
    );
    // And the viewport path is unaffected: the session is open and usable.
    assert!(
        products_of_kind(&service, ProductKind::HistoricalSession) > 0,
        "the session did not open"
    );
    Ok(())
}
