//! Deterministic public composition fixture for EXP-0018.
//!
//! Project-authored miniSEED bytes pass through strict admission, archive
//! normalization, component assembly, waveform health, the qualified-count
//! product, and the narrow station adapter. The split admitted/candidate files
//! let the locked Python verifier freeze an independent reference before it
//! opens any production filtered value.

use std::{
    ffi::{OsStr, OsString},
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};

use eew_core::{
    ArchiveOrigin, CausalPassbandDesign, ComponentAssembler, ComponentAssemblyConfig,
    ComponentReleasePolicy, ManualClock, QualifiedCountDetectorInputAnalyzer,
    QualifiedCountDetectorInputConfig, QualifiedCountDetectorInputFrameSummary,
    QualifiedCountDetectorInputStatistics, WaveformHealthAnalyzer, WaveformHealthConfig,
    find_repository_root, normalize_verified_archive_record,
};
use eew_detect::recursive_sta_lta::{Config as StaLtaConfig, Detector as StaLtaDetector};
use eew_domain::{
    MonotonicTimestamp, ProviderId, ServerReceiptTimestamp, TransportSessionId, UtcTimestamp,
};
use eew_ingest::{
    AdmittedMiniSeedRecord, AdmittedStationXmlSnapshot, MiniSeedLimits, MiniSeedSamples,
    StationXmlLimits, StationXmlSnapshotProvenance, admit_miniseed, admit_stationxml,
};
use eew_station::{
    QualifiedCountStationError, QualifiedCountStationProcessor,
    QualifiedCountStationProcessorConfig, QualifiedCountStationProcessorStatistics,
    QualifiedCountStationResetReason,
};
use miniseed_rs::{ByteOrder, EncodingFormat, MseedRecord, NanoTime, Samples, encode};
use serde::Serialize;
use sha2::{Digest, Sha256};
use xtask::TaskError;

const MANIFEST_SCHEMA: &str = "eew.exp0018-qualified-count-domain-public-fixture/1";
const GENERATOR_IDENTITY: &str = "eew-xtask/exp0018-qualified-count-domain-public-fixture/1";
const ADMITTED_SCHEMA: &str = "eew.exp0018-qualified-count-domain-admitted-integers/1";
const CANDIDATE_SCHEMA: &str = "eew.exp0018-qualified-count-domain-candidate-values/1";
const ADMITTED_IDENTITY: &str = "eew-xtask/exp0018-qualified-count-domain-admitted-integers/1";
const CANDIDATE_IDENTITY: &str = "eew-xtask/exp0018-qualified-count-domain-candidate-values/1";
const REGISTRATION_SHA256: &str =
    "ba15e7a1306cdc84acd135bdfa719c0b33eb527b2c0d1ad2086f75eb0f3df664";
const EVIDENCE_CLASS: &str = "registered_project_authored_synthetic_fault_injection";
const ADMITTED_HASH_DOMAIN: &[u8] = b"eew-exp0018-public-admitted-integers-v1\0";
const CANDIDATE_HASH_DOMAIN: &[u8] = b"eew-exp0018-public-candidate-values-v1\0";
const MANIFEST_HASH_DOMAIN: &[u8] = b"eew-exp0018-qualified-count-public-fixture-v1\0";
const MAX_BUNDLE_BYTES: usize = 16 * 1_048_576;

const PROFILE_21DA: &[u8] = include_bytes!(
    "../../tests/fixtures/miniseed-differential/v2/records/exp0016-21da-corr96-reserved70-frame6.mseed"
);
const PROFILE_6B91: &[u8] = include_bytes!(
    "../../tests/fixtures/miniseed-differential/v2/records/exp0016-6b91-corr93-reserved70-samples692.mseed"
);
const PROFILE_85BB_4: &[u8] = include_bytes!(
    "../../tests/fixtures/miniseed-differential/v2/records/exp0016-85bb-corr00-reserved00-samples4.mseed"
);
const PROFILE_85BB_200: &[u8] = include_bytes!(
    "../../tests/fixtures/miniseed-differential/v2/records/exp0016-85bb-corr00-reserved00-samples200.mseed"
);
const PROFILE_8E93: &[u8] = include_bytes!(
    "../../tests/fixtures/miniseed-differential/v2/records/exp0016-8e93-corr91-reserved70-frame3.mseed"
);
const PROFILE_9622: &[u8] = include_bytes!(
    "../../tests/fixtures/miniseed-differential/v2/records/exp0016-9622-corr89-reserved70-frame2.mseed"
);
const PROFILE_EBB1: &[u8] = include_bytes!(
    "../../tests/fixtures/miniseed-differential/v2/records/exp0016-ebb1-corr94-reserved70-frame5.mseed"
);

const REQUIRED_PROFILES: [&str; 6] = [
    "21da2bd1c5f0b65d535c707574d4c147d82b62bb1c205c499eac29d051736b0d",
    "6b9114cf486cc9a9c0fd4e52ab9f7be976b081a001e8ac47e8ded40fa0545766",
    "85bb6162de57353422cddbb37556351eb98adab5b08546f763146c3f8c43b75f",
    "8e934d763f98c005315ef14e3270262241721b65ab9d87e36672a7ed5d736b3b",
    "96224b7d74bfb6f2908d65452ad674a3045f4b3701c29b0c7865d69d6b4bea35",
    "ebb13074bd98ef7e00f832ed74870d087c000929f1207dd30a16d5bf2e27ed13",
];

#[derive(Clone, Copy)]
enum FixtureStation {
    Gsc,
    Pasc,
}

impl FixtureStation {
    const fn station_id(self) -> &'static str {
        match self {
            Self::Gsc => "GSC",
            Self::Pasc => "PASC",
        }
    }

    const fn fdsn(self) -> &'static str {
        match self {
            Self::Gsc => "CI.GSC.--.HNZ",
            Self::Pasc => "CI.PASC.00.HHZ",
        }
    }

    const fn input_unit(self) -> &'static str {
        match self {
            Self::Gsc => "M/S**2",
            Self::Pasc => "M/S",
        }
    }

    const fn source_fields(self) -> (&'static [u8; 5], &'static [u8; 2], &'static [u8; 3]) {
        match self {
            Self::Gsc => (b"GSC  ", b"  ", b"HNZ"),
            Self::Pasc => (b"PASC ", b"00", b"HHZ"),
        }
    }
}

struct PublicCase {
    scenario_id: &'static str,
    source_fixture: &'static str,
    expected_profile_id: &'static str,
    bytes: &'static [u8],
    station: FixtureStation,
}

const PUBLIC_CASES: [PublicCase; 7] = [
    PublicCase {
        scenario_id: "profile_21da_gsc",
        source_fixture: "exp0016-21da-corr96-reserved70-frame6.mseed",
        expected_profile_id: REQUIRED_PROFILES[0],
        bytes: PROFILE_21DA,
        station: FixtureStation::Gsc,
    },
    PublicCase {
        scenario_id: "profile_6b91_pasc",
        source_fixture: "exp0016-6b91-corr93-reserved70-samples692.mseed",
        expected_profile_id: REQUIRED_PROFILES[1],
        bytes: PROFILE_6B91,
        station: FixtureStation::Pasc,
    },
    PublicCase {
        scenario_id: "profile_85bb_samples4_gsc",
        source_fixture: "exp0016-85bb-corr00-reserved00-samples4.mseed",
        expected_profile_id: REQUIRED_PROFILES[2],
        bytes: PROFILE_85BB_4,
        station: FixtureStation::Gsc,
    },
    PublicCase {
        scenario_id: "profile_85bb_samples200_pasc",
        source_fixture: "exp0016-85bb-corr00-reserved00-samples200.mseed",
        expected_profile_id: REQUIRED_PROFILES[2],
        bytes: PROFILE_85BB_200,
        station: FixtureStation::Pasc,
    },
    PublicCase {
        scenario_id: "profile_8e93_gsc",
        source_fixture: "exp0016-8e93-corr91-reserved70-frame3.mseed",
        expected_profile_id: REQUIRED_PROFILES[3],
        bytes: PROFILE_8E93,
        station: FixtureStation::Gsc,
    },
    PublicCase {
        scenario_id: "profile_9622_pasc",
        source_fixture: "exp0016-9622-corr89-reserved70-frame2.mseed",
        expected_profile_id: REQUIRED_PROFILES[4],
        bytes: PROFILE_9622,
        station: FixtureStation::Pasc,
    },
    PublicCase {
        scenario_id: "profile_ebb1_gsc",
        source_fixture: "exp0016-ebb1-corr94-reserved70-frame5.mseed",
        expected_profile_id: REQUIRED_PROFILES[5],
        bytes: PROFILE_EBB1,
        station: FixtureStation::Gsc,
    },
];

#[derive(Clone, Debug, Serialize)]
struct BundleFile {
    relative_path: String,
    kind: &'static str,
    bytes: usize,
    sha256: String,
}

struct GeneratedFile {
    descriptor: BundleFile,
    bytes: Vec<u8>,
}

#[derive(Debug, Serialize)]
struct ClaimLimits {
    provider_data: bool,
    private_data: bool,
    natural_waveform_suitability: bool,
    physical_amplitude_or_response_accuracy: bool,
    detector_threshold_tuning: bool,
    detector_or_picker_selection: bool,
    captured_or_modeled_latency: bool,
    warning_capability: bool,
    operational_qualification: bool,
}

#[derive(Debug, Serialize)]
struct ManifestCore {
    schema_version: &'static str,
    generator_identity: &'static str,
    evidence_class: &'static str,
    exp0018_registration_sha256: &'static str,
    admitted_integer_file: &'static str,
    candidate_values_file: &'static str,
    files: Vec<BundleFile>,
    required_profile_ids: [&'static str; 6],
    required_streams: [&'static str; 2],
    reference_freeze_order: [&'static str; 3],
    maximum_bundle_bytes: usize,
    claim_limits: ClaimLimits,
}

#[derive(Debug, Serialize)]
struct Manifest {
    #[serde(flatten)]
    core: ManifestCore,
    deterministic_summary_sha256: String,
}

#[derive(Debug, Serialize)]
struct AdmittedCore {
    schema_version: &'static str,
    reference_input_identity: &'static str,
    evidence_class: &'static str,
    exp0018_registration_sha256: &'static str,
    value_domain: &'static str,
    scenarios: Vec<AdmittedScenario>,
    qualified_profile_ids: [&'static str; 6],
    both_registered_unit_families_present: bool,
    adjacent_epoch_gain_and_unit_change_present: bool,
    production_filtered_values_present: bool,
    private_data: bool,
}

#[derive(Debug, Serialize)]
struct AdmittedArtifact {
    #[serde(flatten)]
    core: AdmittedCore,
    deterministic_summary_sha256: String,
}

#[derive(Debug, Serialize)]
struct AdmittedScenario {
    scenario_id: String,
    station_id: String,
    fdsn: String,
    stationxml_relative_path: String,
    stationxml_sha256: String,
    records: Vec<AdmittedRecord>,
}

#[derive(Debug, Serialize)]
struct AdmittedRecord {
    relative_path: String,
    source_fixture: String,
    raw_record_sha256: String,
    capture_record_id: String,
    normalized_profile_id: String,
    start_time_unix_nanos: i64,
    end_exclusive_time_unix_nanos: i64,
    effective_sample_rate_hz: f64,
    metadata_snapshot_sha256: String,
    metadata_epoch_sha256: String,
    response_sha256: String,
    declared_input_unit: String,
    declared_output_unit: String,
    sensitivity_value: f64,
    sensitivity_frequency_hz: f64,
    integer_samples: Vec<i32>,
}

#[derive(Debug, Serialize)]
struct CandidateCore {
    schema_version: &'static str,
    candidate_identity: &'static str,
    evidence_class: &'static str,
    exp0018_registration_sha256: &'static str,
    value_domain: &'static str,
    sensitivity_applied: bool,
    response_removed: bool,
    resampled: bool,
    orientation_applied: bool,
    lookahead_samples: usize,
    scenarios: Vec<CandidateScenario>,
    admitted_integer_values_present: bool,
    independent_reference_values_present: bool,
    private_data: bool,
    warning_capability: bool,
}

#[derive(Debug, Serialize)]
struct CandidateArtifact {
    #[serde(flatten)]
    core: CandidateCore,
    deterministic_summary_sha256: String,
}

#[derive(Debug, Serialize)]
struct CandidateScenario {
    scenario_id: String,
    station_id: String,
    fdsn: String,
    frames: Vec<CandidateFrame>,
    station_candidates: Vec<eew_detect::candidate::DetectionCandidate>,
    count_statistics: QualifiedCountDetectorInputStatistics,
    station_statistics: QualifiedCountStationProcessorStatistics,
}

#[derive(Debug, Serialize)]
struct CandidateFrame {
    summary: QualifiedCountDetectorInputFrameSummary,
    design: CausalPassbandDesign,
    filtered_count_values: Vec<f64>,
    station_resets: Vec<QualifiedCountStationResetReason>,
}

struct ScenarioInput<'a> {
    scenario_id: &'a str,
    station: FixtureStation,
    stationxml_relative_path: &'a str,
    stationxml_sha256: &'a str,
    snapshot: &'a AdmittedStationXmlSnapshot,
    records: Vec<ScenarioRecord>,
}

struct ScenarioRecord {
    relative_path: String,
    source_fixture: String,
    bytes: Vec<u8>,
}

struct ScenarioOutput {
    admitted: AdmittedScenario,
    candidate: CandidateScenario,
}

struct FixtureBundle {
    files: Vec<GeneratedFile>,
    manifest: Vec<u8>,
}

pub(super) fn run(
    workspace_root: &Path,
    arguments: impl Iterator<Item = OsString>,
) -> Result<(), TaskError> {
    let fields = arguments.collect::<Vec<_>>();
    let [flag, output] = fields.as_slice() else {
        return Err(fixture_error(
            "usage: cargo xtask exp0018-qualified-count-domain-public-fixture --output <new-absolute-directory>",
        ));
    };
    if flag != OsStr::new("--output") {
        return Err(fixture_error("EXP-0018 public fixture requires --output"));
    }
    let output = PathBuf::from(output);
    validate_output_path(workspace_root, &output)?;
    let bundle = build_fixture()?;
    write_bundle(&output, &bundle)
}

fn validate_output_path(workspace_root: &Path, output: &Path) -> Result<(), TaskError> {
    if !output.is_absolute() || output.exists() {
        return Err(fixture_error(
            "EXP-0018 public fixture output must be a new absolute directory",
        ));
    }
    let parent = output
        .parent()
        .ok_or_else(|| fixture_error("EXP-0018 public fixture output has no parent"))?
        .canonicalize()
        .map_err(|error| fixture_error(format!("could not resolve output parent: {error}")))?;
    let workspace_root = workspace_root
        .canonicalize()
        .map_err(|error| fixture_error(format!("could not resolve workspace root: {error}")))?;
    if parent.starts_with(&workspace_root) || find_repository_root(&parent).is_some() {
        return Err(fixture_error(
            "EXP-0018 public fixture output must be outside every Git worktree",
        ));
    }
    Ok(())
}

fn build_fixture() -> Result<FixtureBundle, TaskError> {
    let gsc_xml = single_epoch_stationxml(FixtureStation::Gsc, 2_000.0);
    let pasc_xml = single_epoch_stationxml(FixtureStation::Pasc, 4_000.0);
    let adjacent_xml = adjacent_epoch_stationxml();
    let gsc_snapshot = admit_snapshot(&gsc_xml, "gsc")?;
    let pasc_snapshot = admit_snapshot(&pasc_xml, "pasc")?;
    let adjacent_snapshot = admit_snapshot(&adjacent_xml, "pasc-adjacent")?;

    let mut files = vec![
        generated_file("stationxml/gsc.xml", "stationxml", gsc_xml),
        generated_file("stationxml/pasc.xml", "stationxml", pasc_xml),
        generated_file(
            "stationxml/pasc-adjacent.xml",
            "stationxml_adjacent_epoch_gain_and_unit_change",
            adjacent_xml,
        ),
    ];
    let gsc_sha = file_sha(&files, "stationxml/gsc.xml")?;
    let pasc_sha = file_sha(&files, "stationxml/pasc.xml")?;
    let adjacent_sha = file_sha(&files, "stationxml/pasc-adjacent.xml")?;

    let mut scenarios = Vec::new();
    for (index, case) in PUBLIC_CASES.iter().enumerate() {
        let sequence =
            u64::try_from(index + 1).map_err(|_| fixture_error("fixture sequence overflow"))?;
        let bytes = rewrite_record(case.bytes, case.station, sequence, None)?;
        let observed = admit_miniseed(&bytes, MiniSeedLimits::default())
            .map_err(|error| fixture_error(format!("fixture admission failed: {error}")))?;
        if observed.normalized_header_profile_sha256().to_hex() != case.expected_profile_id {
            return Err(fixture_error(format!(
                "{} did not preserve its qualified profile",
                case.scenario_id
            )));
        }
        let relative_path = format!("inputs/{}-000.mseed", case.scenario_id);
        files.push(generated_file(
            &relative_path,
            "qualified_miniseed2_record",
            bytes.clone(),
        ));
        let (xml_path, xml_sha, snapshot) = match case.station {
            FixtureStation::Gsc => ("stationxml/gsc.xml", gsc_sha.as_str(), &gsc_snapshot),
            FixtureStation::Pasc => ("stationxml/pasc.xml", pasc_sha.as_str(), &pasc_snapshot),
        };
        scenarios.push(build_scenario(ScenarioInput {
            scenario_id: case.scenario_id,
            station: case.station,
            stationxml_relative_path: xml_path,
            stationxml_sha256: xml_sha,
            snapshot,
            records: vec![ScenarioRecord {
                relative_path,
                source_fixture: case.source_fixture.to_owned(),
                bytes,
            }],
        })?);
    }

    for (index, (scenario_id, samples, station)) in analytical_cases().into_iter().enumerate() {
        let sequence = u64::try_from(100 + index)
            .map_err(|_| fixture_error("analytical sequence overflow"))?;
        let bytes = analytical_record(&samples, station, sequence)?;
        let admitted = admit_miniseed(&bytes, MiniSeedLimits::default())
            .map_err(|error| fixture_error(format!("analytical admission failed: {error}")))?;
        if admitted.normalized_header_profile_sha256().to_hex() != REQUIRED_PROFILES[2] {
            return Err(fixture_error(format!(
                "{scenario_id} did not preserve the qualified reserved-zero profile"
            )));
        }
        let timing = admitted.timing_quality();
        if !timing
            .timing_quality_percent
            .is_some_and(|value| [80, 90, 100].contains(&value))
            || !timing
                .blockette_1001_frame_count
                .is_some_and(|value| [1, 2, 3, 5, 6, 7].contains(&value))
            || timing.activity_flags != 0
            || timing.io_clock_flags != 0x20
            || timing.data_quality_flags != 0
            || timing.v3_flags != 0
        {
            return Err(fixture_error(format!(
                "{scenario_id} encoded outside the qualified secondary domain: {timing:?}"
            )));
        }
        let relative_path = format!("inputs/{scenario_id}-000.mseed");
        files.push(generated_file(
            &relative_path,
            "qualified_miniseed2_analytical_count_record",
            bytes.clone(),
        ));
        let (xml_path, xml_sha, snapshot) = match station {
            FixtureStation::Gsc => ("stationxml/gsc.xml", gsc_sha.as_str(), &gsc_snapshot),
            FixtureStation::Pasc => ("stationxml/pasc.xml", pasc_sha.as_str(), &pasc_snapshot),
        };
        scenarios.push(build_scenario(ScenarioInput {
            scenario_id,
            station,
            stationxml_relative_path: xml_path,
            stationxml_sha256: xml_sha,
            snapshot,
            records: vec![ScenarioRecord {
                relative_path,
                source_fixture: format!("project-authored-exp0018-{scenario_id}/1"),
                bytes,
            }],
        })?);
    }

    let adjacent_first = rewrite_record(PROFILE_6B91, FixtureStation::Pasc, 80, Some(0))?;
    let adjacent_second = rewrite_record(PROFILE_6B91, FixtureStation::Pasc, 81, Some(692))?;
    let adjacent_records = [adjacent_first, adjacent_second]
        .into_iter()
        .enumerate()
        .map(|(index, bytes)| {
            let relative_path = format!("inputs/adjacent_epoch_gain_unit-{index:03}.mseed");
            files.push(generated_file(
                &relative_path,
                "qualified_miniseed2_adjacent_epoch_record",
                bytes.clone(),
            ));
            ScenarioRecord {
                relative_path,
                source_fixture: "exp0016-6b91-corr93-reserved70-samples692.mseed".to_owned(),
                bytes,
            }
        })
        .collect::<Vec<_>>();
    scenarios.push(build_scenario(ScenarioInput {
        scenario_id: "adjacent_epoch_gain_unit_reset",
        station: FixtureStation::Pasc,
        stationxml_relative_path: "stationxml/pasc-adjacent.xml",
        stationxml_sha256: &adjacent_sha,
        snapshot: &adjacent_snapshot,
        records: adjacent_records,
    })?);

    let (admitted_scenarios, candidate_scenarios) = scenarios
        .into_iter()
        .map(|scenario| (scenario.admitted, scenario.candidate))
        .unzip();
    let admitted_core = AdmittedCore {
        schema_version: ADMITTED_SCHEMA,
        reference_input_identity: ADMITTED_IDENTITY,
        evidence_class: EVIDENCE_CLASS,
        exp0018_registration_sha256: REGISTRATION_SHA256,
        value_domain: "digital_counts",
        scenarios: admitted_scenarios,
        qualified_profile_ids: REQUIRED_PROFILES,
        both_registered_unit_families_present: true,
        adjacent_epoch_gain_and_unit_change_present: true,
        production_filtered_values_present: false,
        private_data: false,
    };
    let admitted_summary = domain_hash(ADMITTED_HASH_DOMAIN, &admitted_core)?;
    let admitted_bytes = encode_pretty(&AdmittedArtifact {
        core: admitted_core,
        deterministic_summary_sha256: admitted_summary,
    })?;
    files.push(generated_file(
        "admitted-integers.json",
        "exp0018_admitted_integer_reference_input",
        admitted_bytes,
    ));

    let candidate_core = CandidateCore {
        schema_version: CANDIDATE_SCHEMA,
        candidate_identity: CANDIDATE_IDENTITY,
        evidence_class: EVIDENCE_CLASS,
        exp0018_registration_sha256: REGISTRATION_SHA256,
        value_domain: "digital_counts",
        sensitivity_applied: false,
        response_removed: false,
        resampled: false,
        orientation_applied: false,
        lookahead_samples: 0,
        scenarios: candidate_scenarios,
        admitted_integer_values_present: false,
        independent_reference_values_present: false,
        private_data: false,
        warning_capability: false,
    };
    let candidate_summary = domain_hash(CANDIDATE_HASH_DOMAIN, &candidate_core)?;
    let candidate_bytes = encode_pretty(&CandidateArtifact {
        core: candidate_core,
        deterministic_summary_sha256: candidate_summary,
    })?;
    files.push(generated_file(
        "candidate-values.json",
        "exp0018_production_candidate_values",
        candidate_bytes,
    ));
    files.sort_by(|left, right| {
        left.descriptor
            .relative_path
            .cmp(&right.descriptor.relative_path)
    });
    let descriptors = files
        .iter()
        .map(|file| file.descriptor.clone())
        .collect::<Vec<_>>();
    let manifest_core = ManifestCore {
        schema_version: MANIFEST_SCHEMA,
        generator_identity: GENERATOR_IDENTITY,
        evidence_class: EVIDENCE_CLASS,
        exp0018_registration_sha256: REGISTRATION_SHA256,
        admitted_integer_file: "admitted-integers.json",
        candidate_values_file: "candidate-values.json",
        files: descriptors,
        required_profile_ids: REQUIRED_PROFILES,
        required_streams: ["CI.GSC.--.HNZ", "CI.PASC.00.HHZ"],
        reference_freeze_order: [
            "open_admitted_integers_and_stationxml",
            "freeze_independent_scipy_topology_coefficients_and_values",
            "open_candidate_values",
        ],
        maximum_bundle_bytes: MAX_BUNDLE_BYTES,
        claim_limits: ClaimLimits {
            provider_data: false,
            private_data: false,
            natural_waveform_suitability: false,
            physical_amplitude_or_response_accuracy: false,
            detector_threshold_tuning: false,
            detector_or_picker_selection: false,
            captured_or_modeled_latency: false,
            warning_capability: false,
            operational_qualification: false,
        },
    };
    let manifest_summary = domain_hash(MANIFEST_HASH_DOMAIN, &manifest_core)?;
    let manifest = encode_pretty(&Manifest {
        core: manifest_core,
        deterministic_summary_sha256: manifest_summary,
    })?;
    let total = files
        .iter()
        .try_fold(manifest.len(), |sum, file| {
            sum.checked_add(file.bytes.len())
        })
        .ok_or_else(|| fixture_error("EXP-0018 public fixture byte total overflow"))?;
    if total > MAX_BUNDLE_BYTES {
        return Err(fixture_error(format!(
            "EXP-0018 public fixture is {total} bytes; maximum is {MAX_BUNDLE_BYTES}"
        )));
    }
    Ok(FixtureBundle { files, manifest })
}

fn build_scenario(input: ScenarioInput<'_>) -> Result<ScenarioOutput, TaskError> {
    let mut normalized = Vec::with_capacity(input.records.len());
    let mut admitted_records = Vec::with_capacity(input.records.len());
    let receipt_sha256 = sha256(input.scenario_id.as_bytes());
    for (ordinal, record) in input.records.iter().enumerate() {
        let admitted =
            admit_miniseed(&record.bytes, MiniSeedLimits::default()).map_err(|error| {
                fixture_error(format!("fixture miniSEED admission failed: {error}"))
            })?;
        let integer_samples = integer_samples(&admitted)?;
        let origin = ArchiveOrigin {
            provider: "exp0018-public-fixture".to_owned(),
            endpoint: "project-authored-object".to_owned(),
            object_key: record.relative_path.clone(),
            receipt_sha256: receipt_sha256.clone(),
        };
        let normalized_record = Arc::new(
            normalize_verified_archive_record(
                &origin,
                &record.bytes,
                u64::try_from(ordinal).map_err(|_| fixture_error("ordinal overflow"))?,
                MiniSeedLimits::default(),
                &[input.snapshot],
            )
            .map_err(|error| fixture_error(format!("fixture normalization failed: {error}")))?,
        );
        let epoch = normalized_record.metadata().epoch();
        let capture = normalized_record.capture().ok_or_else(|| {
            fixture_error("fixture normalization did not bind a verified receipt")
        })?;
        admitted_records.push(AdmittedRecord {
            relative_path: record.relative_path.clone(),
            source_fixture: record.source_fixture.clone(),
            raw_record_sha256: admitted.raw_sha256().to_hex(),
            capture_record_id: capture.record_id.clone(),
            normalized_profile_id: admitted.normalized_header_profile_sha256().to_hex(),
            start_time_unix_nanos: admitted.start_time_utc().unix_nanos(),
            end_exclusive_time_unix_nanos: admitted.expected_next_sample_time_utc().unix_nanos(),
            effective_sample_rate_hz: admitted.effective_sample_rate_hz(),
            metadata_snapshot_sha256: normalized_record
                .metadata()
                .snapshot()
                .raw_sha256()
                .to_hex(),
            metadata_epoch_sha256: epoch.epoch_sha256().to_hex(),
            response_sha256: epoch
                .response_sha256()
                .ok_or_else(|| fixture_error("fixture response identity is absent"))?
                .to_hex(),
            declared_input_unit: epoch
                .input_units()
                .ok_or_else(|| fixture_error("fixture input unit is absent"))?
                .to_owned(),
            declared_output_unit: epoch
                .output_units()
                .ok_or_else(|| fixture_error("fixture output unit is absent"))?
                .to_owned(),
            sensitivity_value: epoch
                .sensitivity_value()
                .ok_or_else(|| fixture_error("fixture sensitivity is absent"))?,
            sensitivity_frequency_hz: epoch
                .sensitivity_frequency_hz()
                .ok_or_else(|| fixture_error("fixture sensitivity frequency is absent"))?,
            integer_samples,
        });
        normalized.push(normalized_record);
    }

    let mut assembler = ComponentAssembler::with_release_policy(
        ComponentAssemblyConfig::new(250_000_000, 64, 256, 64, 32, 128, 512)
            .map_err(|error| fixture_error(format!("fixture assembly config failed: {error}")))?,
        ComponentReleasePolicy::CoverageWatermark,
    );
    for (index, record) in normalized.iter().enumerate() {
        let emitted = assembler
            .ingest(
                record,
                MonotonicTimestamp::from_nanos(
                    u64::try_from(index + 1).map_err(|_| fixture_error("clock overflow"))?,
                ),
            )
            .map_err(|error| fixture_error(format!("fixture assembly failed: {error}")))?;
        if !emitted.emitted().is_empty() {
            return Err(fixture_error(
                "fixture assembly emitted before the deterministic final flush",
            ));
        }
    }
    let windows = assembler
        .finish()
        .map_err(|error| fixture_error(format!("fixture final flush failed: {error}")))?;
    let mut health = WaveformHealthAnalyzer::new(WaveformHealthConfig::default());
    let mut count = QualifiedCountDetectorInputAnalyzer::new(
        QualifiedCountDetectorInputConfig::new(8, 1_024)
            .map_err(|error| fixture_error(format!("count input config failed: {error}")))?,
    );
    let clock = ManualClock::new(
        ServerReceiptTimestamp::new(
            UtcTimestamp::from_unix_nanos(1_788_220_800_000_000_000)
                .map_err(|error| fixture_error(format!("fixture clock failed: {error}")))?,
        ),
        MonotonicTimestamp::from_nanos(1_000_000),
    );
    let detector_config = detector_config();
    let mut station = QualifiedCountStationProcessor::new(
        QualifiedCountStationProcessorConfig::new(8)
            .map_err(|error| fixture_error(format!("station config failed: {error}")))?,
        move |rate_hz| {
            StaLtaDetector::new(detector_config.clone(), rate_hz).map_err(|error| {
                QualifiedCountStationError::UnusableDetector {
                    rate_hz,
                    detail: error.to_string(),
                }
            })
        },
    );
    let mut candidate_frames = Vec::new();
    let mut station_candidates = Vec::new();
    for window in windows {
        let assessed = health
            .assess_window(&window)
            .map_err(|error| fixture_error(format!("fixture health failed: {error}")))?;
        for frame in count
            .process_window(&window, &assessed, &clock)
            .map_err(|error| fixture_error(format!("count input failed: {error}")))?
        {
            let design = frame.design().ok_or_else(|| {
                fixture_error(format!(
                    "public fixture scenario {} emitted unavailable count input: {:?}",
                    input.scenario_id,
                    frame.summary().availability
                ))
            })?;
            let filtered_count_values = frame
                .values()
                .ok_or_else(|| fixture_error("public fixture omitted count values"))?
                .to_vec();
            let outcome = station
                .observe(&frame, &clock)
                .map_err(|error| fixture_error(format!("station adapter failed: {error}")))?;
            station_candidates.extend(outcome.candidates().iter().cloned());
            candidate_frames.push(CandidateFrame {
                summary: frame.summary().clone(),
                design,
                filtered_count_values,
                station_resets: outcome.resets().to_vec(),
            });
        }
    }
    if candidate_frames.is_empty() {
        return Err(fixture_error("public fixture emitted no count frames"));
    }
    Ok(ScenarioOutput {
        admitted: AdmittedScenario {
            scenario_id: input.scenario_id.to_owned(),
            station_id: input.station.station_id().to_owned(),
            fdsn: input.station.fdsn().to_owned(),
            stationxml_relative_path: input.stationxml_relative_path.to_owned(),
            stationxml_sha256: input.stationxml_sha256.to_owned(),
            records: admitted_records,
        },
        candidate: CandidateScenario {
            scenario_id: input.scenario_id.to_owned(),
            station_id: input.station.station_id().to_owned(),
            fdsn: input.station.fdsn().to_owned(),
            frames: candidate_frames,
            station_candidates,
            count_statistics: count.statistics(),
            station_statistics: station.statistics(),
        },
    })
}

fn detector_config() -> StaLtaConfig {
    let mut config = StaLtaConfig::unselected();
    config.windows.short_seconds = 0.01;
    config.windows.long_seconds = 0.10;
    config.thresholds.trigger = 1.01;
    config.thresholds.detrigger = 0.50;
    config.thresholds.minimum_duration_seconds = 0.01;
    config.thresholds.debounce_seconds = 0.0;
    config.warmup_seconds = 0.0;
    config
}

fn analytical_cases() -> Vec<(&'static str, Vec<i32>, FixtureStation)> {
    let constant = vec![17_i32; 200];
    let mut impulse = vec![0_i32; 200];
    impulse[40] = 2_000;
    let step = (0..200)
        .map(|index| if index < 70 { 0 } else { 1_000 })
        .collect::<Vec<_>>();
    const TONE_20: [i32; 20] = [
        0, 31, 59, 81, 95, 100, 95, 81, 59, 31, 0, -31, -59, -81, -95, -100, -95, -81, -59, -31,
    ];
    const TONE_10: [i32; 10] = [0, 59, 95, 95, 59, 0, -59, -95, -95, -59];
    const TONE_4: [i32; 4] = [0, 100, 0, -100];
    let multitone = (0..200)
        .map(|index| {
            3 * TONE_20[index % TONE_20.len()]
                + 2 * TONE_10[index % TONE_10.len()]
                + TONE_4[index % TONE_4.len()]
        })
        .collect::<Vec<_>>();
    let mixed = (0_i32..200)
        .map(|index| {
            let pulse = if index == 45 { 1_500 } else { 0 };
            let level = if index >= 90 { 300 } else { 0 };
            (index % 17 - 8) * 7 + pulse + level
        })
        .collect::<Vec<_>>();
    let scale_two = mixed.iter().map(|value| value * 2).collect::<Vec<_>>();
    let sign_inverse = mixed.iter().map(|value| -*value).collect::<Vec<_>>();
    vec![
        ("analytic_constant", constant, FixtureStation::Gsc),
        ("analytic_impulse", impulse, FixtureStation::Pasc),
        ("analytic_step", step, FixtureStation::Gsc),
        ("analytic_multitone", multitone, FixtureStation::Pasc),
        ("analytic_mixed_base", mixed, FixtureStation::Gsc),
        ("analytic_mixed_scale2", scale_two, FixtureStation::Gsc),
        ("analytic_mixed_sign", sign_inverse, FixtureStation::Gsc),
    ]
}

fn analytical_record(
    samples: &[i32],
    station: FixtureStation,
    sequence: u64,
) -> Result<Vec<u8>, TaskError> {
    let (location, channel) = match station {
        FixtureStation::Gsc => ("", "HNZ"),
        FixtureStation::Pasc => ("00", "HHZ"),
    };
    let mut record = MseedRecord::new()
        .with_nslc("CI", station.station_id(), location, channel)
        .with_start_time(NanoTime {
            year: 2026,
            day: 226,
            hour: 1,
            minute: 2,
            second: 3,
            nanosecond: 0,
        })
        .with_sample_rate(100.0)
        .with_encoding(EncodingFormat::Steim2)
        .with_samples(Samples::Int(samples.to_vec()))
        .with_record_length(512)
        .with_clock_locked(true)
        .with_timing_quality(100);
    record.byte_order = ByteOrder::Big;
    let mut encoded = encode(&record)
        .map_err(|error| fixture_error(format!("analytical miniSEED encode failed: {error}")))?;
    if encoded.len() != 512 {
        return Err(fixture_error(
            "analytical miniSEED encoder did not emit exactly one 512-byte record",
        ));
    }
    let populated_frames = encoded[64..]
        .chunks_exact(64)
        .rposition(|frame| frame.iter().any(|value| *value != 0))
        .map(|index| index + 1)
        .ok_or_else(|| fixture_error("analytical miniSEED has no populated data frame"))?;
    encoded[63] = u8::try_from(populated_frames)
        .map_err(|_| fixture_error("analytical miniSEED frame count overflow"))?;
    rewrite_record(&encoded, station, sequence, None)
}

fn integer_samples(admitted: &AdmittedMiniSeedRecord) -> Result<Vec<i32>, TaskError> {
    match admitted.samples() {
        MiniSeedSamples::Integer(values) => Ok(values.clone()),
        MiniSeedSamples::Float32(_) | MiniSeedSamples::Float64(_) => Err(fixture_error(
            "EXP-0018 public fixture admitted non-integer samples",
        )),
    }
}

fn rewrite_record(
    source: &[u8],
    station: FixtureStation,
    sequence: u64,
    offset_samples: Option<usize>,
) -> Result<Vec<u8>, TaskError> {
    if source.len() != 512 {
        return Err(fixture_error(
            "public profile record is not exactly 512 bytes",
        ));
    }
    let mut bytes = source.to_vec();
    let sequence = format!("{sequence:06}");
    if sequence.len() != 6 {
        return Err(fixture_error("fixture sequence exceeds six digits"));
    }
    bytes[..6].copy_from_slice(sequence.as_bytes());
    let (station_code, location, channel) = station.source_fields();
    bytes[8..13].copy_from_slice(station_code);
    bytes[13..15].copy_from_slice(location);
    bytes[15..18].copy_from_slice(channel);
    bytes[18..20].copy_from_slice(b"CI");
    if let Some(offset_samples) = offset_samples {
        let units_100_microseconds = 30_000_usize
            .checked_add(
                offset_samples
                    .checked_mul(100)
                    .ok_or_else(|| fixture_error("fixture time overflow"))?,
            )
            .ok_or_else(|| fixture_error("fixture time overflow"))?;
        let second = units_100_microseconds / 10_000;
        let fraction = u16::try_from(units_100_microseconds % 10_000)
            .map_err(|_| fixture_error("fixture fraction overflow"))?;
        bytes[26] = u8::try_from(second).map_err(|_| fixture_error("fixture second overflow"))?;
        bytes[28..30].copy_from_slice(&fraction.to_be_bytes());
    }
    Ok(bytes)
}

fn single_epoch_stationxml(station: FixtureStation, sensitivity: f64) -> Vec<u8> {
    let (location, channel) = match station {
        FixtureStation::Gsc => ("", "HNZ"),
        FixtureStation::Pasc => ("00", "HHZ"),
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Source>EXP-0018 project-authored public fixture</Source><Created>2026-09-01T00:00:00Z</Created>
  <Network code="CI" startDate="2000-01-01T00:00:00Z">
    <Station code="{}" startDate="2000-01-01T00:00:00Z">
      <Latitude>34</Latitude><Longitude>-118</Longitude><Elevation>100</Elevation>
      <Site><Name>EXP-0018 public fixture</Name></Site>
      <Channel code="{channel}" locationCode="{location}" startDate="2000-01-01T00:00:00Z" endDate="2030-01-01T00:00:00Z">
        <Latitude>34</Latitude><Longitude>-118</Longitude><Elevation>100</Elevation>
        <Depth>1</Depth><Azimuth>0</Azimuth><Dip>-90</Dip><SampleRate>100</SampleRate>
        <Response><InstrumentSensitivity><Value>{sensitivity}</Value><Frequency>1</Frequency>
          <InputUnits><Name>{}</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits>
        </InstrumentSensitivity></Response>
      </Channel>
    </Station>
  </Network>
</FDSNStationXML>
"#,
        station.station_id(),
        station.input_unit(),
    )
    .into_bytes()
}

fn adjacent_epoch_stationxml() -> Vec<u8> {
    br#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Source>EXP-0018 adjacent-epoch public fixture</Source><Created>2026-09-01T00:00:00Z</Created>
  <Network code="CI" startDate="2000-01-01T00:00:00Z">
    <Station code="PASC" startDate="2000-01-01T00:00:00Z">
      <Latitude>34</Latitude><Longitude>-118</Longitude><Elevation>100</Elevation>
      <Site><Name>EXP-0018 adjacent-epoch fixture</Name></Site>
      <Channel code="HHZ" locationCode="00" startDate="2000-01-01T00:00:00Z" endDate="2026-08-14T01:02:09.920093Z">
        <Latitude>34</Latitude><Longitude>-118</Longitude><Elevation>100</Elevation>
        <Depth>1</Depth><Azimuth>0</Azimuth><Dip>-90</Dip><SampleRate>100</SampleRate>
        <Response><InstrumentSensitivity><Value>2000</Value><Frequency>1</Frequency>
          <InputUnits><Name>M/S</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits>
        </InstrumentSensitivity></Response>
      </Channel>
      <Channel code="HHZ" locationCode="00" startDate="2026-08-14T01:02:09.920093Z" endDate="2030-01-01T00:00:00Z">
        <Latitude>34</Latitude><Longitude>-118</Longitude><Elevation>100</Elevation>
        <Depth>1</Depth><Azimuth>0</Azimuth><Dip>-90</Dip><SampleRate>100</SampleRate>
        <Response><InstrumentSensitivity><Value>4000</Value><Frequency>1</Frequency>
          <InputUnits><Name>M/S**2</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits>
        </InstrumentSensitivity></Response>
      </Channel>
    </Station>
  </Network>
</FDSNStationXML>
"#
    .to_vec()
}

fn admit_snapshot(bytes: &[u8], identity: &str) -> Result<AdmittedStationXmlSnapshot, TaskError> {
    let provenance = StationXmlSnapshotProvenance::new(
        ProviderId::new("exp0018-public-metadata")
            .map_err(|error| fixture_error(format!("metadata provider failed: {error}")))?,
        eew_domain::EndpointId::new(format!("fixture-{identity}"))
            .map_err(|error| fixture_error(format!("metadata endpoint failed: {error}")))?,
        TransportSessionId::new(format!("fixture-{identity}-session"))
            .map_err(|error| fixture_error(format!("metadata session failed: {error}")))?,
        ServerReceiptTimestamp::new(
            UtcTimestamp::from_unix_nanos(1_788_220_800_000_000_000)
                .map_err(|error| fixture_error(format!("metadata receipt failed: {error}")))?,
        ),
        format!("https://example.invalid/exp0018/{identity}.xml"),
    )
    .map_err(|error| fixture_error(format!("metadata provenance failed: {error}")))?;
    admit_stationxml(bytes, provenance, StationXmlLimits::default())
        .map_err(|error| fixture_error(format!("StationXML admission failed: {error}")))
}

fn generated_file(relative_path: &str, kind: &'static str, bytes: Vec<u8>) -> GeneratedFile {
    GeneratedFile {
        descriptor: BundleFile {
            relative_path: relative_path.to_owned(),
            kind,
            bytes: bytes.len(),
            sha256: sha256(&bytes),
        },
        bytes,
    }
}

fn file_sha(files: &[GeneratedFile], relative_path: &str) -> Result<String, TaskError> {
    files
        .iter()
        .find(|file| file.descriptor.relative_path == relative_path)
        .map(|file| file.descriptor.sha256.clone())
        .ok_or_else(|| fixture_error(format!("fixture file {relative_path} is absent")))
}

fn domain_hash<T: Serialize>(domain: &[u8], value: &T) -> Result<String, TaskError> {
    let encoded = serde_json::to_vec(value).map_err(|error| {
        fixture_error(format!("fixture identity serialization failed: {error}"))
    })?;
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update(encoded);
    Ok(hex::encode(hasher.finalize()))
}

fn sha256(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn encode_pretty<T: Serialize>(value: &T) -> Result<Vec<u8>, TaskError> {
    let mut encoded = serde_json::to_vec_pretty(value)
        .map_err(|error| fixture_error(format!("fixture serialization failed: {error}")))?;
    encoded.push(b'\n');
    Ok(encoded)
}

fn write_bundle(output: &Path, bundle: &FixtureBundle) -> Result<(), TaskError> {
    let parent = output
        .parent()
        .ok_or_else(|| fixture_error("fixture output has no parent"))?;
    let name = output
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| fixture_error("fixture output name is not UTF-8"))?;
    let temporary = parent.join(format!(".{name}.{}.tmp", std::process::id()));
    if temporary.exists() {
        return Err(fixture_error("fixture temporary directory already exists"));
    }
    fs::create_dir(&temporary)
        .map_err(|error| fixture_error(format!("could not create fixture temporary: {error}")))?;
    let result = (|| -> Result<(), TaskError> {
        for file in &bundle.files {
            let path = temporary.join(&file.descriptor.relative_path);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).map_err(|error| {
                    fixture_error(format!("could not create fixture directory: {error}"))
                })?;
            }
            write_new(&path, &file.bytes)?;
        }
        write_new(&temporary.join("manifest.json"), &bundle.manifest)?;
        fs::rename(&temporary, output)
            .map_err(|error| fixture_error(format!("could not publish fixture: {error}")))?;
        Ok(())
    })();
    if result.is_err() && temporary.exists() {
        let _cleanup = fs::remove_dir_all(&temporary);
    }
    result
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<(), TaskError> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| fixture_error(format!("could not create {}: {error}", path.display())))?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| fixture_error(format!("could not sync {}: {error}", path.display())))?;
    let observed = fs::read(path)
        .map_err(|error| fixture_error(format!("could not verify {}: {error}", path.display())))?;
    if observed != bytes {
        return Err(fixture_error(format!(
            "fixture readback changed {}",
            path.display()
        )));
    }
    Ok(())
}

fn fixture_error(message: impl Into<String>) -> TaskError {
    TaskError::Exp0018PublicFixture(message.into())
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use super::*;

    #[test]
    fn fixture_is_deterministic_and_covers_every_profile_and_both_units()
    -> Result<(), Box<dyn Error>> {
        let first = build_fixture()?;
        let second = build_fixture()?;
        assert_eq!(first.manifest, second.manifest);
        assert_eq!(first.files.len(), second.files.len());
        for (left, right) in first.files.iter().zip(&second.files) {
            assert_eq!(
                left.descriptor.relative_path,
                right.descriptor.relative_path
            );
            assert_eq!(left.bytes, right.bytes);
        }
        let admitted = first
            .files
            .iter()
            .find(|file| file.descriptor.relative_path == "admitted-integers.json")
            .ok_or("admitted artifact is absent")?;
        let value: serde_json::Value = serde_json::from_slice(&admitted.bytes)?;
        let scenarios = value["scenarios"]
            .as_array()
            .ok_or("admitted scenarios are absent")?;
        let profiles = scenarios
            .iter()
            .flat_map(|scenario| scenario["records"].as_array().into_iter().flatten())
            .filter_map(|record| record["normalized_profile_id"].as_str())
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(profiles, REQUIRED_PROFILES.into_iter().collect());
        let units = scenarios
            .iter()
            .flat_map(|scenario| scenario["records"].as_array().into_iter().flatten())
            .filter_map(|record| record["declared_input_unit"].as_str())
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(units, std::collections::BTreeSet::from(["M/S", "M/S**2"]));
        Ok(())
    }

    #[test]
    fn output_is_atomic_no_clobber_and_outside_git() -> Result<(), Box<dyn Error>> {
        let root = tempfile::tempdir()?;
        let output = root.path().join("fixture");
        let bundle = build_fixture()?;
        write_bundle(&output, &bundle)?;
        assert!(output.join("manifest.json").is_file());
        assert!(write_bundle(&output, &bundle).is_err());
        Ok(())
    }
}
