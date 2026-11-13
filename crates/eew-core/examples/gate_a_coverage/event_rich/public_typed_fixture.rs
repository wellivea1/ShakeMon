//! Project-authored composed fixture for ADR-0077's typed reference boundary.
//!
//! The generator runs the existing EXP-0013 Rust production exporter over
//! project-authored miniSEED and StationXML, then emits the production-admitted
//! integer samples as a separately hashed boundary for the locked Python
//! reference. It is test evidence only and authorizes no private access or
//! scientific claim.

use std::{
    collections::BTreeMap,
    error::Error,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

use eew_core::ArchiveRecordWalker;
use eew_ingest::{MiniSeedLimits, MiniSeedSamples, admit_miniseed};
use miniseed_rs::{ByteOrder, EncodingFormat, MseedRecord, NanoTime, Samples, encode};
use serde::Serialize;

use super::{
    CONFIGURATION_SCHEMA, ConfiguredClaimLimits, ConfiguredCorpus, ConfiguredInterval,
    ConfiguredRole, ConfiguredRun, ConfiguredStation, ConfiguredStream, ConfiguredWaveformObject,
    EDGE_RULE, EVIDENCE_CLASS, EventRichConfiguration, RECEIPT_SCHEMA, RESULT_SCHEMA,
    RUNNER_IDENTITY, SCEDC_BUCKET, SCEDC_HOST, SCEDC_REGION, SOURCE_TERMS_ID, STORAGE_NAMESPACE,
    find_repository_root, native_passband, parse_fdsn, sha256_hex, waveform_fdsn,
};

const MANIFEST_SCHEMA: &str = "eew.adr0077-typed-reference-manifest/1";
const ADMITTED_SCHEMA: &str = "eew.adr0077-admitted-digital-samples/1";
const GENERATOR_IDENTITY: &str = "eew-core/adr0077-composed-typed-reference-fixture/1";
const ADMITTED_HASH_DOMAIN: &[u8] = b"eew-adr0077-admitted-digital-samples-v1\0";
const MAX_BUNDLE_BYTES: usize = 16 * 1_048_576;
const NATIVE_RATE_HZ: u32 = 100;

#[derive(Clone, Copy)]
enum WaveformProfile {
    Steim2Big,
    Int16Big,
    MiniSeed3Int32,
}

#[derive(Clone, Debug, Serialize)]
struct BundleFile {
    relative_path: String,
    kind: &'static str,
    bytes: usize,
    sha256: String,
}

struct GeneratedFile {
    manifest: BundleFile,
    bytes: Vec<u8>,
}

#[derive(Debug, Serialize)]
struct FixtureClaimLimits {
    provider_data: bool,
    private_data: bool,
    natural_waveform_suitability: bool,
    universal_miniseed_equivalence: bool,
    response_removal: bool,
    detector_or_picker_selection: bool,
    captured_or_modeled_latency: bool,
    warning_capability: bool,
    operational_qualification: bool,
}

#[derive(Debug, Serialize)]
struct BundleManifest {
    schema_version: &'static str,
    generator_identity: &'static str,
    evidence_class: &'static str,
    object_root: &'static str,
    configuration_file: &'static str,
    receipt_file: &'static str,
    plan_file: &'static str,
    production_file: &'static str,
    admitted_samples_file: &'static str,
    file_count: usize,
    files: Vec<BundleFile>,
    required_profiles: [&'static str; 2],
    claim_limits: FixtureClaimLimits,
}

#[derive(Debug, Serialize)]
struct AdmittedCore {
    schema_version: &'static str,
    generator_identity: &'static str,
    decoder_identity: &'static str,
    native_sample_rate_hz: u32,
    qualified_profiles: Vec<QualifiedProfile>,
    stationxml: Vec<StationXmlBinding>,
    records: Vec<AdmittedRecord>,
    provider_data: bool,
    private_data: bool,
}

#[derive(Debug, Serialize)]
struct AdmittedArtifact {
    #[serde(flatten)]
    core: AdmittedCore,
    deterministic_summary_sha256: String,
}

#[derive(Debug, Serialize)]
struct QualifiedProfile {
    profile_id: &'static str,
    format_version: &'static str,
    encoding: &'static str,
    byte_order: &'static str,
    record_length_bytes: usize,
    record_count: usize,
    maximum_samples_in_one_record: usize,
    multi_frame_record_present: bool,
    official_libmseed_public_case: &'static str,
    secondary_decoder_required: &'static str,
}

#[derive(Debug, Serialize)]
struct StationXmlBinding {
    station_id: String,
    fdsn: String,
    relative_path: String,
    sha256: String,
    expected_input_unit: &'static str,
    expected_output_unit: &'static str,
    expected_sensitivity_value: f64,
    expected_sensitivity_frequency_hz: f64,
}

#[derive(Debug, Serialize)]
struct AdmittedRecord {
    station_id: String,
    interval_id: String,
    fdsn: String,
    object_relative_path: String,
    object_sha256: String,
    archive_record_ordinal: u64,
    record_offset_bytes: usize,
    record_bytes: usize,
    record_sha256: String,
    profile_id: &'static str,
    format_version: eew_ingest::MiniSeedVersion,
    encoding: eew_ingest::MiniSeedEncoding,
    byte_order: eew_ingest::MiniSeedByteOrder,
    start_time_unix_nanos: i64,
    expected_next_sample_time_unix_nanos: i64,
    effective_sample_rate_hz: f64,
    timing_precision_basis: eew_ingest::TimingPrecisionBasis,
    timing_quantum_nanos: u64,
    samples: Vec<i32>,
}

struct SourceFixture {
    _directory: tempfile::TempDir,
    object_root: PathBuf,
    receipt_path: PathBuf,
    configuration_path: PathBuf,
    configuration_sha256: String,
    configuration: EventRichConfiguration,
    input_files: Vec<GeneratedFile>,
}

struct FixtureBundle {
    files: Vec<GeneratedFile>,
    manifest: Vec<u8>,
}

pub(super) fn export(arguments: impl Iterator<Item = String>) -> Result<(), Box<dyn Error>> {
    let fields = arguments.collect::<Vec<_>>();
    if fields.len() != 1 {
        return Err(
            "usage: event-rich-adr0077-public-fixture <new-absolute-output-directory>".into(),
        );
    }
    let output = PathBuf::from(&fields[0]);
    if !output.is_absolute() {
        return Err("ADR-0077 public fixture output must be absolute".into());
    }
    if output.exists() {
        return Err("ADR-0077 public fixture output must be new and no-clobber".into());
    }
    let parent = output
        .parent()
        .ok_or("ADR-0077 public fixture output has no parent")?
        .canonicalize()?;
    if find_repository_root(&parent).is_some() {
        return Err(
            "refusing to generate the ADR-0077 public fixture inside a Git worktree".into(),
        );
    }

    let bundle = build_fixture()?;
    let total_bytes = bundle
        .files
        .iter()
        .try_fold(bundle.manifest.len(), |total, file| {
            total.checked_add(file.bytes.len())
        })
        .ok_or("ADR-0077 fixture byte total overflow")?;
    if total_bytes > MAX_BUNDLE_BYTES {
        return Err(format!(
            "ADR-0077 fixture is {total_bytes} bytes; maximum is {MAX_BUNDLE_BYTES}"
        )
        .into());
    }

    fs::create_dir(&output)?;
    for file in &bundle.files {
        let destination = output.join(&file.manifest.relative_path);
        fs::create_dir_all(
            destination
                .parent()
                .ok_or("ADR-0077 fixture file has no parent")?,
        )?;
        write_new(&destination, &file.bytes)?;
    }
    write_new(&output.join("manifest.json"), &bundle.manifest)?;
    Ok(())
}

fn build_fixture() -> Result<FixtureBundle, Box<dyn Error>> {
    let source = build_source_fixture()?;
    let plan_arguments = vec![
        source.object_root.display().to_string(),
        source.receipt_path.display().to_string(),
        source.configuration_path.display().to_string(),
        source.configuration_sha256.clone(),
    ];
    let plan = native_passband::build_exp0013_public_fixture_plan(plan_arguments.into_iter())?;
    let plan_sha256 = sha256_hex(&plan);
    let plan_path = source._directory.path().join("plan.json");
    fs::write(&plan_path, &plan)?;
    let export_arguments = vec![
        source.object_root.display().to_string(),
        source.receipt_path.display().to_string(),
        source.configuration_path.display().to_string(),
        source.configuration_sha256.clone(),
        plan_path.display().to_string(),
        plan_sha256,
        native_passband::EXP0013_REGISTRATION_SHA256.to_owned(),
    ];
    let production =
        native_passband::build_exp0013_public_fixture_export(export_arguments.into_iter())?;
    let admitted = build_admitted_artifact(&source)?;

    let mut files = source.input_files;
    files.push(generated_file(
        "configuration.json",
        "event_rich_configuration",
        fs::read(&source.configuration_path)?,
    ));
    files.push(generated_file(
        "receipt.json",
        "project_authored_receipt",
        fs::read(&source.receipt_path)?,
    ));
    files.push(generated_file("plan.json", "value_free_plan", plan));
    files.push(generated_file(
        "production.json",
        "rust_production_artifact",
        production,
    ));
    files.push(generated_file(
        "admitted-samples.json",
        "rust_admitted_sample_boundary",
        admitted,
    ));
    files.sort_by(|left, right| {
        left.manifest
            .relative_path
            .cmp(&right.manifest.relative_path)
    });
    let manifests = files
        .iter()
        .map(|file| file.manifest.clone())
        .collect::<Vec<_>>();
    let manifest = encode_pretty(&BundleManifest {
        schema_version: MANIFEST_SCHEMA,
        generator_identity: GENERATOR_IDENTITY,
        evidence_class: "registered_project_authored_synthetic_fault_injection",
        object_root: "inputs",
        configuration_file: "configuration.json",
        receipt_file: "receipt.json",
        plan_file: "plan.json",
        production_file: "production.json",
        admitted_samples_file: "admitted-samples.json",
        file_count: manifests.len(),
        files: manifests,
        required_profiles: ["v2_steim2_big", "v2_int16_big"],
        claim_limits: FixtureClaimLimits {
            provider_data: false,
            private_data: false,
            natural_waveform_suitability: false,
            universal_miniseed_equivalence: false,
            response_removal: false,
            detector_or_picker_selection: false,
            captured_or_modeled_latency: false,
            warning_capability: false,
            operational_qualification: false,
        },
    })?;
    Ok(FixtureBundle { files, manifest })
}

fn build_source_fixture() -> Result<SourceFixture, Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let object_root = directory.path().join("objects");
    fs::create_dir(&object_root)?;
    let mut configuration = configuration();
    let intervals = configuration.intervals.clone();
    let mut receipt_objects = Vec::new();
    let mut input_files = Vec::new();

    for station in &mut configuration.stations {
        let input_unit = if station.station_id == "AAA" {
            "M/S**2"
        } else {
            "M/S"
        };
        let stationxml = stationxml(station, input_unit)?.into_bytes();
        station.stationxml_sha256 = sha256_hex(&stationxml);
        receipt_objects.push(write_object(
            &object_root,
            &station.stationxml_key,
            &stationxml,
        )?);
        input_files.push(generated_file(
            &format!("inputs/{}", station.stationxml_key),
            "stationxml",
            stationxml,
        ));

        for stream in &mut station.streams {
            let base_key = stream.objects[0]
                .key
                .strip_suffix(".ms")
                .ok_or("ADR-0077 synthetic waveform key has no suffix")?
                .to_owned();
            let mut objects = Vec::new();
            for (index, interval) in intervals.iter().enumerate() {
                let key = format!("{base_key}-{}.mseed", interval.interval_id);
                let profile = match (station.station_id.as_str(), stream.role) {
                    ("AAA", ConfiguredRole::Vertical) => WaveformProfile::Steim2Big,
                    ("BBB", ConfiguredRole::Vertical) => WaveformProfile::Int16Big,
                    _ => WaveformProfile::MiniSeed3Int32,
                };
                let waveform = waveform(
                    stream,
                    u16::try_from(10 + index)?,
                    u32::try_from(index)?,
                    profile,
                )?;
                let content_sha256 = sha256_hex(&waveform);
                receipt_objects.push(write_object(&object_root, &key, &waveform)?);
                input_files.push(generated_file(
                    &format!("inputs/{key}"),
                    match profile {
                        WaveformProfile::Steim2Big => "miniseed2_steim2_big",
                        WaveformProfile::Int16Big => "miniseed2_int16_big",
                        WaveformProfile::MiniSeed3Int32 => "miniseed3_int32",
                    },
                    waveform,
                ));
                objects.push(ConfiguredWaveformObject {
                    interval_id: interval.interval_id.clone(),
                    key,
                    content_sha256,
                });
            }
            stream.objects = objects;
        }
    }

    let receipt = serde_json::json!({
        "schema_version": RECEIPT_SCHEMA,
        "plan_id": configuration.corpus.plan_id,
        "manifest_sha256": configuration.corpus.manifest_sha256,
        "bucket": SCEDC_BUCKET,
        "region": SCEDC_REGION,
        "host": SCEDC_HOST,
        "completed_at_utc": configuration.corpus.acquisition_completed_at_utc,
        "objects": receipt_objects,
        "object_payloads_retained": true,
        "payloads_public_redistribution_authorized": false,
        "warning_capability": false
    });
    let receipt_bytes = serde_json::to_vec_pretty(&receipt)?;
    configuration.corpus.acquisition_receipt_sha256 = sha256_hex(&receipt_bytes);
    let receipt_path = directory.path().join("receipt.json");
    fs::write(&receipt_path, &receipt_bytes)?;
    let configuration_bytes = serde_json::to_vec_pretty(&configuration)?;
    let configuration_sha256 = sha256_hex(&configuration_bytes);
    let configuration_path = directory.path().join("configuration.json");
    fs::write(&configuration_path, &configuration_bytes)?;
    Ok(SourceFixture {
        _directory: directory,
        object_root,
        receipt_path,
        configuration_path,
        configuration_sha256,
        configuration,
        input_files,
    })
}

fn configuration() -> EventRichConfiguration {
    let channel =
        |station_id: &str, location: &str, family: &str, suffix: char, role| ConfiguredStream {
            fdsn: format!("CI.{station_id}.{location}.{family}{suffix}"),
            role,
            objects: vec![ConfiguredWaveformObject {
                interval_id: "window_01".to_owned(),
                key: format!("continuous/{station_id}/{family}{suffix}.ms"),
                content_sha256: "0".repeat(64),
            }],
        };
    let station = |station_id: &str, group: &str, location: &str, family: &str| ConfiguredStation {
        station_id: station_id.to_owned(),
        group: group.to_owned(),
        stationxml_key: format!("stationxml/{station_id}.xml"),
        stationxml_sha256: "0".repeat(64),
        phase_nanos: 0,
        sample_rate_hz: NATIVE_RATE_HZ,
        streams: vec![
            channel(station_id, location, family, 'Z', ConfiguredRole::Vertical),
            channel(
                station_id,
                location,
                family,
                'N',
                ConfiguredRole::NorthHorizontal,
            ),
            channel(
                station_id,
                location,
                family,
                'E',
                ConfiguredRole::EastHorizontal,
            ),
        ],
    };
    EventRichConfiguration {
        schema_version: CONFIGURATION_SCHEMA.to_owned(),
        runner_identity: RUNNER_IDENTITY.to_owned(),
        result_schema: RESULT_SCHEMA.to_owned(),
        evidence_class: EVIDENCE_CLASS.to_owned(),
        corpus: ConfiguredCorpus {
            acquisition_receipt_schema: RECEIPT_SCHEMA.to_owned(),
            acquisition_receipt_sha256: "0".repeat(64),
            metadata_acquisition_receipt_sha256: None,
            manifest_sha256: "b".repeat(64),
            plan_id: "adr0077-public-composed-fixture-v1".to_owned(),
            acquisition_completed_at_utc: "2027-01-15T08:00:00Z".to_owned(),
            metadata_server_receipt_unix_nanos: 1_800_000_000_000_000_000,
        },
        native_sample_rate_hz: NATIVE_RATE_HZ,
        target_sample_rate_hz: 50,
        candidate_valid_sample_floor_per_station: 30_000,
        frozen_edge_rule: EDGE_RULE.to_owned(),
        maximum_result_bytes: super::MAX_RESULT_BYTES,
        intervals: vec![
            ConfiguredInterval {
                interval_id: "window_01".to_owned(),
                start_unix_nanos: 1_484_006_400_000_000_000,
                end_exclusive_unix_nanos: 1_484_006_403_000_000_000,
            },
            ConfiguredInterval {
                interval_id: "window_02".to_owned(),
                start_unix_nanos: 1_484_092_800_000_000_000,
                end_exclusive_unix_nanos: 1_484_092_803_000_000_000,
            },
        ],
        stations: vec![
            station("AAA", "CI.AAA.--.HN", "--", "HN"),
            station("BBB", "CI.BBB.00.HH", "00", "HH"),
        ],
        required_runs: vec![
            ConfiguredRun {
                run_id: "AAA_isolated".to_owned(),
                station_order: vec!["AAA".to_owned()],
            },
            ConfiguredRun {
                run_id: "BBB_isolated".to_owned(),
                station_order: vec!["BBB".to_owned()],
            },
            ConfiguredRun {
                run_id: "AAA_then_BBB".to_owned(),
                station_order: vec!["AAA".to_owned(), "BBB".to_owned()],
            },
            ConfiguredRun {
                run_id: "BBB_then_AAA".to_owned(),
                station_order: vec!["BBB".to_owned(), "AAA".to_owned()],
            },
        ],
        claim_limits: ConfiguredClaimLimits {
            detector_threshold_tuning: false,
            detector_or_picker_selection: false,
            protected_comparison: false,
            captured_or_modeled_latency: false,
            warning_time: false,
            warning_capability: false,
            operational_qualification: false,
        },
    }
}

fn stationxml(station: &ConfiguredStation, input_unit: &str) -> Result<String, Box<dyn Error>> {
    let channels = station
        .streams
        .iter()
        .map(|stream| -> Result<String, Box<dyn Error>> {
            let identity = parse_fdsn(&stream.fdsn)?;
            let location = if identity.location() == "--" {
                ""
            } else {
                identity.location()
            };
            let (azimuth, dip) = match stream.role {
                ConfiguredRole::Vertical => (0.0, -90.0),
                ConfiguredRole::NorthHorizontal => (0.0, 0.0),
                ConfiguredRole::EastHorizontal => (90.0, 0.0),
            };
            Ok(format!(
                r#"<Channel code="{}" locationCode="{location}" startDate="2017-01-01T00:00:00Z">
  <Latitude>34</Latitude><Longitude>-118</Longitude><Elevation>100</Elevation>
  <Depth>1</Depth><Azimuth>{azimuth}</Azimuth><Dip>{dip}</Dip><SampleRate>100</SampleRate>
  <Response><InstrumentSensitivity><Value>2000</Value><Frequency>10</Frequency>
    <InputUnits><Name>{input_unit}</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits>
  </InstrumentSensitivity></Response>
</Channel>"#,
                identity.channel()
            ))
        })
        .collect::<Result<Vec<_>, _>>()?
        .join("");
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Source>adr0077-public-composed-fixture</Source><Created>2017-01-01T00:00:00Z</Created>
  <Network code="CI" startDate="2017-01-01T00:00:00Z">
    <Station code="{}" startDate="2017-01-01T00:00:00Z">
      <Latitude>34</Latitude><Longitude>-118</Longitude><Elevation>100</Elevation>
      <Site><Name>ADR-0077 project-authored fixture</Name></Site>{channels}
    </Station>
  </Network>
</FDSNStationXML>"#,
        station.station_id
    ))
}

fn waveform(
    stream: &ConfiguredStream,
    interval_day: u16,
    phase_nanos: u32,
    profile: WaveformProfile,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let identity = parse_fdsn(&stream.fdsn)?;
    let mut bytes = Vec::new();
    for record_index in 0_u8..4 {
        let sample_count = match record_index {
            0 => 199,
            1 => 150,
            2 => 20,
            _ => 200,
        };
        let samples = (0_i32..sample_count)
            .map(|index| {
                let pulse = if record_index == 1 && index >= 35 {
                    500
                } else {
                    0
                };
                index % 11 - 5 + pulse
            })
            .collect::<Vec<_>>();
        let (day, hour, minute, second, nanosecond) = match record_index {
            0 => (interval_day - 1, 23, 59, 59, phase_nanos),
            1 => (interval_day, 0, 0, 1, phase_nanos),
            2 => (
                interval_day,
                0,
                0,
                2,
                phase_nanos
                    .checked_add(500_000_000)
                    .ok_or("ADR-0077 fixture phase overflow")?,
            ),
            _ => (
                interval_day,
                0,
                0,
                2,
                phase_nanos
                    .checked_add(800_000_000)
                    .ok_or("ADR-0077 fixture phase overflow")?,
            ),
        };
        let start = NanoTime {
            year: 2017,
            day,
            hour,
            minute,
            second,
            nanosecond,
        };
        let record = match profile {
            WaveformProfile::Steim2Big => {
                let mut record = MseedRecord::new()
                    .with_nslc(
                        identity.network(),
                        identity.station(),
                        identity.location(),
                        identity.channel(),
                    )
                    .with_start_time(start)
                    .with_sample_rate(100.0)
                    .with_encoding(EncodingFormat::Steim2)
                    .with_samples(Samples::Int(samples))
                    .with_clock_locked(true)
                    .with_timing_quality(95);
                record.byte_order = ByteOrder::Big;
                record
            }
            WaveformProfile::Int16Big => {
                let mut record = MseedRecord::new()
                    .with_nslc(
                        identity.network(),
                        identity.station(),
                        identity.location(),
                        identity.channel(),
                    )
                    .with_start_time(start)
                    .with_sample_rate(100.0)
                    .with_encoding(EncodingFormat::Int16)
                    .with_samples(Samples::Int(samples))
                    .with_record_length(512)
                    .with_clock_locked(true)
                    .with_timing_quality(95);
                record.byte_order = ByteOrder::Big;
                record
            }
            WaveformProfile::MiniSeed3Int32 => MseedRecord::new_v3()
                .with_nslc(
                    identity.network(),
                    identity.station(),
                    identity.location(),
                    identity.channel(),
                )
                .with_start_time(start)
                .with_sample_rate(100.0)
                .with_encoding(EncodingFormat::Int32)
                .with_samples(Samples::Int(samples)),
        };
        bytes.extend(encode(&record)?);
    }
    Ok(bytes)
}

fn build_admitted_artifact(source: &SourceFixture) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut records = Vec::new();
    let mut stationxml = Vec::new();
    let mut profile_counts = BTreeMap::<&'static str, (usize, usize, bool)>::new();
    for station in &source.configuration.stations {
        let vertical = station
            .streams
            .iter()
            .find(|stream| stream.role == ConfiguredRole::Vertical)
            .ok_or("ADR-0077 station has no vertical stream")?;
        let expected_unit = if station.station_id == "AAA" {
            "M/S**2"
        } else {
            "M/S"
        };
        stationxml.push(StationXmlBinding {
            station_id: station.station_id.clone(),
            fdsn: vertical.fdsn.clone(),
            relative_path: format!("inputs/{}", station.stationxml_key),
            sha256: station.stationxml_sha256.clone(),
            expected_input_unit: expected_unit,
            expected_output_unit: "COUNTS",
            expected_sensitivity_value: 2000.0,
            expected_sensitivity_frequency_hz: 10.0,
        });
        for object in &vertical.objects {
            let object_bytes = fs::read(source.object_root.join(&object.key))?;
            let mut walker = ArchiveRecordWalker::new(&object_bytes);
            let mut offset = 0_usize;
            while let Some(next) = walker.next_record() {
                let (ordinal, bytes) = next?;
                let admitted = admit_miniseed(bytes, MiniSeedLimits::default())?;
                if waveform_fdsn(admitted.source()) != vertical.fdsn {
                    return Err("ADR-0077 admitted record identity changed".into());
                }
                let samples = match admitted.samples() {
                    MiniSeedSamples::Integer(values) => values.clone(),
                    _ => return Err("ADR-0077 fixture admitted a non-integer record".into()),
                };
                let profile_id = match (
                    admitted.version(),
                    admitted.encoding(),
                    admitted.byte_order(),
                ) {
                    (
                        eew_ingest::MiniSeedVersion::V2,
                        eew_ingest::MiniSeedEncoding::Steim2,
                        eew_ingest::MiniSeedByteOrder::Big,
                    ) => "v2_steim2_big",
                    (
                        eew_ingest::MiniSeedVersion::V2,
                        eew_ingest::MiniSeedEncoding::Int16,
                        eew_ingest::MiniSeedByteOrder::Big,
                    ) => "v2_int16_big",
                    _ => return Err("ADR-0077 fixture emitted an unregistered profile".into()),
                };
                let entry = profile_counts.entry(profile_id).or_insert((0, 0, false));
                entry.0 = entry
                    .0
                    .checked_add(1)
                    .ok_or("ADR-0077 profile record count overflow")?;
                entry.1 = entry.1.max(samples.len());
                entry.2 |= profile_id == "v2_steim2_big" && samples.len() >= 150;
                let precision = admitted.timing_precision();
                records.push(AdmittedRecord {
                    station_id: station.station_id.clone(),
                    interval_id: object.interval_id.clone(),
                    fdsn: vertical.fdsn.clone(),
                    object_relative_path: format!("inputs/{}", object.key),
                    object_sha256: object.content_sha256.clone(),
                    archive_record_ordinal: ordinal,
                    record_offset_bytes: offset,
                    record_bytes: bytes.len(),
                    record_sha256: admitted.raw_sha256().to_hex(),
                    profile_id,
                    format_version: admitted.version(),
                    encoding: admitted.encoding(),
                    byte_order: admitted.byte_order(),
                    start_time_unix_nanos: admitted.start_time_utc().unix_nanos(),
                    expected_next_sample_time_unix_nanos: admitted
                        .expected_next_sample_time_utc()
                        .unix_nanos(),
                    effective_sample_rate_hz: admitted.effective_sample_rate_hz(),
                    timing_precision_basis: precision.basis(),
                    timing_quantum_nanos: precision.quantum_nanos(),
                    samples,
                });
                offset = offset
                    .checked_add(bytes.len())
                    .ok_or("ADR-0077 record offset overflow")?;
            }
            if offset != object_bytes.len() {
                return Err("ADR-0077 archive walker did not consume the object".into());
            }
        }
    }
    records.sort_by(|left, right| {
        (
            left.fdsn.as_str(),
            left.interval_id.as_str(),
            left.object_relative_path.as_str(),
            left.archive_record_ordinal,
        )
            .cmp(&(
                right.fdsn.as_str(),
                right.interval_id.as_str(),
                right.object_relative_path.as_str(),
                right.archive_record_ordinal,
            ))
    });
    stationxml.sort_by(|left, right| left.fdsn.cmp(&right.fdsn));
    let v2 = profile_counts
        .get("v2_steim2_big")
        .copied()
        .ok_or("ADR-0077 fixture has no Steim-2 profile")?;
    let v2_int16 = profile_counts
        .get("v2_int16_big")
        .copied()
        .ok_or("ADR-0077 fixture has no INT16 profile")?;
    if !v2.2 || v2.0 < 2 || v2_int16.0 < 2 {
        return Err("ADR-0077 fixture profile coverage is incomplete".into());
    }
    let core = AdmittedCore {
        schema_version: ADMITTED_SCHEMA,
        generator_identity: GENERATOR_IDENTITY,
        decoder_identity: "eew-ingest/strict-miniseed-admission/1",
        native_sample_rate_hz: NATIVE_RATE_HZ,
        qualified_profiles: vec![
            QualifiedProfile {
                profile_id: "v2_steim2_big",
                format_version: "v2",
                encoding: "steim2",
                byte_order: "big",
                record_length_bytes: 512,
                record_count: v2.0,
                maximum_samples_in_one_record: v2.1,
                multi_frame_record_present: v2.2,
                official_libmseed_public_case: "v2-steim2-big-multiframe",
                secondary_decoder_required: "ObsPy 1.5.0",
            },
            QualifiedProfile {
                profile_id: "v2_int16_big",
                format_version: "v2",
                encoding: "int16",
                byte_order: "big",
                record_length_bytes: 512,
                record_count: v2_int16.0,
                maximum_samples_in_one_record: v2_int16.1,
                multi_frame_record_present: false,
                official_libmseed_public_case: "v2-int16-big",
                secondary_decoder_required: "ObsPy 1.5.0",
            },
        ],
        stationxml,
        records,
        provider_data: false,
        private_data: false,
    };
    let mut hash_input = Vec::from(ADMITTED_HASH_DOMAIN);
    hash_input.extend(serde_json::to_vec(&core)?);
    let artifact = AdmittedArtifact {
        deterministic_summary_sha256: sha256_hex(&hash_input),
        core,
    };
    encode_pretty(&artifact)
}

fn write_object(root: &Path, key: &str, bytes: &[u8]) -> Result<serde_json::Value, Box<dyn Error>> {
    let path = root.join(key);
    fs::create_dir_all(path.parent().ok_or("ADR-0077 object has no parent")?)?;
    fs::write(&path, bytes)?;
    Ok(serde_json::json!({
        "key": key,
        "status": "retrieved",
        "received_size_bytes": bytes.len(),
        "content_sha256": sha256_hex(bytes),
        "storage_relative_path": key,
        "source_terms_id": SOURCE_TERMS_ID,
        "storage_namespace": STORAGE_NAMESPACE
    }))
}

fn generated_file(relative_path: &str, kind: &'static str, bytes: Vec<u8>) -> GeneratedFile {
    GeneratedFile {
        manifest: BundleFile {
            relative_path: relative_path.to_owned(),
            kind,
            bytes: bytes.len(),
            sha256: sha256_hex(&bytes),
        },
        bytes,
    }
}

fn encode_pretty<T: Serialize>(value: &T) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<(), Box<dyn Error>> {
    let mut output = OpenOptions::new().write(true).create_new(true).open(path)?;
    output.write_all(bytes)?;
    output.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle_is_deterministic_and_binds_both_profiles() -> Result<(), Box<dyn Error>> {
        let first = build_fixture()?;
        let second = build_fixture()?;
        assert_eq!(first.manifest, second.manifest);
        assert_eq!(first.files.len(), second.files.len());
        for (left, right) in first.files.iter().zip(&second.files) {
            assert_eq!(left.manifest.relative_path, right.manifest.relative_path);
            assert_eq!(left.bytes, right.bytes);
        }
        let admitted = first
            .files
            .iter()
            .find(|file| file.manifest.relative_path == "admitted-samples.json")
            .ok_or("missing admitted artifact")?;
        let value: serde_json::Value = serde_json::from_slice(&admitted.bytes)?;
        assert_eq!(
            value["qualified_profiles"].as_array().map(Vec::len),
            Some(2)
        );
        assert!(
            value["qualified_profiles"]
                .as_array()
                .is_some_and(|profiles| profiles.iter().any(|profile| {
                    profile["profile_id"] == "v2_steim2_big"
                        && profile["multi_frame_record_present"] == true
                }))
        );
        Ok(())
    }
}
