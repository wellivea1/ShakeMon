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
    BackendService, FileReference, HISTORICAL_EXPECTED_STREAM_REGISTRY_SCHEMA,
    HISTORICAL_SESSION_SCHEMA, HISTORICAL_SESSION_SCHEMA_V5, HistoricalComponentRole,
    HistoricalExpectedStream, HistoricalExpectedStreamRegistry, HistoricalSession,
    HistoricalStationProcessing, HistoricalStreamRequirement, HistoricalTimingBasis, ReferenceKind,
};
use eew_domain::{
    EndpointId, ProviderId, ServerReceiptTimestamp, TransportSessionId, UtcTimestamp,
};
use eew_ingest::{StationXmlLimits, StationXmlSnapshotProvenance, admit_stationxml};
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
const METADATA_CHANNELS: [&str; 4] = ["HHZ", "HHN", "HHE", "BHZ"];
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
    _owner: tempfile::TempDir,
}

impl Scratch {
    fn new(name: &str) -> Result<Self, Box<dyn Error>> {
        let owner = tempfile::Builder::new().prefix(name).tempdir()?;
        Ok(Self {
            directory: owner.path().to_path_buf(),
            _owner: owner,
        })
    }
}

#[test]
fn scratch_fixtures_with_the_same_name_keep_independent_owned_files() -> Result<(), Box<dyn Error>>
{
    let first = Scratch::new("replay-reconstruction")?;
    let marker = first.directory.join("owner.txt");
    fs::write(&marker, b"first fixture")?;
    let second = Scratch::new("replay-reconstruction")?;
    assert_ne!(first.directory, second.directory);
    assert_eq!(fs::read(&marker)?, b"first fixture");
    let second_path = second.directory.clone();
    drop(second);
    assert!(!second_path.exists());
    assert_eq!(fs::read(&marker)?, b"first fixture");
    let first_path = first.directory.clone();
    drop(first);
    assert!(!first_path.exists());
    Ok(())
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
    channel_object_for_station(STATION, channel, trace)
}

fn channel_object_for_station(
    station: &str,
    channel: &str,
    trace: &[i32],
) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut object = Vec::new();
    for second in 0..trace.len() / 100 {
        let first = second * 100;
        let record = MseedRecord::new_v3()
            .with_nslc(NETWORK, station, LOCATION, channel)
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
    let channels: String = METADATA_CHANNELS
        .iter()
        .map(|channel| {
            let (azimuth, dip) = match *channel {
                "HHZ" | "BHZ" => (0.0, -90.0),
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

fn admitted_metadata(
    metadata: &[u8],
) -> Result<eew_ingest::AdmittedStationXmlSnapshot, Box<dyn Error>> {
    let provenance = StationXmlSnapshotProvenance::new(
        ProviderId::new("test-provider")?,
        EndpointId::new("test-endpoint")?,
        TransportSessionId::new("SESSION:session.detection.publication")?,
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(ORIGIN_NANOS)?),
        "https://example.invalid/test/stationxml",
    )?;
    Ok(admit_stationxml(
        metadata,
        provenance,
        StationXmlLimits::default(),
    )?)
}

fn expected_stream(
    snapshot: &eew_ingest::AdmittedStationXmlSnapshot,
    channel: &str,
    role: HistoricalComponentRole,
    requirement: HistoricalStreamRequirement,
) -> Result<HistoricalExpectedStream, Box<dyn Error>> {
    expected_stream_for_station(snapshot, STATION, channel, role, requirement)
}

fn expected_stream_for_station(
    snapshot: &eew_ingest::AdmittedStationXmlSnapshot,
    station: &str,
    channel: &str,
    role: HistoricalComponentRole,
    requirement: HistoricalStreamRequirement,
) -> Result<HistoricalExpectedStream, Box<dyn Error>> {
    let canonical = format!(
        "FDSN:{NETWORK}_{station}_{LOCATION}_{}_{}_{}",
        &channel[0..1],
        &channel[1..2],
        &channel[2..3]
    );
    let epochs = snapshot.catalog().epochs_for_source(&canonical);
    if epochs.len() != 1 {
        return Err(format!("{canonical} has {} admitted metadata epochs", epochs.len()).into());
    }
    Ok(HistoricalExpectedStream {
        network: NETWORK.to_owned(),
        station: station.to_owned(),
        location: LOCATION.to_owned(),
        channel: channel.to_owned(),
        component_group: format!("{NETWORK}.{station}.{LOCATION}.{}", &channel[0..2]),
        component_role: role,
        metadata_snapshot_sha256: snapshot.raw_sha256().to_hex(),
        metadata_epoch_sha256: epochs[0].epoch_sha256().to_hex(),
        sample_rate_hz: 100,
        phase_nanos: 0,
        timing_basis: HistoricalTimingBasis::MiniSeed3Nanosecond,
        requirement,
    })
}

fn expected_stream_registry(
    metadata: &[u8],
) -> Result<HistoricalExpectedStreamRegistry, Box<dyn Error>> {
    let snapshot = admitted_metadata(metadata)?;
    let mut streams = Vec::new();
    for (channel, role) in CHANNELS.iter().zip([
        HistoricalComponentRole::Vertical,
        HistoricalComponentRole::NorthHorizontal,
        HistoricalComponentRole::EastHorizontal,
    ]) {
        streams.push(expected_stream(
            &snapshot,
            channel,
            role,
            HistoricalStreamRequirement::Required,
        )?);
    }
    Ok(HistoricalExpectedStreamRegistry {
        schema_version: HISTORICAL_EXPECTED_STREAM_REGISTRY_SCHEMA.to_owned(),
        maximum_windows_per_record: None,
        streams,
    })
}

fn write_session(scratch: &Scratch, declare_metadata_url: bool) -> Result<PathBuf, Box<dyn Error>> {
    write_session_with_epoch(scratch, declare_metadata_url, None)
}

fn write_session_with_epoch(
    scratch: &Scratch,
    declare_metadata_url: bool,
    metadata_epoch_override: Option<&str>,
) -> Result<PathBuf, Box<dyn Error>> {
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
            metadata_source_url: None,
            kind: ReferenceKind::WaveformObject,
            path,
            sha256: hex(&Sha256::digest(&bytes)),
            canonical_source: Some(canonical),
        });
    }
    let metadata = metadata_document();
    let mut expected_stream_registry = expected_stream_registry(metadata.as_bytes())?;
    if let Some(epoch) = metadata_epoch_override {
        for stream in &mut expected_stream_registry.streams {
            stream.metadata_epoch_sha256 = epoch.to_owned();
        }
    }
    let metadata_path = scratch.directory.join("station.xml");
    fs::write(&metadata_path, metadata.as_bytes())?;
    files.push(FileReference {
        metadata_source_url: None,
        kind: ReferenceKind::StationMetadata,
        path: metadata_path,
        sha256: hex(&Sha256::digest(metadata.as_bytes())),
        canonical_source: None,
    });

    let descriptor = HistoricalSession {
        metadata_parser_identity: None,
        station_motion_development: None,
        system_source_development: None,
        station_processing: None,
        source_development: None,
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
        expected_stream_registry: Some(expected_stream_registry),
        external_reference: None,
    };
    let path = scratch.directory.join("session.json");
    fs::write(&path, serde_json::to_vec_pretty(&descriptor)?)?;
    Ok(path)
}

#[test]
fn verified_replay_accepts_original_long_records_only_with_an_explicit_bound()
-> Result<(), Box<dyn Error>> {
    let scratch = Scratch::new("long-original-record")?;
    let path = write_session(&scratch, true)?;
    let mut descriptor: HistoricalSession = serde_json::from_slice(&fs::read(&path)?)?;
    let metadata = metadata_document().replace(
        "<SampleRate>100</SampleRate>",
        "<SampleRate>20</SampleRate>",
    );
    for file in &mut descriptor.files {
        let bytes = if file.kind == ReferenceKind::StationMetadata {
            metadata.as_bytes().to_vec()
        } else {
            let channel = file
                .path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .ok_or("channel path")?;
            let mut waveform = Vec::new();
            for (minute, second, samples) in [(0, 0, 1_400), (2, 10, 80)] {
                waveform.extend(encode(
                    &MseedRecord::new_v3()
                        .with_nslc(NETWORK, STATION, LOCATION, channel)
                        .with_start_time(NanoTime {
                            year: 2017,
                            day: 10,
                            hour: 0,
                            minute,
                            second,
                            nanosecond: 0,
                        })
                        .with_sample_rate(20.0)
                        .with_encoding(EncodingFormat::Int32)
                        .with_samples(Samples::Int(
                            (0..samples).map(|value| value % 29 - 14).collect(),
                        )),
                )?);
            }
            waveform
        };
        fs::write(&file.path, &bytes)?;
        file.sha256 = hex(&Sha256::digest(&bytes));
    }
    let mut registry = expected_stream_registry(metadata.as_bytes())?;
    for stream in &mut registry.streams {
        stream.sample_rate_hz = 20;
    }
    descriptor.end_exclusive_unix_nanos = ORIGIN_NANOS + 140_000_000_000;
    descriptor.schema_version = eew_backend::HISTORICAL_SESSION_SCHEMA_V6.to_owned();
    descriptor.station_processing =
        Some(HistoricalStationProcessing::CompensatedAnchorV5Development);
    descriptor.station_motion_development = Some(Default::default());
    descriptor.expected_stream_registry = Some(registry.clone());
    let run = |session: HistoricalSession| -> Result<_, Box<dyn Error>> {
        let archive =
            eew_backend::read_session(&mut eew_backend::historical::verify(session.clone())?)?;
        let epoch = ProtocolTimestamp::from_utc(UtcTimestamp::from_unix_nanos(ORIGIN_NANOS)?);
        Ok(eew_backend::detection::run(
            service()?.producer(),
            epoch,
            &session,
            &archive,
        )?)
    };
    assert!(
        run(descriptor.clone())
            .err()
            .ok_or("default limit should refuse")?
            .to_string()
            .contains("configured maximum is 64")
    );
    registry.maximum_windows_per_record = Some(69);
    descriptor.expected_stream_registry = Some(registry.clone());
    assert!(
        run(descriptor.clone())
            .err()
            .ok_or("explicit sub-record limit should refuse")?
            .to_string()
            .contains("configured maximum is 69")
    );

    registry.maximum_windows_per_record = Some(70);
    descriptor.expected_stream_registry = Some(registry.clone());
    let admitted = run(descriptor.clone())?;
    assert!(admitted.summary().scientific_path_available);
    assert_eq!(admitted.summary().records_normalized, 6);
    assert!(admitted.summary().frames_consumed.unwrap_or(0) > 0);
    let motion = admitted
        .summary()
        .station_motion
        .as_ref()
        .ok_or("motion summary")?;
    assert!(motion.window_products > 0);
    assert_eq!((motion.pga_available, motion.pgv_available), (0, 0));

    fs::write(&path, serde_json::to_vec_pretty(&descriptor)?)?;
    let mut backend = service()?;
    let epoch = open(&mut backend, &path)?;
    let epoch = seek_to(&mut backend, &epoch, 105_000_000_000)?;
    let expired = backend
        .store()
        .products()
        .into_iter()
        .find(|product| product.product_kind == ProductKind::StationGroundMotion)
        .ok_or("first motion lease")?;
    assert_eq!(expired.lifecycle, eew_protocol::Lifecycle::Expired);
    let expired_id = expired.product_id.clone();
    let epoch = seek_to(&mut backend, &epoch, 137_000_000_000)?;
    let recovered = backend
        .store()
        .products()
        .into_iter()
        .find(|product| {
            product.product_kind == ProductKind::StationGroundMotion
                && product.lifecycle.is_current()
        })
        .ok_or("recovered motion lease")?
        .clone();
    assert_ne!(recovered.product_id, expired_id);
    let epoch = seek_to(&mut backend, &epoch, 105_000_000_000)?;
    seek_to(&mut backend, &epoch, 137_000_000_000)?;
    assert!(backend.store().products().contains(&&recovered));

    registry.maximum_windows_per_record = Some(257);
    descriptor.expected_stream_registry = Some(registry);
    assert!(matches!(
        eew_backend::historical::verify(descriptor),
        Err(eew_backend::historical::SessionError::InvalidMaximumWindowsPerRecord)
    ));
    Ok(())
}

fn permute_descriptor(path: &Path, output: &Path) -> Result<(), Box<dyn Error>> {
    let mut descriptor: HistoricalSession = serde_json::from_slice(&fs::read(path)?)?;
    descriptor.channels.reverse();
    descriptor.files.reverse();
    descriptor
        .expected_stream_registry
        .as_mut()
        .ok_or("the fixture has no expected-stream registry")?
        .streams
        .reverse();
    fs::write(output, serde_json::to_vec_pretty(&descriptor)?)?;
    Ok(())
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "bounded authored travel time converted to the exact 100 Hz fixture grid"
)]
fn write_system_source_session(
    scratch: &Scratch,
    indeterminate: bool,
) -> Result<PathBuf, Box<dyn Error>> {
    use eew_backend::source::{
        HistoricalSourceConfig, IndeterminatePhasePolicy, SystemSourceConfig,
    };
    use eew_products::{
        arrival::{Phase, VelocityModel},
        geometry::GeoPoint,
        grid::Grid,
    };
    let path = write_session(scratch, true)?;
    let mut descriptor: HistoricalSession = serde_json::from_slice(&fs::read(&path)?)?;
    descriptor.schema_version = eew_backend::HISTORICAL_SESSION_SCHEMA_V6.to_owned();
    descriptor.station_processing =
        Some(HistoricalStationProcessing::CompensatedAnchorV5Development);
    if !indeterminate {
        descriptor.end_exclusive_unix_nanos = ORIGIN_NANOS + 60_000_000_000;
    }
    descriptor.system_source_development = Some(SystemSourceConfig {
        source: HistoricalSourceConfig {
            ground_motion: None,
            intensity: None,
            fitting: eew_source::SourceConfig {
                model: VelocityModel::new("authored-system/1", 6.0, 3.5, 0.1)?,
                grid: Grid::new("authored-system", 33.5, 34.5, -118.5, -117.5, 21, 21)?,
                fixed_depth_km: 10.0,
                additional_depths_km: Vec::new(),
                residual_tolerance_s: 0.3,
                minimum_stations: 4,
                maximum_hypotheses: 4,
                maximum_observations: 64,
                maximum_distance_km: 200.0,
                refinement_rounds: 3,
                maximum_evaluations: 2_000_000,
                search_strategy: eew_source::SearchStrategy::CoarseConsensusV1,
            },
            availability_delay_nanos: 0,
            observation_window_nanos: 30_000_000_000,
            event_lease_nanos: 15_000_000_000,
            maximum_updates: 64,
            maximum_total_evaluations: 20_000_000,
        },
        indeterminate_phase: if indeterminate {
            IndeterminatePhasePolicy::AssumeP
        } else {
            IndeterminatePhasePolicy::Exclude
        },
    });
    let template = metadata_document();
    let begin = template
        .find("<Station ")
        .ok_or("missing station template")?;
    let end = template.find("</Station>").ok_or("missing station close")? + "</Station>".len();
    let mut station_xml = String::new();
    let positions = [
        (34.2, -118.0),
        (33.8, -118.0),
        (34.0, -118.24),
        (34.0, -117.76),
        (34.14, -118.169),
        (33.86, -117.831),
    ];
    for (i, (lat, lon)) in positions.into_iter().enumerate() {
        station_xml.push_str(
            &template[begin..end]
                .replace(STATION, &format!("SYS{i}"))
                .replace(
                    "<Latitude>34</Latitude>",
                    &format!("<Latitude>{lat}</Latitude>"),
                )
                .replace(
                    "<Longitude>-118</Longitude>",
                    &format!("<Longitude>{lon}</Longitude>"),
                ),
        );
    }
    let xml = format!("{}{}{}", &template[..begin], station_xml, &template[end..]);
    let metadata = admitted_metadata(xml.as_bytes())?;
    descriptor.channels.clear();
    descriptor.files.clear();
    let metadata_path = scratch.directory.join("system-stations.xml");
    fs::write(&metadata_path, &xml)?;
    descriptor.files.push(FileReference {
        metadata_source_url: None,
        kind: ReferenceKind::StationMetadata,
        path: metadata_path,
        sha256: hex(&Sha256::digest(xml.as_bytes())),
        canonical_source: None,
    });
    let mut streams = Vec::new();
    let base = traces()[0].clone();
    let source = GeoPoint::new(34.0, -118.0, 10.0)?;
    let config = descriptor
        .system_source_development
        .as_ref()
        .ok_or("missing system configuration")?;
    for (i, (lat, lon)) in positions.into_iter().enumerate() {
        let station = format!("SYS{i}");
        // Shared authored offsets isolate this S-consumer check from the
        // unselected picker's sample/frame-offset sensitivity. The independent
        // source-kernel tests, not this fixture, cover travel-time accuracy.
        let travel = config.source.fitting.model.travel_time_s(
            if indeterminate { Phase::P } else { Phase::S },
            &source,
            &GeoPoint::new(
                if indeterminate { lat } else { 34.0 },
                if indeterminate { lon } else { -118.24 },
                -0.099,
            )?,
        );
        let shift = (travel * 100.0).round() as usize + if indeterminate { 0 } else { 2_000 };
        let precursor_shift = (config.source.fitting.model.travel_time_s(
            Phase::P,
            &source,
            &GeoPoint::new(
                if indeterminate { lat } else { 34.0 },
                if indeterminate { lon } else { -118.24 },
                -0.099,
            )?,
        ) * 100.0)
            .round() as usize;
        for (axis, (channel, role)) in CHANNELS
            .iter()
            .zip([
                HistoricalComponentRole::Vertical,
                HistoricalComponentRole::NorthHorizontal,
                HistoricalComponentRole::EastHorizontal,
            ])
            .enumerate()
        {
            let gain = if indeterminate { 1 } else { [1, 4, 3][axis] };
            let trace: Vec<i32> = (0..if indeterminate { base.len() } else { 6_000 })
                .map(|index| {
                    let quiet = [2, -1, 1, -2, 0][index % 5];
                    // The existing picker assesses S only after an earlier
                    // onset. Supply both authored phases without changing it.
                    let precursor = if indeterminate {
                        0
                    } else {
                        index
                            .checked_sub(precursor_shift)
                            .filter(|&value| value >= QUIET_SECONDS * 100 && value < base.len())
                            .map_or(0, |original| {
                                base[original] - [2, -1, 1, -2, 0][original % 5]
                            })
                    };
                    let Some(original) = index
                        .checked_sub(shift)
                        .filter(|&value| value >= QUIET_SECONDS * 100 && value < base.len())
                    else {
                        return quiet + precursor;
                    };
                    let original_noise = [2, -1, 1, -2, 0][original % 5];
                    gain * (base[original] - original_noise) + quiet + precursor
                })
                .collect();
            let bytes = channel_object_for_station(&station, channel, &trace)?;
            let object_path = scratch.directory.join(format!("{station}-{channel}.ms"));
            fs::write(&object_path, &bytes)?;
            let canonical = format!("FDSN:{NETWORK}_{station}_{LOCATION}_H_H_{}", &channel[2..]);
            descriptor.channels.push(canonical.clone());
            descriptor.files.push(FileReference {
                metadata_source_url: None,
                kind: ReferenceKind::WaveformObject,
                path: object_path,
                sha256: hex(&Sha256::digest(&bytes)),
                canonical_source: Some(canonical),
            });
            streams.push(expected_stream_for_station(
                &metadata,
                &station,
                channel,
                role,
                HistoricalStreamRequirement::Required,
            )?);
        }
    }
    descriptor.expected_stream_registry = Some(HistoricalExpectedStreamRegistry {
        schema_version: HISTORICAL_EXPECTED_STREAM_REGISTRY_SCHEMA.to_owned(),
        maximum_windows_per_record: None,
        streams,
    });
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
        maximum_monitored_sites: 32,
    }
}

fn service() -> Result<BackendService, Box<dyn Error>> {
    service_with_limits(limits())
}

fn service_with_limits(capacity: Limits) -> Result<BackendService, Box<dyn Error>> {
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
        capacity,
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

/// Seeks to the end of the standard fixture. Extended descriptors must seek
/// their own declared end explicitly.
fn seek_to_end(service: &mut BackendService, epoch: &str) -> Result<(), Box<dyn Error>> {
    seek_to(
        service,
        epoch,
        u64::try_from(TOTAL_SECONDS)? * 1_000_000_000,
    )
    .map(|_| ())
}

fn seek_to(
    service: &mut BackendService,
    epoch: &str,
    position_ns: u64,
) -> Result<String, Box<dyn Error>> {
    let command_id = format!("c.seek.{position_ns}");
    let outcome = service.handle(&command_in(
        epoch,
        &command_id,
        CommandType::Seek,
        CommandArguments {
            seek_position_ns: Some(position_ns),
            ..CommandArguments::default()
        },
    )?)?;
    if outcome.result.status != CommandStatus::Completed {
        return Err(format!("seek was rejected: {:?}", outcome.result).into());
    }
    Ok(service.snapshot().stream_epoch.as_str().to_owned())
}

fn products_of_kind(service: &BackendService, kind: ProductKind) -> usize {
    service
        .store()
        .products()
        .into_iter()
        .filter(|product| product.product_kind == kind)
        .count()
}

fn scientific_products(service: &BackendService) -> Result<Vec<String>, Box<dyn Error>> {
    let mut products = service
        .store()
        .products()
        .into_iter()
        .filter(|product| {
            matches!(
                product.product_kind,
                ProductKind::DetectionObservation | ProductKind::PhasePick
            )
        })
        .map(|product| serde_json::to_string(&product))
        .collect::<Result<Vec<_>, _>>()?;
    products.sort();
    Ok(products)
}

#[test]
fn prepared_detection_schedule_handoff_preserves_bodies_without_allocating()
-> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let scratch = Scratch {
        directory: directory.path().to_path_buf(),
        _owner: directory,
    };
    let descriptor = write_session(&scratch, true)?;
    let mut verified = eew_backend::historical::verify_file_path(&descriptor)?;
    let archive = eew_backend::archive::read_session(&mut verified)?;
    let producer = service()?.producer().clone();
    let run = eew_backend::detection::run(
        &producer,
        ProtocolTimestamp::from_utc(verified.span()?.0),
        verified.descriptor(),
        &archive,
    )?;
    assert!(!run.scheduled().is_empty());
    let pointer = run.scheduled().as_ptr();
    let expected = run.scheduled().to_vec();
    let mut output = None;
    let counts = allocation_counter::measure(|| output = Some(run.into_scheduled()));
    assert_eq!((counts.count_total, counts.bytes_total), (0, 0));
    let output = output.ok_or("schedule was not handed off")?;
    assert_eq!(output.as_ptr(), pointer);
    assert_eq!(output.len(), expected.len());
    for (actual, expected) in output.iter().zip(expected) {
        assert_eq!(actual.at_ns, expected.at_ns);
        assert_eq!(actual.operation, expected.operation);
        assert_eq!(actual.envelope, expected.envelope);
    }
    Ok(())
}

#[test]
fn session_geography_contains_only_recorded_channels_in_their_metadata_epoch()
-> Result<(), Box<dyn Error>> {
    let scratch = Scratch::new("eew-recorded-station-geography")?;
    let path = write_session(&scratch, true)?;
    let descriptor: HistoricalSession = serde_json::from_slice(&fs::read(&path)?)?;
    let mut backend = service()?;
    open(&mut backend, &path)?;
    let products = backend.store().products();
    let epochs = products
        .iter()
        .find_map(|e| e.payload["channel_geography"].as_array())
        .ok_or("missing channel positions")?;
    let mut sources = Vec::new();
    for e in epochs {
        sources.push(e["source"].as_str().ok_or("missing station identity")?);
        assert_eq!(
            e["start_unix_nanos"].as_i64(),
            Some(descriptor.start_unix_nanos)
        );
        assert_eq!(
            e["end_exclusive_unix_nanos"].as_i64(),
            Some(descriptor.end_exclusive_unix_nanos)
        );
        assert!(e["latitude"].as_f64().is_some() && e["longitude"].as_f64().is_some());
        for k in ["epoch_sha256", "snapshot_sha256"] {
            assert_eq!(e[k].as_str().map(str::len), Some(64));
        }
    }
    assert_eq!(
        sources,
        [
            "FDSN:XF_DET01_00_H_H_E",
            "FDSN:XF_DET01_00_H_H_N",
            "FDSN:XF_DET01_00_H_H_Z"
        ]
    );
    Ok(())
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
    assert!(summary.scientific_path_available);
    assert_eq!(summary.schema_version, "eew.detection-run.summary/2");
    assert_eq!(summary.station_processing, None);
    assert_eq!(
        summary.runner_identity,
        eew_core::COVERAGE_WATERMARK_REPLAY_IDENTITY
    );
    assert_eq!(summary.records_admitted, 90);
    assert_eq!(summary.records_refused, 0);
    assert_eq!(summary.required_streams, 3);
    assert_eq!(summary.optional_streams, 0);
    assert!(summary.descriptor_registry_sha256.is_some());
    assert!(summary.coverage_registry_sha256.is_some());
    assert!(summary.schedule_sha256.is_some());
    assert!(summary.windows_decided > 0);
    assert!(summary.coverage_ready_windows > 0);
    assert!(!summary.warning_capability);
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
    let session = service
        .store()
        .products()
        .into_iter()
        .find(|product| product.product_kind == ProductKind::HistoricalSession)
        .ok_or("the open session was not published")?;
    assert_eq!(
        session.payload["scientific_run"]["runner_identity"].as_str(),
        Some(eew_core::COVERAGE_WATERMARK_REPLAY_IDENTITY)
    );
    assert_eq!(
        session.payload["scientific_run"]["coverage_registry_sha256"].as_str(),
        summary.coverage_registry_sha256.as_deref()
    );
    assert!(
        !serde_json::to_string(&session.payload)?
            .contains(&scratch.directory.display().to_string()),
        "the published scientific summary leaked its local fixture path"
    );
    Ok(())
}

fn deadline_station_products(
    records: &[std::sync::Arc<eew_core::NormalizedWaveformRecord>],
    processor: &mut eew_backend::live_station::DevelopmentStationProcessor,
    origin: i64,
    backlogged_ingress: bool,
) -> Result<Vec<eew_protocol::ProductEnvelope>, Box<dyn Error>> {
    let mut ordered = records.to_vec();
    ordered.sort_by_cached_key(|r| {
        (
            r.summary().record_end_exclusive_utc,
            r.summary().canonical_source,
        )
    });
    let mut products = Vec::new();
    let mut last = origin;
    let batch_ready = ordered
        .last()
        .map(|r| r.summary().record_end_exclusive_utc.unix_nanos() + 5_000_000_000)
        .unwrap_or(origin);
    let total_records = ordered.len();
    for (record_index, record) in ordered.into_iter().enumerate() {
        if let Ok(output) = std::env::var("EEW_DEADLINE_STATION_RESULT") {
            fs::write(
                format!("{output}.record-progress"),
                format!("ingesting {record_index} of {total_records}"),
            )?;
        }
        last = if backlogged_ingress {
            batch_ready
        } else {
            record.summary().record_end_exclusive_utc.unix_nanos() + 5_000_000_000
        };
        let clock = eew_core::ManualClock::new(
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(last)?),
            eew_domain::MonotonicTimestamp::from_nanos(u64::try_from(last - origin)?),
        );
        products.extend(processor.ingest(&record, &clock)?);
    }
    if let Ok(output) = std::env::var("EEW_DEADLINE_STATION_RESULT") {
        fs::write(
            format!("{output}.record-progress"),
            "advancing final deadlines",
        )?;
    }
    let clock = eew_core::ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(last + 5_000_000_000)?),
        eew_domain::MonotonicTimestamp::from_nanos(u64::try_from(last + 5_000_000_000 - origin)?),
    );
    products.extend(processor.advance(&clock)?);
    products.extend(processor.finish(&clock)?);
    Ok(products)
}

#[test]
fn development_deadline_station_produces_native_products_and_refuses_bad_clocks()
-> Result<(), Box<dyn Error>> {
    let scratch = Scratch::new("eew-backend-deadline-station")?;
    let path = write_session(&scratch, true)?;
    let mut session = eew_backend::historical::verify_file_path(&path)?;
    let archive = eew_backend::read_session(&mut session)?;
    let mut processor =
        eew_backend::live_station::DevelopmentStationProcessor::new(service()?.producer().clone())?;
    let products =
        deadline_station_products(archive.normalized(), &mut processor, ORIGIN_NANOS, false)?;
    assert!(!products.is_empty());
    assert!(processor.summary().frames_available > 0);
    exercise_live_station_bridge(
        archive.normalized(),
        processor.summary(),
        &products,
        None,
        None,
        None,
    )?;
    for product in &products {
        product.validate()?;
        assert_eq!(product.payload["warning_capability"], false);
        assert_eq!(product.payload["experimental"], true);
        assert_eq!(
            product.producer.configuration_sha256.to_hex(),
            processor.summary().configuration_sha256
        );
        assert!(matches!(
            product.product_kind,
            ProductKind::DetectionObservation | ProductKind::PhasePick
        ));
    }
    processor.invalidate()?;
    let repeated =
        deadline_station_products(archive.normalized(), &mut processor, ORIGIN_NANOS, false)?;
    assert_eq!(products, repeated);
    let backwards = eew_core::ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(ORIGIN_NANOS)?),
        eew_domain::MonotonicTimestamp::from_nanos(0),
    );
    assert!(processor.advance(&backwards).is_err());
    let failed_summary = processor.summary().clone();
    assert!(
        processor
            .ingest(&archive.normalized()[0], &backwards)
            .is_err()
    );
    assert_eq!(processor.summary(), &failed_summary);
    assert!(failed_summary.failure.is_some());
    Ok(())
}

fn exercise_live_station_bridge(
    records: &[std::sync::Arc<eew_core::NormalizedWaveformRecord>],
    processing: &eew_backend::live_station::Summary,
    products: &[eew_protocol::ProductEnvelope],
    motion: Option<&eew_backend::live_station::motion::Summary>,
    nowcast: Option<&eew_backend::live_station::nowcast::Summary>,
    source: Option<&eew_backend::source::live::Summary>,
) -> Result<(), Box<dyn Error>> {
    use eew_backend::live_station::view::{Channel, Health, InputMode, SCHEMA, View};
    use eew_core::Clock;
    use std::{collections::BTreeMap, sync::Arc};
    let mut channels = BTreeMap::new();
    for record in records {
        let channel = Channel::from_record(record);
        channels.insert(channel.canonical_source.clone(), channel);
    }
    let channels: Vec<_> = channels.into_values().collect();
    let mono = channels
        .iter()
        .map(|c| c.receipt_monotonic.nanos())
        .max()
        .ok_or("no channels")?
        + 1_000_000_000_000;
    let utc = channels
        .iter()
        .map(|c| c.sample_end_utc.unix_nanos())
        .max()
        .ok_or("no samples")?
        + 10_000_000_000;
    let clock = Arc::new(eew_core::ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(utc)?),
        eew_domain::MonotonicTimestamp::from_nanos(mono),
    ));
    let mut backend = eew_backend::BackendService::new_with_publication_clock(
        "service.live.test",
        "epoch.live.test",
        service()?.producer().clone(),
        ProtocolTimestamp::from_utc(clock.now()?.utc.utc()),
        limits(),
        clock.clone(),
    )?;
    let saved_site = if std::env::var_os("EEW_LIVE_SITE_REFERENCE_CHECK").is_some() {
        if let Some(source) = source {
            let coordinate = source.config.source.fitting.grid.cell_center(0, 0)?;
            let mut create = command_in(
                backend.stream_epoch().as_str(),
                "authored.site.reference",
                CommandType::CreateMonitoredSite,
                CommandArguments {
                    create_monitored_site: Some(eew_protocol::MonitoredSiteDraft {
                        label: "authored nominal-reference fixture".to_owned(),
                        latitude_degrees: coordinate.latitude_deg(),
                        longitude_degrees: coordinate.longitude_deg(),
                        elevation_metres: None,
                        horizontal_uncertainty_metres: 25.0,
                        location_source: eew_protocol::LocationSource::Manual,
                        location_provider: None,
                        acquired_utc: ProtocolTimestamp::from_utc(clock.now()?.utc.utc()),
                        persistence: eew_protocol::SitePersistencePolicy::SessionOnly,
                        privacy: eew_protocol::SitePrivacyPolicy::PrivateLocalExact,
                        active: true,
                        local_decision_profile_id: None,
                    }),
                    ..CommandArguments::default()
                },
            )?;
            create.expected_service_instance_id = backend.service_instance_id().clone();
            assert_eq!(
                backend.handle(&create)?.result.status,
                CommandStatus::Completed
            );
            Some(backend.site_registry().sites()[0].clone())
        } else {
            None
        }
    } else {
        None
    };
    let mut view = View {
        version: 0,
        products: Arc::from([]),
        count_lane: None,
        vertical_motion: None,
        display_ratio: None,
        waveform_support: Vec::new(),
        active_transport_session: channels
            .iter()
            .max_by_key(|c| c.receipt_monotonic)
            .map(|c| Arc::from(c.transport_session.as_str())),
        health: Health {
            observed: clock.now()?,
            schema_version: if source.is_some() {
                eew_backend::live_station::view::SOURCE_SCHEMA
            } else if nowcast.is_some() {
                eew_backend::live_station::view::NOWCAST_SCHEMA
            } else if motion.is_some() {
                eew_backend::live_station::view::MOTION_SCHEMA
            } else {
                SCHEMA
            }
            .to_owned(),
            input_mode: InputMode::InjectedFixture,
            processing: processing.clone(),
            motion: motion.cloned(),
            nowcast: nowcast.cloned(),
            source: source.cloned(),
            configured_sources: channels
                .iter()
                .map(|c| c.canonical_source.clone())
                .collect(),
            channels,
            receipt_stale_after_nanos: 5_000_000_000,
            transport_link: eew_backend::LinkState::Connected,
            known_loss_events: 0,
            retained_products: 0,
            discarded_batches: 0,
            failure_category: None,
            finished: false,
            clock_quality: eew_backend::ClockQuality::HostUnqualified,
            data_age_qualified: false,
            warning_capability: false,
        },
    };
    let (sender, receiver) = tokio::sync::watch::channel(Arc::new(view.clone()));
    backend.attach_development_live_station(receiver)?;
    if source.is_some() {
        let accepted = backend.snapshot();
        for fault in ["pick_hash", "phase", "clock", "coverage", "arrival"] {
            let kind = match fault {
                "pick_hash" | "phase" | "clock" => ProductKind::EventHypothesis,
                "coverage" => ProductKind::SourceRevision,
                _ => ProductKind::ArrivalField,
            };
            let Some(index) = products.iter().position(|p| {
                p.product_kind == kind && p.lifecycle == eew_protocol::Lifecycle::Active
            }) else {
                // Negative natural prefixes legitimately publish no fitted source.
                continue;
            };
            let mut prefix = products[..=index].to_vec();
            let payload = &mut prefix[index].payload;
            match fault {
                "pick_hash" => {
                    payload["input_provenance"][0]["pick_product_sha256"] =
                        serde_json::json!("f".repeat(64))
                }
                "phase" => {
                    payload["input_provenance"][0]["phase_used"] = serde_json::json!("invented")
                }
                "clock" => {
                    payload["live_timing"]["fitting_started_monotonic"] =
                        serde_json::json!(u64::MAX)
                }
                "coverage" => payload["horizontal_uncertainty_km"] = serde_json::json!(1.0),
                _ => {
                    // Keep a valid ordered surface while changing the declared operator result.
                    for field in ["earliest_s", "nominal_s", "latest_s"] {
                        let value = payload[field][0].as_f64().ok_or("arrival value")?;
                        payload[field][0] = serde_json::json!(value + 1.0);
                    }
                }
            }
            let mut invalid = view.clone();
            invalid.version = 1;
            invalid.products = Arc::from(prefix);
            invalid.health.retained_products = invalid.products.len();
            sender.send_replace(Arc::new(invalid));
            assert!(
                backend.poll_development_live_station().is_err(),
                "source {fault}"
            );
            assert_eq!(backend.snapshot().products, accepted.products);
            assert_eq!(backend.snapshot().sequence, accepted.sequence);
        }
    }
    if let Some(index) = products.iter().position(|p| {
        p.product_kind == ProductKind::GroundMotionGrid
            && p.lifecycle == eew_protocol::Lifecycle::Active
    }) {
        let accepted = backend.snapshot();
        for fault in ["input_hash", "input_lease"] {
            let mut prefix = products[..=index].to_vec();
            let grid = &mut prefix[index];
            if fault == "input_hash" {
                grid.payload["inputs"][0]["payload_sha256"] = serde_json::json!("f".repeat(64));
            } else {
                let mono = grid.payload["live_timing"]["expiry_monotonic"]
                    .as_u64()
                    .ok_or("mono")?;
                grid.payload["live_timing"]["expiry_monotonic"] = serde_json::json!(mono + 1);
                let utc = grid.payload["expiry_unix_nanos"].as_i64().ok_or("expiry")? + 1;
                grid.payload["expiry_unix_nanos"] = serde_json::json!(utc);
                grid.expiry_utc = Some(ProtocolTimestamp::from_utc(UtcTimestamp::from_unix_nanos(
                    utc,
                )?));
            }
            let mut invalid = view.clone();
            invalid.version = 1;
            invalid.products = Arc::from(prefix);
            invalid.health.retained_products = invalid.products.len();
            sender.send_replace(Arc::new(invalid));
            assert!(backend.poll_development_live_station().is_err(), "{fault}");
            assert_eq!(backend.snapshot().products, accepted.products);
            assert_eq!(backend.snapshot().sequence, accepted.sequence);
        }
    }
    view.version = 1;
    view.products = Arc::from(products[..products.len() / 2].to_vec());
    view.health.retained_products = view.products.len();
    sender.send_replace(Arc::new(view.clone()));
    if motion.is_some() {
        backend
            .poll_development_live_station()?
            .ok_or("intermediate motion cut")?;
        assert!(
            backend
                .snapshot()
                .products
                .iter()
                .any(|p| p.product_kind == ProductKind::StationGroundMotion
                    && p.lifecycle == eew_protocol::Lifecycle::Active)
        );
    }
    view.version = 2;
    view.products = Arc::from(products.to_vec());
    view.health.retained_products = products.len();
    sender.send_replace(Arc::new(view.clone()));
    backend
        .poll_development_live_station()?
        .ok_or("missing native bridge update")?;
    let mut current = std::collections::BTreeMap::new();
    for product in products {
        current.insert(product.product_id.clone(), product);
    }
    for product in current.into_values() {
        assert_eq!(backend.store().get(&product.product_id), Some(product));
    }
    assert!(backend.poll_development_live_station()?.is_none());
    let accepted = backend.snapshot();
    let mut step = command_in(
        backend.stream_epoch().as_str(),
        "live.step.refused",
        CommandType::Step,
        CommandArguments::default(),
    )?;
    step.expected_service_instance_id = backend.service_instance_id().clone();
    assert_eq!(
        backend.handle(&step)?.result.status,
        CommandStatus::Rejected
    );
    assert_eq!(backend.snapshot().products, accepted.products);
    if !products.is_empty() {
        let mut rewritten = products.to_vec();
        rewritten[0].payload["warning_capability"] = serde_json::json!(true);
        let mut invalid = view.clone();
        invalid.version = 3;
        invalid.products = Arc::from(rewritten);
        sender.send_replace(Arc::new(invalid));
        assert!(backend.poll_development_live_station().is_err());
        assert_eq!(backend.snapshot().products, accepted.products);
    }
    view.version = 4;
    view.health.finished = true;
    sender.send_replace(Arc::new(view));
    backend
        .poll_development_live_station()?
        .ok_or("missing final status")?;
    assert!(backend.snapshot().products.iter().all(|p| (p.product_kind
        != ProductKind::SourceRevision
        || source.is_some())
        && (p.product_kind != ProductKind::GroundMotionGrid
            || (nowcast.is_some()
                && p.payload_schema_version == eew_products::direct_motion::LIVE_SCHEMA))));
    if let Some(site) = saved_site {
        let reference = backend
            .store()
            .get(&id(&format!("site-arrivals/{}", site.site_id))?)
            .ok_or("saved-site arrival reference")?;
        let reference: eew_products::site_arrival::NominalSiteArrivals =
            serde_json::from_value(reference.payload.clone())?;
        reference.validate()?;
        assert_eq!(
            reference.state,
            eew_products::site_arrival::ArrivalReferenceState::NoCurrentSources
        );
        assert!(reference.sources.is_empty());
    }
    Ok(())
}

#[test]
fn live_motion_reuses_causal_observer_and_retains_revisioned_native_history()
-> Result<(), Box<dyn Error>> {
    let scratch = Scratch::new("eew-backend-live-motion")?;
    let path = write_session(&scratch, true)?;
    let mut session = eew_backend::historical::verify_file_path(&path)?;
    let archive = eew_backend::read_session(&mut session)?;
    let mut processor =
        eew_backend::live_station::DevelopmentStationProcessor::new(service()?.producer().clone())?;
    processor.enable_motion(
        "authored.live-motion.1",
        UtcTimestamp::from_unix_nanos(ORIGIN_NANOS)?,
    )?;
    let products =
        deadline_station_products(archive.normalized(), &mut processor, ORIGIN_NANOS, false)?;
    let motion: Vec<_> = products
        .iter()
        .filter(|p| p.product_kind == ProductKind::StationGroundMotion)
        .collect();
    assert!(motion.len() > 2);
    assert!(
        processor
            .motion_summary()
            .ok_or("motion summary")?
            .pga_available
            > 0
    );
    assert!(
        processor
            .motion_summary()
            .ok_or("motion summary")?
            .pgv_available
            > 0
    );
    let mut currents = std::collections::BTreeMap::new();
    for product in motion {
        let value: eew_products::ground_motion_v2::StationMotionObservation =
            serde_json::from_value(product.payload.clone())?;
        value.validate()?;
        assert!(value.pga.sigma_ln.is_none() && value.pgv.sigma_ln.is_none());
        assert_eq!(value.source_clock_accuracy, "unknown");
        assert!(!value.qualification.contains("modeled complete-record"));
        assert!(!value.warning_capability);
        if let Some(prior) = currents.insert(product.product_id.clone(), product) {
            assert!(product.revision > prior.revision);
        }
    }
    assert!(
        currents
            .values()
            .all(|p| p.lifecycle == eew_protocol::Lifecycle::Expired)
    );
    exercise_live_station_bridge(
        archive.normalized(),
        processor.summary(),
        &products,
        processor.motion_summary(),
        None,
        None,
    )?;
    // A fresh processor under the same authored authority repeats the original
    // records; runtime resets intentionally start a new episode after withdrawal.
    let mut repeat =
        eew_backend::live_station::DevelopmentStationProcessor::new(service()?.producer().clone())?;
    repeat.enable_motion(
        "authored.live-motion.1",
        UtcTimestamp::from_unix_nanos(ORIGIN_NANOS)?,
    )?;
    assert_eq!(
        products,
        deadline_station_products(archive.normalized(), &mut repeat, ORIGIN_NANOS, false)?
    );
    Ok(())
}

#[test]
fn live_motion_monotonic_expiry_and_loss_start_a_new_episode() -> Result<(), Box<dyn Error>> {
    use eew_domain::MonotonicTimestamp;
    let scratch = Scratch::new("eew-backend-live-motion-expiry")?;
    let path = write_session(&scratch, true)?;
    let mut session = eew_backend::historical::verify_file_path(&path)?;
    let archive = eew_backend::read_session(&mut session)?;
    let mut processor =
        eew_backend::live_station::DevelopmentStationProcessor::new(service()?.producer().clone())?;
    processor.enable_motion(
        "authored.live-motion.expiry",
        UtcTimestamp::from_unix_nanos(ORIGIN_NANOS)?,
    )?;
    let clock = |utc: i64, mono: u64| -> Result<eew_core::ManualClock, Box<dyn Error>> {
        Ok(eew_core::ManualClock::new(
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(utc)?),
            MonotonicTimestamp::from_nanos(mono),
        ))
    };
    let first_clock = clock(ORIGIN_NANOS + 40_000_000_000, 40_000_000_000)?;
    let mut records = archive.normalized().to_vec();
    records.sort_by_cached_key(|r| {
        (
            r.summary().record_end_exclusive_utc,
            r.summary().canonical_source,
        )
    });
    let mut original = Vec::new();
    for record in &records {
        original.extend(processor.ingest(record, &first_clock)?);
    }
    let settled = clock(ORIGIN_NANOS + 45_000_000_000, 45_000_000_000)?;
    original.extend(processor.advance(&settled)?);
    let last = original
        .iter()
        .rev()
        .find(|p| {
            p.product_kind == ProductKind::StationGroundMotion
                && p.lifecycle == eew_protocol::Lifecycle::Active
        })
        .ok_or("active motion")?
        .clone();
    // UTC presentation jumps cannot shorten the same-process monotonic lease.
    let forward_utc = clock(ORIGIN_NANOS + 3_600_000_000_000, 46_000_000_000)?;
    assert!(
        processor
            .advance(&forward_utc)?
            .iter()
            .all(|p| p.product_kind != ProductKind::StationGroundMotion)
    );
    let due = clock(ORIGIN_NANOS + 76_000_000_000, 76_000_000_000)?;
    let expired = processor.advance(&due)?;
    let withdrawn = expired
        .iter()
        .find(|p| p.product_id == last.product_id)
        .ok_or("monotonic expiry")?;
    assert_eq!(withdrawn.lifecycle, eew_protocol::Lifecycle::Expired);
    assert_eq!(withdrawn.payload, last.payload);
    assert!(
        processor
            .advance(&due)?
            .iter()
            .all(|p| p.product_kind != ProductKind::StationGroundMotion)
    );
    processor.invalidate()?;
    let mut restarted = Vec::new();
    for record in &records {
        restarted.extend(processor.ingest(record, &due)?);
    }
    let resumed = clock(ORIGIN_NANOS + 81_000_000_000, 81_000_000_000)?;
    restarted.extend(processor.advance(&resumed)?);
    let new = restarted
        .iter()
        .find(|p| p.product_kind == ProductKind::StationGroundMotion)
        .ok_or("new episode")?;
    assert_ne!(new.product_id, last.product_id);
    processor.invalidate()?;
    let loss = processor.advance(&resumed)?;
    assert!(loss.iter().any(|p| {
        p.product_kind == ProductKind::StationGroundMotion
            && p.lifecycle == eew_protocol::Lifecycle::Expired
            && p.status_reason
                .as_deref()
                .is_some_and(|s| s.contains("input loss"))
    }));
    let mut after_loss = Vec::new();
    for record in &records {
        after_loss.extend(processor.ingest(record, &resumed)?);
    }
    let ready = clock(ORIGIN_NANOS + 86_000_000_000, 86_000_000_000)?;
    after_loss.extend(processor.advance(&ready)?);
    let active = after_loss
        .iter()
        .rev()
        .find(|p| p.product_kind == ProductKind::StationGroundMotion)
        .ok_or("motion after loss")?;
    let retired_id = active.product_id.clone();
    let external = eew_backend::live_station::motion::withdrawals(
        &after_loss,
        eew_core::Clock::now(&ready)?,
        "daemon continuity barrier",
    )?;
    assert!(!external.is_empty());
    processor.invalidate_after_output_withdrawal()?;
    assert!(
        processor
            .advance(&ready)?
            .iter()
            .all(|p| p.product_kind != ProductKind::StationGroundMotion)
    );
    let mut next_episode = Vec::new();
    for record in &records {
        next_episode.extend(processor.ingest(record, &ready)?);
    }
    let next_ready = clock(ORIGIN_NANOS + 91_000_000_000, 91_000_000_000)?;
    next_episode.extend(processor.advance(&next_ready)?);
    assert!(
        next_episode
            .iter()
            .any(|p| p.product_kind == ProductKind::StationGroundMotion
                && p.product_id != retired_id)
    );
    Ok(())
}

#[test]
fn live_nowcast_projects_actual_motion_with_original_inputs_and_finite_withdrawal()
-> Result<(), Box<dyn Error>> {
    let scratch = Scratch::new("eew-backend-live-nowcast")?;
    let path = write_session(&scratch, true)?;
    let mut session = eew_backend::historical::verify_file_path(&path)?;
    let archive = eew_backend::read_session(&mut session)?;
    let epoch = archive.normalized()[0].metadata().epoch();
    let config = eew_products::direct_motion::NowcastConfig {
        grid: eew_products::grid::Grid::new(
            "authored.live.grid",
            epoch.latitude_degrees() - 0.05,
            epoch.latitude_degrees() + 0.05,
            epoch.longitude_degrees() - 0.05,
            epoch.longitude_degrees() + 0.05,
            2,
            2,
        )?,
        radius_km: 60.0,
        decay_exponent: 1.2,
        extrapolation_radius_km: 5.0,
        maximum_data_age_nanos: 60_000_000_000,
    };
    let bytes = serde_json::to_vec_pretty(&config)?;
    let mut processor =
        eew_backend::live_station::DevelopmentStationProcessor::new(service()?.producer().clone())?;
    assert!(processor.enable_direct_nowcast(&bytes).is_err());
    processor.enable_motion(
        "authored.live-nowcast",
        UtcTimestamp::from_unix_nanos(ORIGIN_NANOS)?,
    )?;
    processor.enable_direct_nowcast(&bytes)?;
    assert_eq!(processor.nowcast_configuration(), Some(bytes.as_slice()));
    let products =
        deadline_station_products(archive.normalized(), &mut processor, ORIGIN_NANOS, false)?;
    let summary = processor.nowcast_summary().ok_or("nowcast summary")?;
    assert!(
        summary.window_products > 0
            && summary.pga_supported_cells > 0
            && summary.pgv_supported_cells > 0
    );
    assert!(summary.expiry_products >= 2);
    let mut latest = std::collections::BTreeMap::new();
    for product in products
        .iter()
        .filter(|p| p.product_kind == ProductKind::GroundMotionGrid)
    {
        let frame: eew_products::direct_motion::DirectMotionNowcast =
            serde_json::from_value(product.payload.clone())?;
        frame.validate()?;
        assert_eq!(
            frame.schema_version,
            eew_products::direct_motion::LIVE_SCHEMA
        );
        assert!(
            !frame
                .live_timing
                .as_ref()
                .ok_or("live timing")?
                .data_age_qualified
        );
        assert!(frame.cells.iter().all(|c| c.total_sigma_ln.is_none()));
        assert!(!frame.warning_capability);
        latest.insert(product.product_id.clone(), product);
    }
    assert!(
        latest
            .values()
            .all(|p| p.lifecycle == eew_protocol::Lifecycle::Expired)
    );
    exercise_live_station_bridge(
        archive.normalized(),
        processor.summary(),
        &products,
        processor.motion_summary(),
        processor.nowcast_summary(),
        None,
    )?;
    let mut repeat =
        eew_backend::live_station::DevelopmentStationProcessor::new(service()?.producer().clone())?;
    repeat.enable_motion(
        "authored.live-nowcast",
        UtcTimestamp::from_unix_nanos(ORIGIN_NANOS)?,
    )?;
    repeat.enable_direct_nowcast(&bytes)?;
    assert_eq!(
        products,
        deadline_station_products(archive.normalized(), &mut repeat, ORIGIN_NANOS, false)?
    );
    Ok(())
}

#[test]
#[ignore = "retained development records; set EEW_DEADLINE_STATION_SESSION"]
fn development_deadline_station_consumes_retained_natural_records() -> Result<(), Box<dyn Error>> {
    let progress = |stage: &str| -> Result<(), Box<dyn Error>> {
        if let Ok(output) = std::env::var("EEW_DEADLINE_STATION_RESULT") {
            fs::write(format!("{output}.progress"), stage)?;
        }
        Ok(())
    };
    progress("verifying retained session")?;
    let path = std::env::var("EEW_DEADLINE_STATION_SESSION")?;
    let mut session = eew_backend::historical::verify_file_path(Path::new(&path))?;
    progress("admitting archive records")?;
    let origin = session.descriptor().start_unix_nanos;
    assert_ne!(
        session.descriptor().evidence_class,
        "synthetic_fault_injection"
    );
    let archive = eew_backend::read_session(&mut session)?;
    progress("selecting complete-record prefix")?;
    assert!(archive.records_not_normalized() == 0 && !archive.normalized().is_empty());
    let through = UtcTimestamp::from_unix_nanos(origin + 120_000_000_000)?;
    let selected: Vec<_> = archive
        .normalized()
        .iter()
        .filter(|record| {
            let summary = record.summary();
            summary.record_start_utc.unix_nanos() >= origin
                && summary.record_end_exclusive_utc <= through
        })
        .cloned()
        .collect();
    assert!(!selected.is_empty());
    progress("processing prefix")?;
    let mut processor =
        eew_backend::live_station::DevelopmentStationProcessor::new(service()?.producer().clone())?;
    let live_motion = std::env::var("EEW_LIVE_STATION_MOTION").is_ok_and(|v| v == "1");
    let nowcast_config = std::env::var("EEW_LIVE_DIRECT_NOWCAST_CONFIG")
        .ok()
        .map(fs::read)
        .transpose()?;
    let source_config = std::env::var("EEW_LIVE_SOURCE_CONFIG")
        .ok()
        .map(fs::read)
        .transpose()?;
    if live_motion {
        processor.enable_motion(
            "retained.development.live-motion",
            UtcTimestamp::from_unix_nanos(origin)?,
        )?;
    }
    if let Some(bytes) = &nowcast_config {
        processor.enable_direct_nowcast(bytes)?;
    }
    if let Some(bytes) = &source_config {
        processor.enable_source(
            bytes,
            "retained.development.live-source",
            UtcTimestamp::from_unix_nanos(origin)?,
        )?;
    }
    let first = deadline_station_products(&selected, &mut processor, origin, true)?;
    let summary = processor.summary().clone();
    let motion_summary = processor.motion_summary().cloned();
    let nowcast_summary = processor.nowcast_summary().cloned();
    let source_summary = processor.source_summary().cloned();
    exercise_live_station_bridge(
        &selected,
        &summary,
        &first,
        motion_summary.as_ref(),
        nowcast_summary.as_ref(),
        source_summary.as_ref(),
    )?;
    progress("repeating prefix after invalidation")?;
    assert!(summary.frames_available > 0 && summary.failure.is_none());
    if live_motion || source_config.is_some() {
        processor = eew_backend::live_station::DevelopmentStationProcessor::new(
            service()?.producer().clone(),
        )?;
        if live_motion {
            processor.enable_motion(
                "retained.development.live-motion",
                UtcTimestamp::from_unix_nanos(origin)?,
            )?;
        }
        if let Some(bytes) = &nowcast_config {
            processor.enable_direct_nowcast(bytes)?;
        }
        if let Some(bytes) = &source_config {
            processor.enable_source(
                bytes,
                "retained.development.live-source",
                UtcTimestamp::from_unix_nanos(origin)?,
            )?;
        }
    } else {
        processor.invalidate()?;
    }
    let second = deadline_station_products(&selected, &mut processor, origin, true)?;
    assert_eq!(first, second);
    progress("prefix passed")?;
    if let Ok(output) = std::env::var("EEW_DEADLINE_STATION_RESULT") {
        let mut result = serde_json::json!({
            "evidence": "retained natural complete-record prefix; authored backlogged ingress/processing clock, original archive receipt lineage; engineering check only, no live availability or latency claim",
            "records_available": archive.normalized().len(), "records_selected": selected.len(),
            "sample_start_unix_nanos": origin, "sample_end_limit_unix_nanos": through.unix_nanos(),
            "summary": summary, "products": first.len(), "repeat_exact": true, "warning_capability": false,
            "live_bridge": {"native_envelopes_preserved": first.len(), "schema": eew_backend::live_station::view::SCHEMA, "clock_quality": "host_unqualified", "latency_basis": "unavailable"},
        });
        if live_motion {
            result["motion_summary"] = serde_json::to_value(motion_summary)?;
            result["motion_products"] = serde_json::to_value(
                first
                    .iter()
                    .filter(|p| p.product_kind == ProductKind::StationGroundMotion)
                    .collect::<Vec<_>>(),
            )?;
            result["live_bridge"]["schema"] =
                serde_json::json!(eew_backend::live_station::view::MOTION_SCHEMA);
        }
        if nowcast_summary.is_some() {
            result["nowcast_summary"] = serde_json::to_value(nowcast_summary)?;
            result["nowcast_products"] = serde_json::to_value(
                first
                    .iter()
                    .filter(|p| p.product_kind == ProductKind::GroundMotionGrid)
                    .collect::<Vec<_>>(),
            )?;
            result["live_bridge"]["schema"] =
                serde_json::json!(eew_backend::live_station::view::NOWCAST_SCHEMA);
        }
        if source_summary.is_some() {
            result["source_summary"] = serde_json::to_value(source_summary)?;
            result["source_products"] = serde_json::to_value(
                first
                    .iter()
                    .filter(|p| {
                        matches!(
                            p.product_kind,
                            ProductKind::EventHypothesis
                                | ProductKind::SourceRevision
                                | ProductKind::ArrivalField
                        )
                    })
                    .collect::<Vec<_>>(),
            )?;
            result["live_bridge"]["schema"] =
                serde_json::json!(eew_backend::live_station::view::SOURCE_SCHEMA);
        }
        fs::write(output, serde_json::to_vec_pretty(&result)?)?;
    }
    Ok(())
}

#[test]
fn explicit_compensated_processing_reaches_actual_products_and_repeats()
-> Result<(), Box<dyn Error>> {
    let scratch = Scratch::new("eew-detection-publication-compensated")?;
    let descriptor = write_session(&scratch, true)?;
    let mut legacy = service()?;
    open(&mut legacy, &descriptor)?;
    let legacy_hash = legacy
        .detection_summary()
        .ok_or("missing legacy summary")?
        .configuration_sha256
        .clone();
    let mut selected: HistoricalSession = serde_json::from_slice(&fs::read(&descriptor)?)?;
    assert!(
        !serde_json::to_value(&selected)?
            .as_object()
            .ok_or("not an object")?
            .contains_key("station_processing")
    );
    selected.schema_version = HISTORICAL_SESSION_SCHEMA_V5.to_owned();
    fs::write(&descriptor, serde_json::to_vec_pretty(&selected)?)?;
    let mut default_v5 = service()?;
    open(&mut default_v5, &descriptor)?;
    let default_summary = default_v5
        .detection_summary()
        .ok_or("missing schema-5 legacy summary")?;
    assert_eq!(
        default_summary.schema_version,
        "eew.detection-run.summary/2"
    );
    assert_eq!(default_summary.station_processing, None);
    assert_eq!(default_summary.configuration_sha256, legacy_hash);
    selected.station_processing = Some(HistoricalStationProcessing::CompensatedAnchorV5Development);
    fs::write(&descriptor, serde_json::to_vec_pretty(&selected)?)?;
    let mut backend = service()?;
    let epoch = open(&mut backend, &descriptor)?;
    let summary = backend
        .detection_summary()
        .ok_or("missing selected summary")?;
    assert!(summary.scientific_path_available);
    assert_eq!(summary.schema_version, "eew.detection-run.summary/3");
    assert_eq!(summary.station_processing, selected.station_processing);
    assert_ne!(summary.configuration_sha256, legacy_hash);
    assert!(summary.frames_available > 0);
    assert!(summary.candidates > 0);
    let epoch = seek_to(
        &mut backend,
        &epoch,
        u64::try_from(TOTAL_SECONDS)? * 1_000_000_000,
    )?;
    let first = scientific_products(&backend)?;
    for product in backend.store().products() {
        if product.product_kind == ProductKind::DetectionObservation {
            let candidate: eew_products::detection::DetectionCandidate =
                serde_json::from_value(product.payload.clone())?;
            candidate.validate()?;
            assert!(candidate.lineage.response_corrected);
            assert!(candidate.lineage.canonical_orientation);
            assert!(candidate.lineage.pipeline_identity.contains("/5"));
            assert_eq!(candidate.lineage.sample_rate_hz, 50.0);
            assert_eq!(
                candidate.detector.threshold_basis,
                Some(eew_products::detection::ThresholdBasis::Unselected)
            );
            assert!(!candidate.warning_capability);
        }
    }
    let epoch = seek_to(&mut backend, &epoch, 0)?;
    seek_to_end(&mut backend, &epoch)?;
    assert_eq!(first, scientific_products(&backend)?);
    for schema in [
        eew_backend::HISTORICAL_SESSION_SCHEMA_V1,
        HISTORICAL_SESSION_SCHEMA,
        eew_backend::HISTORICAL_SESSION_SCHEMA_V3,
        eew_backend::HISTORICAL_SESSION_SCHEMA_V4,
    ] {
        let mut invalid = selected.clone();
        invalid.schema_version = schema.to_owned();
        assert!(matches!(
            eew_backend::historical::verify(invalid),
            Err(eew_backend::historical::SessionError::StationProcessingRequiresSchema5)
        ));
    }
    selected.expected_stream_registry = None;
    fs::write(&descriptor, serde_json::to_vec_pretty(&selected)?)?;
    let mut unavailable = service()?;
    open(&mut unavailable, &descriptor)?;
    let summary = unavailable
        .detection_summary()
        .ok_or("missing refused processing summary")?;
    assert!(!summary.scientific_path_available);
    assert!(summary.scientific_path_unavailable_reason.is_some());
    assert_eq!(summary.station_processing, selected.station_processing);
    assert_eq!(summary.frames_consumed, Some(0));
    assert!(!summary.warning_capability);
    Ok(())
}

#[test]
fn explicit_nyquist_processing_admits_authored_archive_motion() -> Result<(), Box<dyn Error>> {
    use eew_backend::{HISTORICAL_SESSION_SCHEMA_V6, historical::SessionError};
    use std::fmt::Write as _;

    let scratch = Scratch::new("eew-nyquist-archive")?;
    let path = write_session(&scratch, true)?;
    let mut descriptor: HistoricalSession = serde_json::from_slice(&fs::read(&path)?)?;
    descriptor.schema_version = HISTORICAL_SESSION_SCHEMA_V6.to_owned();

    // The same public authored degree-five roots used by the component reference.
    let reference: serde_json::Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/scipy-response-correction/v3/reference.json"
    ))?;
    let mut roots = String::new();
    for (element, key) in [("Zero", "sensor_zeros"), ("Pole", "sensor_poles")] {
        for (index, root) in reference["configuration"][key]
            .as_array()
            .ok_or("invalid authored root array")?
            .iter()
            .enumerate()
        {
            write!(
                roots,
                r#"<{element} number="{index}"><Real>{}</Real><Imaginary>{}</Imaginary></{element}>"#,
                root[0], root[1],
            )?;
        }
    }
    let mut metadata = String::new();
    let original = metadata_document();
    let mut sections = original.split(r#"<Zero number="0">"#);
    metadata.push_str(sections.next().ok_or("missing authored metadata")?);
    for section in sections {
        let (_, tail) = section
            .split_once("</PolesZeros>")
            .ok_or("missing stage end")?;
        metadata.push_str(&roots);
        metadata.push_str("</PolesZeros>");
        metadata.push_str(tail);
    }
    descriptor.expected_stream_registry = Some(expected_stream_registry(metadata.as_bytes())?);
    let lead_seconds = 35_usize;
    descriptor.end_exclusive_unix_nanos += i64::try_from(lead_seconds)? * 1_000_000_000;
    for (file, (channel, trace)) in descriptor
        .files
        .iter_mut()
        .zip(CHANNELS.iter().zip(traces()))
    {
        let mut counts = vec![0; lead_seconds * 100];
        counts.extend(trace);
        let bytes = channel_object(channel, &counts)?;
        fs::write(&file.path, &bytes)?;
        file.sha256 = hex(&Sha256::digest(&bytes));
    }
    let station_xml = descriptor
        .files
        .last_mut()
        .ok_or("missing authored metadata file")?;
    fs::write(&station_xml.path, &metadata)?;
    station_xml.sha256 = hex(&Sha256::digest(metadata.as_bytes()));

    fs::write(&path, serde_json::to_vec(&descriptor)?)?;
    let mut default = service()?;
    open(&mut default, &path)?;
    let default_summary = default
        .detection_summary()
        .ok_or("missing default summary")?;
    assert_eq!(default_summary.station_processing, None);
    assert_eq!(
        default_summary.schema_version,
        "eew.detection-run.summary/2"
    );
    assert_eq!(default_summary.candidates, 0);

    descriptor.station_motion_development = Some(Default::default());
    descriptor.station_processing =
        Some(HistoricalStationProcessing::CompensatedAnchorV5Development);
    fs::write(&path, serde_json::to_vec(&descriptor)?)?;
    let mut compensated = service()?;
    open(&mut compensated, &path)?;
    let compensated_summary = compensated
        .detection_summary()
        .ok_or("missing /5 summary")?;
    assert_eq!(compensated_summary.candidates, 0);
    assert_eq!(
        compensated_summary
            .station_motion
            .as_ref()
            .ok_or("missing /5 motion summary")?
            .native_measurements,
        0
    );

    descriptor.station_processing =
        Some(HistoricalStationProcessing::NyquistRegularizedV6Development);
    let mut wrong_schema = descriptor.clone();
    wrong_schema.station_motion_development = None;
    wrong_schema.schema_version = HISTORICAL_SESSION_SCHEMA_V5.to_owned();
    assert!(matches!(
        eew_backend::historical::verify(wrong_schema),
        Err(SessionError::NyquistStationProcessingRequiresSchema6)
    ));
    let mut advanced_mode = descriptor.clone();
    advanced_mode
        .station_motion_development
        .as_mut()
        .ok_or("missing fixture motion")?
        .local_magnitude_development = true;
    assert!(matches!(
        eew_backend::historical::verify(advanced_mode),
        Err(SessionError::InvalidMotionConfig { .. })
    ));

    fs::write(&path, serde_json::to_vec(&descriptor)?)?;
    let mut selected = service()?;
    let epoch = open(&mut selected, &path)?;
    let summary = selected.detection_summary().ok_or("missing /6 summary")?;
    assert!(summary.scientific_path_available);
    assert_eq!(summary.station_processing, descriptor.station_processing);
    assert_ne!(
        summary.configuration_sha256,
        compensated_summary.configuration_sha256
    );
    let duration = u64::try_from(TOTAL_SECONDS + lead_seconds)?;
    assert_eq!(summary.frames_consumed, Some(duration));
    assert!(!summary.warning_capability);
    let motion = summary
        .station_motion
        .as_ref()
        .ok_or("missing /6 motion summary")?;
    assert!(motion.native_measurements > 0, "{motion:?}");
    let pipeline_sha256 = summary.configuration_sha256.clone();
    let check_cut = |backend: &BackendService| -> Result<Vec<String>, Box<dyn Error>> {
        let products = backend.store().products();
        let mut motion = Vec::new();
        for product in products
            .iter()
            .filter(|product| product.product_kind == ProductKind::StationGroundMotion)
        {
            let observation: eew_products::ground_motion_v2::StationMotionObservation =
                serde_json::from_value(product.payload.clone())?;
            observation.validate()?;
            if observation.pgv.peaks.is_some() {
                assert_eq!(observation.pipeline_configuration_sha256, pipeline_sha256);
                assert_eq!(observation.inputs.len(), 3);
                motion.push(serde_json::to_string(product)?);
            }
        }
        motion.sort();
        assert!(!motion.is_empty());
        Ok(motion)
    };
    let at = (duration - 1) * 1_000_000_000;
    let epoch = seek_to(&mut selected, &epoch, at)?;
    let first = check_cut(&selected)?;
    let epoch = seek_to(&mut selected, &epoch, 0)?;
    seek_to(&mut selected, &epoch, at)?;
    assert_eq!(first, check_cut(&selected)?);
    Ok(())
}

#[test]
#[ignore = "requires explicitly supplied hash-bound permitted development contexts; no acquisition"]
fn compensated_backend_consumes_retained_natural_contexts() -> Result<(), Box<dyn Error>> {
    let cases: serde_json::Value = serde_json::from_slice(&fs::read(std::env::var(
        "EEW_COMPENSATED_DEVELOPMENT_CASES",
    )?)?)?;
    let mut results = Vec::new();
    let cases = cases.as_array().ok_or("cases must be an array")?;
    assert_eq!(
        cases.len(),
        4,
        "this check requires the four declared contexts"
    );
    for case in cases {
        let mut verified = eew_backend::historical::verify_file_path(Path::new(
            case["descriptor"].as_str().ok_or("missing descriptor")?,
        ))?;
        let mut descriptor = verified.descriptor().clone();
        assert_eq!(descriptor.evidence_class, "historical_scientific_replay");
        assert_eq!(
            descriptor.station_processing,
            Some(HistoricalStationProcessing::CompensatedAnchorV5Development)
        );
        let archive = eew_backend::read_session(&mut verified)?;
        let mut backend = service()?;
        let run = eew_backend::detection::run(
            &backend.snapshot().products[0].producer,
            ProtocolTimestamp::from_utc(UtcTimestamp::from_unix_nanos(
                descriptor.start_unix_nanos,
            )?),
            &descriptor,
            &archive,
        )?;
        let summary = run.summary();
        if let Ok(path) = std::env::var("EEW_COMPENSATED_DEVELOPMENT_RESULT") {
            let records: Vec<_> = archive.normalized().iter().map(|record| {
                let admitted = record.admitted_miniseed();
                serde_json::json!({"source": record.summary().canonical_source, "sha256": admitted.raw_sha256(), "start": admitted.start_time_utc(), "end": admitted.expected_next_sample_time_utc()})
            }).collect();
            fs::write(
                Path::new(&path).with_file_name(format!(
                    "{}-consumption.json",
                    case["name"].as_str().ok_or("missing context name")?
                )),
                serde_json::to_vec_pretty(
                    &serde_json::json!({"summary":summary,"records":records}),
                )?,
            )?;
        }
        assert!(
            summary.scientific_path_available,
            "{:?}",
            summary.scientific_path_unavailable_reason
        );
        assert!(summary.metadata_refusals.is_empty());
        assert_eq!(summary.records_refused, 0);
        assert_eq!(summary.records_not_normalized, 0);
        assert_eq!(summary.records_beyond_limit, 0);
        assert_eq!(
            summary.frames_consumed,
            Some(case["frames"].as_u64().ok_or("missing frame reference")?)
        );
        assert_eq!(
            summary.frames_emitted,
            case["pipeline_frames"]
                .as_u64()
                .ok_or("missing pipeline frame reference")?
        );
        assert_eq!(
            summary.candidates,
            case["candidates"]
                .as_u64()
                .ok_or("missing candidate reference")?
        );
        assert_eq!(
            summary.picks,
            case["picks"].as_u64().ok_or("missing pick reference")?
        );
        let mut candidate_onsets = Vec::new();
        let mut pick_onsets = Vec::new();
        for product in run.scheduled() {
            match product.envelope.product_kind {
                ProductKind::DetectionObservation => {
                    let candidate: eew_products::detection::DetectionCandidate =
                        serde_json::from_value(product.envelope.payload.clone())?;
                    candidate.validate()?;
                    candidate_onsets.push(serde_json::json!([
                        candidate.first_crossing_utc,
                        candidate.stream.canonical_source
                    ]));
                    assert_eq!(
                        candidate.detector.configuration_sha256,
                        case["station_configuration_sha256"]
                            .as_str()
                            .ok_or("missing station configuration pin")?
                    );
                    assert!(candidate.lineage.pipeline_identity.contains(
                        eew_core::ResponseCorrectionProfile::CompensatedAnchorV5.identity()
                    ));
                    assert_eq!(candidate.lineage.sample_rate_hz, 50.0);
                    assert!(
                        candidate.lineage.response_corrected
                            && candidate.lineage.canonical_orientation
                    );
                    assert_eq!(
                        candidate.detector.threshold_basis,
                        Some(eew_products::detection::ThresholdBasis::Unselected)
                    );
                    assert!(!candidate.warning_capability);
                }
                ProductKind::PhasePick => {
                    let pick: eew_products::phase_pick::PhasePick =
                        serde_json::from_value(product.envelope.payload.clone())?;
                    pick.validate()?;
                    pick_onsets.push(serde_json::json!([pick.onset_utc, pick.family]));
                    assert!(!pick.warning_capability);
                }
                _ => return Err("unexpected station product".into()),
            }
        }
        assert_eq!(
            serde_json::to_value(candidate_onsets)?,
            case["candidate_onsets"]
        );
        assert_eq!(serde_json::to_value(pick_onsets)?, case["pick_onsets"]);
        descriptor.schema_version = eew_backend::HISTORICAL_SESSION_SCHEMA_V6.to_owned();
        descriptor.system_source_development = Some(eew_backend::source::SystemSourceConfig {
            source: eew_backend::source::HistoricalSourceConfig {
                ground_motion: None,
                intensity: None,
                fitting: eew_source::SourceConfig {
                    model: eew_products::arrival::VelocityModel::new(
                        "unselected-natural-diagnostic/1",
                        6.0,
                        3.5,
                        0.1,
                    )?,
                    grid: eew_products::grid::Grid::new(
                        "natural-diagnostic",
                        32.0,
                        36.0,
                        -120.0,
                        -114.0,
                        5,
                        5,
                    )?,
                    fixed_depth_km: 10.0,
                    additional_depths_km: Vec::new(),
                    residual_tolerance_s: 0.3,
                    minimum_stations: 4,
                    maximum_hypotheses: 4,
                    maximum_observations: 64,
                    maximum_distance_km: 500.0,
                    refinement_rounds: 1,
                    maximum_evaluations: 100_000,
                    search_strategy: eew_source::SearchStrategy::CoarseConsensusV1,
                },
                availability_delay_nanos: 0,
                observation_window_nanos: 900_000_000_000,
                event_lease_nanos: 60_000_000_000,
                maximum_updates: 64,
                maximum_total_evaluations: 1_000_000,
            },
            indeterminate_phase: eew_backend::source::IndeterminatePhasePolicy::Exclude,
        });
        let _validated = eew_backend::historical::verify(descriptor.clone())?;
        let excluded = eew_backend::source::run_system(
            &backend.snapshot().products[0].producer,
            &descriptor,
            &archive,
            &run,
        )?;
        descriptor
            .system_source_development
            .as_mut()
            .ok_or("missing system config")?
            .indeterminate_phase = eew_backend::source::IndeterminatePhasePolicy::AssumeP;
        let assumed = eew_backend::source::run_system(
            &backend.snapshot().products[0].producer,
            &descriptor,
            &archive,
            &run,
        )?;
        for source in [&excluded, &assumed] {
            assert_eq!(source.summary.metadata_unavailable, 0);
            assert_eq!(source.summary.availability_outside_session, 0);
            assert_eq!(source.summary.out_of_scope_observations, 0);
            assert!(
                source.scheduled.is_empty(),
                "one station cannot create a source"
            );
        }
        let expected_s = case["pick_onsets"]
            .as_array()
            .ok_or("missing onset reference")?
            .iter()
            .filter(|row| row[1] == "s")
            .count();
        assert_eq!(excluded.summary.admitted_observations, expected_s);
        assert_eq!(
            assumed.summary.admitted_observations,
            usize::try_from(summary.picks)?
        );
        assert_eq!(
            assumed
                .summary
                .system_onsets
                .as_ref()
                .ok_or("missing system summary")?
                .s_assessments,
            expected_s
        );
        results.push(serde_json::json!({"context": case["name"], "summary": summary,"system_excluded":excluded.summary,"system_assumed":assumed.summary}));
    }
    if let Ok(path) = std::env::var("EEW_COMPENSATED_DEVELOPMENT_RESULT") {
        fs::write(path, serde_json::to_vec_pretty(&results)?)?;
    }
    Ok(())
}

#[test]
#[ignore = "requires four retained permitted contexts and local output directory; no acquisition"]
fn station_motion_consumes_retained_natural_contexts() -> Result<(), Box<dyn Error>> {
    use eew_products::ground_motion_v2::StationMotionObservation;
    let cases: serde_json::Value = serde_json::from_slice(&fs::read(std::env::var(
        "EEW_COMPENSATED_DEVELOPMENT_CASES",
    )?)?)?;
    let output = PathBuf::from(std::env::var("EEW_STATION_MOTION_DEVELOPMENT_RESULT")?);
    fs::create_dir_all(&output)?;
    let cases = cases.as_array().ok_or("cases array")?;
    assert_eq!(cases.len(), 4);
    let mut results = Vec::new();
    for case in cases {
        let name = case["name"].as_str().ok_or("context")?;
        let mut verified = eew_backend::historical::verify_file_path(Path::new(
            case["descriptor"].as_str().ok_or("descriptor")?,
        ))?;
        let mut descriptor = verified.descriptor().clone();
        assert_eq!(descriptor.evidence_class, "historical_scientific_replay");
        descriptor.schema_version = eew_backend::HISTORICAL_SESSION_SCHEMA_V6.to_owned();
        descriptor.station_motion_development =
            Some(eew_backend::station_motion::HistoricalMotionConfig::default());
        let review_enabled = std::env::var_os("EEW_POST_EVENT_REVIEW_DEVELOPMENT").is_some();
        descriptor
            .station_motion_development
            .as_mut()
            .ok_or("motion config")?
            .post_event_review_development = review_enabled;
        descriptor.source_development = None;
        descriptor.system_source_development = None;
        let _verified_motion = eew_backend::historical::verify(descriptor.clone())?;
        let archive = eew_backend::read_session(&mut verified)?;
        let mut backend = service()?;
        let producer = backend.snapshot().products[0].producer.clone();
        let mut frames = Vec::new();
        let run = eew_backend::detection::run_with_frame_observer(
            &producer,
            ProtocolTimestamp::from_utc(UtcTimestamp::from_unix_nanos(
                descriptor.start_unix_nanos,
            )?),
            &descriptor,
            &archive,
            |frame| {
                let canonical = frame.canonical();
                let health = &frame
                    .response_correction()
                    .summary()
                    .health_assessed_window
                    .station_health;
                frames.push(serde_json::json!({
                "group":frame.component_window().summary().group,
                "grid_start":frame.output_start_utc(),"grid_end":frame.output_end_exclusive_utc(),
                "valid_from":frame.validity().and_then(|v|v.valid_from_output_sample_index),
                "unit":frame.unit().map(|unit|unit.stationxml_symbol()),
                "rate":frame.target_sample_rate_hz(),
                "upstream_reset":frame.orientation().summary().upstream_reset_channels,
                "amplitude_excluded":health.amplitude_recommendation==eew_core::HealthUseRecommendation::Exclude,
                "core_delay_ns":frame.signal_group_delay_nanos(),
                "instrument_delay_ns":frame.summary().instrument_residual_delay_nanos,
                "input_grid_phase":frame.basis().map(|b|b.input_grid_phase_nanos),
                "output_grid_phase":frame.basis().map(|b|b.output_grid_phase_nanos),
                "timing_basis":frame.basis().map(|b|b.timing_precision_basis),
                "timing_quantum_ns":frame.basis().map(|b|b.timing_quantum_nanos),
                "input_basis":frame.basis().map(|basis|basis.inputs.iter().map(|input|serde_json::json!([
                    input.canonical_source,input.metadata_epoch_sha256,input.response_sha256,input.direction_cosines_zne
                ])).collect::<Vec<_>>()),
                "vectors":canonical.map(|values|values.values().iter().map(|v|[
                    format!("{:016x}",v.z_up.to_bits()),format!("{:016x}",v.north.to_bits()),format!("{:016x}",v.east.to_bits())
                ]).collect::<Vec<_>>()),
            }));
            },
        )?;
        assert_eq!(run.summary().frames_consumed, case["frames"].as_u64());
        assert_eq!(
            run.summary().candidates,
            case["candidates"].as_u64().ok_or("candidates")?
        );
        assert_eq!(run.summary().picks, case["picks"].as_u64().ok_or("picks")?);
        let summary = run
            .summary()
            .station_motion
            .as_ref()
            .ok_or("motion summary")?;
        assert!(summary.upstream_available);
        assert_eq!(summary.frames_consumed, u64::try_from(frames.len())?);
        assert!(summary.pga_available > 0 && summary.pgv_available > 0);
        let products = run
            .scheduled()
            .iter()
            .filter(|p| {
                p.envelope.product_kind == ProductKind::StationGroundMotion
                    && p.operation == eew_protocol::Operation::Upsert
            })
            .map(|product| {
                let value: StationMotionObservation =
                    serde_json::from_value(product.envelope.payload.clone())?;
                value.validate()?;
                assert_eq!(value.pga.sigma_ln, None);
                assert_eq!(value.pgv.sigma_ln, None);
                Ok(value)
            })
            .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
        assert_eq!(products.len(), frames.len());
        assert_eq!(
            products.iter().filter(|p| p.pga.peaks.is_some()).count(),
            usize::try_from(summary.pga_available)?
        );
        assert_eq!(
            products.iter().filter(|p| p.pgv.peaks.is_some()).count(),
            usize::try_from(summary.pgv_available)?
        );
        let mut reference = serde_json::json!({"context":name,"frames":frames,"products":products,"summary":summary});
        if review_enabled {
            let reviews = eew_backend::post_event::run(&producer, &descriptor, &run)?;
            assert!(reviews.summary.available && !reviews.scheduled.is_empty());
            for scheduled in &reviews.scheduled {
                let review: eew_products::post_event::StationMotionReview =
                    serde_json::from_value(scheduled.envelope.payload.clone())?;
                review.validate()?;
                for (pga, peak) in [(true, &review.pga), (false, &review.pgv)] {
                    let peak = peak.as_ref().ok_or("natural supported peak")?;
                    let original = run
                        .scheduled()
                        .iter()
                        .find(|s| {
                            s.operation == eew_protocol::Operation::Upsert
                                && s.envelope.product_id.as_str() == peak.input_product_id
                                && s.envelope.revision.get() == peak.input_revision
                        })
                        .ok_or("natural original window")?;
                    assert_eq!(peak.input, original.envelope.payload);
                    assert_eq!(peak.input_created_utc, original.envelope.created_utc.utc());
                    assert_eq!(
                        peak.input_payload_sha256,
                        format!(
                            "{:x}",
                            Sha256::digest(serde_json::to_vec(&original.envelope.payload)?)
                        )
                    );
                    let expected = products
                        .iter()
                        .filter(|v| {
                            v.observation_id == peak.input_product_id && v.clipped != Some(true)
                        })
                        .filter_map(|v| {
                            if pga {
                                v.pga.peaks.as_ref()
                            } else {
                                v.pgv.peaks.as_ref()
                            }
                        })
                        .flat_map(|p| [p.north, p.east])
                        .reduce(f64::max)
                        .ok_or("natural maximum")?;
                    assert_eq!(peak.horizontal_amplitude_si, expected);
                }
            }
            reference["post_event_reviews"] = serde_json::to_value(
                reviews
                    .scheduled
                    .iter()
                    .map(|s| &s.envelope)
                    .collect::<Vec<_>>(),
            )?;
            reference["post_event_summary"] = serde_json::to_value(reviews.summary)?;
        }
        fs::write(
            output.join(format!("{name}-reference.json")),
            serde_json::to_vec(&reference)?,
        )?;
        results.push(serde_json::json!({"context":name,"summary":summary}));
    }
    fs::write(
        output.join("results.json"),
        serde_json::to_vec_pretty(&results)?,
    )?;
    Ok(())
}

#[test]
#[ignore = "requires explicitly pinned coincident development sessions and a private output directory; no acquisition"]
fn coincident_development_keeps_three_station_support_and_original_assessments()
-> Result<(), Box<dyn Error>> {
    use eew_backend::source::IndeterminatePhasePolicy;
    use eew_products::{
        ground_motion_v2::StationMotionObservation,
        phase_pick::{PhaseFamily, PhasePick},
    };
    use std::collections::{BTreeMap, BTreeSet};
    let cases: serde_json::Value = serde_json::from_slice(&fs::read(std::env::var(
        "EEW_COINCIDENT_DEVELOPMENT_CASES",
    )?)?)?;
    let output = PathBuf::from(std::env::var("EEW_COINCIDENT_DEVELOPMENT_RESULT")?);
    fs::create_dir_all(&output)?;
    let mut results = Vec::new();
    for case in cases.as_array().ok_or("case array")? {
        let name = case["name"].as_str().ok_or("context name")?;
        let mut verified = eew_backend::historical::verify_file_path(Path::new(
            case["descriptor"].as_str().ok_or("descriptor")?,
        ))?;
        let mut descriptor = verified.descriptor().clone();
        assert_eq!(descriptor.evidence_class, "historical_scientific_replay");
        assert_eq!(
            descriptor.station_processing,
            Some(HistoricalStationProcessing::CompensatedAnchorV5Development)
        );
        assert_eq!(
            descriptor.schema_version,
            eew_backend::HISTORICAL_SESSION_SCHEMA_V6
        );
        assert_eq!(
            descriptor
                .system_source_development
                .as_ref()
                .ok_or("system source config")?
                .source
                .fitting
                .minimum_stations,
            4
        );
        assert_eq!(
            descriptor
                .source_development
                .as_ref()
                .ok_or("external source config")?
                .fitting
                .minimum_stations,
            4
        );
        let urls: BTreeSet<_> = descriptor
            .files
            .iter()
            .filter(|file| file.kind == ReferenceKind::StationMetadata)
            .map(|file| {
                file.metadata_source_url
                    .as_deref()
                    .ok_or("per-file metadata URL")
            })
            .collect::<Result<_, _>>()?;
        assert_eq!(urls.len(), 3);
        let archive = eew_backend::read_session(&mut verified)?;
        let mut backend = service()?;
        let producer = backend.snapshot().products[0].producer.clone();
        let mut frames_by_station = BTreeMap::<String, u64>::new();
        let run = eew_backend::detection::run_with_frame_observer(
            &producer,
            ProtocolTimestamp::from_utc(UtcTimestamp::from_unix_nanos(
                descriptor.start_unix_nanos,
            )?),
            &descriptor,
            &archive,
            |frame| {
                *frames_by_station
                    .entry(
                        frame
                            .component_window()
                            .summary()
                            .group
                            .station()
                            .to_owned(),
                    )
                    .or_default() += 1;
            },
        )?;
        let summary = run.summary();
        fs::write(
            output.join(format!("{name}-consumption.json")),
            serde_json::to_vec_pretty(
                &serde_json::json!({"summary":summary,"frames_by_station":frames_by_station}),
            )?,
        )?;
        assert!(
            summary.scientific_path_available,
            "{:?}",
            summary.scientific_path_unavailable_reason
        );
        assert!(summary.metadata_refusals.is_empty());
        assert_eq!(summary.records_refused, 0);
        assert_eq!(summary.records_not_normalized, 0);
        assert_eq!(summary.records_beyond_limit, 0);
        assert_eq!(
            frames_by_station
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            vec!["DJJ", "GSC", "PASC"]
        );
        assert_eq!(
            summary.frames_consumed,
            Some(frames_by_station.values().sum())
        );
        let mut assessments = [0_usize; 3];
        let mut mmi_products = 0_u64;
        let mut motion_stations = BTreeSet::new();
        for product in run.scheduled() {
            if product.envelope.product_kind == ProductKind::PhasePick {
                let pick: PhasePick = serde_json::from_value(product.envelope.payload.clone())?;
                pick.validate()?;
                assert!(!pick.warning_capability);
                let index = match pick.family {
                    PhaseFamily::P => 0,
                    PhaseFamily::S => 1,
                    PhaseFamily::Indeterminate => 2,
                };
                assessments[index] += 1;
            } else if product.envelope.product_kind == ProductKind::StationGroundMotion
                && product.operation == eew_protocol::Operation::Upsert
                && product.envelope.payload_schema_version
                    == eew_products::ground_motion_v2::STATION_MOTION_SCHEMA
            {
                let value: StationMotionObservation =
                    serde_json::from_value(product.envelope.payload.clone())?;
                value.validate()?;
                assert_eq!(value.pga.sigma_ln, None);
                assert_eq!(value.pgv.sigma_ln, None);
                if value.pga.peaks.is_some() && value.pgv.peaks.is_some() {
                    let _new = motion_stations.insert(value.station_id);
                }
            } else if product.envelope.payload_schema_version
                == eew_products::station_intensity::STATION_MMI_SCHEMA
                && product.operation == eew_protocol::Operation::Upsert
            {
                let value: eew_products::station_intensity::StationMmiObservation =
                    serde_json::from_value(product.envelope.payload.clone())?;
                value.validate()?;
                mmi_products += 1;
            }
        }
        if descriptor
            .station_motion_development
            .as_ref()
            .is_some_and(|config| config.mmi_development)
        {
            assert_eq!(
                mmi_products,
                summary.frames_consumed.ok_or("consumed frames")?
            );
            let expected = case["expected"]
                .as_object()
                .ok_or("MMI expected original census")?;
            assert_eq!(summary.frames_consumed, expected["frames"].as_u64());
            assert_eq!(
                summary.candidates,
                expected["candidates"].as_u64().ok_or("candidates")?
            );
            assert_eq!(summary.picks, expected["picks"].as_u64().ok_or("picks")?);
            assert_eq!(
                serde_json::json!({"p":assessments[0],"s":assessments[1],"indeterminate":assessments[2]}),
                expected["original_assessments"]
            );
        } else {
            assert_eq!(mmi_products, 0);
        }
        assert_eq!(
            assessments.iter().sum::<usize>(),
            usize::try_from(summary.picks)?
        );
        assert_eq!(motion_stations.len(), 3);
        let excluded = eew_backend::source::run_system(&producer, &descriptor, &archive, &run)?;
        descriptor
            .system_source_development
            .as_mut()
            .ok_or("system config")?
            .indeterminate_phase = IndeterminatePhasePolicy::AssumeP;
        let assumed = eew_backend::source::run_system(&producer, &descriptor, &archive, &run)?;
        let external =
            eew_backend::source::run_with_detection(&producer, &descriptor, &archive, &run)?;
        for source in [&excluded, &assumed, &external] {
            assert!(
                source.scheduled.is_empty(),
                "three retained stations cannot satisfy the four-station minimum"
            );
            assert_eq!(source.summary.births, 0);
        }
        assert_eq!(
            excluded.summary.admitted_observations,
            assessments[0] + assessments[1]
        );
        assert_eq!(
            assumed.summary.admitted_observations,
            assessments.iter().sum::<usize>()
        );
        assert_eq!(
            assumed
                .summary
                .system_onsets
                .as_ref()
                .ok_or("system summary")?
                .s_assessments,
            assessments[1]
        );
        let references: Vec<_> = archive.external_phases().iter().map(|input|serde_json::json!({"reference_id":input.observation.reference_id,"event_id":input.event.event_id,"header_origin_utc":input.event.origin_utc,"header_raw_row":input.event.raw_row,"header_line_number":input.event.line_number,"canonical_source":input.observation.source.canonical(),"arrival_utc":input.observation.arrival_utc,"detailed_phase":input.observation.detailed_phase,"polarity":input.observation.polarity,"onset_code":input.observation.onset_code,"provider_quality":input.observation.provider_quality,"offset_seconds":input.observation.offset_seconds,"raw_row":input.observation.raw_row,"line_number":input.observation.line_number,"support":format!("{:?}",input.support),"raw_file_sha256":input.raw_file_sha256})).collect();
        // Keep onset diagnostics compact by default. An opted-in field diagnostic
        // retains actual original motion envelopes for independent input checks.
        let products: Vec<_> = run
            .scheduled()
            .iter()
            .filter(|product| {
                matches!(
                    product.envelope.product_kind,
                    ProductKind::DetectionObservation | ProductKind::PhasePick
                )
                || product.envelope.payload_schema_version == eew_products::station_intensity::STATION_MMI_SCHEMA
                || (descriptor.station_motion_development.as_ref().is_some_and(|c|c.direct_nowcast.is_some()) && matches!(product.envelope.payload_schema_version.as_str(), eew_products::ground_motion_v2::STATION_MOTION_SCHEMA | eew_products::direct_motion::SCHEMA))
            })
            .map(|product| {
                serde_json::json!({"at_ns":product.at_ns,"operation":product.operation,"envelope":product.envelope})
            })
            .collect();
        let result = serde_json::json!({"context":name,"summary":summary,"frames_by_station":frames_by_station,"original_assessments":{"p":assessments[0],"s":assessments[1],"indeterminate":assessments[2]},"system_excluded":excluded.summary,"system_assumed":assumed.summary,"external":external.summary,"references":references,"products":products,"minimum_stations":4,"retained_stations":3,"qualification":"development diagnostic; original unselected assessments and uncertain references; insufficient station support; no accuracy, calibration, H2 or captured-latency claim"});
        fs::write(
            output.join(format!("{name}.json")),
            serde_json::to_vec(&result)?,
        )?;
        results.push(serde_json::json!({"context":name,"summary":summary,"frames_by_station":frames_by_station,"original_assessments":result["original_assessments"],"system_excluded":excluded.summary,"system_assumed":assumed.summary,"external":external.summary}));
    }
    fs::write(
        output.join("results.json"),
        serde_json::to_vec_pretty(&results)?,
    )?;
    Ok(())
}

#[test]
fn live_source_consumes_actual_station_picks_metadata_and_finite_withdrawals()
-> Result<(), Box<dyn Error>> {
    use eew_products::source_v2::SourceRevisionV2;
    use eew_source::SearchStrategy::{CoarseConsensusV1, RefineSeedBeamV1};
    let mut legacy_assumed_p_hash = None;
    for (indeterminate, strategy) in [
        (false, CoarseConsensusV1),
        (true, CoarseConsensusV1),
        (true, RefineSeedBeamV1),
    ] {
        let scratch = Scratch::new("live-source-station-picks")?;
        let path = write_system_source_session(&scratch, indeterminate)?;
        let mut session = eew_backend::historical::verify_file_path(&path)?;
        let mut config = session
            .descriptor()
            .system_source_development
            .as_ref()
            .ok_or("source config")?
            .clone();
        config.source.fitting.search_strategy = strategy;
        let bytes = serde_json::to_vec_pretty(&config)?;
        let archive = eew_backend::read_session(&mut session)?;
        let run=||->Result<(Vec<eew_protocol::ProductEnvelope>,eew_backend::live_station::DevelopmentStationProcessor),Box<dyn Error>> {
            let mut processor=eew_backend::live_station::DevelopmentStationProcessor::new(service()?.producer().clone())?;
            processor.enable_source(&bytes,"authored.live-source",UtcTimestamp::from_unix_nanos(ORIGIN_NANOS)?)?;
            assert_eq!(processor.source_configuration(),Some(bytes.as_slice()));
            let products=deadline_station_products(archive.normalized(),&mut processor,ORIGIN_NANOS,false)?;
            Ok((products,processor))
        };
        let (products, processor) = run()?;
        let summary = processor.source_summary().ok_or("source summary")?;
        assert_eq!(summary.config.source.fitting.search_strategy, strategy);
        if indeterminate && strategy == CoarseConsensusV1 {
            legacy_assumed_p_hash = Some(summary.configuration_sha256.clone());
        } else if strategy == RefineSeedBeamV1 {
            assert_ne!(
                Some(&summary.configuration_sha256),
                legacy_assumed_p_hash.as_ref()
            );
        }
        assert!(summary.source.admitted_observations >= 4, "{summary:?}");
        assert!(summary.source.births > 0, "{summary:?}");
        if !indeterminate {
            assert!(summary.onsets.s_assessments >= 4);
            assert_eq!(summary.onsets.indeterminate_assumed_p, 0);
        } else {
            assert!(summary.onsets.indeterminate_assumed_p >= 4);
        }
        let mut latest = std::collections::BTreeMap::new();
        let mut points = 0;
        for product in &products {
            if product.product_kind == ProductKind::SourceRevision {
                let source: SourceRevisionV2 = serde_json::from_value(product.payload.clone())?;
                source.validate()?;
                assert_eq!(source.schema_version, SourceRevisionV2::LIVE_SCHEMA);
                assert!(
                    source
                        .live_timing
                        .as_ref()
                        .is_some_and(|t| !t.data_age_qualified)
                );
                assert!(
                    source.horizontal_uncertainty_km.is_none()
                        && source.depth_uncertainty_km.is_none()
                );
                points += usize::from(
                    product.lifecycle == eew_protocol::Lifecycle::Active
                        && source.geometry.hypocenter().is_some(),
                );
            }
            if matches!(
                product.product_kind,
                ProductKind::EventHypothesis
                    | ProductKind::SourceRevision
                    | ProductKind::ArrivalField
            ) {
                latest.insert(product.product_id.clone(), product);
            }
        }
        assert!(points > 0, "{summary:?}");
        assert!(
            products
                .iter()
                .any(|p| p.product_kind == ProductKind::ArrivalField
                    && p.lifecycle == eew_protocol::Lifecycle::Active)
        );
        assert!(latest.values().all(|p| !p.lifecycle.is_current()));
        exercise_live_station_bridge(
            archive.normalized(),
            processor.summary(),
            &products,
            None,
            None,
            Some(summary),
        )?;
        let (repeat, _) = run()?;
        assert_eq!(
            products, repeat,
            "actual clock-authored outputs repeat exactly"
        );
    }
    Ok(())
}

#[test]
fn live_source_expiry_uses_monotonic_time_across_backwards_utc() -> Result<(), Box<dyn Error>> {
    let scratch = Scratch::new("live-source-backwards-utc")?;
    let path = write_system_source_session(&scratch, true)?;
    let mut session = eew_backend::historical::verify_file_path(&path)?;
    let config = session
        .descriptor()
        .system_source_development
        .as_ref()
        .ok_or("source config")?
        .clone();
    let archive = eew_backend::read_session(&mut session)?;
    let mut processor =
        eew_backend::live_station::DevelopmentStationProcessor::new(service()?.producer().clone())?;
    processor.enable_source(
        &serde_json::to_vec(&config)?,
        "authored.source.backwards-utc",
        UtcTimestamp::from_unix_nanos(ORIGIN_NANOS)?,
    )?;
    let mut ordered = archive.normalized().to_vec();
    ordered.sort_by_cached_key(|r| {
        (
            r.summary().record_end_exclusive_utc,
            r.summary().canonical_source,
        )
    });
    let mut products = Vec::new();
    for record in ordered {
        let now = record.summary().record_end_exclusive_utc.unix_nanos() + 5_000_000_000;
        let clock = eew_core::ManualClock::new(
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(now)?),
            eew_domain::MonotonicTimestamp::from_nanos(u64::try_from(now - ORIGIN_NANOS)?),
        );
        products.extend(processor.ingest(&record, &clock)?);
        if products
            .iter()
            .any(|p| p.product_kind == ProductKind::SourceRevision && p.lifecycle.is_current())
        {
            break;
        }
    }
    let active = products
        .iter()
        .rev()
        .find(|p| p.product_kind == ProductKind::SourceRevision && p.lifecycle.is_current())
        .ok_or("active source")?;
    let source: eew_products::source_v2::SourceRevisionV2 =
        serde_json::from_value(active.payload.clone())?;
    let deadline = source
        .live_timing
        .as_ref()
        .ok_or("source clocks")?
        .expiry_monotonic;
    let births = processor
        .source_summary()
        .ok_or("source summary")?
        .source
        .births;
    let clock = eew_core::ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(ORIGIN_NANOS + 1_000_000_000)?),
        deadline,
    );
    let expired = processor.advance(&clock)?;
    assert!(
        expired
            .iter()
            .any(|p| p.product_kind == ProductKind::SourceRevision && !p.lifecycle.is_current())
    );
    assert_eq!(
        processor
            .source_summary()
            .ok_or("source summary")?
            .source
            .births,
        births
    );
    products.extend(expired);
    exercise_live_station_bridge(
        archive.normalized(),
        processor.summary(),
        &products,
        None,
        None,
        processor.source_summary(),
    )?;
    assert!(processor.advance(&clock)?.iter().all(|p| !matches!(
        p.product_kind,
        ProductKind::EventHypothesis | ProductKind::SourceRevision | ProductKind::ArrivalField
    )));
    Ok(())
}

#[test]
fn live_source_work_refusal_keeps_independent_motion_running() -> Result<(), Box<dyn Error>> {
    let scratch = Scratch::new("source-work-refusal-independent-motion")?;
    let path = write_system_source_session(&scratch, true)?;
    let mut session = eew_backend::historical::verify_file_path(&path)?;
    let mut config = session
        .descriptor()
        .system_source_development
        .as_ref()
        .ok_or("source config")?
        .clone();
    config.source.maximum_total_evaluations = 1;
    let bytes = serde_json::to_vec(&config)?;
    let archive = eew_backend::read_session(&mut session)?;
    let nowcast = serde_json::to_vec(&eew_products::direct_motion::NowcastConfig {
        grid: eew_products::grid::Grid::new(
            "authored.source-refusal.grid",
            33.9,
            34.1,
            -118.1,
            -117.9,
            2,
            2,
        )?,
        radius_km: 60.0,
        decay_exponent: 1.2,
        extrapolation_radius_km: 5.0,
        maximum_data_age_nanos: 60_000_000_000,
    })?;
    let mut processor =
        eew_backend::live_station::DevelopmentStationProcessor::new(service()?.producer().clone())?;
    processor.enable_motion(
        "authored.motion-source-refusal",
        UtcTimestamp::from_unix_nanos(ORIGIN_NANOS)?,
    )?;
    processor.enable_direct_nowcast(&nowcast)?;
    processor.enable_source(
        &bytes,
        "authored.source-work-refusal",
        UtcTimestamp::from_unix_nanos(ORIGIN_NANOS)?,
    )?;
    let products =
        deadline_station_products(archive.normalized(), &mut processor, ORIGIN_NANOS, false)?;
    assert!(processor.summary().failure.is_none());
    assert_eq!(
        processor.summary().records_consumed,
        u64::try_from(archive.normalized().len())?
    );
    let motion = processor.motion_summary().ok_or("motion summary")?;
    assert!(motion.pga_available > 0 && motion.pgv_available > 0);
    let direct = processor.nowcast_summary().ok_or("direct summary")?;
    assert!(
        direct.window_products > 0
            && direct.pga_supported_cells > 0
            && direct.pgv_supported_cells > 0
    );
    let source = processor.source_summary().ok_or("source summary")?;
    assert!(!source.source.enabled);
    assert!(
        source
            .source
            .qualification
            .as_ref()
            .is_some_and(|q| q.contains("capacity"))
    );
    assert_eq!(source.active_hypotheses, 0);
    assert!(
        products
            .iter()
            .any(|p| p.product_kind == ProductKind::StationGroundMotion
                && p.lifecycle == eew_protocol::Lifecycle::Active)
    );
    let mut latest = std::collections::BTreeMap::new();
    for product in &products {
        if matches!(
            product.product_kind,
            ProductKind::EventHypothesis | ProductKind::SourceRevision | ProductKind::ArrivalField
        ) {
            latest.insert(product.product_id.clone(), product);
        }
    }
    assert!(latest.values().all(|p| !p.lifecycle.is_current()));
    let mut baseline =
        eew_backend::live_station::DevelopmentStationProcessor::new(service()?.producer().clone())?;
    baseline.enable_motion(
        "authored.motion-source-refusal",
        UtcTimestamp::from_unix_nanos(ORIGIN_NANOS)?,
    )?;
    baseline.enable_direct_nowcast(&nowcast)?;
    let baseline =
        deadline_station_products(archive.normalized(), &mut baseline, ORIGIN_NANOS, false)?;
    let independent = |p: &&eew_protocol::ProductEnvelope| {
        matches!(
            p.product_kind,
            ProductKind::StationGroundMotion | ProductKind::GroundMotionGrid
        )
    };
    assert_eq!(
        products.iter().filter(independent).collect::<Vec<_>>(),
        baseline.iter().filter(independent).collect::<Vec<_>>()
    );
    exercise_live_station_bridge(
        archive.normalized(),
        processor.summary(),
        &products,
        Some(motion),
        Some(direct),
        Some(source),
    )?;
    Ok(())
}

#[test]
fn live_source_authority_clock_failure_is_not_a_local_resource_refusal()
-> Result<(), Box<dyn Error>> {
    struct FailedClock;
    impl eew_core::Clock for FailedClock {
        fn now(&self) -> Result<eew_core::ClockReading, eew_core::ClockError> {
            Err(eew_core::ClockError::Overflow)
        }
    }
    let scratch = Scratch::new("source-authority-clock-global")?;
    let path = write_system_source_session(&scratch, true)?;
    let mut session = eew_backend::historical::verify_file_path(&path)?;
    let bytes = serde_json::to_vec(
        session
            .descriptor()
            .system_source_development
            .as_ref()
            .ok_or("source config")?,
    )?;
    let archive = eew_backend::read_session(&mut session)?;
    let mut processor =
        eew_backend::live_station::DevelopmentStationProcessor::new(service()?.producer().clone())?;
    processor.enable_motion(
        "authored.motion-clock-refusal",
        UtcTimestamp::from_unix_nanos(ORIGIN_NANOS)?,
    )?;
    processor.enable_source(
        &bytes,
        "authored.source-clock-refusal",
        UtcTimestamp::from_unix_nanos(ORIGIN_NANOS)?,
    )?;
    assert!(
        processor
            .ingest(
                archive.normalized().first().ok_or("normalized input")?,
                &FailedClock
            )
            .is_err()
    );
    assert!(processor.summary().failure.is_some());
    assert!(
        processor
            .source_summary()
            .ok_or("source summary")?
            .source
            .enabled
    );
    let now = eew_core::ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
            ORIGIN_NANOS + 40_000_000_000,
        )?),
        eew_domain::MonotonicTimestamp::from_nanos(40_000_000_000),
    );
    assert!(processor.advance(&now).is_err());
    Ok(())
}

#[test]
fn live_source_saved_site_arrivals_use_actual_pipeline_and_deletion_preserves_native_state()
-> Result<(), Box<dyn Error>> {
    use eew_backend::live_station::view::{Channel, Health, InputMode, View};
    use eew_core::Clock;
    use std::{collections::BTreeMap, sync::Arc};
    let scratch = Scratch::new("live-source-site-arrivals")?;
    let path = write_system_source_session(&scratch, true)?;
    let mut session = eew_backend::historical::verify_file_path(&path)?;
    let config = session
        .descriptor()
        .system_source_development
        .as_ref()
        .ok_or("source config")?
        .clone();
    let archive = eew_backend::read_session(&mut session)?;
    let mut processor =
        eew_backend::live_station::DevelopmentStationProcessor::new(service()?.producer().clone())?;
    processor.enable_source(
        &serde_json::to_vec(&config)?,
        "authored.actual.site.source",
        UtcTimestamp::from_unix_nanos(ORIGIN_NANOS)?,
    )?;
    let products =
        deadline_station_products(archive.normalized(), &mut processor, ORIGIN_NANOS, false)?;
    let index = products
        .iter()
        .position(|p| {
            p.product_kind == ProductKind::ArrivalField
                && p.lifecycle.is_current()
                && p.payload["phase"] == serde_json::json!("S")
        })
        .ok_or("actual source S field")?;
    let prefix = products[..=index].to_vec();
    let timing: eew_products::source_v2::LiveSourceTiming =
        serde_json::from_value(prefix[index].payload["live_timing"].clone())?;
    let clock = Arc::new(eew_core::ManualClock::new(
        ServerReceiptTimestamp::new(timing.published_utc),
        timing.published_monotonic,
    ));
    let mut channels = BTreeMap::new();
    for record in archive
        .normalized()
        .iter()
        .filter(|r| r.summary().record_end_exclusive_utc <= timing.published_utc)
    {
        let channel = Channel::from_record(record);
        channels.insert(channel.canonical_source.clone(), channel);
    }
    let channels: Vec<_> = channels.into_values().collect();
    let mut registry =
        eew_backend::site::SiteRegistry::ephemeral(limits().maximum_monitored_sites)?;
    let site = registry.create(
        eew_protocol::MonitoredSiteDraft {
            label: "private nominal arrival coordinate".to_owned(),
            latitude_degrees: 34.0,
            longitude_degrees: -118.0,
            elevation_metres: Some(200.0),
            horizontal_uncertainty_metres: 25.0,
            location_source: eew_protocol::LocationSource::Manual,
            location_provider: None,
            acquired_utc: ProtocolTimestamp::from_utc(timing.published_utc),
            persistence: eew_protocol::SitePersistencePolicy::SessionOnly,
            privacy: eew_protocol::SitePrivacyPolicy::PrivateLocalExact,
            active: true,
            local_decision_profile_id: None,
        },
        ProtocolTimestamp::from_utc(timing.published_utc),
    )?;
    let view = View {
        version: 0,
        products: Arc::from(prefix.clone()),
        count_lane: None,
        vertical_motion: None,
        display_ratio: None,
        waveform_support: Vec::new(),
        active_transport_session: channels
            .iter()
            .max_by_key(|c| c.receipt_monotonic)
            .map(|c| Arc::from(c.transport_session.as_str())),
        health: Health {
            schema_version: eew_backend::live_station::view::SOURCE_SCHEMA.to_owned(),
            input_mode: InputMode::InjectedFixture,
            observed: clock.now()?,
            processing: processor.summary().clone(),
            motion: None,
            nowcast: None,
            source: processor.source_summary().cloned(),
            configured_sources: channels
                .iter()
                .map(|c| c.canonical_source.clone())
                .collect(),
            channels,
            receipt_stale_after_nanos: 5_000_000_000,
            transport_link: eew_backend::LinkState::Connected,
            known_loss_events: 0,
            retained_products: prefix.len(),
            discarded_batches: 0,
            failure_category: None,
            finished: false,
            clock_quality: eew_backend::ClockQuality::HostUnqualified,
            data_age_qualified: false,
            warning_capability: false,
        },
    };
    let (_sender, receiver) = tokio::sync::watch::channel(Arc::new(view));
    let mut backend = BackendService::new_with_site_registry_and_publication_clock(
        "service.live.site",
        "epoch.live.site",
        service()?.producer().clone(),
        ProtocolTimestamp::from_utc(timing.published_utc),
        limits(),
        registry,
        clock.clone(),
    )?;
    backend.attach_development_live_station(receiver)?;
    let reference_id = id(&format!("site-arrivals/{}", site.site_id))?;
    let original = backend
        .store()
        .get(&reference_id)
        .ok_or("backend nominal arrivals")?;
    let reference: eew_products::site_arrival::NominalSiteArrivals =
        serde_json::from_value(original.payload.clone())?;
    reference.validate()?;
    assert!(
        reference.sources.iter().any(|s| s.values.is_some()),
        "{reference:?}"
    );
    assert!(backend.poll_development_live_station()?.is_none());
    let native = backend
        .snapshot()
        .products
        .into_iter()
        .filter(|p| {
            prefix
                .iter()
                .any(|original| original.product_id == p.product_id)
        })
        .collect::<Vec<_>>();
    let mut delete = command_in(
        backend.stream_epoch().as_str(),
        "private.site.delete",
        CommandType::DeleteMonitoredSite,
        CommandArguments {
            delete_monitored_site: Some(eew_protocol::DeleteMonitoredSite {
                site_id: site.site_id.clone(),
                expected_revision: site.revision,
            }),
            ..CommandArguments::default()
        },
    )?;
    delete.expected_service_instance_id = backend.service_instance_id().clone();
    assert_eq!(
        backend.handle(&delete)?.result.status,
        CommandStatus::Completed
    );
    assert!(backend.site_registry().sites().is_empty());
    for original in native {
        assert_eq!(backend.store().get(&original.product_id), Some(&original));
    }
    assert!(backend.store().get(&reference_id).is_none());
    assert!(!serde_json::to_string(&backend.snapshot())?.contains(site.site_id.as_str()));
    assert!(backend.poll_development_live_station()?.is_none());
    Ok(())
}

#[test]
fn historical_system_source_consumes_the_opt_in_search_profile() -> Result<(), Box<dyn Error>> {
    let scratch = Scratch::new("system-source-search-profile")?;
    let path = write_system_source_session(&scratch, false)?;
    let mut descriptor: HistoricalSession = serde_json::from_slice(&fs::read(&path)?)?;
    descriptor
        .system_source_development
        .as_mut()
        .ok_or("source config")?
        .source
        .fitting
        .search_strategy = eew_source::SearchStrategy::RefineSeedBeamV1;
    fs::write(&path, serde_json::to_vec(&descriptor)?)?;
    let mut backend = service()?;
    let epoch = open(&mut backend, &path)?;
    seek_to(&mut backend, &epoch, 49_000_000_000)?;
    let products = backend.store().products();
    let session = products
        .iter()
        .find(|product| product.product_kind == ProductKind::HistoricalSession)
        .ok_or("session summary")?;
    let summary = &session.payload["system_source_development"];
    assert!(
        summary["system_onsets"]["s_assessments"]
            .as_u64()
            .ok_or("S count")?
            >= 4
    );
    assert_eq!(summary["system_onsets"]["indeterminate_assumed_p"], 0);
    assert!(
        summary["configuration_sha256"]
            .as_str()
            .is_some_and(|hash| hash.len() == 64)
    );
    assert!(
        products
            .iter()
            .any(|product| product.product_kind == ProductKind::SourceRevision)
    );
    for hypothesis in products
        .iter()
        .filter(|product| product.product_kind == ProductKind::EventHypothesis)
    {
        assert_eq!(
            hypothesis.payload["observation_basis"],
            "unselected_system_phase_pick"
        );
        for input in hypothesis.payload["input_provenance"]
            .as_array()
            .ok_or("provenance")?
        {
            assert_eq!(input["original_phase_assessment"], "s");
            assert_eq!(input["phase_used"], "S");
            assert_eq!(input["phase_assumed"], false);
        }
    }
    Ok(())
}

#[test]
fn system_sources_consume_actual_s_picks_with_no_reclassification_or_future_leak()
-> Result<(), Box<dyn Error>> {
    let scratch = Scratch::new("system-source-s")?;
    let path = write_system_source_session(&scratch, false)?;
    let mut backend = service()?;
    let epoch = open(&mut backend, &path)?;
    assert!(
        backend
            .capabilities()
            .product_schema_versions
            .iter()
            .any(|schema| schema == eew_products::source_v2::SourceRevisionV2::SCHEMA)
    );
    let epoch = seek_to(&mut backend, &epoch, 19_000_000_000)?;
    assert_eq!(products_of_kind(&backend, ProductKind::EventHypothesis), 0);
    assert_eq!(products_of_kind(&backend, ProductKind::SourceRevision), 0);
    let epoch = seek_to(&mut backend, &epoch, 49_000_000_000)?;
    let session = backend
        .store()
        .products()
        .into_iter()
        .find(|p| p.product_kind == ProductKind::HistoricalSession)
        .ok_or("missing session")?;
    let summary = &session.payload["system_source_development"];

    assert!(
        summary["admitted_observations"]
            .as_u64()
            .ok_or("missing count")?
            >= 4,
        "{summary}"
    );
    assert!(
        summary["system_onsets"]["s_assessments"]
            .as_u64()
            .ok_or("missing S count")?
            >= 4,
        "{summary}"
    );
    assert_eq!(summary["system_onsets"]["indeterminate_assumed_p"], 0);
    let products = backend.store().products();

    let hypotheses: Vec<_> = products
        .iter()
        .filter(|p| p.product_kind == ProductKind::EventHypothesis)
        .collect();
    assert!(!hypotheses.is_empty(), "{summary}");
    for hypothesis in &hypotheses {
        assert_eq!(
            hypothesis.producer.component,
            "eew-backend/system-onset-source"
        );
        assert_eq!(
            hypothesis.payload["observation_basis"],
            "unselected_system_phase_pick"
        );
        for input in hypothesis.payload["input_provenance"]
            .as_array()
            .ok_or("missing provenance")?
        {
            assert_eq!(input["original_phase_assessment"], "s");
            assert_eq!(input["phase_used"], "S");
            assert_eq!(input["phase_assumed"], false);
            let pick = products
                .iter()
                .find(|p| {
                    p.product_id.as_str() == input["pick_product_id"].as_str().unwrap_or_default()
                })
                .ok_or("orphan assignment")?;
            assert!(pick.created_utc <= hypothesis.created_utc);
            assert!(
                hypothesis.payload["assigned_pick_ids"]
                    .as_array()
                    .ok_or("missing assignments")?
                    .contains(&pick.payload["pick_id"])
            );
            assert_eq!(
                input["metadata"].as_array().ok_or("missing epochs")?.len(),
                3
            );
        }
    }
    let first: Vec<_> = products
        .iter()
        .filter(|p| {
            matches!(
                p.product_kind,
                ProductKind::EventHypothesis
                    | ProductKind::SourceRevision
                    | ProductKind::ArrivalField
            )
        })
        .map(serde_json::to_string)
        .collect::<Result<_, _>>()?;
    let epoch = seek_to(&mut backend, &epoch, 0)?;
    seek_to(&mut backend, &epoch, 49_000_000_000)?;
    let repeat: Vec<_> = backend
        .store()
        .products()
        .into_iter()
        .filter(|p| {
            matches!(
                p.product_kind,
                ProductKind::EventHypothesis
                    | ProductKind::SourceRevision
                    | ProductKind::ArrivalField
            )
        })
        .map(|p| serde_json::to_string(&p))
        .collect::<Result<_, _>>()?;
    assert_eq!(first, repeat);
    let epoch = backend.snapshot().stream_epoch.as_str().to_owned();
    seek_to(&mut backend, &epoch, 60_000_000_000)?;
    assert!(
        backend
            .store()
            .products()
            .iter()
            .filter(|p| matches!(
                p.product_kind,
                ProductKind::EventHypothesis
                    | ProductKind::SourceRevision
                    | ProductKind::ArrivalField
            ))
            .all(|p| p.lifecycle == eew_protocol::Lifecycle::Expired)
    );
    Ok(())
}

#[test]
fn station_motion_retains_admitted_positions_without_physical_values() -> Result<(), Box<dyn Error>>
{
    use eew_products::{geometry::GeoPoint, ground_motion_v2::StationMotionObservation};
    use eew_protocol::{LineageKind, ProductEnvelope};

    for conflicting in [false, true] {
        let scratch = Scratch::new("motion-metadata-position")?;
        let path = write_session(&scratch, true)?;
        let mut descriptor: HistoricalSession = serde_json::from_slice(&fs::read(&path)?)?;
        // A valid metadata document with a deliberately unsupported 3/2 sensor
        // family. Metadata geometry survives; physical correction must refuse it.
        let mut xml = metadata_document().replace(
            "<Zero number=\"1\"><Real>0</Real><Imaginary>0</Imaginary></Zero>",
            "<Zero number=\"1\"><Real>0</Real><Imaginary>0</Imaginary></Zero><Zero number=\"2\"><Real>0</Real><Imaginary>0</Imaginary></Zero>",
        );
        if conflicting {
            let at = xml.find("<Channel code=\"HHN\"").ok_or("HHN metadata")?;
            let (before, after) = xml.split_at(at);
            xml = format!(
                "{before}{}",
                after.replacen("<Latitude>34</Latitude>", "<Latitude>35</Latitude>", 1)
            );
        }
        let registry = expected_stream_registry(xml.as_bytes())?;
        let metadata_hash = hex(&Sha256::digest(xml.as_bytes()));
        let metadata = descriptor
            .files
            .iter_mut()
            .find(|file| file.kind == ReferenceKind::StationMetadata)
            .ok_or("metadata file")?;
        fs::write(&metadata.path, &xml)?;
        metadata.sha256 = metadata_hash.clone();
        descriptor.schema_version = eew_backend::HISTORICAL_SESSION_SCHEMA_V6.to_owned();
        descriptor.station_processing =
            Some(HistoricalStationProcessing::CompensatedAnchorV5Development);
        descriptor.expected_stream_registry = Some(registry.clone());
        descriptor.station_motion_development = Some(Default::default());
        fs::write(&path, serde_json::to_vec_pretty(&descriptor)?)?;

        let expected_position = if conflicting {
            None
        } else {
            Some(GeoPoint::new(34.0, -118.0, -0.099)?)
        };
        let check = |products: &[ProductEnvelope]| -> Result<(), Box<dyn Error>> {
            let windows: Vec<_> = products
                .iter()
                .filter(|p| {
                    p.product_kind == ProductKind::StationGroundMotion && p.lifecycle.is_current()
                })
                .collect();
            assert!(!windows.is_empty());
            for product in windows {
                product.validate()?;
                let value: StationMotionObservation =
                    serde_json::from_value(product.payload.clone())?;
                value.validate()?;
                assert_eq!(
                    value.location, expected_position,
                    "conflicting={conflicting}"
                );
                assert!(value.inputs.is_empty());
                for measurement in [&value.pga, &value.pgv] {
                    assert!(measurement.peaks.is_none());
                    assert!(measurement.unavailable_reason.is_some());
                    assert_eq!(measurement.valid_sample_count, 0);
                }
                if expected_position.is_some() {
                    assert!(product.payload["location_basis"].as_str().is_some());
                    let metadata: Vec<_> = product
                        .lineage
                        .iter()
                        .filter(|r| r.kind == LineageKind::ProviderObject)
                        .collect();
                    assert_eq!(metadata.len(), 3);
                    for stream in &registry.streams {
                        let canonical = format!(
                            "FDSN:{NETWORK}_{STATION}_{LOCATION}_H_H_{}",
                            &stream.channel[2..]
                        );
                        let id = format!("{canonical}:{}", stream.metadata_epoch_sha256);
                        assert!(metadata.iter().any(|r| {
                            r.id.as_str() == id
                                && r.sha256
                                    .as_ref()
                                    .is_some_and(|h| h.to_hex() == metadata_hash)
                        }));
                    }
                } else {
                    assert!(product.payload["location_basis"].is_null());
                }
            }
            Ok(())
        };
        let mut backend = service()?;
        let epoch = open(&mut backend, &path)?;
        seek_to(&mut backend, &epoch, 30_000_000_000)?;
        check(
            &backend
                .store()
                .products()
                .into_iter()
                .cloned()
                .collect::<Vec<_>>(),
        )?;

        let mut verified = eew_backend::historical::verify_file_path(&path)?;
        let archive = eew_backend::read_session(&mut verified)?;
        let mut live = eew_backend::live_station::DevelopmentStationProcessor::new(
            service()?.producer().clone(),
        )?;
        live.enable_motion(
            "authored.metadata-position",
            UtcTimestamp::from_unix_nanos(ORIGIN_NANOS)?,
        )?;
        let products =
            deadline_station_products(archive.normalized(), &mut live, ORIGIN_NANOS, false)?;
        check(&products)?;
    }
    Ok(())
}

#[tokio::test]
async fn station_motion_publishes_without_sources_and_preserves_replay_expiry_and_provenance()
-> Result<(), Box<dyn Error>> {
    use eew_products::ground_motion_v2::{STATION_MOTION_SCHEMA, StationMotionObservation};
    let scratch = Scratch::new("station-motion-independent")?;
    let path = write_system_source_session(&scratch, false)?;
    let mut descriptor: HistoricalSession = serde_json::from_slice(&fs::read(&path)?)?;
    descriptor.system_source_development = None;
    descriptor.source_development = None;
    descriptor.station_motion_development =
        Some(eew_backend::station_motion::HistoricalMotionConfig::default());
    descriptor.end_exclusive_unix_nanos = ORIGIN_NANOS + 120_000_000_000;
    fs::write(&path, serde_json::to_vec_pretty(&descriptor)?)?;
    let mut backend = service()?;
    let epoch = open(&mut backend, &path)?;
    assert!(
        backend
            .capabilities()
            .product_schema_versions
            .iter()
            .any(|schema| schema == STATION_MOTION_SCHEMA)
    );
    let epoch = seek_to(&mut backend, &epoch, 49_000_000_000)?;
    assert_eq!(products_of_kind(&backend, ProductKind::SourceRevision), 0);
    assert_eq!(products_of_kind(&backend, ProductKind::EventHypothesis), 0);
    let products = backend
        .store()
        .products()
        .into_iter()
        .filter(|p| p.product_kind == ProductKind::StationGroundMotion)
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(products.len(), 6);
    assert!(products.iter().any(|p|p.payload["pga"]["peaks"].is_object() && p.payload["pgv"]["peaks"].is_object()));
    for product in &products {
        let value: StationMotionObservation = serde_json::from_value(product.payload.clone())?;
        value.validate()?;
        assert_eq!(product.producer.component, "eew-backend/station-motion");
        assert_eq!(value.observation_id, product.product_id.as_str());
        assert_eq!(value.available_at_utc, product.created_utc.utc());
        assert_eq!(
            product.expiry_utc.ok_or("expiry")?.unix_nanos() - product.created_utc.unix_nanos(),
            30_000_000_000
        );
        assert_eq!(value.pga.sigma_ln, None);
        assert_eq!(value.pgv.sigma_ln, None);
        assert_eq!(value.source_clock_accuracy, "unknown");
        if value.pga.peaks.is_some() {
            assert_eq!(value.pga.conversion_delay_nanos, 320_000_000);
            assert_eq!(value.pgv.conversion_delay_nanos, 0);
            assert_eq!(value.inputs.len(), 3);
            assert!(value.location.is_some());
            assert!(value.pga.coefficient_bits_sha256.is_some());
        }
        assert!(product.payload["waveform_health"].is_object());
        assert!(product.payload["orientation_summary"].is_object());
    }
    for client in ["motion.first", "motion.reconnected"] {
        use eew_backend::{
            ClientSession, DEFAULT_MAX_FRAME_BYTES, client_hello, read_frame, write_frame,
        };
        use eew_protocol::{ClientReducer, LogicalMessage};
        let (server, mut stream) = tokio::io::duplex(1 << 20);
        let hello = client_hello(
            client,
            products[0].producer.build.clone(),
            ProtocolTimestamp::parse("2026-10-09T00:00:00Z")?,
            1 << 20,
        )?;
        write_frame(
            &mut stream,
            &LogicalMessage::ClientHello(Box::new(hello)),
            DEFAULT_MAX_FRAME_BYTES,
        )
        .await?;
        let connection = ClientSession::handshake(server, &mut backend).await?;
        assert!(matches!(
            read_frame(&mut stream, DEFAULT_MAX_FRAME_BYTES).await?,
            LogicalMessage::ServerHello(_)
        ));
        let LogicalMessage::Snapshot(snapshot) =
            read_frame(&mut stream, DEFAULT_MAX_FRAME_BYTES).await?
        else {
            return Err("motion reconnect snapshot missing".into());
        };
        let mut reducer = ClientReducer::new(snapshot.capabilities.limits);
        reducer.apply_snapshot(&snapshot)?;
        let received = reducer.current_of_kind(ProductKind::StationGroundMotion);
        assert_eq!(received.len(), products.len());
        for (actual, original) in received.iter().zip(&products) {
            // Compare the exact declared JSON wire representation. Independent
            // binary64 convolution checks cover the production numerical values.
            let expected_wire: eew_protocol::ProductEnvelope =
                serde_json::from_slice(&serde_json::to_vec(original)?)?;
            assert_eq!(*actual, &expected_wire);
            let value: StationMotionObservation = serde_json::from_value(actual.payload.clone())?;
            value.validate()?;
            assert_eq!(value.pga.sigma_ln, None);
            assert_eq!(value.pgv.sigma_ln, None);
        }
        drop(connection);
    }
    let epoch = seek_to(&mut backend, &epoch, 8_000_000_000)?;
    let epoch = seek_to(&mut backend, &epoch, 49_000_000_000)?;
    let repeated = backend
        .store()
        .products()
        .into_iter()
        .filter(|p| p.product_kind == ProductKind::StationGroundMotion)
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(products, repeated);
    seek_to(&mut backend, &epoch, 120_000_000_000)?;
    assert!(
        backend
            .store()
            .products()
            .iter()
            .filter(|p| p.product_kind == ProductKind::StationGroundMotion)
            .all(|p| !p.lifecycle.is_current())
    );
    Ok(())
}

fn write_direct_motion_policy_session(scratch: &Scratch) -> Result<PathBuf, Box<dyn Error>> {
    use eew_products::direct_motion::NowcastConfig;
    let path = write_system_source_session(scratch, false)?;
    let mut descriptor: HistoricalSession = serde_json::from_slice(&fs::read(&path)?)?;
    descriptor.source_development = None;
    descriptor.system_source_development = None;
    descriptor.station_motion_development =
        Some(eew_backend::station_motion::HistoricalMotionConfig {
            mmi_development: true,
            site_policy_development:Some(eew_backend::site::policy::PolicyConfig {profiles:[
                (eew_products::direct_motion::MotionMeasure::Pga,eew_core::DecisionPolicyClass::Human),
                (eew_products::direct_motion::MotionMeasure::Pgv,eew_core::DecisionPolicyClass::FixedAsset),
            ].into_iter().map(|(measure,policy_class)|eew_backend::site::policy::PolicyProfile {
                policy_id:format!("authored.{measure:?}.{policy_class:?}"),policy_class,measure,
                rule:eew_backend::site::policy::PolicyRule::ObservedFiniteWindow,
                levels:vec![eew_backend::site::policy::PolicyLevel {ordinal:1,issue_score:1e-12,retain_score:5e-13}],
                maximum_lease_nanos:10_000_000_000}).collect()}),
            motion_envelope_development: Some(eew_products::motion_envelope::EnvelopeConfig {
                policy_id:eew_products::motion_envelope::POLICY_ID.to_owned(),
                conversion:eew_products::source_intensity::FieldConfig {
                    component_model_id:eew_products::source_intensity::COMPONENT_MODEL_ID.to_owned(),
                    gmice_model_id:eew_products::intensity::WORDEN_BILINEAR_ID.to_owned(),
                    region:eew_products::source_intensity::Region::California,
                    distance_basis:eew_products::source_intensity::DistanceBasis::PointHypocentralRuptureScenario},
                include_mmi:true,maximum_pairs:128 }),
            direct_nowcast: Some(NowcastConfig {
                grid: eew_products::grid::Grid::new(
                    "authored-direct",
                    33.7,
                    34.3,
                    -118.3,
                    -117.7,
                    4,
                    4,
                )?,
                radius_km: 60.0,
                decay_exponent: 1.2,
                extrapolation_radius_km: 10.0,
                maximum_data_age_nanos: 10_000_000_000,
            }),
            ..Default::default()
        });
    descriptor.end_exclusive_unix_nanos = ORIGIN_NANOS + 120_000_000_000;
    fs::write(&path, serde_json::to_vec_pretty(&descriptor)?)?;
    Ok(path)
}

/// Reuse one complete station for policy/transport checks; source and multi-station
/// numerical conformance use the complete fixture above.
fn write_one_station_direct_policy_session(scratch: &Scratch) -> Result<PathBuf, Box<dyn Error>> {
    let path = write_direct_motion_policy_session(scratch)?;
    let mut input: HistoricalSession = serde_json::from_slice(&fs::read(&path)?)?;
    let registry = input
        .expected_stream_registry
        .as_mut()
        .ok_or("stream registry")?;
    let station = registry.streams.first().ok_or("station")?.station.clone();
    registry.streams.retain(|stream| stream.station == station);
    let prefix = format!("FDSN:{NETWORK}_{station}_{LOCATION}_");
    input.channels.retain(|source| source.starts_with(&prefix));
    input.files.retain(|file| {
        file.kind != ReferenceKind::WaveformObject
            || file
                .canonical_source
                .as_ref()
                .is_some_and(|source| source.starts_with(&prefix))
    });
    fs::write(&path, serde_json::to_vec_pretty(&input)?)?;
    Ok(path)
}

/// Opt-in, persistent authored inputs for native policy-panel screenshot review.
/// Reuse the released session/registry readers and never replace an earlier export.
fn export_policy_replay_fixture(
    session_path: &Path,
    backend: &BackendService,
    output: &Path,
) -> Result<(), Box<dyn Error>> {
    fs::create_dir(output)?;
    let output = fs::canonicalize(output)?;
    let mut descriptor: HistoricalSession = serde_json::from_slice(&fs::read(session_path)?)?;
    for (index, reference) in descriptor.files.iter_mut().enumerate() {
        let destination = output.join(format!("input-{index:03}"));
        fs::copy(&reference.path, &destination)?;
        reference.path = destination;
    }
    let descriptor_path = output.join("session.json");
    fs::write(&descriptor_path, serde_json::to_vec_pretty(&descriptor)?)?;
    eew_backend::historical::verify_file_path(&descriptor_path)?;
    let mut registry = eew_backend::SiteRegistry::load_local_file(
        output.join("sites.json"),
        limits().maximum_monitored_sites,
    )?;
    for site in backend.site_registry().sites() {
        let mut draft = site.as_draft();
        draft.persistence = eew_protocol::SitePersistencePolicy::LocalFile;
        registry.create(draft, site.created_utc)?;
    }
    Ok(())
}

// Compare the production compact preparation with the original public pipeline
// at every publication instant, including lifecycle terminals and equal-time cuts.
fn assert_compact_preparation_matches_original_pipeline(
    path: &Path,
) -> Result<std::collections::BTreeSet<String>, Box<dyn Error>> {
    let mut backend = service()?;
    let producer = backend.producer().clone();
    let mut verified = eew_backend::historical::verify_file_path(path)?;
    let archive = eew_backend::read_session(&mut verified)?;
    let descriptor = verified.descriptor();
    let origin = ProtocolTimestamp::from_utc(verified.span()?.0);
    let detection = eew_backend::detection::run(&producer, origin, descriptor, &archive)?;
    let external =
        eew_backend::source::run_with_detection(&producer, descriptor, &archive, &detection)?;
    let system = eew_backend::source::run_system(&producer, descriptor, &archive, &detection)?;
    let review = eew_backend::post_event::run(&producer, descriptor, &detection)?;
    let summary = detection.summary().clone();
    let mut originals = detection.into_scheduled();
    originals.extend(external.scheduled);
    originals.extend(system.scheduled);
    originals.extend(review.scheduled);
    originals.sort_by_key(|p| p.at_ns);
    assert!(!originals.is_empty());
    if descriptor.source_development.is_some() && descriptor.system_source_development.is_some() {
        for basis in [
            "external_uncertain_phase_reference",
            "unselected_system_phase_pick",
        ] {
            assert!(
                originals
                    .iter()
                    .any(|p| p.envelope.product_kind == ProductKind::EventHypothesis
                        && p.envelope.payload["observation_basis"].as_str() == Some(basis)),
                "missing original source basis {basis}"
            );
        }
    }
    let schemas = originals
        .iter()
        .map(|p| p.envelope.payload_schema_version.clone())
        .collect();
    let kinds = originals
        .iter()
        .map(|p| p.envelope.product_kind)
        .collect::<std::collections::BTreeSet<_>>();
    let times = originals
        .iter()
        .map(|p| p.at_ns)
        .collect::<std::collections::BTreeSet<_>>();
    drop(archive);
    drop(verified);
    open(&mut backend, path)?;
    assert_eq!(backend.detection_summary(), Some(&summary));
    let mut expected = eew_protocol::ProductStore::new(eew_protocol::RevisionJournal::new(
        id("service.original-pipeline")?,
        id("epoch.original-pipeline")?,
        100_000,
    )?);
    let mut pending = originals.into_iter().peekable();
    for at_ns in times {
        let published = backend.advance_to(at_ns)?;
        let mut due = Vec::new();
        while pending.peek().is_some_and(|p| p.at_ns <= at_ns) {
            due.push(pending.next().ok_or("original schedule missing")?);
        }
        if at_ns != 0 {
            let published = published.ok_or("native cut was not published as a delta")?;
            let actual_cut = published
                .changes
                .iter()
                .filter(|change| kinds.contains(&change.product.product_kind))
                .map(|change| {
                    serde_json::to_vec(&change.product).map(|bytes| (change.operation, bytes))
                })
                .collect::<Result<Vec<_>, _>>()?;
            let original_cut = due
                .iter()
                .map(|p| serde_json::to_vec(&p.envelope).map(|bytes| (p.operation, bytes)))
                .collect::<Result<Vec<_>, _>>()?;
            assert_eq!(
                actual_cut, original_cut,
                "original publication cut differs at {at_ns}"
            );
        }
        for p in due {
            expected.apply(p.operation, p.envelope)?;
        }
        let actual_ids = backend
            .store()
            .products()
            .into_iter()
            .filter(|p| kinds.contains(&p.product_kind))
            .map(|p| &p.product_id)
            .collect::<std::collections::BTreeSet<_>>();
        let original_ids = expected
            .products()
            .into_iter()
            .map(|p| &p.product_id)
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            actual_ids, original_ids,
            "native inventory differs at {at_ns}"
        );
    }
    for original in expected.products() {
        let actual = backend
            .store()
            .get(&original.product_id)
            .ok_or("final original product missing")?;
        assert_eq!(
            serde_json::to_vec(actual)?,
            serde_json::to_vec(original)?,
            "final original body differs"
        );
    }
    Ok(schemas)
}

#[test]
fn compact_preparation_preserves_original_motion_nowcast_and_post_event_cuts()
-> Result<(), Box<dyn Error>> {
    let scratch = Scratch::new("compact-original-motion")?;
    let path = write_direct_motion_policy_session(&scratch)?;
    let mut descriptor: HistoricalSession = serde_json::from_slice(&fs::read(&path)?)?;
    descriptor
        .station_motion_development
        .as_mut()
        .ok_or("motion configuration")?
        .post_event_review_development = true;
    fs::write(&path, serde_json::to_vec_pretty(&descriptor)?)?;
    let schemas = assert_compact_preparation_matches_original_pipeline(&path)?;
    assert!(schemas.contains(eew_products::direct_motion::SCHEMA));
    assert!(schemas.contains(eew_products::post_event::SCHEMA));
    Ok(())
}

#[test]
fn compact_preparation_preserves_original_system_source_cuts() -> Result<(), Box<dyn Error>> {
    let scratch = Scratch::new("compact-original-source")?;
    let path = write_system_source_session(&scratch, false)?;
    let schemas = assert_compact_preparation_matches_original_pipeline(&path)?;
    assert!(schemas.contains(eew_products::source_v2::SourceRevisionV2::SCHEMA));
    Ok(())
}

#[test]
fn compact_preparation_preserves_original_magnitude_and_external_source_cuts()
-> Result<(), Box<dyn Error>> {
    let scratch = Scratch::new("compact-original-magnitude-external")?;
    let path = write_system_source_session(&scratch, true)?;
    let mut descriptor: HistoricalSession = serde_json::from_slice(&fs::read(&path)?)?;
    descriptor.end_exclusive_unix_nanos = ORIGIN_NANOS + 120_000_000_000;
    descriptor.station_motion_development =
        Some(eew_backend::station_motion::HistoricalMotionConfig {
            local_magnitude_development: true,
            ..Default::default()
        });
    descriptor
        .system_source_development
        .as_mut()
        .ok_or("source config")?
        .source
        .maximum_updates = 1024;
    let mut config = descriptor
        .system_source_development
        .as_ref()
        .ok_or("missing system configuration")?
        .source
        .clone();
    config.availability_delay_nanos = 30_000_000_000;
    config.observation_window_nanos = 60_000_000_000;
    let mut phases = String::from("700002 eq l 2017/1/10,00:00:10.000 0 0 50 1 l 1\n");
    for (i, (lat, lon)) in [
        (34.2, -118.0),
        (33.8, -118.0),
        (34.0, -118.24),
        (34.0, -117.76),
        (34.14, -118.169),
        (33.86, -117.831),
    ]
    .into_iter()
    .enumerate()
    {
        let offset = config.fitting.model.travel_time_s(
            eew_products::arrival::Phase::P,
            &eew_products::geometry::GeoPoint::new(34.0, -118.0, 10.0)?,
            &eew_products::geometry::GeoPoint::new(lat, lon, -0.099)?,
        );
        phases.push_str(&format!(
            "{NETWORK} SYS{i} HHZ 00 0 0 0 P c. i 0.8 3 {offset:.9}\n"
        ));
    }
    let phase_path = scratch.directory.join("external.phase");
    fs::write(&phase_path, &phases)?;
    descriptor.files.push(FileReference {
        metadata_source_url: None,
        kind: ReferenceKind::ExternalStpPhases,
        path: phase_path,
        sha256: hex(&Sha256::digest(phases.as_bytes())),
        canonical_source: None,
    });
    descriptor.source_development = Some(config);
    fs::write(&path, serde_json::to_vec_pretty(&descriptor)?)?;
    let schemas = assert_compact_preparation_matches_original_pipeline(&path)?;
    assert!(schemas.contains(eew_products::source_v2::SourceRevisionV2::SCHEMA));
    assert!(schemas.contains(eew_products::local_magnitude::SOURCE_MAGNITUDE_SCHEMA));
    Ok(())
}

#[test]
fn post_event_review_keeps_original_products_and_is_released_only_at_session_end()
-> Result<(), Box<dyn Error>> {
    use eew_products::{
        ground_motion_v2::{STATION_MOTION_SCHEMA, StationMotionObservation},
        post_event::{SCHEMA, StationMotionReview},
    };
    let scratch = Scratch::new("post-event-review")?;
    let path = write_direct_motion_policy_session(&scratch)?;
    let mut descriptor: HistoricalSession = serde_json::from_slice(&fs::read(&path)?)?;
    let registry = descriptor
        .expected_stream_registry
        .as_mut()
        .ok_or("registry")?;
    let station = registry.streams.first().ok_or("station")?.station.clone();
    registry.streams.retain(|s| s.station == station);
    let prefix = format!("FDSN:{NETWORK}_{station}_{LOCATION}_");
    descriptor.channels.retain(|s| s.starts_with(&prefix));
    descriptor.files.retain(|f| {
        f.kind != ReferenceKind::WaveformObject
            || f.canonical_source
                .as_ref()
                .is_some_and(|s| s.starts_with(&prefix))
    });
    fs::write(&path, serde_json::to_vec_pretty(&descriptor)?)?;
    let mut verified = eew_backend::historical::verify_file_path(&path)?;
    let archive = eew_backend::archive::read_session(&mut verified)?;
    let detection = eew_backend::detection::run(
        service()?.producer(),
        ProtocolTimestamp::from_utc(verified.span()?.0),
        &descriptor,
        &archive,
    )?;
    let end = u64::try_from(descriptor.end_exclusive_unix_nanos - descriptor.start_unix_nanos)?;
    let create_site = |backend: &mut BackendService, epoch: &str| -> Result<(), Box<dyn Error>> {
        let created = backend.handle(&command_in(
            epoch,
            "c.post-event.site",
            CommandType::CreateMonitoredSite,
            CommandArguments {
                create_monitored_site: Some(eew_protocol::MonitoredSiteDraft {
                    label: "Private review fixture".to_owned(),
                    latitude_degrees: 34.0,
                    longitude_degrees: -118.0,
                    elevation_metres: None,
                    horizontal_uncertainty_metres: 50.0,
                    location_source: eew_protocol::LocationSource::Manual,
                    location_provider: None,
                    acquired_utc: ProtocolTimestamp::parse("2026-08-20T00:00:00Z")?,
                    persistence: eew_protocol::SitePersistencePolicy::SessionOnly,
                    privacy: eew_protocol::SitePrivacyPolicy::PrivateLocalExact,
                    active: true,
                    local_decision_profile_id: None,
                }),
                ..Default::default()
            },
        )?)?;
        assert_eq!(created.result.status, CommandStatus::Completed);
        Ok(())
    };
    let mut baseline = service()?;
    let baseline_epoch = open(&mut baseline, &path)?;
    create_site(&mut baseline, &baseline_epoch)?;
    let baseline_epoch = seek_to(&mut baseline, &baseline_epoch, 20_000_000_000)?;
    let baseline_epoch = seek_to(&mut baseline, &baseline_epoch, end - 1)?;
    let _ = seek_to(&mut baseline, &baseline_epoch, end)?;
    descriptor
        .station_motion_development
        .as_mut()
        .ok_or("motion config")?
        .post_event_review_development = true;
    fs::write(&path, serde_json::to_vec_pretty(&descriptor)?)?;
    let mut reviewed = service()?;
    let epoch = open(&mut reviewed, &path)?;
    create_site(&mut reviewed, &epoch)?;
    let epoch = seek_to(&mut reviewed, &epoch, 20_000_000_000)?;
    let epoch = seek_to(&mut reviewed, &epoch, end - 1)?;
    assert!(
        reviewed
            .store()
            .products()
            .iter()
            .all(|p| p.payload_schema_version != SCHEMA)
    );
    let _ = seek_to(&mut reviewed, &epoch, end)?;
    let review_envelope = reviewed
        .store()
        .products()
        .into_iter()
        .find(|p| p.payload_schema_version == SCHEMA)
        .ok_or("review")?
        .clone();
    assert_eq!(review_envelope.lifecycle, eew_protocol::Lifecycle::Final);
    assert_eq!(review_envelope.expiry_utc, None);
    let review: StationMotionReview = serde_json::from_value(review_envelope.payload.clone())?;
    review.validate()?;
    let site_review_envelope = reviewed
        .store()
        .products()
        .into_iter()
        .find(|p| p.payload_schema_version == eew_backend::site::review::SCHEMA)
        .ok_or("site review")?
        .clone();
    let site_review = eew_backend::site::review::Review::from_envelope(&site_review_envelope)?;
    assert_eq!(
        site_review.scope,
        eew_backend::site::review::ReviewScope::Complete
    );
    assert_eq!(site_review.sites.len(), 1);
    assert_eq!(site_review.sites[0].tracks.len(), 2);
    assert!(site_review.sites[0].tracks.iter().all(|t| t.peak.is_some()));
    assert!(
        !site_review
            .original_policy
            .as_ref()
            .ok_or("original review policy")?
            .preview
            .history
            .is_empty()
    );
    if let Ok(path) = std::env::var("EEW_POST_EVENT_SITE_CLIENT_INPUT") {
        fs::write(path, serde_json::to_vec(&reviewed.store().products())?)?;
    }
    let original_windows: Vec<_> = detection
        .scheduled()
        .iter()
        .filter(|p| {
            p.operation == eew_protocol::Operation::Upsert
                && p.envelope.payload_schema_version == STATION_MOTION_SCHEMA
        })
        .collect();
    assert_eq!(
        usize::try_from(review.counts.windows)?,
        original_windows.len()
    );
    for (pga, peak) in [(true, &review.pga), (false, &review.pgv)] {
        let peak = peak.as_ref().ok_or("physical peak")?;
        let mut expected = 0.0_f64;
        for window in &original_windows {
            let motion: StationMotionObservation =
                serde_json::from_value(window.envelope.payload.clone())?;
            let measurement = if pga { motion.pga } else { motion.pgv };
            if let Some(peaks) = measurement.peaks {
                expected = expected.max(peaks.north).max(peaks.east);
            }
        }
        assert_eq!(peak.horizontal_amplitude_si, expected);
        let original = original_windows
            .iter()
            .find(|s| {
                s.envelope.product_id.as_str() == peak.input_product_id
                    && s.envelope.revision.get() == peak.input_revision
            })
            .ok_or("original winning window")?;
        assert_eq!(
            original.envelope.payload,
            serde_json::to_value(&peak.input)?
        );
        assert_eq!(original.envelope.created_utc.utc(), peak.input_created_utc);
        assert_eq!(
            format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(&original.envelope.payload)?)
            ),
            peak.input_payload_sha256
        );
    }
    // Review admission preserves the entire original-time policy and science
    // state. Only the session's declared review configuration is different.
    let policy = baseline
        .store()
        .products()
        .into_iter()
        .find(|p| p.payload_schema_version == eew_backend::site::policy::PREVIEW_SCHEMA)
        .ok_or("original policy")?;
    let preview: eew_backend::site::policy::PolicyPreview =
        serde_json::from_value(policy.payload.clone())?;
    assert!(
        !preview.history.is_empty(),
        "exercise actual original-time decision records"
    );
    for original in baseline
        .store()
        .products()
        .into_iter()
        .filter(|p| p.product_kind != ProductKind::HistoricalSession)
    {
        assert_eq!(
            reviewed.store().get(&original.product_id),
            Some(original),
            "{}",
            original.product_id
        );
    }
    let final_epoch = reviewed.snapshot().stream_epoch.as_str().to_owned();
    // A later seek is a new request, not a retry of the earlier command ID.
    let rewind = reviewed.handle(&command_in(
        &final_epoch,
        "c.post-event.rewind",
        CommandType::Seek,
        CommandArguments {
            seek_position_ns: Some(end - 1),
            ..Default::default()
        },
    )?)?;
    assert_eq!(rewind.result.status, CommandStatus::Completed);
    let earlier_epoch = reviewed.snapshot().stream_epoch.as_str().to_owned();
    assert!(
        reviewed
            .store()
            .products()
            .iter()
            .all(|p| p.payload_schema_version != SCHEMA)
    );
    let forward = reviewed.handle(&command_in(
        &earlier_epoch,
        "c.post-event.forward",
        CommandType::Seek,
        CommandArguments {
            seek_position_ns: Some(end),
            ..Default::default()
        },
    )?)?;
    assert_eq!(forward.result.status, CommandStatus::Completed);
    assert_eq!(
        reviewed.store().get(&review_envelope.product_id),
        Some(&review_envelope)
    );
    let mut invalid = review.clone();
    invalid.warning_capability = true;
    assert!(invalid.validate().is_err());
    invalid = review.clone();
    invalid.available_at_utc =
        eew_domain::UtcTimestamp::from_unix_nanos(descriptor.end_exclusive_unix_nanos - 1)?;
    assert!(invalid.validate().is_err());
    invalid = review.clone();
    invalid.pga.as_mut().ok_or("peak")?.horizontal_amplitude_si += 1.0;
    assert!(invalid.validate().is_err());
    invalid = review;
    invalid.counts.pga_unavailable = invalid.counts.windows;
    assert!(invalid.validate().is_err());
    Ok(())
}

#[tokio::test]
async fn post_event_site_review_recovers_original_cut_refuses_tampering_and_deletes_private_snapshots()
-> Result<(), Box<dyn Error>> {
    use eew_backend::reconstruction::ReconstructionFile;
    let scratch = Scratch::new("post-event-site-recovery")?;
    let descriptor = write_direct_motion_policy_session(&scratch)?;
    let mut input: HistoricalSession = serde_json::from_slice(&fs::read(&descriptor)?)?;
    let registry = input.expected_stream_registry.as_mut().ok_or("registry")?;
    let station = registry.streams.first().ok_or("station")?.station.clone();
    registry.streams.retain(|s| s.station == station);
    let prefix = format!("FDSN:{NETWORK}_{station}_{LOCATION}_");
    input.channels.retain(|source| source.starts_with(&prefix));
    input.files.retain(|f| {
        f.kind != ReferenceKind::WaveformObject
            || f.canonical_source
                .as_ref()
                .is_some_and(|source| source.starts_with(&prefix))
    });
    input
        .station_motion_development
        .as_mut()
        .ok_or("motion")?
        .post_event_review_development = true;
    fs::write(&descriptor, serde_json::to_vec_pretty(&input)?)?;
    let sites_path = scratch.directory.join("private-review-sites.json");
    let checkpoint_path = scratch.directory.join("private-review-replay.json");
    let producer = service()?.producer().clone();
    let construct = |epoch: &str| -> Result<BackendService, Box<dyn Error>> {
        Ok(BackendService::new_with_site_registry(
            "service.test",
            epoch,
            producer.clone(),
            ProtocolTimestamp::parse("2026-08-20T00:00:00Z")?,
            limits(),
            eew_backend::SiteRegistry::load_local_file(
                &sites_path,
                limits().maximum_monitored_sites,
            )?,
        )?)
    };
    let mut original = construct("epoch.test")?;
    let epoch = open(&mut original, &descriptor)?;
    let created = original.handle(&command_in(
        &epoch,
        "create.review.site",
        CommandType::CreateMonitoredSite,
        CommandArguments {
            create_monitored_site: Some(eew_protocol::MonitoredSiteDraft {
                label: "Private post-session site fixture".to_owned(),
                latitude_degrees: 34.0,
                longitude_degrees: -118.0,
                elevation_metres: None,
                horizontal_uncertainty_metres: 50.0,
                location_source: eew_protocol::LocationSource::Manual,
                location_provider: None,
                acquired_utc: ProtocolTimestamp::parse("2026-08-20T00:00:00Z")?,
                persistence: eew_protocol::SitePersistencePolicy::LocalFile,
                privacy: eew_protocol::SitePrivacyPolicy::PrivateLocalExact,
                active: true,
                local_decision_profile_id: None,
            }),
            ..Default::default()
        },
    )?)?;
    assert_eq!(created.result.status, CommandStatus::Completed);
    let epoch = seek_to(&mut original, &epoch, 49_000_000_000)?;
    let _ = seek_to(&mut original, &epoch, 120_000_000_000)?;
    let review = original
        .store()
        .products()
        .into_iter()
        .find(|p| p.payload_schema_version == eew_backend::site::review::SCHEMA)
        .ok_or("review")?
        .clone();
    let software = eew_domain::ContentHash::from_bytes([9; 32]);
    let (writer, absent) = ReconstructionFile::open(&checkpoint_path, software)?;
    original.attach_reconstruction_file(writer.clone(), absent)?;
    let checkpoint = original.reconstruction_checkpoint()?.ok_or("checkpoint")?;
    writer.start(&checkpoint)?.await??;
    drop(original);
    drop(writer);
    let (writer, checkpoint) = ReconstructionFile::open(&checkpoint_path, software)?;
    let mut corrupted = checkpoint.clone().ok_or("checkpoint")?;
    corrupted
        .replay
        .as_mut()
        .ok_or("replay")?
        .snapshot
        .products
        .iter_mut()
        .find(|p| p.payload_schema_version == eew_backend::site::review::SCHEMA)
        .ok_or("review")?
        .payload["warning_capability"] = serde_json::json!(true);
    let mut restored = construct("epoch.review.restored")?;
    let before = restored.snapshot();
    assert!(
        restored
            .attach_reconstruction_file(writer.clone(), Some(corrupted))
            .is_err()
    );
    assert_eq!(restored.snapshot().products, before.products);
    restored.attach_reconstruction_file(writer.clone(), checkpoint)?;
    assert_eq!(restored.store().get(&review.product_id), Some(&review));
    assert_eq!(restored.run_state(), eew_protocol::ClockRunState::Paused);
    let site = restored.site_registry().sites()[0].clone();
    let epoch = restored.stream_epoch().as_str().to_owned();
    let deleted = restored.handle(&command_in(
        &epoch,
        "delete.review.site",
        CommandType::DeleteMonitoredSite,
        CommandArguments {
            delete_monitored_site: Some(eew_protocol::DeleteMonitoredSite {
                site_id: site.site_id,
                expected_revision: site.revision,
            }),
            ..Default::default()
        },
    )?)?;
    assert_eq!(deleted.result.status, CommandStatus::Completed);
    assert!(
        restored
            .store()
            .products()
            .iter()
            .all(|p| p.payload_schema_version != eew_backend::site::review::SCHEMA)
    );
    let checkpoint = restored.reconstruction_checkpoint()?.ok_or("checkpoint")?;
    writer.start(&checkpoint)?.await??;
    assert!(
        !String::from_utf8(fs::read(&checkpoint_path)?)?
            .contains("Private post-session site fixture")
    );
    Ok(())
}

#[tokio::test]
async fn private_replay_checkpoint_reconstructs_original_science_and_policy_before_reconnect()
-> Result<(), Box<dyn Error>> {
    check_private_replay_reconstruction(false, false).await
}

#[tokio::test]
async fn private_replay_checkpoint_reconstructs_under_pressure_before_reconnect()
-> Result<(), Box<dyn Error>> {
    check_private_replay_reconstruction(true, false).await
}

#[tokio::test]
async fn private_replay_rejects_restored_history_exceeding_complete_snapshot_capacity()
-> Result<(), Box<dyn Error>> {
    check_private_replay_reconstruction(false, true).await
}

// Keep both complete recovery scenarios and their original assertions under
// separate test deadlines; neither is a wall-clock performance measurement.
async fn check_private_replay_reconstruction(
    pressure: bool,
    narrow_recovery: bool,
) -> Result<(), Box<dyn Error>> {
    use eew_backend::reconstruction::{ReconstructionCheckpoint, ReconstructionFile};
    use eew_backend::{ClientSession, read_frame, write_frame};
    use eew_protocol::{ClientReducer, LogicalMessage};
    let scratch = Scratch::new("replay-reconstruction")?;
    let descriptor = write_one_station_direct_policy_session(&scratch)?;
    let registry_path = scratch
        .directory
        .join(format!("private-sites-{pressure}.json"));
    let checkpoint_path = scratch
        .directory
        .join(format!("private-replay-{pressure}.json"));
    let producer = service()?.producer().clone();
    let build = producer.build.clone();
    let construct_with_limits = |epoch: &str, capacity| -> Result<BackendService, Box<dyn Error>> {
        Ok(BackendService::new_with_site_registry(
            "service.test",
            epoch,
            producer.clone(),
            ProtocolTimestamp::parse("2026-08-20T00:00:00Z")?,
            capacity,
            eew_backend::SiteRegistry::load_local_file(
                &registry_path,
                limits().maximum_monitored_sites,
            )?,
        )?)
    };
    let construct = |epoch: &str| construct_with_limits(epoch, limits());
    let mut original = construct("epoch.test")?;
    let epoch = open(&mut original, &descriptor)?;
    let created = original.handle(&command_in(
        &epoch,
        "c.reconstruction.site",
        CommandType::CreateMonitoredSite,
        CommandArguments {
            create_monitored_site: Some(eew_protocol::MonitoredSiteDraft {
                label: "Private reconstruction fixture".to_owned(),
                latitude_degrees: 34.0,
                longitude_degrees: -118.0,
                elevation_metres: None,
                horizontal_uncertainty_metres: 50.0,
                location_source: eew_protocol::LocationSource::Manual,
                location_provider: None,
                acquired_utc: ProtocolTimestamp::parse("2026-08-20T00:00:00Z")?,
                persistence: eew_protocol::SitePersistencePolicy::LocalFile,
                privacy: eew_protocol::SitePrivacyPolicy::PrivateLocalExact,
                active: true,
                local_decision_profile_id: None,
            }),
            ..Default::default()
        },
    )?)?;
    assert_eq!(created.result.status, CommandStatus::Completed);
    let _ = seek_to(&mut original, &epoch, 49_000_000_000)?;
    if !pressure {
        // Actual visited policy cuts grow original evaluation custody without
        // changing the native scientific prefix or configuration.
        for offset in 1..=if narrow_recovery { 10 } else { 1 } {
            original.advance_to(49_000_000_000 + offset)?;
        }
    }
    let software = eew_domain::ContentHash::from_bytes([9; 32]);
    let (writer, absent) = ReconstructionFile::open(&checkpoint_path, software)?;
    original.attach_reconstruction_file(writer.clone(), absent)?;
    let hello = eew_backend::client_hello(
        "console.reconstruction",
        build.clone(),
        ProtocolTimestamp::parse("2026-10-11T00:00:00Z")?,
        16_777_216,
    )?;
    let (mut client, stream) = tokio::io::duplex(4096);
    write_frame(
        &mut client,
        &LogicalMessage::ClientHello(Box::new(hello)),
        16_777_216,
    )
    .await?;
    let reader = async {
        let _: LogicalMessage = read_frame(&mut client, 16_777_216).await?;
        read_frame::<_, LogicalMessage>(&mut client, 16_777_216).await
    };
    let (connected, publication) =
        tokio::join!(ClientSession::handshake(stream, &mut original), reader);
    let publication = publication?;
    assert!(matches!(publication, LogicalMessage::Snapshot(_)));
    let bytes = fs::read(&checkpoint_path)?;
    let checkpoint = ReconstructionCheckpoint::decode(&bytes, software)?;
    let recorded = checkpoint
        .replay
        .as_ref()
        .ok_or("replay checkpoint")?
        .clone();
    let policy = recorded
        .snapshot
        .products
        .iter()
        .find(|p| p.payload_schema_version == eew_backend::site::policy::PREVIEW_SCHEMA)
        .ok_or("recorded policy")?
        .clone();
    let original_evaluations = recorded
        .snapshot
        .products
        .iter()
        .find(|p| p.payload_schema_version == eew_backend::site::policy::EVALUATIONS_SCHEMA)
        .ok_or("recorded original evaluations")?
        .clone();
    let original_preview = &recorded
        .policy_context
        .as_ref()
        .ok_or("original policy context")?
        .preview;
    let custody = eew_backend::site::policy::EvaluationHistory::from_envelope(
        &original_evaluations,
        original_preview,
    )?;
    assert!(custody.missing_evaluation_sha256.is_empty());
    assert!(
        original_preview
            .history
            .iter()
            .all(|r| custody.evaluation_for(r.basis.evaluation_sha256).is_some())
    );
    let cursor = original.position_ns();
    let full_snapshot_bytes = serde_json::to_vec(&original.snapshot())?.len();
    original.advance_to(120_000_000_000)?;
    let original_terminal: eew_backend::site::policy::PolicyPreview = serde_json::from_value(
        original
            .store()
            .products()
            .into_iter()
            .find(|p| p.payload_schema_version == eew_backend::site::policy::PREVIEW_SCHEMA)
            .ok_or("original terminal policy missing")?
            .payload
            .clone(),
    )?;
    let terminal_semantics = policy_semantics(&original_terminal)?;
    drop(connected?);
    drop(original);
    drop(writer);

    let (writer, checkpoint) = ReconstructionFile::open(&checkpoint_path, software)?;
    if narrow_recovery {
        let mut capacity = limits();
        capacity.maximum_message_bytes = u64::try_from(full_snapshot_bytes - 1)?;
        let mut fresh = construct_with_limits("epoch.test", capacity)?;
        let fresh_epoch = open(&mut fresh, &descriptor)?;
        seek_to(&mut fresh, &fresh_epoch, cursor)?;
        assert!(
            serde_json::to_vec(&fresh.snapshot())?.len() + 4096 < full_snapshot_bytes - 1,
            "fresh seek must fit; only restored visited-state history exceeds capacity"
        );
        let mut limited = construct_with_limits("epoch.narrow", capacity)?;
        let before = limited.snapshot();
        let refusal = limited.attach_reconstruction_file(writer.clone(), checkpoint);
        assert!(
            matches!(refusal, Err(eew_backend::BackendError::Publication { .. })),
            "oversized restored state must be refused: {refusal:?}"
        );
        let after = limited.snapshot();
        assert_eq!(after.products, before.products);
        assert_eq!(after.clock, before.clock);
        assert_eq!(after.mode, before.mode);
        assert_eq!(after.sequence, before.sequence);
        assert_eq!(after.stream_epoch, before.stream_epoch);
        assert!(limited.reconstruction_file().is_none());
        assert_eq!(fs::read(&checkpoint_path)?, bytes);
        return Ok(());
    }
    let mut restarted = construct("epoch.restarted")?;
    // A corrupted recorded binding is refused before rebuilding the archive.
    let unavailable = descriptor.with_extension("pending-recovery-check");
    fs::rename(&descriptor, &unavailable)?;
    let mut corrupted = checkpoint.clone().ok_or("checkpoint")?;
    corrupted
        .replay
        .as_mut()
        .ok_or("replay")?
        .snapshot
        .products
        .iter_mut()
        .find(|p| p.payload_schema_version == eew_products::motion_envelope::SCHEMA)
        .ok_or("maximum")?
        .payload["reference_payload_sha256"] = serde_json::json!("f".repeat(64));
    let before = restarted.snapshot();
    let refusal = restarted
        .attach_reconstruction_file(writer.clone(), Some(corrupted))
        .err()
        .ok_or("changed maximum reference digest must be refused")?;
    assert!(
        refusal
            .to_string()
            .contains("maximum reference payload differs")
    );
    assert_eq!(
        restarted.mode(),
        before.mode,
        "refusal must not adopt replay state"
    );
    assert_eq!(
        restarted
            .store()
            .products()
            .into_iter()
            .cloned()
            .collect::<Vec<_>>(),
        before.products
    );
    let mut corrupted = checkpoint.clone().ok_or("checkpoint")?;
    corrupted
        .replay
        .as_mut()
        .ok_or("replay")?
        .snapshot
        .products
        .iter_mut()
        .find(|p| p.payload_schema_version == eew_backend::site::policy::EVALUATIONS_SCHEMA)
        .ok_or("evaluation companion")?
        .payload["warning_capability"] = serde_json::json!(true);
    let refusal = restarted
        .attach_reconstruction_file(writer.clone(), Some(corrupted))
        .err()
        .ok_or("unqualified evaluation authority must be refused")?;
    assert!(
        refusal
            .to_string()
            .contains("invalid original evaluation custody header")
    );
    assert_eq!(
        restarted
            .store()
            .products()
            .into_iter()
            .cloned()
            .collect::<Vec<_>>(),
        before.products
    );
    assert!(restarted.reconstruction_file().is_none());
    fs::rename(&unavailable, &descriptor)?;
    restarted
        .attach_reconstruction_file(writer.clone(), checkpoint)
        .map_err(|e| format!("pressure={pressure}; {e}"))?;
    assert_eq!(restarted.position_ns(), cursor);
    assert_eq!(restarted.store().sequence(), eew_protocol::Sequence::ORIGIN);
    assert_eq!(restarted.run_state(), eew_protocol::ClockRunState::Paused);
    assert_ne!(restarted.stream_epoch(), &recorded.snapshot.stream_epoch);
    assert_eq!(restarted.store().get(&policy.product_id), Some(&policy));
    assert_eq!(
        restarted.store().get(&original_evaluations.product_id),
        Some(&original_evaluations)
    );

    let hello = eew_backend::client_hello(
        "console.reconstructed",
        build,
        ProtocolTimestamp::parse("2026-10-11T00:00:00Z")?,
        16_777_216,
    )?;
    let (mut client, stream) = tokio::io::duplex(4096);
    write_frame(
        &mut client,
        &LogicalMessage::ClientHello(Box::new(hello)),
        16_777_216,
    )
    .await?;
    let reader = async {
        let _: LogicalMessage = read_frame(&mut client, 16_777_216).await?;
        read_frame::<_, LogicalMessage>(&mut client, 16_777_216).await
    };
    let (connected, snapshot) =
        tokio::join!(ClientSession::handshake(stream, &mut restarted), reader);
    let LogicalMessage::Snapshot(snapshot) = snapshot? else {
        return Err("recovery snapshot missing".into());
    };
    let mut reducer = ClientReducer::new(limits());
    reducer.apply_snapshot(&snapshot)?;
    assert_eq!(
        reducer
            .products()
            .into_iter()
            .find(|p| p.product_id == policy.product_id),
        Some(&policy)
    );
    drop(connected?);
    if pressure {
        restarted.advance_to(49_000_000_001)?;
        let recovered_policy = restarted
            .store()
            .products()
            .into_iter()
            .find(|p| p.payload_schema_version == eew_backend::site::policy::PREVIEW_SCHEMA)
            .ok_or("recovered policy")?;
        let recovered: eew_backend::site::policy::PolicyPreview =
            serde_json::from_value(recovered_policy.payload.clone())?;
        assert_eq!(
            recovered.scope,
            eew_backend::site::policy::PreviewScope::Evaluated
        );
        assert_eq!(
            recovered
                .history
                .iter()
                .filter(|r| r.action == eew_core::DecisionAction::Issue)
                .collect::<Vec<_>>(),
            original_preview
                .history
                .iter()
                .filter(|r| r.action == eew_core::DecisionAction::Issue)
                .collect::<Vec<_>>()
        );
    }
    let expire = restarted
        .advance_to(70_000_000_001)?
        .ok_or("expiry delta")?;
    let expired = expire
        .changes
        .iter()
        .find(|c| c.product.payload_schema_version == eew_backend::site::policy::PREVIEW_SCHEMA)
        .ok_or("expired policy")?;
    let preview: eew_backend::site::policy::PolicyPreview =
        serde_json::from_value(expired.product.payload.clone())?;
    preview.recorded_owner()?;
    assert!(
        preview
            .history
            .iter()
            .any(|r| r.action == eew_core::DecisionAction::Expire)
    );
    assert!(!preview.warning_capability && !preview.protective_action_capability);
    // Resume the real private checkpoint from T+49 through the terminal cut.
    // The extra T+70 visit may rebind rows, but must not change semantic episodes.
    restarted.advance_to(120_000_000_000)?;
    let policy = |backend: &BackendService| -> Result<eew_backend::site::policy::PolicyPreview, Box<dyn Error>> {
        Ok(serde_json::from_value(backend.store().products().into_iter()
            .find(|p| p.payload_schema_version == eew_backend::site::policy::PREVIEW_SCHEMA)
            .ok_or("terminal policy missing")?.payload.clone())?)
    };
    assert_eq!(policy_semantics(&policy(&restarted)?)?, terminal_semantics);
    if !pressure {
        let site = restarted.site_registry().sites()[0].clone();
        let mut draft = site.as_draft();
        draft.persistence = eew_protocol::SitePersistencePolicy::SessionOnly;
        let epoch = restarted.stream_epoch().as_str().to_owned();
        let result = restarted.handle(&command_in(
            &epoch,
            "refuse.volatile-site",
            CommandType::CreateMonitoredSite,
            CommandArguments {
                create_monitored_site: Some(draft),
                ..Default::default()
            },
        )?)?;
        assert_eq!(result.result.status, CommandStatus::Rejected);
        assert_eq!(restarted.site_registry().sites().len(), 1);
        let result = restarted.handle(&command_in(
            &epoch,
            "refuse.relative-descriptor",
            CommandType::OpenVerifiedReplay,
            CommandArguments {
                descriptor_path: Some("relative-session.json".to_owned()),
                ..Default::default()
            },
        )?)?;
        assert_eq!(result.result.status, CommandStatus::Rejected);
        let result = restarted.handle(&command_in(
            &epoch,
            "privacy.delete",
            CommandType::DeleteMonitoredSite,
            CommandArguments {
                delete_monitored_site: Some(eew_protocol::DeleteMonitoredSite {
                    site_id: site.site_id,
                    expected_revision: site.revision,
                }),
                ..Default::default()
            },
        )?)?;
        assert_eq!(result.result.status, CommandStatus::Completed);
        let checkpoint = restarted
            .reconstruction_checkpoint()?
            .ok_or("private checkpoint")?;
        let replay = checkpoint.replay.as_ref().ok_or("private replay")?;
        assert!(replay.sites.is_empty());
        for companion in
            replay.snapshot.products.iter().filter(|p| {
                p.payload_schema_version == eew_backend::site::policy::EVALUATIONS_SCHEMA
            })
        {
            assert!(
                companion.payload["evaluations"]
                    .as_array()
                    .ok_or("evaluations")?
                    .is_empty()
            );
            assert!(
                companion.payload["missing_evaluation_sha256"]
                    .as_array()
                    .ok_or("missing evaluations")?
                    .is_empty()
            );
        }
        assert!(
            replay
                .policy_context
                .as_ref()
                .is_none_or(|c| c.sites.is_empty())
        );
        writer.start(&checkpoint)?.await??;
        assert!(
            !String::from_utf8(fs::read(&checkpoint_path)?)?
                .contains("Private reconstruction fixture")
        );
    }
    Ok(())
}

fn policy_semantics(
    preview: &eew_backend::site::policy::PolicyPreview,
) -> Result<serde_json::Value, Box<dyn Error>> {
    let owner = preview.recorded_owner()?.ok_or("policy cut refused")?;
    Ok(serde_json::json!({
        "history":preview.history.iter().filter(|r| r.action != eew_core::DecisionAction::Update)
            .map(|r| serde_json::json!([r.basis.policy_class, r.action, r.level, r.cause,
                r.generated_at_monotonic.nanos(), r.expires_at_monotonic.nanos()]))
            .collect::<Vec<_>>(),
        "states":owner.records().map(|r| serde_json::json!([
            r.basis.policy_class, r.state, r.level, r.expires_at_monotonic.nanos()
        ])).collect::<Vec<_>>(),
    }))
}

#[test]
fn a_terminal_seek_preserves_crossed_observed_policy_episodes() -> Result<(), Box<dyn Error>> {
    use eew_backend::site::policy::PolicyPreview;
    use eew_core::{DecisionAction, DecisionPolicyClass};
    let directory = tempfile::tempdir()?;
    let scratch = Scratch {
        directory: directory.path().to_path_buf(),
        _owner: directory,
    };
    let path = write_one_station_direct_policy_session(&scratch)?;
    let mut backend = service()?;
    let mut epoch = open(&mut backend, &path)?;
    // The same authored target exists at replay position zero in both runs.
    let created = backend.handle(&command_in(
        &epoch,
        "crossed.policy.site",
        CommandType::CreateMonitoredSite,
        CommandArguments {
            create_monitored_site: Some(eew_protocol::MonitoredSiteDraft {
                label: "authored fixed policy target".to_owned(),
                latitude_degrees: 34.0,
                longitude_degrees: -118.0,
                elevation_metres: None,
                horizontal_uncertainty_metres: 50.0,
                location_source: eew_protocol::LocationSource::Manual,
                location_provider: None,
                acquired_utc: ProtocolTimestamp::parse("2026-08-20T00:00:00Z")?,
                persistence: eew_protocol::SitePersistencePolicy::SessionOnly,
                privacy: eew_protocol::SitePrivacyPolicy::PrivateLocalExact,
                active: true,
                local_decision_profile_id: None,
            }),
            ..Default::default()
        },
    )?)?;
    assert_eq!(created.result.status, CommandStatus::Completed);
    let mut run = |cuts: &[u64]| -> Result<
        (Vec<eew_protocol::ProductEnvelope>, PolicyPreview),
        Box<dyn Error>,
    > {
        for &at in cuts {
            epoch = seek_to(&mut backend, &epoch, at)?;
            if at == 0 {
                let preview = backend
                    .store()
                    .products()
                    .into_iter()
                    .find(|p| p.payload_schema_version == eew_backend::site::policy::PREVIEW_SCHEMA)
                    .ok_or("rewound policy preview missing")?;
                assert_eq!(
                    preview.payload["history"],
                    serde_json::json!([]),
                    "the terminal-seek route must start without the earlier visited history"
                );
            }
        }
        assert_eq!(backend.clock().replay_position_ns, Some(120_000_000_000));
        let products = backend.store().products();
        let native = products
            .iter()
            .filter(|p| {
                matches!(
                    p.payload_schema_version.as_str(),
                    eew_products::ground_motion_v2::STATION_MOTION_SCHEMA
                        | eew_products::station_intensity::STATION_MMI_SCHEMA
                        | eew_products::direct_motion::SCHEMA
                )
            })
            .map(|p| (*p).clone())
            .collect();
        let preview: PolicyPreview = serde_json::from_value(
            products
                .iter()
                .find(|p| p.payload_schema_version == eew_backend::site::policy::PREVIEW_SCHEMA)
                .ok_or("policy preview missing")?
                .payload
                .clone(),
        )?;
        preview.recorded_owner()?;
        Ok((native, preview))
    };
    let (fine_native, fine) = run(&[49_000_000_000, 120_000_000_000])?;
    let (coarse_native, coarse) = run(&[0, 120_000_000_000])?;
    assert!(!fine_native.is_empty());
    assert_eq!(coarse_native, fine_native);
    assert_eq!(policy_semantics(&coarse)?, policy_semantics(&fine)?);
    for class in [DecisionPolicyClass::Human, DecisionPolicyClass::FixedAsset] {
        for action in [DecisionAction::Issue, DecisionAction::Expire] {
            assert!(
                fine.history
                    .iter()
                    .any(|r| r.basis.policy_class == class && r.action == action)
            );
            assert!(
                coarse
                    .history
                    .iter()
                    .any(|r| r.basis.policy_class == class && r.action == action),
                "terminal seek lost a crossed {class:?} {action:?} episode"
            );
        }
    }
    // Rewind reuses the immutable prepared archive and a fresh policy namespace.
    // Exact histories across all servicing cuts still require further checks.
    assert!(!coarse.warning_capability && !coarse.protective_action_capability);
    Ok(())
}

#[tokio::test]
async fn direct_motion_nowcast_revises_expires_reconnects_and_never_requires_a_source()
-> Result<(), Box<dyn Error>> {
    use eew_products::direct_motion::{DirectMotionNowcast, SCHEMA};
    let scratch = Scratch::new("direct-motion-independent")?;
    let path = write_one_station_direct_policy_session(&scratch)?;
    let mut capacity = limits();
    capacity.maximum_delta_changes = 64;
    let mut backend = service_with_limits(capacity)?;
    let epoch = open(&mut backend, &path)?;
    assert!(
        backend
            .capabilities()
            .product_schema_versions
            .iter()
            .any(|v| v == SCHEMA)
    );
    let create = backend.handle(&command_in(
        &epoch,
        "direct.private.site",
        CommandType::CreateMonitoredSite,
        CommandArguments {
            create_monitored_site: Some(eew_protocol::MonitoredSiteDraft {
                label: "private direct fixture".to_owned(),
                latitude_degrees: 34.0,
                longitude_degrees: -118.0,
                elevation_metres: None,
                horizontal_uncertainty_metres: 50.0,
                location_source: eew_protocol::LocationSource::Manual,
                location_provider: None,
                acquired_utc: ProtocolTimestamp::parse("2026-08-20T00:00:00Z")?,
                persistence: eew_protocol::SitePersistencePolicy::SessionOnly,
                privacy: eew_protocol::SitePrivacyPolicy::PrivateLocalExact,
                active: true,
                local_decision_profile_id: None,
            }),
            ..Default::default()
        },
    )?)?;
    assert_eq!(
        create.result.status,
        CommandStatus::Completed,
        "{:?}",
        create.result
    );
    let outcome = backend.handle(&command_in(
        &epoch,
        "c.seek.large-snapshot",
        CommandType::Seek,
        CommandArguments {
            seek_position_ns: Some(49_000_000_000),
            ..Default::default()
        },
    )?)?;
    assert_eq!(outcome.result.status, CommandStatus::Completed);
    assert!(outcome.delta.is_none());
    let cut = outcome
        .snapshot
        .as_ref()
        .ok_or("large replay cut requires a complete snapshot")?;
    cut.validate_publication_draft(backend.capabilities().limits)?;
    let epoch = cut.stream_epoch.as_str().to_owned();
    // A bounded snapshot has room for the final native parents and their site
    // reference together; there is no wait for another scientific-time tick.
    let held = backend
        .store()
        .products()
        .into_iter()
        .find(|p| p.payload_schema_version == eew_products::motion_envelope::SCHEMA)
        .ok_or("held envelope")?;
    assert_eq!(held.payload["state"], "evaluated");
    assert_eq!(
        cut.products
            .iter()
            .find(|p| p.product_id == held.product_id),
        Some(held)
    );
    let envelope_products = backend
        .store()
        .products()
        .into_iter()
        .filter(|p| p.payload_schema_version == eew_products::motion_envelope::SCHEMA)
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(envelope_products.len(), 1);
    let envelope: eew_products::motion_envelope::NominalMotionEnvelope =
        serde_json::from_value(envelope_products[0].payload.clone())?;
    envelope.validate()?;
    assert_eq!(envelope.pairs.len(), 2);
    assert!(envelope.pairs.iter().all(|p| p.source_track_index.is_none()
        && p.result.value_si.is_some()
        && p.result.dominance == eew_products::motion_envelope::Dominance::DirectOnly));

    let policy_product = backend
        .store()
        .products()
        .into_iter()
        .find(|p| p.payload_schema_version == eew_backend::site::policy::PREVIEW_SCHEMA)
        .ok_or("policy preview")?
        .clone();
    let preview: eew_backend::site::policy::PolicyPreview =
        serde_json::from_value(policy_product.payload.clone())?;
    let owner = preview.recorded_owner()?.ok_or("policy owner")?;
    assert_eq!(preview.rows.len(), 2);
    assert_eq!(owner.records().len(), 2);
    assert_eq!(
        preview.evidence_class,
        eew_domain::EvidenceClass::SyntheticFaultInjection
    );
    assert!(
        preview
            .rows
            .iter()
            .all(|r| r.decision.is_some() && r.desired_level == Some(1))
    );
    assert!(!preview.warning_capability && !preview.protective_action_capability);
    let custody = backend
        .store()
        .products()
        .into_iter()
        .find(|p| p.payload_schema_version == eew_backend::site::policy::EVALUATIONS_SCHEMA)
        .ok_or("original evaluation companion")?;
    let history = eew_backend::site::policy::EvaluationHistory::from_envelope(custody, &preview)?;
    assert!(history.missing_evaluation_sha256.is_empty());
    assert!(
        preview
            .history
            .iter()
            .all(|r| history.evaluation_for(r.basis.evaluation_sha256).is_some())
    );
    if let Ok(path) = std::env::var("EEW_SITE_POLICY_CLIENT_INPUT") {
        fs::write(path, serde_json::to_vec(&backend.store().products())?)?;
    }
    if let Some(output) = std::env::var_os("EEW_SITE_POLICY_REPLAY_OUTPUT") {
        export_policy_replay_fixture(&path, &backend, Path::new(&output))?;
    }
    assert_eq!(products_of_kind(&backend, ProductKind::SourceRevision), 0);
    let products = backend
        .store()
        .products()
        .into_iter()
        .filter(|p| p.payload_schema_version == SCHEMA)
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(products.len(), 2);
    for envelope in &products {
        envelope.validate()?;
        let frame: DirectMotionNowcast = serde_json::from_value(envelope.payload.clone())?;
        frame.validate()?;
        assert!(frame.revision > 1);
        assert!(!frame.warning_capability);
        assert!(frame.cells.iter().any(|c| c.value_si.is_some()));
        assert!(frame.cells.iter().all(|c| c.total_sigma_ln.is_none()));
        assert_eq!(
            frame.available_at_unix_nanos,
            envelope.created_utc.unix_nanos()
        );
        assert!(envelope.lineage.iter().all(|l| l.sha256.is_some()));
        assert_eq!(
            envelope
                .expiry_utc
                .ok_or("direct frame lease")?
                .unix_nanos(),
            frame.expiry_unix_nanos
        );
        for input in &frame.inputs {
            assert!(
                input.expiry_unix_nanos
                    > backend
                        .clock()
                        .data_time_utc
                        .ok_or("data clock")?
                        .unix_nanos()
            );
            let parent = backend
                .store()
                .products()
                .into_iter()
                .find(|p| p.product_id.as_str() == input.motion.observation_id)
                .ok_or("current direct-input parent")?;
            assert!(parent.lifecycle.is_current());
            assert_eq!(parent.revision.get(), input.revision);
            assert_eq!(
                parent.expiry_utc.ok_or("input lease")?.unix_nanos(),
                input.expiry_unix_nanos
            );
        }
    }
    if let Ok(path) = std::env::var("EEW_DIRECT_MOTION_CLIENT_INPUT") {
        fs::write(path, serde_json::to_vec(&products)?)?;
    }
    for client in ["direct.first", "direct.reconnected", "direct.signed"] {
        use eew_backend::{
            ClientSession, DEFAULT_MAX_FRAME_BYTES, client_hello, read_frame, write_frame,
        };
        use eew_protocol::{ClientReducer, LogicalMessage};
        let frame_limit = 1 << 20;
        let (server, mut stream) = tokio::io::duplex(4096);
        let hello = client_hello(
            client,
            products[0].producer.build.clone(),
            ProtocolTimestamp::parse("2026-10-10T00:00:00Z")?,
            u64::from(frame_limit),
        )?;
        let (mut connection, snapshot, authentication) = if client == "direct.signed" {
            use eew_core::{Clock, SystemClock};
            use eew_protocol::signed::{
                DevelopmentSigner, ReceiveClock, SignedMessage, SignedReceiver,
                SignedSessionRequest, TrustedBackendKey, VerifiedMessage, signed_frame_limit,
            };
            let document =
                ring::signature::Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new())
                    .map_err(|_| "development test key")?;
            let signer = DevelopmentSigner::from_pkcs8(document.as_ref())?;
            let request = SignedSessionRequest::new(hello)?;
            let mut receiver = SignedReceiver::new(
                vec![TrustedBackendKey::from_hex(&signer.public_key_hex())?],
                request.session_nonce,
                frame_limit,
            )?;
            write_frame(&mut stream, &request, DEFAULT_MAX_FRAME_BYTES).await?;
            let clock = SystemClock::new();
            let reader = async {
                let mut messages = Vec::new();
                for _ in 0..2 {
                    let signed: SignedMessage =
                        read_frame(&mut stream, signed_frame_limit(frame_limit)?).await?;
                    let at = clock.now()?;
                    let VerifiedMessage::New(message) = receiver.verify(
                        &signed,
                        ReceiveClock {
                            utc: ProtocolTimestamp::from_utc(at.utc.utc()),
                            monotonic: at.monotonic,
                        },
                    )?
                    else {
                        return Err::<_, Box<dyn Error>>("new signed message".into());
                    };
                    messages.push(*message);
                }
                assert!(matches!(messages[0], LogicalMessage::ServerHello(_)));
                let LogicalMessage::Snapshot(snapshot) = messages.pop().ok_or("signed snapshot")?
                else {
                    return Err("signed snapshot type".into());
                };
                Ok::<_, Box<dyn Error>>(snapshot)
            };
            // Real peers read while the server writes; the signed carrier is
            // larger than this duplex buffer and must survive backpressure.
            let (connection, snapshot) = tokio::join!(
                ClientSession::handshake_with_signer(server, &mut backend, Some(signer)),
                reader
            );
            (connection?, snapshot?, Some((receiver, clock)))
        } else {
            write_frame(
                &mut stream,
                &LogicalMessage::ClientHello(Box::new(hello)),
                DEFAULT_MAX_FRAME_BYTES,
            )
            .await?;
            let reader = async {
                assert!(matches!(
                    read_frame(&mut stream, DEFAULT_MAX_FRAME_BYTES).await?,
                    LogicalMessage::ServerHello(_)
                ));
                let LogicalMessage::Snapshot(snapshot) =
                    read_frame(&mut stream, DEFAULT_MAX_FRAME_BYTES).await?
                else {
                    return Err::<_, Box<dyn Error>>("direct reconnect snapshot missing".into());
                };
                Ok::<_, Box<dyn Error>>(snapshot)
            };
            let (connection, snapshot) =
                tokio::join!(ClientSession::handshake(server, &mut backend), reader);
            (connection?, snapshot?, None)
        };
        let mut reducer = ClientReducer::new(snapshot.capabilities.limits);
        reducer.apply_snapshot(&snapshot)?;
        let recovered_envelope = reducer
            .current_of_kind(ProductKind::SiteImpact)
            .into_iter()
            .find(|p| p.payload_schema_version == eew_products::motion_envelope::SCHEMA)
            .ok_or("envelope reconnect")?;
        assert_eq!(recovered_envelope, &envelope_products[0]);
        let recovered_policy = reducer
            .current_of_kind(ProductKind::ExperimentalDecision)
            .into_iter()
            .find(|p| p.payload_schema_version == eew_backend::site::policy::PREVIEW_SCHEMA)
            .ok_or("policy reconnect")?;
        assert_eq!(recovered_policy, &policy_product);
        let recovered = reducer.current_of_kind(ProductKind::GroundMotionGrid);
        assert_eq!(recovered.len(), 2);
        for envelope in recovered {
            let frame: DirectMotionNowcast = serde_json::from_value(envelope.payload.clone())?;
            frame.validate()?;
        }
        if let Some((mut receiver, clock)) = authentication {
            use eew_core::Clock;
            use eew_protocol::signed::{
                ReceiveClock, SignedMessage, VerifiedMessage, signed_frame_limit,
            };
            // Archive advancement releases intervening scientific products, too.
            // The peer receives one-second intervals through expiry.
            for second in 50_u64..=70 {
                let Some(delta) = backend.advance_to(second * 1_000_000_000 + 1)? else {
                    continue;
                };
                let reader = async {
                    let signed: SignedMessage =
                        read_frame(&mut stream, signed_frame_limit(frame_limit)?).await?;
                    let at = clock.now()?;
                    let VerifiedMessage::New(message) = receiver.verify(
                        &signed,
                        ReceiveClock {
                            utc: ProtocolTimestamp::from_utc(at.utc.utc()),
                            monotonic: at.monotonic,
                        },
                    )?
                    else {
                        return Err::<_, Box<dyn Error>>("new signed delta".into());
                    };
                    let LogicalMessage::Delta(delta) = *message else {
                        return Err("signed delta type".into());
                    };
                    Ok::<_, Box<dyn Error>>(delta)
                };
                let ((), received) = tokio::try_join!(
                    async {
                        connection
                            .send_delta(&mut backend, &delta)
                            .await
                            .map_err(Box::<dyn Error>::from)
                    },
                    reader
                )?;
                reducer.apply_delta(received.as_ref())?;
            }
            let product = reducer
                .current_of_kind(ProductKind::ExperimentalDecision)
                .into_iter()
                .find(|p| p.payload_schema_version == eew_backend::site::policy::PREVIEW_SCHEMA)
                .ok_or("signed expired policy")?;
            let preview: eew_backend::site::policy::PolicyPreview =
                serde_json::from_value(product.payload.clone())?;
            preview.recorded_owner()?;
            assert!(
                preview
                    .history
                    .iter()
                    .any(|r| r.action == eew_core::DecisionAction::Expire)
            );
            assert!(!preview.warning_capability && !preview.protective_action_capability);
        }
        drop(connection);
    }
    let epoch = seek_to(&mut backend, &epoch, 8_000_000_000)?;
    let epoch = seek_to(&mut backend, &epoch, 49_000_000_000)?;
    let repeated = backend
        .store()
        .products()
        .into_iter()
        .filter(|p| p.payload_schema_version == SCHEMA)
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(products, repeated);
    let repeated_envelopes = backend
        .store()
        .products()
        .into_iter()
        .filter(|p| p.payload_schema_version == eew_products::motion_envelope::SCHEMA)
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(repeated_envelopes.len(), envelope_products.len());
    for (original, repeated) in envelope_products.iter().zip(&repeated_envelopes) {
        let current: eew_products::motion_envelope::NominalMotionEnvelope =
            serde_json::from_value(repeated.payload.clone())?;
        current.validate()?;
        let reference = backend
            .store()
            .get(&id(&current.reference_product_id)?)
            .ok_or("rewound nominal reference")?;
        let digest = hex(&Sha256::digest(serde_json::to_vec(&reference.payload)?));
        assert_eq!(current.reference_revision, reference.revision.get());
        assert_eq!(current.reference_payload_sha256, digest);
        assert_eq!(repeated.lineage.len(), 1);
        assert_eq!(repeated.lineage[0].kind, eew_protocol::LineageKind::Product);
        assert_eq!(repeated.lineage[0].id, reference.product_id);
        assert_eq!(repeated.lineage[0].sha256, Some(Sha256Hex::parse(&digest)?));
        // Rewind starts at T+8, so it stages fewer nominal-reference revisions.
        // Compare every other body/header field and independently bind the new
        // revision to its actual current reference; native parents match above.
        let mut rebound = original.clone();
        rebound.revision = repeated.revision;
        for key in ["revision", "reference_revision", "reference_payload_sha256"] {
            rebound.payload[key] = repeated.payload[key].clone();
        }
        rebound.lineage.clone_from(&repeated.lineage);
        assert_eq!(&rebound, repeated);
    }

    let repeated_policy = backend
        .store()
        .products()
        .into_iter()
        .find(|p| p.payload_schema_version == eew_backend::site::policy::PREVIEW_SCHEMA)
        .ok_or("repeated policy")?;
    let repeated_preview: eew_backend::site::policy::PolicyPreview =
        serde_json::from_value(repeated_policy.payload.clone())?;
    assert_eq!(
        preview
            .rows
            .iter()
            .map(|r| (&r.evaluation.score, r.desired_level))
            .collect::<Vec<_>>(),
        repeated_preview
            .rows
            .iter()
            .map(|r| (&r.evaluation.score, r.desired_level))
            .collect::<Vec<_>>()
    );
    assert_ne!(
        preview.product_id, repeated_preview.product_id,
        "rewind has a distinct explicit replay namespace"
    );
    let epoch = seek_to(&mut backend, &epoch, 70_000_000_000)?;
    backend.advance_to(70_000_000_001)?;
    let expired_policy = backend
        .store()
        .products()
        .into_iter()
        .find(|p| p.payload_schema_version == eew_backend::site::policy::PREVIEW_SCHEMA)
        .ok_or("expired policy")?;
    let expired_preview: eew_backend::site::policy::PolicyPreview =
        serde_json::from_value(expired_policy.payload.clone())?;
    assert!(
        expired_preview
            .recorded_owner()?
            .ok_or("expired owner")?
            .records()
            .all(|r| r.state.is_terminal())
    );

    for envelope in backend
        .store()
        .products()
        .into_iter()
        .filter(|p| p.payload_schema_version == SCHEMA && p.lifecycle.is_current())
    {
        let frame: DirectMotionNowcast = serde_json::from_value(envelope.payload.clone())?;
        assert!(
            frame.cells.iter().all(|c| c.value_si.is_none()),
            "data-age deadline clears motion before raw lease expiry"
        );
    }
    seek_to(&mut backend, &epoch, 120_000_000_000)?;
    assert!(
        backend
            .store()
            .products()
            .into_iter()
            .filter(|p| p.payload_schema_version == SCHEMA)
            .all(|p| p.lifecycle == eew_protocol::Lifecycle::Expired)
    );
    Ok(())
}

#[test]
fn invalid_motion_mode_capacity_or_work_keeps_the_previous_session() -> Result<(), Box<dyn Error>> {
    let scratch = Scratch::new("station-motion-refusal")?;
    let path = write_system_source_session(&scratch, true)?;
    let mut descriptor: HistoricalSession = serde_json::from_slice(&fs::read(&path)?)?;
    descriptor.system_source_development = None;
    descriptor.station_motion_development =
        Some(eew_backend::station_motion::HistoricalMotionConfig::default());
    fs::write(&path, serde_json::to_vec_pretty(&descriptor)?)?;
    let mut backend = service()?;
    open(&mut backend, &path)?;
    let before = backend.snapshot();
    for failure in 0..5 {
        let mut invalid = descriptor.clone();
        match failure {
            0 => invalid.schema_version = eew_backend::HISTORICAL_SESSION_SCHEMA_V5.to_owned(),
            1 => invalid.station_processing = None,
            2 => {
                invalid
                    .station_motion_development
                    .as_mut()
                    .ok_or("motion")?
                    .maximum_groups = 0
            }
            3 => {
                invalid
                    .station_motion_development
                    .as_mut()
                    .ok_or("motion")?
                    .maximum_groups = 1
            }
            _ => {
                invalid
                    .station_motion_development
                    .as_mut()
                    .ok_or("motion")?
                    .maximum_products = 1
            }
        }
        fs::write(&path, serde_json::to_vec_pretty(&invalid)?)?;
        let epoch = backend.snapshot().stream_epoch.as_str().to_owned();
        let outcome = backend.handle(&command_in(
            &epoch,
            &format!("motion-refuse.{failure}"),
            CommandType::OpenVerifiedReplay,
            CommandArguments {
                descriptor_path: Some(path.display().to_string()),
                ..Default::default()
            },
        )?)?;
        assert_ne!(outcome.result.status, CommandStatus::Completed);
        let after = backend.snapshot();
        assert_eq!(before.stream_epoch, after.stream_epoch);
        assert_eq!(before.products, after.products);
    }
    Ok(())
}

#[tokio::test]
async fn station_mmi_consumes_exact_motion_revisions_without_sources_and_recovers_over_frames()
-> Result<(), Box<dyn Error>> {
    use eew_backend::{
        ClientSession, DEFAULT_MAX_FRAME_BYTES, client_hello, read_frame, write_frame,
    };
    use eew_products::station_intensity::{STATION_MMI_SCHEMA, StationMmiObservation};
    use eew_protocol::{ClientReducer, LogicalMessage};
    use sha2::{Digest, Sha256};
    let scratch = Scratch::new("station-mmi")?;
    let path = write_system_source_session(&scratch, false)?;
    let mut descriptor: HistoricalSession = serde_json::from_slice(&fs::read(&path)?)?;
    descriptor.system_source_development = None;
    descriptor.source_development = None;
    // Keep the authored replay clock running past the final data window so
    // the actual renewable leases can elapse; a paused 60-second replay cannot
    // expire an observation whose recorded deadline is later than 60 seconds.
    descriptor.end_exclusive_unix_nanos = ORIGIN_NANOS + 120_000_000_000;
    descriptor.station_motion_development =
        Some(eew_backend::station_motion::HistoricalMotionConfig {
            mmi_development: true,
            ..eew_backend::station_motion::HistoricalMotionConfig::default()
        });
    fs::write(&path, serde_json::to_vec_pretty(&descriptor)?)?;
    let mut backend = service()?;
    assert!(
        !backend
            .capabilities()
            .product_schema_versions
            .iter()
            .any(|schema| schema == STATION_MMI_SCHEMA)
    );
    let epoch = open(&mut backend, &path)?;
    assert!(
        backend
            .capabilities()
            .product_schema_versions
            .iter()
            .any(|schema| schema == STATION_MMI_SCHEMA)
    );
    let epoch = seek_to(&mut backend, &epoch, 49_000_000_000)?;
    assert_eq!(products_of_kind(&backend, ProductKind::SourceRevision), 0);
    let products = backend
        .store()
        .products()
        .into_iter()
        .filter(|p| p.product_kind == ProductKind::StationGroundMotion)
        .cloned()
        .collect::<Vec<_>>();
    let children = products
        .iter()
        .filter(|p| p.payload_schema_version == STATION_MMI_SCHEMA)
        .collect::<Vec<_>>();
    assert_eq!(children.len(), 6);
    let mut available = [false, false];
    for child in &children {
        let value: StationMmiObservation = serde_json::from_value(child.payload.clone())?;
        value.validate()?;
        assert_eq!(child.producer.component, "eew-backend/station-intensity");
        assert_eq!(value.observation_id, child.product_id.as_str());
        let parent = products
            .iter()
            .find(|parent| parent.product_id.as_str() == value.input_motion.observation_id)
            .ok_or("missing parent motion")?;
        assert_eq!(value.input_motion_revision, parent.revision.get());
        assert_eq!(child.expiry_utc, parent.expiry_utc);
        assert_eq!(child.created_utc, parent.created_utc);
        assert_eq!(
            value.input_motion_payload_sha256,
            format!("{:x}", Sha256::digest(serde_json::to_vec(&parent.payload)?))
        );
        assert_eq!(
            serde_json::from_value::<eew_products::ground_motion_v2::StationMotionObservation>(
                parent.payload.clone()
            )?,
            value.input_motion
        );
        assert_eq!(value.pga.total_sigma_mmi, None);
        assert_eq!(value.pgv.total_sigma_mmi, None);
        available[0] |= value.pga.estimate.is_some();
        available[1] |= value.pgv.estimate.is_some();
    }
    assert!(available.iter().all(|available| *available));
    for id in ["mmi.first", "mmi.reconnected"] {
        let (server, mut stream) = tokio::io::duplex(1 << 20);
        let hello = client_hello(
            id,
            products[0].producer.build.clone(),
            ProtocolTimestamp::parse("2026-10-10T00:00:00Z")?,
            1 << 20,
        )?;
        write_frame(
            &mut stream,
            &LogicalMessage::ClientHello(Box::new(hello)),
            DEFAULT_MAX_FRAME_BYTES,
        )
        .await?;
        let connection = ClientSession::handshake(server, &mut backend).await?;
        assert!(matches!(
            read_frame(&mut stream, DEFAULT_MAX_FRAME_BYTES).await?,
            LogicalMessage::ServerHello(_)
        ));
        let LogicalMessage::Snapshot(snapshot) =
            read_frame(&mut stream, DEFAULT_MAX_FRAME_BYTES).await?
        else {
            return Err("MMI snapshot missing".into());
        };
        let mut reducer = ClientReducer::new(snapshot.capabilities.limits);
        reducer.apply_snapshot(&snapshot)?;
        let received = reducer.current_of_kind(ProductKind::StationGroundMotion);
        assert_eq!(received.len(), products.len());
        for (actual, original) in received.iter().zip(&products) {
            let wire: eew_protocol::ProductEnvelope =
                serde_json::from_slice(&serde_json::to_vec(original)?)?;
            assert_eq!(*actual, &wire);
            if actual.payload_schema_version == STATION_MMI_SCHEMA {
                serde_json::from_value::<StationMmiObservation>(actual.payload.clone())?
                    .validate()?;
            }
        }
        drop(connection);
    }
    let epoch = seek_to(&mut backend, &epoch, 8_000_000_000)?;
    let epoch = seek_to(&mut backend, &epoch, 49_000_000_000)?;
    let repeated = backend
        .store()
        .products()
        .into_iter()
        .filter(|p| p.product_kind == ProductKind::StationGroundMotion)
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(products, repeated);
    let before = backend.snapshot();
    descriptor
        .station_motion_development
        .as_mut()
        .ok_or("motion")?
        .maximum_products = 1;
    fs::write(&path, serde_json::to_vec_pretty(&descriptor)?)?;
    assert!(open(&mut backend, &path).is_err());
    let mut after = backend.snapshot();
    // Snapshot message IDs are freshly allocated transport identities, not
    // session state. All retained state must still match after refusal.
    after.message_id = before.message_id.clone();
    assert!(
        after == before,
        "refused MMI preparation changed retained snapshot state"
    );
    seek_to(&mut backend, &epoch, 120_000_000_000)?;
    let remaining = backend
        .store()
        .products()
        .iter()
        .filter(|p| p.product_kind == ProductKind::StationGroundMotion && p.lifecycle.is_current())
        .map(|p| {
            (
                p.product_id.as_str().to_owned(),
                p.revision.get(),
                p.expiry_utc.map(|time| time.unix_nanos()),
            )
        })
        .collect::<Vec<_>>();
    assert!(
        remaining.is_empty(),
        "unexpired products: {remaining:?}; replay clock {:?}",
        backend.snapshot().clock
    );
    Ok(())
}

#[test]
fn indeterminate_system_onsets_need_an_explicit_preserved_p_assumption()
-> Result<(), Box<dyn Error>> {
    let scratch = Scratch::new("system-source-indeterminate")?;
    let path = write_system_source_session(&scratch, true)?;
    let mut backend = service()?;
    let epoch = open(&mut backend, &path)?;
    seek_to_end(&mut backend, &epoch)?;
    let products = backend.store().products();
    let hypotheses: Vec<_> = products
        .iter()
        .filter(|p| p.product_kind == ProductKind::EventHypothesis)
        .collect();
    assert!(!hypotheses.is_empty());
    for hypothesis in hypotheses {
        for input in hypothesis.payload["input_provenance"]
            .as_array()
            .ok_or("missing provenance")?
        {
            assert_eq!(input["original_phase_assessment"], "indeterminate");
            assert_eq!(input["phase_used"], "P");
            assert_eq!(input["phase_assumed"], true);
            assert_eq!(input["original_pick"]["family"], "indeterminate");
        }
    }
    let mut descriptor: HistoricalSession = serde_json::from_slice(&fs::read(&path)?)?;
    descriptor
        .system_source_development
        .as_mut()
        .ok_or("missing config")?
        .indeterminate_phase = eew_backend::source::IndeterminatePhasePolicy::Exclude;
    fs::write(&path, serde_json::to_vec_pretty(&descriptor)?)?;
    let mut excluded = service()?;
    let epoch = open(&mut excluded, &path)?;
    seek_to_end(&mut excluded, &epoch)?;
    assert_eq!(products_of_kind(&excluded, ProductKind::EventHypothesis), 0);
    let summary = &excluded
        .store()
        .products()
        .into_iter()
        .find(|p| p.product_kind == ProductKind::HistoricalSession)
        .ok_or("missing session")?
        .payload;
    assert!(
        summary["system_source_development"]["system_onsets"]["indeterminate_excluded"]
            .as_u64()
            .ok_or("missing excluded count")?
            >= 4
    );
    Ok(())
}

#[test]
fn descriptor_and_file_permutations_do_not_change_the_scientific_run() -> Result<(), Box<dyn Error>>
{
    let scratch = Scratch::new("eew-detection-publication-permutation")?;
    let forward = write_session(&scratch, true)?;
    let reversed = scratch.directory.join("session-reversed.json");
    permute_descriptor(&forward, &reversed)?;

    let mut first = service()?;
    let first_epoch = open(&mut first, &forward)?;
    let mut second = service()?;
    let second_epoch = open(&mut second, &reversed)?;
    assert_eq!(first.detection_summary(), second.detection_summary());

    seek_to_end(&mut first, &first_epoch)?;
    seek_to_end(&mut second, &second_epoch)?;
    assert_eq!(scientific_products(&first)?, scientific_products(&second)?);
    Ok(())
}

#[test]
fn invalid_system_mode_or_exhausted_work_keeps_the_previous_session() -> Result<(), Box<dyn Error>>
{
    let scratch = Scratch::new("system-source-refusal")?;
    let path = write_system_source_session(&scratch, true)?;
    let mut backend = service()?;
    open(&mut backend, &path)?;
    let before = backend.snapshot();
    let valid: HistoricalSession = serde_json::from_slice(&fs::read(&path)?)?;
    for failure in 0..4 {
        let mut descriptor = valid.clone();
        match failure {
            0 => descriptor.schema_version = eew_backend::HISTORICAL_SESSION_SCHEMA_V5.to_owned(),
            1 => descriptor.station_processing = None,
            2 => {
                descriptor
                    .system_source_development
                    .as_mut()
                    .ok_or("missing config")?
                    .source
                    .availability_delay_nanos = 1
            }
            _ => {
                descriptor
                    .system_source_development
                    .as_mut()
                    .ok_or("missing config")?
                    .source
                    .maximum_total_evaluations = 1
            }
        }
        fs::write(&path, serde_json::to_vec_pretty(&descriptor)?)?;
        let epoch = backend.snapshot().stream_epoch.as_str().to_owned();
        let outcome = backend.handle(&command_in(
            &epoch,
            &format!("refuse.{failure}"),
            CommandType::OpenVerifiedReplay,
            CommandArguments {
                descriptor_path: Some(path.display().to_string()),
                ..Default::default()
            },
        )?)?;
        assert_ne!(outcome.result.status, CommandStatus::Completed);
        let after = backend.snapshot();
        assert_eq!(before.stream_epoch, after.stream_epoch);
        assert_eq!(before.products, after.products);
    }
    Ok(())
}

#[test]
fn a_declared_optional_stream_remains_raw_only_and_is_not_unregistered()
-> Result<(), Box<dyn Error>> {
    let scratch = Scratch::new("eew-detection-publication-optional")?;
    let base = write_session(&scratch, true)?;
    let mut descriptor: HistoricalSession = serde_json::from_slice(&fs::read(&base)?)?;

    let bytes = channel_object("BHZ", &traces()[0])?;
    let path = scratch.directory.join("BHZ.ms");
    fs::write(&path, &bytes)?;
    let canonical = format!("FDSN:{NETWORK}_{STATION}_{LOCATION}_B_H_Z");
    descriptor.channels.push(canonical.clone());
    descriptor.files.push(FileReference {
        metadata_source_url: None,
        kind: ReferenceKind::WaveformObject,
        path,
        sha256: hex(&Sha256::digest(&bytes)),
        canonical_source: Some(canonical),
    });
    let snapshot = admitted_metadata(metadata_document().as_bytes())?;
    descriptor
        .expected_stream_registry
        .as_mut()
        .ok_or("the fixture has no registry")?
        .streams
        .push(expected_stream(
            &snapshot,
            "BHZ",
            HistoricalComponentRole::Vertical,
            HistoricalStreamRequirement::Optional,
        )?);
    let optional = scratch.directory.join("session-optional.json");
    fs::write(&optional, serde_json::to_vec_pretty(&descriptor)?)?;

    let mut service = service()?;
    open(&mut service, &optional)?;
    let summary = service
        .detection_summary()
        .ok_or("the session opened without a scientific summary")?;
    assert!(summary.scientific_path_available);
    assert_eq!(summary.records_admitted, 120);
    assert_eq!(summary.records_normalized, 120);
    assert_eq!(summary.optional_streams, 1);
    assert_eq!(summary.optional_records_ignored, 30);
    assert_eq!(summary.unregistered_records, 0);
    Ok(())
}

#[test]
fn detections_are_not_released_before_the_records_that_created_them() -> Result<(), Box<dyn Error>>
{
    // The observation time is earlier than the complete record availability.
    // The payload retains that observation time, but the product cannot exist
    // until the coverage-decided frame has been processed.
    let scratch = Scratch::new("eew-detection-publication-schedule")?;
    let descriptor = write_session(&scratch, true)?;
    let mut service = service()?;
    let epoch = open(&mut service, &descriptor)?;

    let at_open = products_of_kind(&service, ProductKind::DetectionObservation);
    assert_eq!(
        at_open, 0,
        "a detection from second {QUIET_SECONDS} was published at position zero"
    );

    let epoch = seek_to(
        &mut service,
        &epoch,
        u64::try_from(QUIET_SECONDS)? * 1_000_000_000 + 500_000_000,
    )?;
    assert_eq!(
        products_of_kind(&service, ProductKind::DetectionObservation),
        0,
        "a detection was published before its complete record was available"
    );

    // Seek past the recordization boundary.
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
        detection.created_utc > detection.effective_utc,
        "product creation was relabeled as the earlier sample crossing"
    );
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
    assert!(!summary.scientific_path_available);
    assert!(summary.scientific_path_unavailable_reason.is_some());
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

#[test]
fn an_epoch_mismatch_is_published_as_a_barrier_not_as_no_detection() -> Result<(), Box<dyn Error>> {
    let scratch = Scratch::new("eew-detection-publication-epoch-barrier")?;
    let descriptor = write_session_with_epoch(&scratch, true, Some(&"09".repeat(32)))?;
    let mut service = service()?;
    open(&mut service, &descriptor)?;

    let summary = service
        .detection_summary()
        .ok_or("the session opened without a detection summary")?;
    assert!(
        summary.scientific_path_available,
        "the valid registry should run even though its records disagree"
    );
    assert_eq!(summary.frames_available, 0);
    assert_eq!(summary.candidates, 0);
    assert!(
        summary
            .barrier_reasons
            .iter()
            .any(|reason| reason.reason == "metadata_epoch_changed" && reason.count > 0)
    );
    assert!(
        products_of_kind(&service, ProductKind::HistoricalSession) > 0,
        "the mismatch incorrectly refused raw playback"
    );
    Ok(())
}

#[test]
fn a_role_that_disagrees_with_exact_metadata_keeps_raw_playback_and_disables_science()
-> Result<(), Box<dyn Error>> {
    let scratch = Scratch::new("eew-detection-publication-role-mismatch")?;
    let valid = write_session(&scratch, true)?;
    let mismatched = scratch.directory.join("session-role-mismatch.json");
    let mut descriptor: HistoricalSession = serde_json::from_slice(&fs::read(&valid)?)?;
    let streams = &mut descriptor
        .expected_stream_registry
        .as_mut()
        .ok_or("the fixture has no declared stream registry")?
        .streams;
    for stream in streams {
        stream.component_role = match stream.channel.as_str() {
            "HHZ" => HistoricalComponentRole::EastHorizontal,
            "HHE" => HistoricalComponentRole::Vertical,
            _ => stream.component_role,
        };
    }
    fs::write(&mismatched, serde_json::to_vec_pretty(&descriptor)?)?;

    let mut service = service()?;
    open(&mut service, &mismatched)?;
    let summary = service
        .detection_summary()
        .ok_or("the session opened without a scientific summary")?;
    assert!(!summary.scientific_path_available);
    assert!(
        summary
            .scientific_path_unavailable_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("exact metadata epoch"))
    );
    assert_eq!(summary.candidates, 0);
    assert!(
        products_of_kind(&service, ProductKind::HistoricalSession) > 0,
        "the false role declaration incorrectly refused raw playback"
    );
    Ok(())
}

#[test]
fn an_invalid_registry_keeps_raw_playback_and_disables_science() -> Result<(), Box<dyn Error>> {
    let scratch = Scratch::new("eew-detection-publication-invalid-registry")?;
    let valid = write_session(&scratch, true)?;
    let invalid = scratch.directory.join("session-invalid-registry.json");
    let mut descriptor: HistoricalSession = serde_json::from_slice(&fs::read(&valid)?)?;
    descriptor
        .expected_stream_registry
        .as_mut()
        .and_then(|registry| registry.streams.first_mut())
        .ok_or("the fixture has no declared stream")?
        .component_group = "XF.WRONG.00.HH".to_owned();
    fs::write(&invalid, serde_json::to_vec_pretty(&descriptor)?)?;

    let mut service = service()?;
    open(&mut service, &invalid)?;
    let summary = service
        .detection_summary()
        .ok_or("the session opened without a scientific summary")?;
    assert!(!summary.scientific_path_available);
    assert!(
        summary
            .scientific_path_unavailable_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("component group"))
    );
    assert_eq!(summary.candidates, 0);
    assert!(
        products_of_kind(&service, ProductKind::HistoricalSession) > 0,
        "the invalid scientific registry incorrectly refused raw playback"
    );
    Ok(())
}

#[test]
fn system_and_external_source_tracks_coexist_without_shared_ids() -> Result<(), Box<dyn Error>> {
    let scratch = Scratch::new("system-and-external-sources")?;
    let path = write_system_source_session(&scratch, false)?;
    let mut descriptor: HistoricalSession = serde_json::from_slice(&fs::read(&path)?)?;
    let mut config = descriptor
        .system_source_development
        .as_ref()
        .ok_or("missing system configuration")?
        .source
        .clone();
    config.availability_delay_nanos = 30_000_000_000;
    config.observation_window_nanos = 60_000_000_000;
    let mut phases = String::from("700002 eq l 2017/1/10,00:00:10.000 0 0 50 1 l 1\n");
    for (i, (lat, lon)) in [
        (34.2, -118.0),
        (33.8, -118.0),
        (34.0, -118.24),
        (34.0, -117.76),
        (34.14, -118.169),
        (33.86, -117.831),
    ]
    .into_iter()
    .enumerate()
    {
        let offset = config.fitting.model.travel_time_s(
            eew_products::arrival::Phase::P,
            &eew_products::geometry::GeoPoint::new(34.0, -118.0, 10.0)?,
            &eew_products::geometry::GeoPoint::new(lat, lon, -0.099)?,
        );
        phases.push_str(&format!(
            "{NETWORK} SYS{i} HHZ 00 0 0 0 P c. i 0.8 3 {offset:.9}\n"
        ));
    }
    let phase_path = scratch.directory.join("external.phase");
    fs::write(&phase_path, &phases)?;
    descriptor.files.push(FileReference {
        metadata_source_url: None,
        kind: ReferenceKind::ExternalStpPhases,
        path: phase_path,
        sha256: hex(&Sha256::digest(phases.as_bytes())),
        canonical_source: None,
    });
    descriptor.source_development = Some(config);
    fs::write(&path, serde_json::to_vec_pretty(&descriptor)?)?;
    let mut backend = service()?;
    let epoch = open(&mut backend, &path)?;
    seek_to(&mut backend, &epoch, 49_000_000_000)?;
    let products = backend.store().products();
    let hypotheses: Vec<_> = products
        .iter()
        .filter(|p| {
            p.product_kind == ProductKind::EventHypothesis
                && p.lifecycle == eew_protocol::Lifecycle::Active
        })
        .collect();
    assert_eq!(hypotheses.len(), 2);
    assert_ne!(hypotheses[0].product_id, hypotheses[1].product_id);
    assert_ne!(
        hypotheses[0].payload["observation_basis"],
        hypotheses[1].payload["observation_basis"]
    );
    assert_ne!(
        hypotheses[0].producer.component,
        hypotheses[1].producer.component
    );
    assert_eq!(
        products
            .iter()
            .filter(|p| p.product_kind == ProductKind::SourceRevision
                && p.lifecycle == eew_protocol::Lifecycle::Active)
            .count(),
        2
    );
    assert_eq!(
        products
            .iter()
            .filter(|p| p.product_kind == ProductKind::ArrivalField
                && p.lifecycle == eew_protocol::Lifecycle::Active)
            .count(),
        4
    );
    Ok(())
}

#[test]
fn local_magnitude_revision_limit_refuses_prefix_with_complete_cause_counts()
-> Result<(), Box<dyn Error>> {
    const MAXIMUM_UPDATES: u64 = 8;
    let scratch = Scratch::new("local-magnitude-revision-limit")?;
    let path = write_system_source_session(&scratch, true)?;
    let mut descriptor: HistoricalSession = serde_json::from_slice(&fs::read(&path)?)?;
    descriptor.end_exclusive_unix_nanos = ORIGIN_NANOS + 120_000_000_000;
    descriptor.station_motion_development =
        Some(eew_backend::station_motion::HistoricalMotionConfig {
            local_magnitude_development: true,
            ..Default::default()
        });
    descriptor
        .system_source_development
        .as_mut()
        .ok_or("source config")?
        .source
        .maximum_updates = usize::try_from(MAXIMUM_UPDATES)?;
    fs::write(&path, serde_json::to_vec_pretty(&descriptor)?)?;
    let mut verified = eew_backend::historical::verify_file_path(&path)?;
    let archive = eew_backend::read_session(&mut verified)?;
    let producer = service()?.producer().clone();
    let detection = eew_backend::detection::run(
        &producer,
        ProtocolTimestamp::from_utc(verified.span()?.0),
        verified.descriptor(),
        &archive,
    )?;
    let refusal =
        eew_backend::source::run_system(&producer, verified.descriptor(), &archive, &detection)
            .err()
            .ok_or("revision limit must return an error, with no source-run prefix")?
            .to_string();
    assert!(
        refusal.contains("magnitude revision capacity exceeded; no prefix adopted;"),
        "{refusal}"
    );
    let fields: std::collections::BTreeMap<_, _> = refusal
        .split(';')
        .filter_map(|field| field.trim().split_once('='))
        .collect();
    let count = |name| -> Result<u64, Box<dyn Error>> {
        Ok(fields.get(name).ok_or("missing refusal count")?.parse()?)
    };
    assert!(count("at_ns")? > 0);
    assert_eq!(count("maximum_updates")?, MAXIMUM_UPDATES);
    assert_eq!(count("attempted_revisions")?, MAXIMUM_UPDATES + 1);
    assert_eq!(
        count("estimate_changes")?
            + count("station_result_changes")?
            + count("other_observation_changes")?,
        MAXIMUM_UPDATES + 1,
        "the refused attempt must be counted exactly once"
    );
    Ok(())
}

#[test]
fn provisional_local_magnitude_consumes_actual_waveforms_and_revises_source_without_renewing_lease()
-> Result<(), Box<dyn Error>> {
    use eew_products::local_magnitude::{
        LOCAL_MAGNITUDE_SCALE, SOURCE_MAGNITUDE_SCHEMA, SourceMagnitudeObservation,
    };
    let scratch = Scratch::new("local-magnitude-waveform")?;
    let path = write_system_source_session(&scratch, true)?;
    let mut descriptor: HistoricalSession = serde_json::from_slice(&fs::read(&path)?)?;
    descriptor.end_exclusive_unix_nanos = ORIGIN_NANOS + 120_000_000_000;
    descriptor.station_motion_development =
        Some(eew_backend::station_motion::HistoricalMotionConfig {
            local_magnitude_development: true,
            ..Default::default()
        });
    descriptor
        .system_source_development
        .as_mut()
        .ok_or("source config")?
        .source
        .maximum_updates = 1024;
    fs::write(&path, serde_json::to_vec_pretty(&descriptor)?)?;
    let mut backend = service()?;
    let epoch = open(&mut backend, &path)?;
    let middle_epoch = seek_to(&mut backend, &epoch, 26_000_000_000)?;
    let before: Vec<_> = backend
        .store()
        .products()
        .into_iter()
        .filter(|p| p.payload_schema_version == eew_products::source_v2::SourceRevisionV2::SCHEMA)
        .cloned()
        .collect();
    let _epoch = seek_to(&mut backend, &middle_epoch, 27_000_000_000)?;
    let products = backend.store().products();
    let magnitudes: Vec<_> = products
        .iter()
        .filter(|p| p.payload_schema_version == SOURCE_MAGNITUDE_SCHEMA)
        .collect();
    assert!(
        !magnitudes.is_empty(),
        "actual source must emit its magnitude availability"
    );
    let mut available = 0;
    let mut fixed_leases = 0;
    for old in &before {
        if let Some(new) = products.iter().find(|p| {
            p.product_id == old.product_id && p.payload_schema_version == old.payload_schema_version
        }) && new.revision > old.revision
            && new.payload["input_observation_ids"] == old.payload["input_observation_ids"]
            && new.payload["geometry"] == old.payload["geometry"]
            && new.payload["origin_time"] == old.payload["origin_time"]
        {
            assert_eq!(
                new.expiry_utc, old.expiry_utc,
                "waveform magnitude must not renew the source lease"
            );
            fixed_leases += 1;
        }
    }
    assert!(
        fixed_leases > 0,
        "an actual waveform-driven source revision must be observed"
    );

    for product in magnitudes {
        let value: SourceMagnitudeObservation = serde_json::from_value(product.payload.clone())?;
        value.validate()?;
        assert_eq!(
            value.source_revision,
            u32::try_from(product.revision.get())?
        );
        assert_eq!(value.total_sigma, None);
        if value.estimate.value().is_some() {
            available += 1;
            assert_eq!(value.estimate.scale(), Some(LOCAL_MAGNITUDE_SCALE));
            assert!(
                value
                    .stations
                    .iter()
                    .filter(|s| s.station_ml.is_some())
                    .count()
                    >= 2
            );
            assert!(value.stations.iter().all(|s| {
                s.inputs
                    .iter()
                    .all(|i| i.available_at_unix_nanos <= value.available_at_unix_nanos)
            }));
        }
        let parent = products
            .iter()
            .find(|p| p.product_id.as_str() == value.source_product_id)
            .ok_or("source parent")?;
        let source: eew_products::source_v2::SourceRevisionV2 =
            serde_json::from_value(parent.payload.clone())?;
        assert_eq!(source.magnitude, value.estimate);
        assert_eq!(parent.expiry_utc, product.expiry_utc);
        let parent_hash = Sha256Hex::parse(&format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&parent.payload)?)
        ))?;
        assert!(
            product
                .lineage
                .iter()
                .any(|reference| reference.sha256.as_ref() == Some(&parent_hash)),
            "child must pin its actual source payload"
        );
    }
    assert!(
        available > 0,
        "waveform-derived provisional ML must exist in the authored source case"
    );
    let selected: Vec<_> = products
        .iter()
        .filter(|p| p.payload_schema_version == SOURCE_MAGNITUDE_SCHEMA)
        .map(|p| (*p).clone())
        .collect();
    if let Ok(path) = std::env::var("EEW_LOCAL_MAGNITUDE_CLIENT_INPUT") {
        fs::write(path, serde_json::to_vec(&selected)?)?;
    }
    let mut repeated = service()?;
    let epoch = open(&mut repeated, &path)?;
    let final_epoch = seek_to(&mut repeated, &epoch, 27_000_000_000)?;
    let repeated_values: Vec<_> = repeated
        .store()
        .products()
        .into_iter()
        .filter(|p| p.payload_schema_version == SOURCE_MAGNITUDE_SCHEMA)
        .cloned()
        .collect();
    assert_eq!(
        serde_json::to_value(selected)?,
        serde_json::to_value(repeated_values)?,
        "actual source magnitude replay must be deterministic"
    );
    let _end_epoch = seek_to(
        &mut repeated,
        &final_epoch,
        u64::try_from(descriptor.end_exclusive_unix_nanos - descriptor.start_unix_nanos)?,
    )?;
    let terminal: Vec<_> = repeated
        .store()
        .products()
        .into_iter()
        .filter(|p| p.payload_schema_version == SOURCE_MAGNITUDE_SCHEMA)
        .collect();
    assert!(!terminal.is_empty());
    for product in terminal {
        product.validate()?;
        assert!(matches!(
            product.lifecycle,
            eew_protocol::Lifecycle::Expired | eew_protocol::Lifecycle::Cancelled
        ));
        assert!(product.status_reason.is_some());
    }
    Ok(())
}
