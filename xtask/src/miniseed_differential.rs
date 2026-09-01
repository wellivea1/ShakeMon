use std::{
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use eew_ingest::{
    AdmittedMiniSeedRecord, MiniSeed2ProfileFields, MiniSeedByteOrder, MiniSeedEncoding,
    MiniSeedLimits, MiniSeedProfileInspection, MiniSeedSamples, MiniSeedVersion, admit_miniseed,
    inspect_miniseed_profile,
};
use miniseed_rs::{ByteOrder, EncodingFormat, MseedRecord, NanoTime, Samples, encode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::TaskError;

const CORPUS_SCHEMA_V1: &str = "eew-miniseed-differential-corpus-v1";
const CORPUS_ID_V1: &str = "project-synthetic-miniseed-v1";
const CORPUS_SCHEMA_V2: &str = "eew-miniseed-differential-corpus-v2";
const CORPUS_ID_V2: &str = "project-synthetic-miniseed-v2-exp0016";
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
const V1_CORPUS_RELATIVE: &str = "tests/fixtures/miniseed-differential/v1";
pub(crate) const V2_CORPUS_RELATIVE: &str = "tests/fixtures/miniseed-differential/v2";
const ORACLE_SOURCE_RELATIVE: &str = "tools/libmseed-reference/oracle.c";
const ORACLE_CASE_TIMEOUT: Duration = Duration::from_secs(10);
const EXP0015_SIGNATURE_HASH_DOMAIN: &[u8] = b"eew-exp0015-normalized-header-profile-v1\0";
pub(crate) const EXP0016_REGISTRATION_SHA256: &str =
    "4df1a28be6ee29e978d214488bb2d06a961fb75dc552de5ce21343b48c8ab5e0";
const EXP0016_OBSPY_OBSERVATIONS_FILE: &str = "locked-obspy-1.5.0-observations.json";
const EXP0016_QUALIFICATION_FILE: &str = "exp0016-qualification.json";
const EXP0016_QUALIFICATION_SCHEMA: &str =
    "eew.exp0016-observed-miniseed-profile-public-qualification/1";
const EXP0016_QUALIFICATION_IDENTITY: &str =
    "eew-xtask/exp0016-observed-miniseed-profile-public-qualification/1";
const EXP0016_QUALIFICATION_HASH_DOMAIN: &[u8] =
    b"eew-exp0016-observed-miniseed-profile-public-qualification-v1\0";

#[derive(Clone, Copy)]
struct Exp0016RegisteredSignature {
    signature_id: &'static str,
    microsecond_correction: i8,
    reserved: u8,
    compatibility_class: &'static str,
}

const EXP0016_REGISTERED_SIGNATURES: [Exp0016RegisteredSignature; 6] = [
    Exp0016RegisteredSignature {
        signature_id: "21da2bd1c5f0b65d535c707574d4c147d82b62bb1c205c499eac29d051736b0d",
        microsecond_correction: 96,
        reserved: 70,
        compatibility_class: "legacy_compatibility_nonzero_reserved_octet",
    },
    Exp0016RegisteredSignature {
        signature_id: "6b9114cf486cc9a9c0fd4e52ab9f7be976b081a001e8ac47e8ded40fa0545766",
        microsecond_correction: 93,
        reserved: 70,
        compatibility_class: "legacy_compatibility_nonzero_reserved_octet",
    },
    Exp0016RegisteredSignature {
        signature_id: "85bb6162de57353422cddbb37556351eb98adab5b08546f763146c3f8c43b75f",
        microsecond_correction: 0,
        reserved: 0,
        compatibility_class: "reserved_zero_baseline",
    },
    Exp0016RegisteredSignature {
        signature_id: "8e934d763f98c005315ef14e3270262241721b65ab9d87e36672a7ed5d736b3b",
        microsecond_correction: 91,
        reserved: 70,
        compatibility_class: "legacy_compatibility_nonzero_reserved_octet",
    },
    Exp0016RegisteredSignature {
        signature_id: "96224b7d74bfb6f2908d65452ad674a3045f4b3701c29b0c7865d69d6b4bea35",
        microsecond_correction: 89,
        reserved: 70,
        compatibility_class: "legacy_compatibility_nonzero_reserved_octet",
    },
    Exp0016RegisteredSignature {
        signature_id: "ebb13074bd98ef7e00f832ed74870d087c000929f1207dd30a16d5bf2e27ed13",
        microsecond_correction: 94,
        reserved: 70,
        compatibility_class: "legacy_compatibility_nonzero_reserved_octet",
    },
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CorpusRevision {
    V1,
    V2,
}

impl CorpusRevision {
    const fn schema(self) -> &'static str {
        match self {
            Self::V1 => CORPUS_SCHEMA_V1,
            Self::V2 => CORPUS_SCHEMA_V2,
        }
    }

    const fn corpus_id(self) -> &'static str {
        match self {
            Self::V1 => CORPUS_ID_V1,
            Self::V2 => CORPUS_ID_V2,
        }
    }

    const fn relative_path(self) -> &'static str {
        match self {
            Self::V1 => V1_CORPUS_RELATIVE,
            Self::V2 => V2_CORPUS_RELATIVE,
        }
    }

    fn definitions(self) -> Result<Vec<CaseDefinition>, TaskError> {
        match self {
            Self::V1 => case_definitions_v1(),
            Self::V2 => case_definitions_v2(),
        }
    }
}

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
    #[serde(skip_serializing_if = "Option::is_none")]
    exp0016_qualification: Option<Exp0016QualificationCase>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Exp0016QualificationCase {
    pub(crate) signature_id: String,
    pub(crate) compatibility_class: String,
    pub(crate) blockette_1001_microsecond_correction: i8,
    pub(crate) blockette_1001_reserved: u8,
    pub(crate) timing_quality: u8,
    pub(crate) frame_count: u8,
    pub(crate) expected_start_time_unix_nanos: i64,
    pub(crate) expected_next_sample_time_unix_nanos: i64,
    pub(crate) samples: Vec<i32>,
}

#[derive(Serialize)]
struct Exp0015NormalizedHeaderFields {
    mini_seed_version: MiniSeedVersion,
    data_quality_indicator: Option<char>,
    encoding: MiniSeedEncoding,
    encoding_code: u8,
    byte_order: MiniSeedByteOrder,
    record_length_bytes: usize,
    wire_sample_rate: f64,
    effective_sample_rate_hz: f64,
    applied_time_correction_nanos: i64,
    mini_seed_2: Option<MiniSeed2ProfileFields>,
    activity_flags: u8,
    io_clock_flags: u8,
    data_quality_flags: u8,
    v3_flags: u8,
    publication_version: Option<u8>,
    extra_headers_present: bool,
}

impl Exp0015NormalizedHeaderFields {
    fn from_inspection(value: &MiniSeedProfileInspection) -> Result<Self, TaskError> {
        Ok(Self {
            mini_seed_version: value.version,
            data_quality_indicator: value.data_quality_indicator,
            encoding: value.encoding,
            encoding_code: u8::try_from(encoding_code(value.encoding))
                .map_err(|_| differential("miniSEED encoding code exceeds u8"))?,
            byte_order: value.byte_order,
            record_length_bytes: value.record_length_bytes,
            wire_sample_rate: value.wire_sample_rate,
            effective_sample_rate_hz: value.effective_sample_rate_hz,
            applied_time_correction_nanos: value.applied_time_correction_nanos,
            mini_seed_2: value.mini_seed_2.clone(),
            activity_flags: value.timing_quality.activity_flags,
            io_clock_flags: value.timing_quality.io_clock_flags,
            data_quality_flags: value.timing_quality.data_quality_flags,
            v3_flags: value.timing_quality.v3_flags,
            publication_version: value.publication_version,
            extra_headers_present: value.extra_headers_sha256.is_some(),
        })
    }
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
struct CorpusManifest {
    schema: String,
    corpus_id: String,
    generator: GeneratorPin,
    official_reference: ReferencePin,
    #[serde(skip_serializing_if = "Option::is_none")]
    exp0016_registration_sha256: Option<String>,
    cases: Vec<CaseManifest>,
}

struct CaseDefinition {
    id: &'static str,
    description: &'static str,
    relation: Relation,
    expected_project_error: Option<String>,
    exp0016_qualification: Option<Exp0016QualificationCase>,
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
            generate_corpus(&output, CorpusRevision::V1)
        }
        "generate-v2" => {
            let output = required_single_path(arguments, "--output")?;
            generate_corpus(&output, CorpusRevision::V2)
        }
        "observe" => {
            let options = parse_external_options(arguments, true)?;
            let output = options.output.ok_or(TaskError::Usage)?;
            let oracle = options.oracle.ok_or(TaskError::Usage)?;
            let libmseed_source = options.libmseed_source.ok_or(TaskError::Usage)?;
            observe(root, &oracle, &libmseed_source, &output, CorpusRevision::V1)
        }
        "observe-v2" => {
            let options = parse_external_options(arguments, true)?;
            let output = options.output.ok_or(TaskError::Usage)?;
            let oracle = options.oracle.ok_or(TaskError::Usage)?;
            let libmseed_source = options.libmseed_source.ok_or(TaskError::Usage)?;
            observe(root, &oracle, &libmseed_source, &output, CorpusRevision::V2)
        }
        "verify" => {
            let options = parse_external_options(arguments, false)?;
            verify_revision(
                root,
                options.oracle.as_deref(),
                options.libmseed_source.as_deref(),
                CorpusRevision::V1,
            )
        }
        "verify-v2" => {
            let options = parse_external_options(arguments, false)?;
            verify_revision(
                root,
                options.oracle.as_deref(),
                options.libmseed_source.as_deref(),
                CorpusRevision::V2,
            )
        }
        "qualify-v2" => {
            let output = required_single_path(arguments, "--output")?;
            write_exp0016_qualification(root, &output)
        }
        "verify-qualification" if arguments.next().is_none() => verify_exp0016_qualification(root),
        _ => Err(TaskError::Usage),
    }
}

pub fn verify_committed(root: &Path) -> Result<(), TaskError> {
    verify_revision(root, None, None, CorpusRevision::V1)?;
    verify_revision(root, None, None, CorpusRevision::V2)?;
    verify_exp0016_qualification(root)
}

fn generate_corpus(output: &Path, revision: CorpusRevision) -> Result<(), TaskError> {
    if output.exists() {
        return Err(differential(format!(
            "refusing to replace existing corpus output {}",
            output.display()
        )));
    }
    let records = output.join("records");
    fs::create_dir_all(&records)
        .map_err(|error| differential(format!("create {}: {error}", records.display())))?;

    let definitions = revision.definitions()?;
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
                exp0016_qualification: definition.exp0016_qualification.clone(),
            })
        })
        .collect::<Result<Vec<_>, TaskError>>()?;
    let manifest = expected_manifest(revision, cases);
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

fn expected_manifest(revision: CorpusRevision, cases: Vec<CaseManifest>) -> CorpusManifest {
    CorpusManifest {
        schema: revision.schema().to_owned(),
        corpus_id: revision.corpus_id().to_owned(),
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
        exp0016_registration_sha256: (revision == CorpusRevision::V2)
            .then(|| EXP0016_REGISTRATION_SHA256.to_owned()),
        cases,
    }
}

fn case_definitions_v1() -> Result<Vec<CaseDefinition>, TaskError> {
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

fn case_definitions_v2() -> Result<Vec<CaseDefinition>, TaskError> {
    let mut cases = case_definitions_v1()?;
    cases.extend([
        exp0016_accepted(
            "exp0016-21da-corr96-reserved70-frame6",
            "EXP-0016 observed Steim-2 signature 21da with opaque reserved octet 70",
            "21da2bd1c5f0b65d535c707574d4c147d82b62bb1c205c499eac29d051736b0d",
            96,
            70,
            100,
            6,
            large_delta_samples(80),
        )?,
        exp0016_accepted(
            "exp0016-6b91-corr93-reserved70-samples692",
            "EXP-0016 dominant observed Steim-2 signature 6b91 at the sample-count maximum",
            "6b9114cf486cc9a9c0fd4e52ab9f7be976b081a001e8ac47e8ded40fa0545766",
            93,
            70,
            80,
            7,
            tiny_delta_samples(692),
        )?,
        exp0016_accepted(
            "exp0016-85bb-corr00-reserved00-samples200",
            "EXP-0016 observed reserved-zero Steim-2 baseline with 200 multi-frame samples",
            "85bb6162de57353422cddbb37556351eb98adab5b08546f763146c3f8c43b75f",
            0,
            0,
            100,
            6,
            steim_multiframe_samples(),
        )?,
        exp0016_accepted(
            "exp0016-85bb-corr00-reserved00-samples4",
            "EXP-0016 observed reserved-zero Steim-2 baseline at the sample-count minimum",
            "85bb6162de57353422cddbb37556351eb98adab5b08546f763146c3f8c43b75f",
            0,
            0,
            100,
            1,
            tiny_delta_samples(4),
        )?,
        exp0016_accepted(
            "exp0016-8e93-corr91-reserved70-frame3",
            "EXP-0016 observed Steim-2 signature 8e93 with opaque reserved octet 70",
            "8e934d763f98c005315ef14e3270262241721b65ab9d87e36672a7ed5d736b3b",
            91,
            70,
            90,
            3,
            large_delta_samples(35),
        )?,
        exp0016_accepted(
            "exp0016-9622-corr89-reserved70-frame2",
            "EXP-0016 observed Steim-2 signature 9622 with opaque reserved octet 70",
            "96224b7d74bfb6f2908d65452ad674a3045f4b3701c29b0c7865d69d6b4bea35",
            89,
            70,
            100,
            2,
            large_delta_samples(20),
        )?,
        exp0016_accepted(
            "exp0016-ebb1-corr94-reserved70-frame5",
            "EXP-0016 observed Steim-2 signature ebb1 with opaque reserved octet 70",
            "ebb13074bd98ef7e00f832ed74870d087c000929f1207dd30a16d5bf2e27ed13",
            94,
            70,
            100,
            5,
            large_delta_samples(65),
        )?,
    ]);
    Ok(cases)
}

#[allow(clippy::too_many_arguments)]
fn exp0016_accepted(
    id: &'static str,
    description: &'static str,
    signature_id: &'static str,
    microsecond_correction: i8,
    reserved: u8,
    timing_quality: u8,
    expected_frame_count: u8,
    samples: Vec<i32>,
) -> Result<CaseDefinition, TaskError> {
    let mut record = MseedRecord::new()
        .with_nslc("XF", "DIF16", "00", "HHZ")
        .with_start_time(start_time())
        .with_sample_rate(100.0)
        .with_encoding(EncodingFormat::Steim2)
        .with_samples(Samples::Int(samples.clone()))
        .with_record_length(512)
        .with_clock_locked(true)
        .with_timing_quality(timing_quality);
    record.byte_order = ByteOrder::Big;
    let mut bytes = encoded(record)?;
    if bytes.len() != 512 || bytes.get(56..58) != Some(1001_u16.to_be_bytes().as_slice()) {
        return Err(differential(format!(
            "EXP-0016 generator emitted unexpected framing for {id}"
        )));
    }
    bytes[61] = microsecond_correction.to_be_bytes()[0];
    bytes[62] = reserved;
    let populated_frame_count = populated_steim2_frames(&bytes)?;
    if populated_frame_count != expected_frame_count {
        return Err(differential(format!(
            "EXP-0016 case {id} populated {populated_frame_count} frames, expected {expected_frame_count}"
        )));
    }
    bytes[63] = expected_frame_count;
    let expected_start_time_unix_nanos = 1_786_669_323_400_000_000_i64
        .checked_add(i64::from(microsecond_correction) * 1_000)
        .ok_or_else(|| differential("EXP-0016 corrected start-time overflow"))?;
    let duration_nanos = i64::try_from(samples.len())
        .map_err(|_| differential("EXP-0016 sample count exceeds i64"))?
        .checked_mul(10_000_000)
        .ok_or_else(|| differential("EXP-0016 duration overflow"))?;
    let expected_next_sample_time_unix_nanos = expected_start_time_unix_nanos
        .checked_add(duration_nanos)
        .ok_or_else(|| differential("EXP-0016 expected-next time overflow"))?;
    let inspection = inspect_miniseed_profile(&bytes, MiniSeedLimits::default())
        .map_err(|error| differential(format!("inspect EXP-0016 case {id}: {error}")))?;
    let observed_signature = exp0015_signature_id(&inspection)?;
    if observed_signature != signature_id {
        return Err(differential(format!(
            "EXP-0016 case {id} signature is {observed_signature}, expected {signature_id}"
        )));
    }
    let classified = classify_exp0016_record(&bytes)?;
    if classified.signature_id != signature_id
        || classified.microsecond_correction != microsecond_correction
        || classified.reserved != reserved
    {
        return Err(differential(format!(
            "EXP-0016 case {id} differs from its registered signature"
        )));
    }
    if inspection.sample_count != samples.len()
        || inspection.start_time_utc.unix_nanos() != expected_start_time_unix_nanos
        || inspection.expected_next_sample_time_utc.unix_nanos()
            != expected_next_sample_time_unix_nanos
        || inspection.timing_quality.timing_quality_percent != Some(timing_quality)
        || inspection.timing_quality.blockette_1001_frame_count != Some(expected_frame_count)
    {
        return Err(differential(format!(
            "EXP-0016 case {id} inspection differs from its authored secondary fields"
        )));
    }
    let admitted = admit_miniseed(&bytes, MiniSeedLimits::default())
        .map_err(|error| differential(format!("admit EXP-0016 case {id}: {error}")))?;
    if admitted.source().source().canonical() != "FDSN:XF_DIF16_00_H_H_Z"
        || admitted.samples() != &MiniSeedSamples::Integer(samples.clone())
        || admitted.start_time_utc().unix_nanos() != expected_start_time_unix_nanos
        || admitted.expected_next_sample_time_utc().unix_nanos()
            != expected_next_sample_time_unix_nanos
        || admitted.effective_sample_rate_hz().to_bits() != 100.0_f64.to_bits()
    {
        return Err(differential(format!(
            "EXP-0016 case {id} project admission differs from authored identity, samples, or time"
        )));
    }
    Ok(CaseDefinition {
        id,
        description,
        relation: Relation::EquivalentAccept,
        expected_project_error: None,
        exp0016_qualification: Some(Exp0016QualificationCase {
            signature_id: signature_id.to_owned(),
            compatibility_class: classified.compatibility_class.to_owned(),
            blockette_1001_microsecond_correction: microsecond_correction,
            blockette_1001_reserved: reserved,
            timing_quality,
            frame_count: expected_frame_count,
            expected_start_time_unix_nanos,
            expected_next_sample_time_unix_nanos,
            samples,
        }),
        bytes,
    })
}

fn exp0015_signature_id(inspection: &MiniSeedProfileInspection) -> Result<String, TaskError> {
    let normalized = Exp0015NormalizedHeaderFields::from_inspection(inspection)?;
    let serialized = serde_json::to_vec(&normalized)
        .map_err(|error| differential(format!("serialize EXP-0015 profile signature: {error}")))?;
    let mut digest = Sha256::new();
    digest.update(EXP0015_SIGNATURE_HASH_DOMAIN);
    digest.update(serialized);
    Ok(hex::encode(digest.finalize()))
}

fn classify_exp0016_record(bytes: &[u8]) -> Result<&'static Exp0016RegisteredSignature, TaskError> {
    let inspection = inspect_miniseed_profile(bytes, MiniSeedLimits::default())
        .map_err(|error| differential(format!("inspect EXP-0016 profile: {error}")))?;
    let signature_id = exp0015_signature_id(&inspection)?;
    let registered = EXP0016_REGISTERED_SIGNATURES
        .iter()
        .find(|candidate| candidate.signature_id == signature_id)
        .ok_or_else(|| differential("EXP-0016 record has an unregistered signature"))?;
    if !(4..=692).contains(&inspection.sample_count)
        || !matches!(
            inspection.timing_quality.timing_quality_percent,
            Some(80 | 90 | 100)
        )
    {
        return Err(differential(
            "EXP-0016 record is outside the registered sample-count or timing-quality domain",
        ));
    }
    let declared_frames = inspection
        .timing_quality
        .blockette_1001_frame_count
        .ok_or_else(|| differential("EXP-0016 record has no Blockette 1001 frame count"))?;
    if !matches!(declared_frames, 1 | 2 | 3 | 5 | 6 | 7)
        || populated_steim2_frames(bytes)? != declared_frames
    {
        return Err(differential(
            "EXP-0016 frame count is unregistered or inconsistent with authored recordization",
        ));
    }
    Ok(registered)
}

fn populated_steim2_frames(bytes: &[u8]) -> Result<u8, TaskError> {
    let data = bytes
        .get(64..512)
        .ok_or_else(|| differential("EXP-0016 Steim-2 record is not 512-byte framed"))?;
    let mut populated = 0_usize;
    for (index, frame) in data.chunks_exact(64).enumerate() {
        if frame.iter().any(|byte| *byte != 0) {
            populated = index + 1;
        }
    }
    u8::try_from(populated).map_err(|_| differential("EXP-0016 frame count exceeds u8"))
}

fn large_delta_samples(count: usize) -> Vec<i32> {
    let mut value = 10_000_i32;
    (0..count)
        .map(|index| {
            if index > 0 {
                value += if index % 2 == 0 {
                    100_000_000
                } else {
                    -100_000_000
                };
            }
            value
        })
        .collect()
}

fn tiny_delta_samples(count: usize) -> Vec<i32> {
    let mut value = 123_456_i32;
    (0..count)
        .map(|index| {
            if index > 0 {
                value += if index % 3 == 0 { -1 } else { 1 };
            }
            value
        })
        .collect()
}

fn accepted(id: &'static str, description: &'static str, bytes: Vec<u8>) -> CaseDefinition {
    CaseDefinition {
        id,
        description,
        relation: Relation::EquivalentAccept,
        expected_project_error: None,
        exp0016_qualification: None,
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
        exp0016_qualification: None,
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
    if path.exists() {
        return Err(differential(format!(
            "refusing to replace existing immutable output {}",
            path.display()
        )));
    }
    let parent = path
        .parent()
        .ok_or_else(|| differential("immutable output has no parent directory"))?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(|error| {
        differential(format!(
            "create temporary immutable output in {}: {error}",
            parent.display()
        ))
    })?;
    temporary
        .write_all(bytes)
        .map_err(|error| differential(format!("write temporary immutable output: {error}")))?;
    temporary
        .as_file()
        .sync_all()
        .map_err(|error| differential(format!("sync temporary immutable output: {error}")))?;
    temporary.persist_noclobber(path).map_err(|error| {
        differential(format!(
            "finalize immutable output {}: {}",
            path.display(),
            error.error
        ))
    })?;
    Ok(())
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    diagnostics: Vec<OracleDiagnostic>,
    #[serde(flatten)]
    result: OracleResult,
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
struct OracleDiagnostic {
    stream: String,
    text: String,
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
    ReferenceTimeout {
        input_length: u64,
        timeout_milliseconds: u64,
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

#[derive(Debug, Deserialize)]
struct ObspyDecoderPin {
    name: String,
    version: String,
    production_dependency: bool,
}

#[derive(Debug, Deserialize)]
struct ObspyWarning {
    category: String,
    message: String,
}

#[derive(Debug, Deserialize)]
struct ObspyObservation {
    case_id: String,
    status: String,
    record_sha256: String,
    signature_id: String,
    compatibility_class: String,
    blockette_1001_microsecond_correction: i8,
    blockette_1001_reserved: u8,
    timing_quality: u8,
    frame_count: u8,
    sample_count: usize,
    sample_values_sha256: String,
    start_time_unix_nanos: i64,
    end_time_unix_nanos: i64,
    expected_next_sample_time_unix_nanos: i64,
    sample_rate_hz: f64,
    source: String,
    encoding: String,
    record_length_bytes: usize,
    warnings: Vec<ObspyWarning>,
}

#[derive(Debug, Deserialize)]
struct ObspyObservationSnapshot {
    schema_version: String,
    reference_identity: String,
    evidence_class: String,
    experiment_id: String,
    registration_sha256: String,
    corpus_schema: String,
    corpus_id: String,
    corpus_manifest_sha256: String,
    decoder: ObspyDecoderPin,
    network_access: bool,
    provider_data: bool,
    private_data: bool,
    case_count: usize,
    observations: Vec<ObspyObservation>,
    claim_limits: std::collections::BTreeMap<String, bool>,
    deterministic_summary_sha256: String,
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
    revision: CorpusRevision,
) -> Result<(), TaskError> {
    verify_libmseed_source_pin(libmseed_source)?;
    let corpus_dir = root.join(revision.relative_path());
    let (manifest, manifest_bytes) = load_and_validate_corpus(&corpus_dir, revision)?;
    let observations = match revision {
        CorpusRevision::V1 => collect_oracle_observations(oracle, &corpus_dir, &manifest.cases)?,
        CorpusRevision::V2 => {
            let mut inherited = load_inherited_v1_observations(root)?;
            let fresh = collect_oracle_observations(
                oracle,
                &corpus_dir,
                manifest
                    .cases
                    .iter()
                    .filter(|case| case.exp0016_qualification.is_some()),
            )?;
            inherited.extend(fresh);
            inherited
        }
    };
    let counts = evaluate_relations(&corpus_dir, &manifest, &observations)?;
    let oracle_source = read_bounded(&root.join(ORACLE_SOURCE_RELATIVE), 1024 * 1024)?;
    let snapshot = ObservationSnapshot {
        schema: SNAPSHOT_SCHEMA.to_owned(),
        corpus_id: revision.corpus_id().to_owned(),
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

fn verify_revision(
    root: &Path,
    oracle: Option<&Path>,
    libmseed_source: Option<&Path>,
    revision: CorpusRevision,
) -> Result<(), TaskError> {
    let corpus_dir = root.join(revision.relative_path());
    let (manifest, manifest_bytes) = load_and_validate_corpus(&corpus_dir, revision)?;
    let snapshot_path = corpus_dir.join(OBSERVATIONS_FILE);
    let snapshot_bytes = read_bounded(&snapshot_path, 4 * 1024 * 1024)?;
    let snapshot: ObservationSnapshot = serde_json::from_slice(&snapshot_bytes)
        .map_err(|error| differential(format!("parse {}: {error}", snapshot_path.display())))?;
    validate_snapshot(root, &snapshot, &manifest, &manifest_bytes, revision)?;
    let counts = evaluate_relations(&corpus_dir, &manifest, &snapshot.observations)?;

    if let (Some(oracle), Some(libmseed_source)) = (oracle, libmseed_source) {
        verify_libmseed_source_pin(libmseed_source)?;
        let fresh = collect_oracle_observations(
            oracle,
            &corpus_dir,
            manifest.cases.iter().filter(|case| {
                revision == CorpusRevision::V1 || case.exp0016_qualification.is_some()
            }),
        )?;
        let expected = match revision {
            CorpusRevision::V1 => snapshot.observations.as_slice(),
            CorpusRevision::V2 => {
                let inherited_count = case_definitions_v1()?.len();
                snapshot
                    .observations
                    .get(inherited_count..)
                    .ok_or_else(|| differential("v2 observation snapshot lost its v1 prefix"))?
            }
        };
        if fresh != expected {
            return Err(differential(
                "fresh official libmseed observations differ from the committed snapshot",
            ));
        }
    }
    print_verdict("verified", &manifest, counts, None)
}

fn load_inherited_v1_observations(root: &Path) -> Result<Vec<ObservationEntry>, TaskError> {
    let corpus_dir = root.join(CorpusRevision::V1.relative_path());
    let (manifest, manifest_bytes) = load_and_validate_corpus(&corpus_dir, CorpusRevision::V1)?;
    let snapshot_path = corpus_dir.join(OBSERVATIONS_FILE);
    let snapshot_bytes = read_bounded(&snapshot_path, 4 * 1024 * 1024)?;
    let snapshot: ObservationSnapshot = serde_json::from_slice(&snapshot_bytes)
        .map_err(|error| differential(format!("parse {}: {error}", snapshot_path.display())))?;
    validate_snapshot(
        root,
        &snapshot,
        &manifest,
        &manifest_bytes,
        CorpusRevision::V1,
    )?;
    let _counts = evaluate_relations(&corpus_dir, &manifest, &snapshot.observations)?;
    Ok(snapshot.observations)
}

fn write_exp0016_qualification(root: &Path, output: &Path) -> Result<(), TaskError> {
    if !output.is_absolute() {
        return Err(differential(
            "EXP-0016 qualification output must be an absolute path",
        ));
    }
    let bytes = build_exp0016_qualification(root)?;
    write_new(output, &bytes)?;
    writeln!(
        std::io::stdout().lock(),
        "wrote complete EXP-0016 public qualification to {}",
        output.display()
    )
    .map_err(|error| differential(format!("write EXP-0016 diagnostic: {error}")))
}

fn verify_exp0016_qualification(root: &Path) -> Result<(), TaskError> {
    let expected = build_exp0016_qualification(root)?;
    let path = root
        .join(V2_CORPUS_RELATIVE)
        .join(EXP0016_QUALIFICATION_FILE);
    let observed = read_bounded(&path, 16 * 1024 * 1024)?;
    if observed != expected {
        return Err(differential(
            "committed EXP-0016 qualification differs from exact regeneration",
        ));
    }
    writeln!(
        std::io::stdout().lock(),
        "verified EXP-0016 public qualification: 6 signatures, 7 positive records, 13 mutation classes"
    )
    .map_err(|error| differential(format!("write EXP-0016 verdict: {error}")))
}

fn build_exp0016_qualification(root: &Path) -> Result<Vec<u8>, TaskError> {
    let corpus_dir = root.join(V2_CORPUS_RELATIVE);
    let (manifest, manifest_bytes) = load_and_validate_corpus(&corpus_dir, CorpusRevision::V2)?;
    let official_path = corpus_dir.join(OBSERVATIONS_FILE);
    let official_bytes = read_bounded(&official_path, 4 * 1024 * 1024)?;
    let official: ObservationSnapshot = serde_json::from_slice(&official_bytes)
        .map_err(|error| differential(format!("parse {}: {error}", official_path.display())))?;
    validate_snapshot(
        root,
        &official,
        &manifest,
        &manifest_bytes,
        CorpusRevision::V2,
    )?;
    let _relations = evaluate_relations(&corpus_dir, &manifest, &official.observations)?;

    let obspy_path = corpus_dir.join(EXP0016_OBSPY_OBSERVATIONS_FILE);
    let obspy_bytes = read_bounded(&obspy_path, 16 * 1024 * 1024)?;
    let obspy = load_and_validate_obspy_snapshot(&obspy_bytes, &manifest_bytes)?;

    let mut case_rows = Vec::new();
    let mut signature_ids = BTreeSet::new();
    let mut sample_counts = BTreeSet::new();
    let mut timing_qualities = BTreeSet::new();
    let mut frame_counts = BTreeSet::new();
    let mut corrections = BTreeSet::new();
    let mut reserved_octets = BTreeSet::new();
    for case in manifest
        .cases
        .iter()
        .filter(|case| case.exp0016_qualification.is_some())
    {
        let qualification = case
            .exp0016_qualification
            .as_ref()
            .ok_or_else(|| differential("EXP-0016 case lost its qualification fields"))?;
        let record = read_bounded(&corpus_dir.join(&case.file), 512)?;
        if record.len() != 512 || sha256_hex(&record) != case.sha256 {
            return Err(differential(format!(
                "EXP-0016 raw identity changed for {}",
                case.id
            )));
        }
        let registered = classify_exp0016_record(&record)?;
        if registered.signature_id != qualification.signature_id
            || registered.compatibility_class != qualification.compatibility_class
        {
            return Err(differential(format!(
                "EXP-0016 project profile classification changed for {}",
                case.id
            )));
        }
        let admitted = admit_miniseed(&record, MiniSeedLimits::default()).map_err(|error| {
            differential(format!("project decoder rejected {}: {error}", case.id))
        })?;
        if admitted.samples() != &MiniSeedSamples::Integer(qualification.samples.clone())
            || admitted.start_time_utc().unix_nanos()
                != qualification.expected_start_time_unix_nanos
            || admitted.expected_next_sample_time_utc().unix_nanos()
                != qualification.expected_next_sample_time_unix_nanos
        {
            return Err(differential(format!(
                "EXP-0016 project sample/time relation changed for {}",
                case.id
            )));
        }

        let official_entry = official
            .observations
            .iter()
            .find(|entry| entry.case_id == case.id)
            .ok_or_else(|| differential(format!("missing official result for {}", case.id)))?;
        if !official_entry.observation.diagnostics.is_empty() {
            return Err(differential(format!(
                "official libmseed emitted a diagnostic for registered positive case {}",
                case.id
            )));
        }
        let OracleResult::Accept {
            start_time_unix_nanos,
            sample_count,
            sample_values,
            end_time_unix_nanos,
            sample_period_nanos,
            ..
        } = &official_entry.observation.result
        else {
            return Err(differential(format!(
                "official libmseed did not accept {}",
                case.id
            )));
        };
        let expected_values = qualification
            .samples
            .iter()
            .copied()
            .map(i64::from)
            .map(Value::from)
            .collect::<Vec<_>>();
        if *start_time_unix_nanos != qualification.expected_start_time_unix_nanos
            || usize::try_from(*sample_count)
                .map_err(|_| differential("official sample count is negative or excessive"))?
                != qualification.samples.len()
            || sample_values != &expected_values
            || end_time_unix_nanos
                .checked_add(*sample_period_nanos)
                .ok_or_else(|| differential("official next-sample time overflow"))?
                != qualification.expected_next_sample_time_unix_nanos
        {
            return Err(differential(format!(
                "EXP-0016 official sample/time relation changed for {}",
                case.id
            )));
        }

        let obspy_entry = obspy
            .observations
            .iter()
            .find(|entry| entry.case_id == case.id)
            .ok_or_else(|| differential(format!("missing ObsPy result for {}", case.id)))?;
        let sample_values_sha256 = sha256_hex(
            &serde_json::to_vec(&qualification.samples).map_err(|error| {
                differential(format!(
                    "serialize authored samples for {}: {error}",
                    case.id
                ))
            })?,
        );
        if obspy_entry.status != "accept"
            || obspy_entry.record_sha256 != case.sha256
            || obspy_entry.signature_id != qualification.signature_id
            || obspy_entry.compatibility_class != qualification.compatibility_class
            || obspy_entry.blockette_1001_microsecond_correction
                != qualification.blockette_1001_microsecond_correction
            || obspy_entry.blockette_1001_reserved != qualification.blockette_1001_reserved
            || obspy_entry.timing_quality != qualification.timing_quality
            || obspy_entry.frame_count != qualification.frame_count
            || obspy_entry.sample_count != qualification.samples.len()
            || obspy_entry.sample_values_sha256 != sample_values_sha256
            || obspy_entry.start_time_unix_nanos != qualification.expected_start_time_unix_nanos
            || obspy_entry.expected_next_sample_time_unix_nanos
                != qualification.expected_next_sample_time_unix_nanos
            || obspy_entry.end_time_unix_nanos
                != qualification.expected_next_sample_time_unix_nanos - 10_000_000
            || obspy_entry.sample_rate_hz.to_bits() != 100.0_f64.to_bits()
            || obspy_entry.source != "FDSN:XF_DIF16_00_H_H_Z"
            || obspy_entry.encoding != "steim2"
            || obspy_entry.record_length_bytes != 512
        {
            return Err(differential(format!(
                "EXP-0016 ObsPy sample/time relation changed for {}",
                case.id
            )));
        }
        let warnings = obspy_entry
            .warnings
            .iter()
            .map(|warning| {
                serde_json::json!({
                    "category": warning.category,
                    "message": warning.message,
                })
            })
            .collect::<Vec<_>>();
        if !warnings.is_empty() {
            return Err(differential(format!(
                "ObsPy emitted a warning for registered positive case {}",
                case.id
            )));
        }

        signature_ids.insert(qualification.signature_id.clone());
        sample_counts.insert(qualification.samples.len());
        timing_qualities.insert(qualification.timing_quality);
        frame_counts.insert(qualification.frame_count);
        corrections.insert(qualification.blockette_1001_microsecond_correction);
        reserved_octets.insert(qualification.blockette_1001_reserved);
        case_rows.push(serde_json::json!({
            "case_id": case.id,
            "raw_sha256": case.sha256,
            "signature_id": qualification.signature_id,
            "compatibility_class": qualification.compatibility_class,
            "blockette_1001_microsecond_correction": qualification.blockette_1001_microsecond_correction,
            "blockette_1001_reserved": qualification.blockette_1001_reserved,
            "timing_quality": qualification.timing_quality,
            "frame_count": qualification.frame_count,
            "sample_count": qualification.samples.len(),
            "sample_values_sha256": sample_values_sha256,
            "start_time_unix_nanos": qualification.expected_start_time_unix_nanos,
            "expected_next_sample_time_unix_nanos": qualification.expected_next_sample_time_unix_nanos,
            "decoder_relations": {
                "project_inspector_exact_signature": "pass",
                "project_decoder_exact_samples_and_time": "pass",
                "official_libmseed_3_5_4_exact_samples_and_time": "pass",
                "locked_ObsPy_1_5_0_exact_samples_and_time": "pass",
            },
            "warnings": {
                "official_libmseed_bounded_oracle": official_entry.observation.diagnostics,
                "locked_ObsPy": warnings,
            },
        }));
    }

    if signature_ids
        != EXP0016_REGISTERED_SIGNATURES
            .iter()
            .map(|signature| signature.signature_id.to_owned())
            .collect()
        || !sample_counts.contains(&4)
        || !sample_counts.contains(&200)
        || !sample_counts.contains(&692)
        || timing_qualities != BTreeSet::from([80, 90, 100])
        || frame_counts != BTreeSet::from([1, 2, 3, 5, 6, 7])
        || corrections != BTreeSet::from([0, 89, 91, 93, 94, 96])
        || reserved_octets != BTreeSet::from([0, 70])
    {
        return Err(differential(
            "EXP-0016 positive cases do not cover the complete registered domain",
        ));
    }

    let mutation_results = exp0016_mutation_results(
        &corpus_dir,
        &manifest,
        &manifest_bytes,
        &official_bytes,
        &obspy_bytes,
    )?;
    let positive_case_count = case_rows.len();
    let mutation_class_count = mutation_results.len();
    let core = serde_json::json!({
        "schema_version": EXP0016_QUALIFICATION_SCHEMA,
        "qualification_identity": EXP0016_QUALIFICATION_IDENTITY,
        "evidence_class": "registered_project_authored_synthetic_and_fault_injection",
        "experiment_id": "EXP-0016",
        "registration_sha256": EXP0016_REGISTRATION_SHA256,
        "status": "pass_for_exact_public_raw_profile_qualification_only",
        "source_artifacts": {
            "corpus_manifest": {
                "path": format!("{V2_CORPUS_RELATIVE}/manifest.json"),
                "sha256": sha256_hex(&manifest_bytes),
                "bytes": manifest_bytes.len(),
            },
            "official_libmseed_observations": {
                "path": format!("{V2_CORPUS_RELATIVE}/{OBSERVATIONS_FILE}"),
                "sha256": sha256_hex(&official_bytes),
                "bytes": official_bytes.len(),
                "version": LIBMSEED_VERSION,
                "commit": LIBMSEED_COMMIT,
            },
            "locked_ObsPy_observations": {
                "path": format!("{V2_CORPUS_RELATIVE}/{EXP0016_OBSPY_OBSERVATIONS_FILE}"),
                "sha256": sha256_hex(&obspy_bytes),
                "bytes": obspy_bytes.len(),
                "version": "1.5.0",
            },
        },
        "profile_count": signature_ids.len(),
        "positive_case_count": positive_case_count,
        "profiles": case_rows,
        "secondary_domain": {
            "sample_count_required_and_observed": [4, 200, 692],
            "timing_quality": timing_qualities,
            "frame_count": frame_counts,
            "microsecond_correction": corrections,
            "blockette_1001_reserved": reserved_octets,
        },
        "mutation_results": mutation_results,
        "aggregate": {
            "all_six_signatures_qualified": true,
            "all_three_decoders_exact_samples_and_time": true,
            "all_required_secondary_domain_covered": true,
            "all_registered_mutation_classes_pass": true,
            "reserved_70_interpreted_semantically": false,
            "nonzero_reserved_octet_FDSN_conformance_claimed": false,
            "DSP_Gate_A_or_C1": "not_evaluated",
        },
        "resource_boundary": {
            "maximum_positive_records": 64,
            "observed_positive_records": positive_case_count,
            "maximum_mutation_cases": 256,
            "observed_mutation_classes": mutation_class_count,
            "maximum_single_record_bytes": 512,
            "maximum_complete_artifact_bytes": 16 * 1024 * 1024,
            "network_access": false,
            "provider_data": false,
            "private_data": false,
            "atomic_no_clobber_output": true,
        },
        "claim_limits": {
            "FDSN_conformance_of_nonzero_reserved_octet": false,
            "reserved_octet_semantics": false,
            "private_record_physical_truth": false,
            "natural_waveform_suitability": false,
            "universal_miniseed_equivalence": false,
            "response_or_calibration_accuracy": false,
            "DSP_Gate_A_or_C1": false,
            "detector_or_picker_selection": false,
            "captured_or_modeled_latency": false,
            "warning_capability": false,
            "operational_qualification": false,
        },
    });
    let deterministic_summary_sha256 = domain_hash_json(EXP0016_QUALIFICATION_HASH_DOMAIN, &core)?;
    let mut artifact = core;
    artifact
        .as_object_mut()
        .ok_or_else(|| differential("EXP-0016 artifact core is not an object"))?
        .insert(
            "deterministic_summary_sha256".to_owned(),
            Value::from(deterministic_summary_sha256),
        );
    let mut bytes = serde_json::to_vec_pretty(&artifact)
        .map_err(|error| differential(format!("serialize EXP-0016 artifact: {error}")))?;
    bytes.push(b'\n');
    if bytes.len() > 16 * 1024 * 1024 {
        return Err(differential(
            "EXP-0016 qualification artifact exceeds 16 MiB",
        ));
    }
    Ok(bytes)
}

fn load_and_validate_obspy_snapshot(
    bytes: &[u8],
    manifest_bytes: &[u8],
) -> Result<ObspyObservationSnapshot, TaskError> {
    let mut value: Value = serde_json::from_slice(bytes)
        .map_err(|error| differential(format!("parse locked ObsPy snapshot: {error}")))?;
    let summary = value
        .as_object_mut()
        .and_then(|object| object.remove("deterministic_summary_sha256"))
        .and_then(|value| value.as_str().map(str::to_owned))
        .ok_or_else(|| differential("locked ObsPy snapshot has no summary hash"))?;
    let observed_summary = domain_hash_json(b"eew-exp0016-locked-obspy-observations-v1\0", &value)?;
    if summary != observed_summary {
        return Err(differential(
            "locked ObsPy snapshot deterministic summary changed",
        ));
    }
    let snapshot: ObspyObservationSnapshot = serde_json::from_slice(bytes)
        .map_err(|error| differential(format!("decode locked ObsPy snapshot: {error}")))?;
    if snapshot.schema_version != "eew.exp0016-locked-obspy-profile-observations/1"
        || snapshot.reference_identity
            != "eew-reference/exp0016-locked-obspy-profile-observations/1"
        || snapshot.evidence_class != "registered_project_authored_synthetic_and_fault_injection"
        || snapshot.experiment_id != "EXP-0016"
        || snapshot.registration_sha256 != EXP0016_REGISTRATION_SHA256
        || snapshot.corpus_schema != CORPUS_SCHEMA_V2
        || snapshot.corpus_id != CORPUS_ID_V2
        || snapshot.corpus_manifest_sha256 != sha256_hex(manifest_bytes)
        || snapshot.decoder.name != "ObsPy"
        || snapshot.decoder.version != "1.5.0"
        || snapshot.decoder.production_dependency
        || snapshot.network_access
        || snapshot.provider_data
        || snapshot.private_data
        || snapshot.case_count != 7
        || snapshot.observations.len() != 7
        || snapshot.claim_limits.values().any(|value| *value)
        || snapshot.deterministic_summary_sha256 != summary
    {
        return Err(differential(
            "locked ObsPy snapshot identity, scope, or claim boundary changed",
        ));
    }
    Ok(snapshot)
}

fn domain_hash_json(domain: &[u8], value: &Value) -> Result<String, TaskError> {
    let serialized = serde_json::to_vec(value)
        .map_err(|error| differential(format!("serialize domain-hash input: {error}")))?;
    let mut digest = Sha256::new();
    digest.update(domain);
    digest.update(serialized);
    Ok(hex::encode(digest.finalize()))
}

fn exp0016_mutation_results(
    corpus_dir: &Path,
    manifest: &CorpusManifest,
    manifest_bytes: &[u8],
    official_bytes: &[u8],
    obspy_bytes: &[u8],
) -> Result<Vec<Value>, TaskError> {
    let baseline_case = manifest
        .cases
        .iter()
        .find(|case| {
            case.exp0016_qualification
                .as_ref()
                .is_some_and(|value| value.blockette_1001_microsecond_correction == 93)
        })
        .ok_or_else(|| differential("EXP-0016 mutation baseline is missing"))?;
    let small_case = manifest
        .cases
        .iter()
        .find(|case| {
            case.exp0016_qualification.as_ref().is_some_and(|value| {
                value.blockette_1001_microsecond_correction == 0 && value.samples.len() == 4
            })
        })
        .ok_or_else(|| differential("EXP-0016 small mutation baseline is missing"))?;
    let baseline = read_bounded(&corpus_dir.join(&baseline_case.file), 512)?;
    let small = read_bounded(&corpus_dir.join(&small_case.file), 512)?;
    let baseline_admitted = admit_miniseed(&baseline, MiniSeedLimits::default())
        .map_err(|error| differential(format!("admit mutation baseline: {error}")))?;
    let baseline_signature = classify_exp0016_record(&baseline)?.signature_id;
    let mut results = Vec::new();

    let mut correction = baseline.clone();
    correction[61] = 94;
    let correction_profile = classify_exp0016_record(&correction)?;
    let correction_admitted = admit_miniseed(&correction, MiniSeedLimits::default())
        .map_err(|error| differential(format!("admit correction mutation: {error}")))?;
    if correction_profile.signature_id == baseline_signature
        || correction_profile.microsecond_correction != 94
        || correction_admitted.start_time_utc().unix_nanos()
            != baseline_admitted.start_time_utc().unix_nanos() + 1_000
    {
        return Err(differential(
            "EXP-0016 correction mutation was not detected",
        ));
    }
    results.push(mutation_pass(
        "correction_byte_changes_signature_identity_and_expected_time",
    ));

    let mut reserved = baseline.clone();
    reserved[62] = 0;
    require_exp0016_unqualified(&reserved, "reserved mutation")?;
    let reserved_admitted = admit_miniseed(&reserved, MiniSeedLimits::default())
        .map_err(|error| differential(format!("admit reserved mutation: {error}")))?;
    if reserved_admitted.samples() != baseline_admitted.samples()
        || reserved_admitted.start_time_utc() != baseline_admitted.start_time_utc()
        || sha256_hex(&reserved) == sha256_hex(&baseline)
    {
        return Err(differential(
            "EXP-0016 reserved mutation acquired hidden sample/time semantics",
        ));
    }
    results.push(mutation_pass(
        "reserved_byte_changes_signature_and_raw_identity_without_changing_project_decoded_samples_or_time",
    ));

    let mut unregistered_pair = baseline.clone();
    unregistered_pair[62] = 69;
    require_exp0016_unqualified(&unregistered_pair, "unregistered pair")?;
    let _accepted_but_unqualified = admit_miniseed(&unregistered_pair, MiniSeedLimits::default())
        .map_err(|error| {
        differential(format!(
            "decoder did not tolerate unregistered pair: {error}"
        ))
    })?;
    results.push(mutation_pass(
        "unregistered_correction_reserved_pair_is_unqualified_even_if_a_decoder_accepts",
    ));

    if correction_profile.signature_id
        != "ebb13074bd98ef7e00f832ed74870d087c000929f1207dd30a16d5bf2e27ed13"
        || correction_profile.signature_id == baseline_signature
    {
        return Err(differential(
            "EXP-0016 fixture identity survived signature reassignment",
        ));
    }
    results.push(mutation_pass(
        "fixture_id_cannot_survive_reassignment_to_another_frozen_signature",
    ));

    let mut timing_quality = baseline.clone();
    timing_quality[60] = 95;
    require_exp0016_unqualified(&timing_quality, "timing-quality mutation")?;
    results.push(mutation_pass(
        "timing_quality_outside_exact_set_is_unqualified",
    ));

    let mut frame_outside = baseline.clone();
    frame_outside[63] = 4;
    require_exp0016_unqualified(&frame_outside, "outside frame-count mutation")?;
    let mut frame_inconsistent = baseline.clone();
    frame_inconsistent[63] = 5;
    require_exp0016_unqualified(&frame_inconsistent, "inconsistent frame-count mutation")?;
    results.push(mutation_pass(
        "frame_count_outside_exact_set_or_inconsistent_with_recordization_fails_closed",
    ));

    for (offset, value, label) in [
        (36, 0x01, "activity flag"),
        (37, 0x00, "I/O clock flag"),
        (38, 0x01, "data-quality flag"),
    ] {
        let mut changed = baseline.clone();
        changed[offset] = value;
        require_exp0016_unqualified(&changed, label)?;
    }
    results.push(mutation_pass(
        "activity_io_clock_data_quality_or_v3_flag_change_is_unqualified",
    ));

    let mut structural = Vec::new();
    let mut encoding = baseline.clone();
    encoding[52] = 10;
    structural.push((encoding, "encoding"));
    let mut byte_order = baseline.clone();
    byte_order[53] = 0;
    structural.push((byte_order, "byte order"));
    let mut record_length = baseline.clone();
    record_length[54] = 10;
    structural.push((record_length, "record length"));
    let mut data_offset = baseline.clone();
    data_offset[44..46].copy_from_slice(&63_u16.to_be_bytes());
    structural.push((data_offset, "data offset"));
    let mut first_blockette = baseline.clone();
    first_blockette[46..48].copy_from_slice(&49_u16.to_be_bytes());
    structural.push((first_blockette, "first blockette"));
    let mut topology = baseline.clone();
    topology[56..58].copy_from_slice(&1000_u16.to_be_bytes());
    structural.push((topology, "blockette topology"));
    for (changed, label) in structural {
        require_exp0016_unqualified(&changed, label)?;
    }
    results.push(mutation_pass(
        "wrong_encoding_byte_order_record_length_data_offset_or_blockette_topology_fails_closed",
    ));

    require_exp0016_unqualified(&baseline[..511], "truncation")?;
    let mut trailing = baseline.clone();
    trailing.push(0);
    require_exp0016_unqualified(&trailing, "trailing byte")?;
    let mut impossible_count = baseline.clone();
    impossible_count[30..32].copy_from_slice(&1_000_u16.to_be_bytes());
    require_exp0016_unqualified(&impossible_count, "impossible sample count")?;
    results.push(mutation_pass(
        "truncated_record_trailing_data_impossible_sample_count_and_resource_excess_fail_closed",
    ));

    let small_qualification = small_case
        .exp0016_qualification
        .as_ref()
        .ok_or_else(|| differential("small case lost qualification"))?;
    let mut changed_samples = small_qualification.samples.clone();
    let last = changed_samples
        .last_mut()
        .ok_or_else(|| differential("small case has no samples"))?;
    *last += 7;
    let changed_payload = exp0016_accepted(
        "exp0016-payload-mutation",
        "EXP-0016 project-authored payload mutation",
        "85bb6162de57353422cddbb37556351eb98adab5b08546f763146c3f8c43b75f",
        0,
        0,
        100,
        1,
        changed_samples,
    )?;
    let changed_admitted = admit_miniseed(&changed_payload.bytes, MiniSeedLimits::default())
        .map_err(|error| differential(format!("admit payload mutation: {error}")))?;
    let small_admitted = admit_miniseed(&small, MiniSeedLimits::default())
        .map_err(|error| differential(format!("admit small baseline: {error}")))?;
    if sha256_hex(&changed_payload.bytes) == sha256_hex(&small)
        || changed_admitted.samples() == small_admitted.samples()
    {
        return Err(differential("EXP-0016 payload mutation was not detected"));
    }
    results.push(mutation_pass(
        "payload_mutation_changes_raw_and_sample_identity",
    ));

    let packet_records = [&small, &baseline];
    let expected_samples = packet_records
        .iter()
        .map(|bytes| {
            admit_miniseed(bytes, MiniSeedLimits::default())
                .map_err(|error| differential(format!("admit packetization baseline: {error}")))
        })
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .flat_map(|record| match record.samples().clone() {
            MiniSeedSamples::Integer(values) => values,
            MiniSeedSamples::Float32(_) | MiniSeedSamples::Float64(_) => Vec::new(),
        })
        .collect::<Vec<_>>();
    let concatenated = packet_records
        .iter()
        .flat_map(|bytes| bytes.iter().copied())
        .collect::<Vec<_>>();
    let observed_samples = concatenated
        .chunks_exact(512)
        .map(|bytes| {
            admit_miniseed(bytes, MiniSeedLimits::default()).map_err(|error| {
                differential(format!("admit concatenated packetization record: {error}"))
            })
        })
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .flat_map(|record| match record.samples().clone() {
            MiniSeedSamples::Integer(values) => values,
            MiniSeedSamples::Float32(_) | MiniSeedSamples::Float64(_) => Vec::new(),
        })
        .collect::<Vec<_>>();
    if observed_samples != expected_samples
        || !concatenated.chunks_exact(512).remainder().is_empty()
    {
        return Err(differential(
            "EXP-0016 equivalent packetization changed ordered samples",
        ));
    }
    results.push(mutation_pass(
        "concatenation_and_equivalent_packetization_preserve_ordered_sample_time_content",
    ));

    for (bytes, label) in [
        (manifest_bytes, "manifest"),
        (official_bytes, "official observations"),
        (obspy_bytes, "ObsPy observations"),
    ] {
        let mut changed = bytes.to_vec();
        let last = changed
            .last_mut()
            .ok_or_else(|| differential(format!("{label} is empty")))?;
        *last ^= 1;
        if sha256_hex(&changed) == sha256_hex(bytes) {
            return Err(differential(format!(
                "{label} hash mutation was not detected"
            )));
        }
    }
    if domain_hash_json(b"EXP0016-mutation\0", &serde_json::json!({"value": 1}))?
        == domain_hash_json(b"EXP0016-mutation\0", &serde_json::json!({"value": 2}))?
    {
        return Err(differential(
            "deterministic summary mutation was not detected",
        ));
    }
    results.push(mutation_pass(
        "manifest_observation_or_deterministic_summary_hash_mutation_fails_closed",
    ));

    let directory = tempfile::tempdir()
        .map_err(|error| differential(format!("create no-clobber fixture: {error}")))?;
    let output = directory.path().join("qualification.json");
    write_new(&output, b"complete")?;
    if write_new(&output, b"replacement").is_ok() || read_bounded(&output, 16)? != b"complete" {
        return Err(differential("EXP-0016 output clobber was not refused"));
    }
    results.push(mutation_pass("output_is_atomic_no_clobber_and_bounded"));

    if results.len() != 13 {
        return Err(differential("EXP-0016 mutation class count changed"));
    }
    Ok(results)
}

fn require_exp0016_unqualified(bytes: &[u8], label: &str) -> Result<(), TaskError> {
    if classify_exp0016_record(bytes).is_ok() {
        return Err(differential(format!("EXP-0016 {label} remained qualified")));
    }
    Ok(())
}

fn mutation_pass(mutation_class: &'static str) -> Value {
    serde_json::json!({
        "mutation_class": mutation_class,
        "verdict": "pass",
    })
}

fn load_and_validate_corpus(
    corpus_dir: &Path,
    revision: CorpusRevision,
) -> Result<(CorpusManifest, Vec<u8>), TaskError> {
    let manifest_path = corpus_dir.join("manifest.json");
    let manifest_bytes = read_bounded(&manifest_path, 1024 * 1024)?;
    let manifest: CorpusManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|error| differential(format!("parse {}: {error}", manifest_path.display())))?;

    let definitions = revision.definitions()?;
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
            exp0016_qualification: definition.exp0016_qualification.clone(),
        })
        .collect();
    let expected = expected_manifest(revision, expected_cases);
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
    revision: CorpusRevision,
) -> Result<(), TaskError> {
    if snapshot.schema != SNAPSHOT_SCHEMA
        || snapshot.corpus_id != revision.corpus_id()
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

fn collect_oracle_observations<'a>(
    oracle: &Path,
    corpus_dir: &Path,
    cases: impl IntoIterator<Item = &'a CaseManifest>,
) -> Result<Vec<ObservationEntry>, TaskError> {
    if !oracle.is_file() {
        return Err(differential(format!(
            "official oracle executable does not exist: {}",
            oracle.display()
        )));
    }
    cases
        .into_iter()
        .map(|case| {
            let record = corpus_dir.join(&case.file);
            let mut child = Command::new(oracle)
                .arg(&record)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|error| {
                    differential(format!("run official oracle for {}: {error}", case.id))
                })?;
            let deadline = Instant::now() + ORACLE_CASE_TIMEOUT;
            let timed_out = loop {
                if child
                    .try_wait()
                    .map_err(|error| {
                        differential(format!("poll official oracle for {}: {error}", case.id))
                    })?
                    .is_some()
                {
                    break false;
                }
                if Instant::now() >= deadline {
                    child.kill().map_err(|error| {
                        differential(format!(
                            "terminate timed-out official oracle for {}: {error}",
                            case.id
                        ))
                    })?;
                    break true;
                }
                thread::sleep(Duration::from_millis(10));
            };
            let output = child.wait_with_output().map_err(|error| {
                differential(format!("collect official oracle for {}: {error}", case.id))
            })?;
            if output.stdout.len() > 1024 * 1024 || output.stderr.len() > 1024 * 1024 {
                return Err(differential(format!(
                    "official oracle output exceeded the one MiB bound for {}",
                    case.id
                )));
            }
            let observation = if timed_out {
                OracleObservation {
                    schema: ORACLE_SCHEMA.to_owned(),
                    libmseed_version: LIBMSEED_VERSION.to_owned(),
                    diagnostics: Vec::new(),
                    result: OracleResult::ReferenceTimeout {
                        input_length: u64::try_from(case.length)
                            .map_err(|_| differential("fixture length overflow"))?,
                        timeout_milliseconds: u64::try_from(ORACLE_CASE_TIMEOUT.as_millis())
                            .map_err(|_| differential("oracle timeout exceeds u64"))?,
                        stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
                    },
                }
            } else if output.status.success() {
                let mut observation: OracleObservation = serde_json::from_slice(&output.stdout)
                    .map_err(|error| {
                        differential(format!(
                            "parse official oracle output for {}: {error}",
                            case.id
                        ))
                    })?;
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
                if !stderr.is_empty() {
                    observation.diagnostics.push(OracleDiagnostic {
                        stream: "stderr".to_owned(),
                        text: stderr,
                    });
                }
                observation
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
                    diagnostics: Vec::new(),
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
                    OracleResult::Reject { .. }
                    | OracleResult::ReferenceCrash { .. }
                    | OracleResult::ReferenceTimeout { .. } => {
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
        | OracleResult::ReferenceCrash { input_length, .. }
        | OracleResult::ReferenceTimeout { input_length, .. } => *input_length,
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
        LIBMSEED_COMMIT, Relation, case_definitions_v1, parse_external_options,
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
        let cases = case_definitions_v1()?;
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
    fn exp0016_v2_cases_cover_every_frozen_signature_and_secondary_boundary()
    -> Result<(), crate::TaskError> {
        let cases = super::case_definitions_v2()?;
        assert_eq!(cases.len(), 30);
        let qualified = cases
            .iter()
            .filter_map(|case| {
                case.exp0016_qualification
                    .as_ref()
                    .map(|qualification| (case, qualification))
            })
            .collect::<Vec<_>>();
        assert_eq!(qualified.len(), 7);

        let signature_ids = qualified
            .iter()
            .map(|(_, qualification)| qualification.signature_id.as_str())
            .collect::<Vec<_>>();
        assert!(signature_ids.windows(2).all(|pair| pair[0] <= pair[1]));
        assert_eq!(
            signature_ids
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>(),
            std::collections::BTreeSet::from([
                "21da2bd1c5f0b65d535c707574d4c147d82b62bb1c205c499eac29d051736b0d",
                "6b9114cf486cc9a9c0fd4e52ab9f7be976b081a001e8ac47e8ded40fa0545766",
                "85bb6162de57353422cddbb37556351eb98adab5b08546f763146c3f8c43b75f",
                "8e934d763f98c005315ef14e3270262241721b65ab9d87e36672a7ed5d736b3b",
                "96224b7d74bfb6f2908d65452ad674a3045f4b3701c29b0c7865d69d6b4bea35",
                "ebb13074bd98ef7e00f832ed74870d087c000929f1207dd30a16d5bf2e27ed13",
            ])
        );
        assert_eq!(
            qualified
                .iter()
                .map(|(_, qualification)| qualification.samples.len())
                .min(),
            Some(4)
        );
        assert_eq!(
            qualified
                .iter()
                .map(|(_, qualification)| qualification.samples.len())
                .max(),
            Some(692)
        );
        assert_eq!(
            qualified
                .iter()
                .map(|(_, qualification)| qualification.timing_quality)
                .collect::<std::collections::BTreeSet<_>>(),
            std::collections::BTreeSet::from([80, 90, 100])
        );
        assert_eq!(
            qualified
                .iter()
                .map(|(_, qualification)| qualification.frame_count)
                .collect::<std::collections::BTreeSet<_>>(),
            std::collections::BTreeSet::from([1, 2, 3, 5, 6, 7])
        );
        assert_eq!(
            qualified
                .iter()
                .map(|(_, qualification)| { qualification.blockette_1001_microsecond_correction })
                .collect::<std::collections::BTreeSet<_>>(),
            std::collections::BTreeSet::from([0, 89, 91, 93, 94, 96])
        );
        assert_eq!(
            qualified
                .iter()
                .map(|(_, qualification)| qualification.blockette_1001_reserved)
                .collect::<std::collections::BTreeSet<_>>(),
            std::collections::BTreeSet::from([0, 70])
        );

        for (case, qualification) in qualified {
            let inspection = eew_ingest::inspect_miniseed_profile(
                &case.bytes,
                eew_ingest::MiniSeedLimits::default(),
            )
            .map_err(|error| crate::TaskError::Differential(error.to_string()))?;
            assert_eq!(
                super::exp0015_signature_id(&inspection)?,
                qualification.signature_id
            );
            assert_eq!(
                super::populated_steim2_frames(&case.bytes)?,
                qualification.frame_count
            );
        }
        Ok(())
    }

    #[test]
    fn exp0016_reserved_and_correction_mutations_are_explicit_not_semantic()
    -> Result<(), crate::TaskError> {
        let cases = super::case_definitions_v2()?;
        let (case, qualification) = cases
            .iter()
            .find_map(|case| {
                case.exp0016_qualification
                    .as_ref()
                    .filter(|qualification| {
                        qualification.blockette_1001_microsecond_correction == 93
                    })
                    .map(|qualification| (case, qualification))
            })
            .ok_or_else(|| {
                crate::TaskError::Differential("missing correction-93 fixture".to_owned())
            })?;
        let baseline =
            eew_ingest::admit_miniseed(&case.bytes, eew_ingest::MiniSeedLimits::default())
                .map_err(|error| crate::TaskError::Differential(error.to_string()))?;

        let mut reserved_zero = case.bytes.clone();
        reserved_zero[62] = 0;
        let changed =
            eew_ingest::admit_miniseed(&reserved_zero, eew_ingest::MiniSeedLimits::default())
                .map_err(|error| crate::TaskError::Differential(error.to_string()))?;
        assert_eq!(changed.samples(), baseline.samples());
        assert_eq!(changed.start_time_utc(), baseline.start_time_utc());
        let changed_inspection = eew_ingest::inspect_miniseed_profile(
            &reserved_zero,
            eew_ingest::MiniSeedLimits::default(),
        )
        .map_err(|error| crate::TaskError::Differential(error.to_string()))?;
        assert_ne!(
            super::exp0015_signature_id(&changed_inspection)?,
            qualification.signature_id
        );

        let mut another_registered_correction = case.bytes.clone();
        another_registered_correction[61] = 94;
        let reassigned = eew_ingest::inspect_miniseed_profile(
            &another_registered_correction,
            eew_ingest::MiniSeedLimits::default(),
        )
        .map_err(|error| crate::TaskError::Differential(error.to_string()))?;
        assert_eq!(
            super::exp0015_signature_id(&reassigned)?,
            "ebb13074bd98ef7e00f832ed74870d087c000929f1207dd30a16d5bf2e27ed13"
        );
        assert_ne!(
            super::exp0015_signature_id(&reassigned)?,
            qualification.signature_id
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
