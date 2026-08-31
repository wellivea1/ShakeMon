use std::{
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Command,
};

use eew_ingest::{
    AdmittedMiniSeedRecord, MiniSeedEncoding, MiniSeedLimits, MiniSeedSamples, MiniSeedVersion,
    admit_miniseed,
};
use miniseed_rs::{ByteOrder, EncodingFormat, MseedRecord, NanoTime, Samples, encode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::TaskError;

const CORPUS_SCHEMA: &str = "eew-miniseed-differential-corpus-v1";
const CORPUS_ID: &str = "project-synthetic-miniseed-v1";
const GENERATOR_NAME: &str = "miniseed-rs";
const GENERATOR_VERSION: &str = "0.2.1";
const LIBMSEED_NAME: &str = "EarthScope libmseed";
const LIBMSEED_VERSION: &str = "3.5.4";
const LIBMSEED_TAG: &str = "v3.5.4";
const LIBMSEED_COMMIT: &str = "d6e6ad306de5b7bdde072e5a5e3d58ddcc11abd8";
const LIBMSEED_LICENSE: &str = "Apache-2.0";
const OBSERVATIONS_FILE: &str = "official-libmseed-3.5.4-observations.json";
const ORACLE_SCHEMA: &str = "eew-libmseed-oracle-observation-v1";
const SNAPSHOT_SCHEMA: &str = "eew-libmseed-observation-snapshot-v1";
const DEFAULT_CORPUS_RELATIVE: &str = "tests/fixtures/miniseed-differential/v1";
const ORACLE_SOURCE_RELATIVE: &str = "tools/libmseed-reference/oracle.c";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Relation {
    EquivalentAccept,
    BothReject,
    ProjectStricter,
    ReferenceCrashProjectReject,
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
struct GeneratorPin {
    name: String,
    version: String,
    role: String,
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
struct ReferencePin {
    name: String,
    version: String,
    tag: String,
    commit: String,
    license: String,
    role: String,
    observations_file: String,
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
struct CaseManifest {
    id: String,
    file: String,
    description: String,
    sha256: String,
    length: usize,
    relation: Relation,
    #[serde(skip_serializing_if = "Option::is_none")]
    expected_project_error: Option<String>,
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
struct CorpusManifest {
    schema: String,
    corpus_id: String,
    generator: GeneratorPin,
    official_reference: ReferencePin,
    cases: Vec<CaseManifest>,
}

struct CaseDefinition {
    id: &'static str,
    description: &'static str,
    relation: Relation,
    expected_project_error: Option<String>,
    bytes: Vec<u8>,
}

pub fn run<I>(root: &Path, mut arguments: I) -> Result<(), TaskError>
where
    I: Iterator<Item = OsString>,
{
    let action = arguments.next().ok_or(TaskError::Usage)?;
    match action.to_string_lossy().as_ref() {
        "generate" => {
            let output = required_single_path(arguments, "--output")?;
            generate_corpus(&output)
        }
        "observe" => {
            let options = parse_external_options(arguments, true)?;
            let output = options.output.ok_or(TaskError::Usage)?;
            let oracle = options.oracle.ok_or(TaskError::Usage)?;
            let libmseed_source = options.libmseed_source.ok_or(TaskError::Usage)?;
            observe(root, &oracle, &libmseed_source, &output)
        }
        "verify" => {
            let options = parse_external_options(arguments, false)?;
            verify(
                root,
                options.oracle.as_deref(),
                options.libmseed_source.as_deref(),
            )
        }
        _ => Err(TaskError::Usage),
    }
}

pub fn verify_committed(root: &Path) -> Result<(), TaskError> {
    verify(root, None, None)
}

fn generate_corpus(output: &Path) -> Result<(), TaskError> {
    if output.exists() {
        return Err(differential(format!(
            "refusing to replace existing corpus output {}",
            output.display()
        )));
    }
    let records = output.join("records");
    fs::create_dir_all(&records)
        .map_err(|error| differential(format!("create {}: {error}", records.display())))?;

    let definitions = case_definitions()?;
    let cases = definitions
        .iter()
        .map(|definition| {
            let file = format!("records/{}.mseed", definition.id);
            write_new(&output.join(&file), &definition.bytes)?;
            Ok(CaseManifest {
                id: definition.id.to_owned(),
                file,
                description: definition.description.to_owned(),
                sha256: sha256_hex(&definition.bytes),
                length: definition.bytes.len(),
                relation: definition.relation,
                expected_project_error: definition.expected_project_error.clone(),
            })
        })
        .collect::<Result<Vec<_>, TaskError>>()?;
    let manifest = expected_manifest(cases);
    let mut serialized = serde_json::to_vec_pretty(&manifest)
        .map_err(|error| differential(format!("serialize corpus manifest: {error}")))?;
    serialized.push(b'\n');
    write_new(&output.join("manifest.json"), &serialized)?;
    writeln!(
        std::io::stdout().lock(),
        "generated {} registered miniSEED cases at {}",
        manifest.cases.len(),
        output.display()
    )
    .map_err(|error| differential(format!("write generation diagnostic: {error}")))?;
    Ok(())
}

fn expected_manifest(cases: Vec<CaseManifest>) -> CorpusManifest {
    CorpusManifest {
        schema: CORPUS_SCHEMA.to_owned(),
        corpus_id: CORPUS_ID.to_owned(),
        generator: GeneratorPin {
            name: GENERATOR_NAME.to_owned(),
            version: GENERATOR_VERSION.to_owned(),
            role: "fixture serialization only; never the differential oracle".to_owned(),
        },
        official_reference: ReferencePin {
            name: LIBMSEED_NAME.to_owned(),
            version: LIBMSEED_VERSION.to_owned(),
            tag: LIBMSEED_TAG.to_owned(),
            commit: LIBMSEED_COMMIT.to_owned(),
            license: LIBMSEED_LICENSE.to_owned(),
            role: "external non-production differential oracle".to_owned(),
            observations_file: OBSERVATIONS_FILE.to_owned(),
        },
        cases,
    }
}

fn case_definitions() -> Result<Vec<CaseDefinition>, TaskError> {
    let mut cases = Vec::new();
    cases.push(accepted(
        "v2-int16-big",
        "miniSEED 2 INT16 big-endian boundary values",
        encoded(v2_record(
            EncodingFormat::Int16,
            ByteOrder::Big,
            Samples::Int(vec![i32::from(i16::MIN), -1, 0, 1, i32::from(i16::MAX)]),
        ))?,
    ));

    let mut corrected = encoded(v2_record(
        EncodingFormat::Int32,
        ByteOrder::Little,
        Samples::Int(vec![1, -2, 3, -4, 100_000, -100_000]),
    ))?;
    corrected[40..44].copy_from_slice(&10_i32.to_be_bytes());
    corrected[61] = (-5_i8).to_ne_bytes()[0];
    cases.push(accepted(
        "v2-int32-little-corrected",
        "miniSEED 2 INT32 little-endian with unapplied fixed and microsecond corrections",
        corrected,
    ));
    cases.push(accepted(
        "v2-float32-big",
        "miniSEED 2 FLOAT32 big-endian finite values including negative zero",
        encoded(v2_record(
            EncodingFormat::Float32,
            ByteOrder::Big,
            Samples::Float(vec![-0.0, 1.5, -2.25, 16.125]),
        ))?,
    ));
    cases.push(accepted(
        "v2-float64-little",
        "miniSEED 2 FLOAT64 little-endian finite values",
        encoded(v2_record(
            EncodingFormat::Float64,
            ByteOrder::Little,
            Samples::Double(vec![0.0, 1.5, -2.25, 1024.125]),
        ))?,
    ));
    cases.push(accepted(
        "v2-steim1-big",
        "miniSEED 2 Steim-1 big-endian signed differences",
        encoded(v2_record(
            EncodingFormat::Steim1,
            ByteOrder::Big,
            Samples::Int(steim_samples()),
        ))?,
    ));
    cases.push(accepted(
        "v2-steim2-little",
        "miniSEED 2 Steim-2 little-endian signed differences",
        encoded(v2_record(
            EncodingFormat::Steim2,
            ByteOrder::Little,
            Samples::Int(steim_samples()),
        ))?,
    ));
    cases.push(accepted(
        "v2-steim2-big-multiframe",
        "miniSEED 2 Steim-2 big-endian multi-frame signed differences",
        encoded(v2_record(
            EncodingFormat::Steim2,
            ByteOrder::Big,
            Samples::Int(steim_multiframe_samples()),
        ))?,
    ));

    cases.push(accepted(
        "v3-int16",
        "miniSEED 3 INT16 boundary values",
        encoded(v3_record(
            EncodingFormat::Int16,
            Samples::Int(vec![i32::from(i16::MIN), -1, 0, 1, i32::from(i16::MAX)]),
        ))?,
    ));
    let mut v3_int32 = v3_record(EncodingFormat::Int32, Samples::Int(vec![10, 20, 30, 40]));
    v3_int32.sample_rate = -0.01;
    v3_int32.publication_version = 2;
    v3_int32.flags = 4;
    v3_int32.extra_headers = valid_extra_headers();
    cases.push(accepted(
        "v3-int32-negative-period",
        "miniSEED 3 INT32 negative period, flags, publication version, CRC, and JSON headers",
        encoded(v3_int32)?,
    ));
    cases.push(accepted(
        "v3-float32",
        "miniSEED 3 FLOAT32 finite values including negative zero",
        encoded(v3_record(
            EncodingFormat::Float32,
            Samples::Float(vec![-0.0, 1.5, -2.25, 16.125]),
        ))?,
    ));
    cases.push(accepted(
        "v3-float64",
        "miniSEED 3 FLOAT64 finite values",
        encoded(v3_record(
            EncodingFormat::Float64,
            Samples::Double(vec![0.0, 1.5, -2.25, 1024.125]),
        ))?,
    ));
    cases.push(accepted(
        "v3-steim1",
        "miniSEED 3 Steim-1 signed differences",
        encoded(v3_record(
            EncodingFormat::Steim1,
            Samples::Int(steim_samples()),
        ))?,
    ));
    cases.push(accepted(
        "v3-steim2",
        "miniSEED 3 Steim-2 signed differences",
        encoded(v3_record(
            EncodingFormat::Steim2,
            Samples::Int(steim_samples()),
        ))?,
    ));

    add_rejection_cases(&mut cases)?;
    Ok(cases)
}

fn accepted(id: &'static str, description: &'static str, bytes: Vec<u8>) -> CaseDefinition {
    CaseDefinition {
        id,
        description,
        relation: Relation::EquivalentAccept,
        expected_project_error: None,
        bytes,
    }
}

fn rejected(
    id: &'static str,
    description: &'static str,
    relation: Relation,
    expected_project_error: impl Into<String>,
    bytes: Vec<u8>,
) -> CaseDefinition {
    CaseDefinition {
        id,
        description,
        relation,
        expected_project_error: Some(expected_project_error.into()),
        bytes,
    }
}

fn v2_record(encoding: EncodingFormat, byte_order: ByteOrder, samples: Samples) -> MseedRecord {
    let mut record = MseedRecord::new()
        .with_nslc("XF", "DIF01", "00", "HHZ")
        .with_start_time(start_time())
        .with_sample_rate(100.0)
        .with_encoding(encoding)
        .with_samples(samples)
        .with_clock_locked(true)
        .with_timing_quality(95);
    record.byte_order = byte_order;
    record
}

fn v3_record(encoding: EncodingFormat, samples: Samples) -> MseedRecord {
    MseedRecord::new_v3()
        .with_nslc("XF", "DIF01", "00", "HHZ")
        .with_start_time(start_time())
        .with_sample_rate(100.0)
        .with_encoding(encoding)
        .with_samples(samples)
}

fn start_time() -> NanoTime {
    NanoTime {
        year: 2026,
        day: 226,
        hour: 1,
        minute: 2,
        second: 3,
        nanosecond: 400_000_000,
    }
}

fn valid_extra_headers() -> String {
    serde_json::json!({"FDSN":{"Time":{"Quality":95}}}).to_string()
}

fn steim_samples() -> Vec<i32> {
    vec![
        1000, 1001, 999, 1004, 998, 1010, 1011, 1005, 1005, 1020, 1000, 995,
    ]
}

fn steim_multiframe_samples() -> Vec<i32> {
    let deltas = [
        1, -2, 7, -8, 15, -16, 31, -32, 127, -128, 511, -512, 16_383, -16_384, 100_000, -100_000,
    ];
    let mut value = 123_456_i32;
    (0..200)
        .map(|index| {
            value += deltas[index % deltas.len()];
            value
        })
        .collect()
}

fn encoded(record: MseedRecord) -> Result<Vec<u8>, TaskError> {
    encode(&record).map_err(|error| differential(format!("encode synthetic record: {error}")))
}

fn add_rejection_cases(cases: &mut Vec<CaseDefinition>) -> Result<(), TaskError> {
    let baseline_v2 = encoded(v2_record(
        EncodingFormat::Int32,
        ByteOrder::Big,
        Samples::Int(vec![1, -2, 3, -4]),
    ))?;

    let mut cyclic = baseline_v2.clone();
    cyclic[50..52].copy_from_slice(&48_u16.to_be_bytes());
    cases.push(rejected(
        "v2-cyclic-blockette",
        "miniSEED 2 backward Blockette 1000 link",
        Relation::ProjectStricter,
        "invalid miniSEED blockette chain: next offset is zero, backward, cyclic, or outside the blockette area",
        cyclic,
    ));

    let mut unsupported = baseline_v2.clone();
    unsupported[52] = 99;
    cases.push(rejected(
        "v2-unsupported-encoding",
        "miniSEED 2 unknown encoding code 99",
        Relation::BothReject,
        "unsupported miniSEED encoding code 99",
        unsupported,
    ));

    let mut leap_second = baseline_v2.clone();
    leap_second[26] = 60;
    cases.push(rejected(
        "v2-leap-second",
        "miniSEED 2 preserved leap-second timestamp outside semantic time support",
        Relation::ProjectStricter,
        "miniSEED leap-second timestamp is preserved in raw capture but unsupported for semantic admission",
        leap_second,
    ));

    let mut wrong_length = baseline_v2.clone();
    wrong_length[54] = 10;
    cases.push(rejected(
        "v2-declared-length-too-large",
        "miniSEED 2 Blockette 1000 declares 1024 bytes but only 512 are present",
        Relation::ReferenceCrashProjectReject,
        "miniSEED record is truncated: expected at least 1024 bytes, received 512",
        wrong_length,
    ));

    let mut impossible_samples = baseline_v2;
    impossible_samples[30..32].copy_from_slice(&300_u16.to_be_bytes());
    cases.push(rejected(
        "v2-impossible-sample-capacity",
        "miniSEED 2 sample count exceeds the uncompressed payload capacity",
        Relation::BothReject,
        "miniSEED encoding 3 cannot contain 300 samples in 448 bytes",
        impossible_samples,
    ));

    let baseline_v3 = encoded(v3_record(
        EncodingFormat::Int32,
        Samples::Int(vec![1, -2, 3, -4]),
    ))?;
    let mut corrupt_crc = baseline_v3.clone();
    let last = corrupt_crc
        .last_mut()
        .ok_or_else(|| differential("generated v3 record was empty"))?;
    *last ^= 1;
    cases.push(rejected(
        "v3-corrupt-crc",
        "miniSEED 3 payload corruption without CRC repair",
        Relation::BothReject,
        "miniSEED 3 CRC-32C verification failed",
        corrupt_crc,
    ));

    let mut trailing = baseline_v3;
    let expected_length = trailing.len();
    trailing.push(0);
    let actual_length = trailing.len();
    cases.push(rejected(
        "v3-trailing-byte",
        "miniSEED 3 complete record followed by an unframed byte",
        Relation::ProjectStricter,
        format!(
            "miniSEED record has trailing bytes: expected {expected_length}, received {actual_length}"
        ),
        trailing,
    ));

    let mut array_headers = v3_record(EncodingFormat::Int32, Samples::Int(vec![1, 2, 3, 4]));
    array_headers.extra_headers = "[]".to_owned();
    cases.push(rejected(
        "v3-non-object-extra-headers",
        "miniSEED 3 syntactically valid JSON extra headers with a non-object root",
        Relation::ProjectStricter,
        "invalid miniSEED extra_headers: top-level JSON value is not an object",
        encoded(array_headers)?,
    ));

    let mut non_profile_sid = encoded(v3_record(
        EncodingFormat::Int32,
        Samples::Int(vec![1, 2, 3, 4]),
    ))?;
    let network_offset = 45;
    if non_profile_sid.get(network_offset) != Some(&b'X') {
        return Err(differential(
            "generated v3 SID did not have the registered network offset",
        ));
    }
    non_profile_sid[network_offset] = b'x';
    let _crc = miniseed_rs::crc::compute_v3_crc(&mut non_profile_sid);
    cases.push(rejected(
        "v3-lowercase-network",
        "miniSEED 3 FDSN waveform SID outside the project uppercase profile",
        Relation::ProjectStricter,
        "invalid miniSEED network: source component is outside the uppercase-alphanumeric waveform profile",
        non_profile_sid,
    ));

    let non_finite = encoded(v3_record(
        EncodingFormat::Float32,
        Samples::Float(vec![f32::NAN]),
    ))?;
    cases.push(rejected(
        "v3-non-finite-sample",
        "miniSEED 3 FLOAT32 NaN sample",
        Relation::ProjectStricter,
        "decoded miniSEED floating-point samples contain a non-finite value",
        non_finite,
    ));
    Ok(())
}

struct ExternalOptions {
    oracle: Option<PathBuf>,
    libmseed_source: Option<PathBuf>,
    output: Option<PathBuf>,
}

fn parse_external_options<I>(
    mut arguments: I,
    require_output: bool,
) -> Result<ExternalOptions, TaskError>
where
    I: Iterator<Item = OsString>,
{
    let mut options = ExternalOptions {
        oracle: None,
        libmseed_source: None,
        output: None,
    };
    while let Some(flag) = arguments.next() {
        let value = arguments.next().ok_or(TaskError::Usage)?;
        match flag.to_string_lossy().as_ref() {
            "--oracle" if options.oracle.is_none() => options.oracle = Some(PathBuf::from(value)),
            "--libmseed-source" if options.libmseed_source.is_none() => {
                options.libmseed_source = Some(PathBuf::from(value));
            }
            "--output" if require_output && options.output.is_none() => {
                options.output = Some(PathBuf::from(value));
            }
            _ => return Err(TaskError::Usage),
        }
    }
    if options.oracle.is_some() != options.libmseed_source.is_some()
        || require_output
            && (options.oracle.is_none()
                || options.libmseed_source.is_none()
                || options.output.is_none())
    {
        return Err(TaskError::Usage);
    }
    Ok(options)
}

fn required_single_path<I>(mut arguments: I, expected_flag: &str) -> Result<PathBuf, TaskError>
where
    I: Iterator<Item = OsString>,
{
    let flag = arguments.next().ok_or(TaskError::Usage)?;
    let value = arguments.next().ok_or(TaskError::Usage)?;
    if flag != OsStr::new(expected_flag) || arguments.next().is_some() {
        return Err(TaskError::Usage);
    }
    Ok(PathBuf::from(value))
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<(), TaskError> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| differential(format!("create {}: {error}", path.display())))?;
    file.write_all(bytes)
        .map_err(|error| differential(format!("write {}: {error}", path.display())))?;
    file.sync_all()
        .map_err(|error| differential(format!("sync {}: {error}", path.display())))
}

fn read_bounded(path: &Path, maximum: u64) -> Result<Vec<u8>, TaskError> {
    let file = fs::File::open(path)
        .map_err(|error| differential(format!("open {}: {error}", path.display())))?;
    let read_limit = maximum
        .checked_add(1)
        .ok_or_else(|| differential("bounded read limit overflow"))?;
    let mut bytes = Vec::new();
    file.take(read_limit)
        .read_to_end(&mut bytes)
        .map_err(|error| differential(format!("read {}: {error}", path.display())))?;
    if u64::try_from(bytes.len()).map_err(|_| differential("read length overflow"))? > maximum {
        return Err(differential(format!(
            "{} is {} bytes, above the {} byte bound",
            path.display(),
            bytes.len(),
            maximum
        )));
    }
    Ok(bytes)
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn sha256_canonical_lf_text(bytes: &[u8]) -> String {
    let mut digest = Sha256::new();
    let mut cursor = 0;
    while cursor < bytes.len() {
        if bytes[cursor] == b'\r' && bytes.get(cursor + 1) == Some(&b'\n') {
            digest.update(b"\n");
            cursor += 2;
        } else {
            digest.update([bytes[cursor]]);
            cursor += 1;
        }
    }
    hex::encode(digest.finalize())
}

fn differential(message: impl Into<String>) -> TaskError {
    TaskError::Differential(message.into())
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
struct OracleObservation {
    schema: String,
    libmseed_version: String,
    #[serde(flatten)]
    result: OracleResult,
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum OracleResult {
    Accept {
        input_length: u64,
        record_length: i32,
        sid: String,
        format_version: u8,
        flags: u8,
        start_time_unix_nanos: i64,
        wire_sample_rate_bits: String,
        effective_sample_rate_bits: String,
        encoding: i16,
        publication_version: u8,
        sample_count: i64,
        crc: u32,
        extra_headers: Option<String>,
        data_length: u32,
        unpacked_samples: i64,
        sample_type: String,
        sample_values: Vec<Value>,
        end_time_unix_nanos: i64,
        sample_period_nanos: i64,
    },
    Reject {
        input_length: u64,
        error_code: i32,
        error: String,
    },
    ReferenceCrash {
        input_length: u64,
        termination: String,
        stderr: String,
    },
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
struct ObservationEntry {
    case_id: String,
    observation: OracleObservation,
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
struct ObservationSnapshot {
    schema: String,
    corpus_id: String,
    manifest_sha256: String,
    oracle_source_sha256: String,
    library_name: String,
    library_version: String,
    library_tag: String,
    library_commit: String,
    observations: Vec<ObservationEntry>,
}

#[derive(Clone, Copy, Default)]
struct VerdictCounts {
    equivalent_accept: usize,
    both_reject: usize,
    project_stricter: usize,
    reference_crash_project_reject: usize,
}

fn observe(
    root: &Path,
    oracle: &Path,
    libmseed_source: &Path,
    output: &Path,
) -> Result<(), TaskError> {
    verify_libmseed_source_pin(libmseed_source)?;
    let corpus_dir = root.join(DEFAULT_CORPUS_RELATIVE);
    let (manifest, manifest_bytes) = load_and_validate_corpus(&corpus_dir)?;
    let observations = collect_oracle_observations(oracle, &corpus_dir, &manifest)?;
    let counts = evaluate_relations(&corpus_dir, &manifest, &observations)?;
    let oracle_source = read_bounded(&root.join(ORACLE_SOURCE_RELATIVE), 1024 * 1024)?;
    let snapshot = ObservationSnapshot {
        schema: SNAPSHOT_SCHEMA.to_owned(),
        corpus_id: CORPUS_ID.to_owned(),
        manifest_sha256: sha256_hex(&manifest_bytes),
        oracle_source_sha256: sha256_canonical_lf_text(&oracle_source),
        library_name: LIBMSEED_NAME.to_owned(),
        library_version: LIBMSEED_VERSION.to_owned(),
        library_tag: LIBMSEED_TAG.to_owned(),
        library_commit: LIBMSEED_COMMIT.to_owned(),
        observations,
    };
    let mut bytes = serde_json::to_vec_pretty(&snapshot)
        .map_err(|error| differential(format!("serialize official observations: {error}")))?;
    bytes.push(b'\n');
    write_new(output, &bytes)?;
    print_verdict("recorded", &manifest, counts, Some(output))
}

fn verify(
    root: &Path,
    oracle: Option<&Path>,
    libmseed_source: Option<&Path>,
) -> Result<(), TaskError> {
    let corpus_dir = root.join(DEFAULT_CORPUS_RELATIVE);
    let (manifest, manifest_bytes) = load_and_validate_corpus(&corpus_dir)?;
    let snapshot_path = corpus_dir.join(OBSERVATIONS_FILE);
    let snapshot_bytes = read_bounded(&snapshot_path, 4 * 1024 * 1024)?;
    let snapshot: ObservationSnapshot = serde_json::from_slice(&snapshot_bytes)
        .map_err(|error| differential(format!("parse {}: {error}", snapshot_path.display())))?;
    validate_snapshot(root, &snapshot, &manifest, &manifest_bytes)?;
    let counts = evaluate_relations(&corpus_dir, &manifest, &snapshot.observations)?;

    if let (Some(oracle), Some(libmseed_source)) = (oracle, libmseed_source) {
        verify_libmseed_source_pin(libmseed_source)?;
        let fresh = collect_oracle_observations(oracle, &corpus_dir, &manifest)?;
        if fresh != snapshot.observations {
            return Err(differential(
                "fresh official libmseed observations differ from the committed snapshot",
            ));
        }
    }
    print_verdict("verified", &manifest, counts, None)
}

fn load_and_validate_corpus(corpus_dir: &Path) -> Result<(CorpusManifest, Vec<u8>), TaskError> {
    let manifest_path = corpus_dir.join("manifest.json");
    let manifest_bytes = read_bounded(&manifest_path, 1024 * 1024)?;
    let manifest: CorpusManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|error| differential(format!("parse {}: {error}", manifest_path.display())))?;

    let definitions = case_definitions()?;
    let expected_cases = definitions
        .iter()
        .map(|definition| CaseManifest {
            id: definition.id.to_owned(),
            file: format!("records/{}.mseed", definition.id),
            description: definition.description.to_owned(),
            sha256: sha256_hex(&definition.bytes),
            length: definition.bytes.len(),
            relation: definition.relation,
            expected_project_error: definition.expected_project_error.clone(),
        })
        .collect();
    let expected = expected_manifest(expected_cases);
    if manifest != expected {
        return Err(differential(
            "corpus manifest differs from the registered generator definition",
        ));
    }
    let mut canonical = serde_json::to_vec_pretty(&expected)
        .map_err(|error| differential(format!("serialize expected manifest: {error}")))?;
    canonical.push(b'\n');
    if manifest_bytes != canonical {
        return Err(differential(
            "corpus manifest bytes are not the canonical generated representation",
        ));
    }

    for (definition, case) in definitions.iter().zip(&manifest.cases) {
        let path = corpus_dir.join(&case.file);
        let bytes = read_bounded(&path, 1024 * 1024)?;
        if bytes != definition.bytes {
            return Err(differential(format!(
                "fixture {} differs from deterministic regeneration",
                case.id
            )));
        }
        if bytes.len() != case.length || sha256_hex(&bytes) != case.sha256 {
            return Err(differential(format!(
                "fixture {} length or SHA-256 differs from its manifest",
                case.id
            )));
        }
    }
    validate_fixture_file_set(corpus_dir, &manifest)?;
    Ok((manifest, manifest_bytes))
}

fn validate_fixture_file_set(
    corpus_dir: &Path,
    manifest: &CorpusManifest,
) -> Result<(), TaskError> {
    let expected = manifest
        .cases
        .iter()
        .map(|case| format!("{}.mseed", case.id))
        .collect::<BTreeSet<_>>();
    let records = corpus_dir.join("records");
    let actual = fs::read_dir(&records)
        .map_err(|error| differential(format!("read {}: {error}", records.display())))?
        .map(|entry| {
            let entry = entry.map_err(|error| {
                differential(format!(
                    "read directory entry in {}: {error}",
                    records.display()
                ))
            })?;
            let file_type = entry.file_type().map_err(|error| {
                differential(format!(
                    "stat directory entry {}: {error}",
                    entry.path().display()
                ))
            })?;
            if !file_type.is_file() {
                return Err(differential(format!(
                    "non-file entry found in fixture records: {}",
                    entry.path().display()
                )));
            }
            entry
                .file_name()
                .into_string()
                .map_err(|_| differential("fixture record filename is not Unicode"))
        })
        .collect::<Result<BTreeSet<_>, TaskError>>()?;
    if actual != expected {
        return Err(differential(
            "fixture record file set differs from the manifest",
        ));
    }
    Ok(())
}

fn validate_snapshot(
    root: &Path,
    snapshot: &ObservationSnapshot,
    manifest: &CorpusManifest,
    manifest_bytes: &[u8],
) -> Result<(), TaskError> {
    if snapshot.schema != SNAPSHOT_SCHEMA
        || snapshot.corpus_id != CORPUS_ID
        || snapshot.manifest_sha256 != sha256_hex(manifest_bytes)
        || snapshot.library_name != LIBMSEED_NAME
        || snapshot.library_version != LIBMSEED_VERSION
        || snapshot.library_tag != LIBMSEED_TAG
        || snapshot.library_commit != LIBMSEED_COMMIT
    {
        return Err(differential(
            "official observation snapshot has a schema, corpus, manifest, or library pin mismatch",
        ));
    }
    let source = read_bounded(&root.join(ORACLE_SOURCE_RELATIVE), 1024 * 1024)?;
    if snapshot.oracle_source_sha256 != sha256_canonical_lf_text(&source) {
        return Err(differential(
            "official observation snapshot does not match the tracked oracle source",
        ));
    }
    let expected_ids = manifest
        .cases
        .iter()
        .map(|case| case.id.as_str())
        .collect::<Vec<_>>();
    let actual_ids = snapshot
        .observations
        .iter()
        .map(|entry| entry.case_id.as_str())
        .collect::<Vec<_>>();
    if actual_ids != expected_ids {
        return Err(differential(
            "official observations do not exactly cover the ordered corpus case set",
        ));
    }
    Ok(())
}

fn collect_oracle_observations(
    oracle: &Path,
    corpus_dir: &Path,
    manifest: &CorpusManifest,
) -> Result<Vec<ObservationEntry>, TaskError> {
    if !oracle.is_file() {
        return Err(differential(format!(
            "official oracle executable does not exist: {}",
            oracle.display()
        )));
    }
    manifest
        .cases
        .iter()
        .map(|case| {
            let record = corpus_dir.join(&case.file);
            let output = Command::new(oracle)
                .arg(&record)
                .output()
                .map_err(|error| {
                    differential(format!("run official oracle for {}: {error}", case.id))
                })?;
            if output.stdout.len() > 1024 * 1024 || output.stderr.len() > 1024 * 1024 {
                return Err(differential(format!(
                    "official oracle output exceeded the one MiB bound for {}",
                    case.id
                )));
            }
            let observation = if output.status.success() {
                serde_json::from_slice(&output.stdout).map_err(|error| {
                    differential(format!(
                        "parse official oracle output for {}: {error}",
                        case.id
                    ))
                })?
            } else {
                if output.status.code() == Some(2) {
                    return Err(differential(format!(
                        "official oracle infrastructure failed for {}: {}",
                        case.id,
                        String::from_utf8_lossy(&output.stderr).trim()
                    )));
                }
                OracleObservation {
                    schema: ORACLE_SCHEMA.to_owned(),
                    libmseed_version: LIBMSEED_VERSION.to_owned(),
                    result: OracleResult::ReferenceCrash {
                        input_length: u64::try_from(case.length)
                            .map_err(|_| differential("fixture length overflow"))?,
                        termination: output.status.to_string(),
                        stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
                    },
                }
            };
            validate_oracle_identity(&case.id, &observation)?;
            Ok(ObservationEntry {
                case_id: case.id.clone(),
                observation,
            })
        })
        .collect()
}

fn validate_oracle_identity(
    case_id: &str,
    observation: &OracleObservation,
) -> Result<(), TaskError> {
    if observation.schema != ORACLE_SCHEMA || observation.libmseed_version != LIBMSEED_VERSION {
        return Err(differential(format!(
            "official oracle schema or library version mismatch for {case_id}"
        )));
    }
    Ok(())
}

fn verify_libmseed_source_pin(source: &Path) -> Result<(), TaskError> {
    if !source.is_dir() {
        return Err(differential(format!(
            "libmseed source directory does not exist: {}",
            source.display()
        )));
    }
    let commit = git_text(source, &["rev-parse", "HEAD"])?;
    if commit != LIBMSEED_COMMIT {
        return Err(differential(format!(
            "libmseed source commit is {commit}, expected {LIBMSEED_COMMIT}"
        )));
    }
    let tag = git_text(source, &["describe", "--exact-match", "--tags", "HEAD"])?;
    if tag != LIBMSEED_TAG {
        return Err(differential(format!(
            "libmseed source tag is {tag}, expected {LIBMSEED_TAG}"
        )));
    }
    let status = git_text(source, &["status", "--porcelain", "--untracked-files=no"])?;
    if !status.is_empty() {
        return Err(differential("libmseed source checkout has tracked changes"));
    }
    let header = read_bounded(&source.join("libmseed.h"), 1024 * 1024)?;
    let quote = char::from(34);
    let expected_define = format!("#define LIBMSEED_VERSION {quote}{LIBMSEED_VERSION}{quote}");
    if !String::from_utf8_lossy(&header).contains(&expected_define) {
        return Err(differential(
            "libmseed header does not contain the expected version definition",
        ));
    }
    Ok(())
}

fn git_text(source: &Path, arguments: &[&str]) -> Result<String, TaskError> {
    let output = Command::new("git")
        .arg("-C")
        .arg(source)
        .args(arguments)
        .output()
        .map_err(|error| differential(format!("run git for {}: {error}", source.display())))?;
    if output.stdout.len() > 1024 * 1024 || output.stderr.len() > 1024 * 1024 {
        return Err(differential("git pin-check output exceeded one MiB"));
    }
    if !output.status.success() {
        return Err(differential(format!(
            "git {} failed for {} with {}: {}",
            arguments.join(" "),
            source.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    String::from_utf8(output.stdout)
        .map(|text| text.trim().to_owned())
        .map_err(|_| differential("git pin-check output was not UTF-8"))
}

fn evaluate_relations(
    corpus_dir: &Path,
    manifest: &CorpusManifest,
    observations: &[ObservationEntry],
) -> Result<VerdictCounts, TaskError> {
    if observations.len() != manifest.cases.len() {
        return Err(differential(
            "official observation count differs from the manifest case count",
        ));
    }
    let mut counts = VerdictCounts::default();
    for (case, entry) in manifest.cases.iter().zip(observations) {
        if case.id != entry.case_id {
            return Err(differential(format!(
                "official observation order mismatch at {}",
                case.id
            )));
        }
        validate_oracle_identity(&case.id, &entry.observation)?;
        let bytes = read_bounded(&corpus_dir.join(&case.file), 1024 * 1024)?;
        validate_oracle_input_length(&case.id, bytes.len(), &entry.observation.result)?;
        let project = admit_miniseed(&bytes, MiniSeedLimits::default());
        match case.relation {
            Relation::EquivalentAccept => {
                let official = match &entry.observation.result {
                    OracleResult::Accept { .. } => &entry.observation.result,
                    OracleResult::Reject { .. } | OracleResult::ReferenceCrash { .. } => {
                        return Err(differential(format!(
                            "{} was registered equivalent_accept but official libmseed did not accept it",
                            case.id
                        )));
                    }
                };
                let admitted = project.map_err(|error| {
                    differential(format!(
                        "{} was registered equivalent_accept but project admission rejected it: {error}",
                        case.id
                    ))
                })?;
                compare_accepted(&case.id, &admitted, official)?;
                counts.equivalent_accept += 1;
            }
            Relation::BothReject => {
                if !matches!(entry.observation.result, OracleResult::Reject { .. }) {
                    return Err(differential(format!(
                        "{} was registered both_reject but official libmseed accepted it",
                        case.id
                    )));
                }
                validate_project_rejection(case, project)?;
                counts.both_reject += 1;
            }
            Relation::ProjectStricter => {
                if !matches!(entry.observation.result, OracleResult::Accept { .. }) {
                    return Err(differential(format!(
                        "{} was registered project_stricter but official libmseed rejected it",
                        case.id
                    )));
                }
                validate_project_rejection(case, project)?;
                counts.project_stricter += 1;
            }
            Relation::ReferenceCrashProjectReject => {
                if !matches!(
                    entry.observation.result,
                    OracleResult::ReferenceCrash { .. }
                ) {
                    return Err(differential(format!(
                        "{} was registered reference_crash_project_reject but the reference did not crash",
                        case.id
                    )));
                }
                validate_project_rejection(case, project)?;
                counts.reference_crash_project_reject += 1;
            }
        }
    }
    Ok(counts)
}

fn validate_oracle_input_length(
    case_id: &str,
    actual: usize,
    result: &OracleResult,
) -> Result<(), TaskError> {
    let observed = match result {
        OracleResult::Accept { input_length, .. }
        | OracleResult::Reject { input_length, .. }
        | OracleResult::ReferenceCrash { input_length, .. } => *input_length,
    };
    if observed != u64::try_from(actual).map_err(|_| differential("fixture length overflow"))? {
        return Err(differential(format!(
            "official oracle input length mismatch for {case_id}"
        )));
    }
    Ok(())
}

fn validate_project_rejection(
    case: &CaseManifest,
    project: Result<AdmittedMiniSeedRecord, eew_ingest::MiniSeedError>,
) -> Result<(), TaskError> {
    let error = match project {
        Ok(_) => {
            return Err(differential(format!(
                "{} was registered as a project rejection but project admission accepted it",
                case.id
            )));
        }
        Err(error) => error,
    };
    let expected = case.expected_project_error.as_deref().ok_or_else(|| {
        differential(format!(
            "{} is a rejection without a registered project error",
            case.id
        ))
    })?;
    if error.to_string() != expected {
        return Err(differential(format!(
            "{} project rejection changed: expected `{expected}`, observed `{error}`",
            case.id
        )));
    }
    Ok(())
}

fn compare_accepted(
    case_id: &str,
    admitted: &AdmittedMiniSeedRecord,
    official: &OracleResult,
) -> Result<(), TaskError> {
    let OracleResult::Accept {
        record_length,
        sid,
        format_version,
        flags,
        start_time_unix_nanos,
        wire_sample_rate_bits,
        effective_sample_rate_bits,
        encoding,
        publication_version,
        sample_count,
        extra_headers,
        unpacked_samples,
        sample_type,
        sample_values,
        end_time_unix_nanos,
        sample_period_nanos,
        ..
    } = official
    else {
        return Err(differential(format!(
            "official result for {case_id} was not accepted"
        )));
    };

    let project_length = i32::try_from(admitted.raw_record().len())
        .map_err(|_| differential("admitted record length exceeds i32"))?;
    require_match(case_id, "record_length", project_length == *record_length)?;
    require_match(
        case_id,
        "source_identifier",
        admitted.source().source().canonical() == sid,
    )?;
    require_match(
        case_id,
        "format_version",
        version_code(admitted.version()) == *format_version,
    )?;
    require_match(
        case_id,
        "start_time",
        admitted.start_time_utc().unix_nanos() == *start_time_unix_nanos,
    )?;
    require_match(
        case_id,
        "wire_sample_rate",
        f64_bits(admitted.wire_sample_rate()) == *wire_sample_rate_bits,
    )?;
    require_match(
        case_id,
        "effective_sample_rate",
        f64_bits(admitted.effective_sample_rate_hz()) == *effective_sample_rate_bits,
    )?;
    require_match(
        case_id,
        "encoding",
        encoding_code(admitted.encoding()) == *encoding,
    )?;

    let project_count = i64::try_from(admitted.samples().len())
        .map_err(|_| differential("admitted sample count exceeds i64"))?;
    require_match(case_id, "sample_count", project_count == *sample_count)?;
    require_match(
        case_id,
        "unpacked_sample_count",
        project_count == *unpacked_samples,
    )?;
    let (project_type, project_values) = project_sample_values(admitted.samples());
    require_match(case_id, "sample_type", project_type == *sample_type)?;
    require_match(case_id, "sample_values", project_values == *sample_values)?;

    if admitted.version() == MiniSeedVersion::V3 {
        require_match(
            case_id,
            "flags",
            admitted.timing_quality().v3_flags == *flags,
        )?;
        require_match(
            case_id,
            "publication_version",
            admitted.publication_version() == Some(*publication_version),
        )?;
        require_match(
            case_id,
            "extra_headers",
            admitted.extra_headers() == extra_headers.as_deref(),
        )?;
    } else {
        compare_v2_quality(
            case_id,
            admitted,
            *flags,
            *publication_version,
            extra_headers.as_deref(),
        )?;
    }

    let official_next = end_time_unix_nanos
        .checked_add(*sample_period_nanos)
        .ok_or_else(|| differential(format!("official next-sample time overflow for {case_id}")))?;
    require_match(
        case_id,
        "expected_next_sample_time",
        admitted.expected_next_sample_time_utc().unix_nanos() == official_next,
    )?;
    Ok(())
}

fn compare_v2_quality(
    case_id: &str,
    admitted: &AdmittedMiniSeedRecord,
    official_flags: u8,
    official_publication_version: u8,
    official_extra_headers: Option<&str>,
) -> Result<(), TaskError> {
    let quality = admitted.timing_quality();
    let expected_flags = (quality.activity_flags & 0x01)
        | if quality.data_quality_flags & 0x80 == 0 {
            0
        } else {
            0x02
        }
        | if quality.io_clock_flags & 0x20 == 0 {
            0
        } else {
            0x04
        };
    require_match(case_id, "v2_mapped_flags", expected_flags == official_flags)?;

    let expected_publication_version = match admitted.data_quality_indicator() {
        Some('R') => 1,
        Some('D') => 2,
        Some('Q') => 3,
        Some('M') => 4,
        _ => 0,
    };
    require_match(
        case_id,
        "v2_mapped_publication_version",
        expected_publication_version == official_publication_version,
    )?;

    let extra_text = official_extra_headers.ok_or_else(|| {
        differential(format!(
            "official libmseed omitted v2 quality headers for {case_id}"
        ))
    })?;
    let extra: Value = serde_json::from_str(extra_text).map_err(|error| {
        differential(format!(
            "parse official v2 quality headers for {case_id}: {error}"
        ))
    })?;
    let observed_quality = extra.pointer("/FDSN/Time/Quality").and_then(Value::as_u64);
    let expected_quality = quality.timing_quality_percent.map(u64::from);
    require_match(
        case_id,
        "v2_timing_quality_percent",
        observed_quality == expected_quality,
    )?;

    let correction_bytes: [u8; 4] = admitted
        .raw_record()
        .get(40..44)
        .ok_or_else(|| differential(format!("v2 time correction is missing for {case_id}")))?
        .try_into()
        .map_err(|_| differential(format!("v2 time correction is truncated for {case_id}")))?;
    let correction_units = i32::from_be_bytes(correction_bytes);
    let observed_correction = extra
        .pointer("/FDSN/Time/Correction")
        .and_then(Value::as_f64);
    if correction_units == 0 {
        require_match(
            case_id,
            "v2_fixed_time_correction",
            observed_correction.is_none(),
        )?;
    } else {
        let expected_correction = f64::from(correction_units) / 10_000.0;
        require_match(
            case_id,
            "v2_fixed_time_correction",
            observed_correction.map(f64::to_bits) == Some(expected_correction.to_bits()),
        )?;
    }
    Ok(())
}

fn version_code(version: MiniSeedVersion) -> u8 {
    match version {
        MiniSeedVersion::V2 => 2,
        MiniSeedVersion::V3 => 3,
    }
}

fn encoding_code(encoding: MiniSeedEncoding) -> i16 {
    match encoding {
        MiniSeedEncoding::Int16 => 1,
        MiniSeedEncoding::Int32 => 3,
        MiniSeedEncoding::Float32 => 4,
        MiniSeedEncoding::Float64 => 5,
        MiniSeedEncoding::Steim1 => 10,
        MiniSeedEncoding::Steim2 => 11,
    }
}

fn f64_bits(value: f64) -> String {
    format!("{:016x}", value.to_bits())
}

fn project_sample_values(samples: &MiniSeedSamples) -> (String, Vec<Value>) {
    match samples {
        MiniSeedSamples::Integer(values) => (
            "i".to_owned(),
            values
                .iter()
                .copied()
                .map(i64::from)
                .map(Value::from)
                .collect(),
        ),
        MiniSeedSamples::Float32(values) => (
            "f".to_owned(),
            values
                .iter()
                .map(|value| Value::from(format!("{:08x}", value.to_bits())))
                .collect(),
        ),
        MiniSeedSamples::Float64(values) => (
            "d".to_owned(),
            values
                .iter()
                .map(|value| Value::from(format!("{:016x}", value.to_bits())))
                .collect(),
        ),
    }
}

fn require_match(case_id: &str, field: &str, condition: bool) -> Result<(), TaskError> {
    if !condition {
        return Err(differential(format!(
            "project and official libmseed differ for {case_id} field {field}"
        )));
    }
    Ok(())
}

fn print_verdict(
    verb: &str,
    manifest: &CorpusManifest,
    counts: VerdictCounts,
    output: Option<&Path>,
) -> Result<(), TaskError> {
    let destination = output
        .map(|path| format!("; snapshot={}", path.display()))
        .unwrap_or_default();
    writeln!(
        std::io::stdout().lock(),
        "{verb} {} cases against {} {} at {}: equivalent_accept={}, both_reject={}, project_stricter={}, reference_crash_project_reject={}{}",
        manifest.cases.len(),
        LIBMSEED_NAME,
        LIBMSEED_VERSION,
        LIBMSEED_COMMIT,
        counts.equivalent_accept,
        counts.both_reject,
        counts.project_stricter,
        counts.reference_crash_project_reject,
        destination
    )
    .map_err(|error| differential(format!("write differential verdict: {error}")))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::{
        LIBMSEED_COMMIT, Relation, case_definitions, parse_external_options,
        sha256_canonical_lf_text, sha256_hex,
    };

    #[test]
    fn oracle_source_hash_is_checkout_line_ending_independent() {
        let lf = b"first line\nsecond line\n";
        let crlf = b"first line\r\nsecond line\r\n";
        assert_eq!(sha256_canonical_lf_text(lf), sha256_hex(lf));
        assert_eq!(sha256_canonical_lf_text(crlf), sha256_hex(lf));
        assert_ne!(sha256_hex(crlf), sha256_hex(lf));
    }

    #[test]
    fn generated_case_ids_and_bytes_are_unique() -> Result<(), crate::TaskError> {
        let cases = case_definitions()?;
        let ids = cases
            .iter()
            .map(|case| case.id)
            .collect::<std::collections::BTreeSet<_>>();
        let hashes = cases
            .iter()
            .map(|case| sha256_hex(&case.bytes))
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(cases.len(), 23);
        assert_eq!(ids.len(), cases.len());
        assert_eq!(hashes.len(), cases.len());
        assert_eq!(LIBMSEED_COMMIT.len(), 40);
        assert_eq!(
            cases
                .iter()
                .filter(|case| case.relation == Relation::EquivalentAccept)
                .count(),
            13
        );
        Ok(())
    }

    #[test]
    fn big_endian_multiframe_steim2_matches_the_project_authored_samples()
    -> Result<(), crate::TaskError> {
        let expected = super::steim_multiframe_samples();
        let record = super::encoded(super::v2_record(
            miniseed_rs::EncodingFormat::Steim2,
            miniseed_rs::ByteOrder::Big,
            miniseed_rs::Samples::Int(expected.clone()),
        ))?;
        let admitted = eew_ingest::admit_miniseed(&record, eew_ingest::MiniSeedLimits::default())
            .map_err(|error| crate::TaskError::Differential(error.to_string()))?;
        let observed = match admitted.samples() {
            eew_ingest::MiniSeedSamples::Integer(observed) => observed,
            _ => {
                return Err(crate::TaskError::Differential(
                    "Steim-2 did not decode to integer samples".to_owned(),
                ));
            }
        };
        assert_eq!(observed, &expected);
        Ok(())
    }

    #[test]
    fn external_oracle_paths_must_be_supplied_as_a_pair() {
        let only_oracle = vec![OsString::from("--oracle"), OsString::from("oracle")];
        assert!(parse_external_options(only_oracle.into_iter(), false).is_err());
    }
}
