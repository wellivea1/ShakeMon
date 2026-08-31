use std::{
    ffi::OsString,
    fs,
    io::{self, Write},
    path::Path,
};

use serde::Serialize;
use sha2::{Digest, Sha256};
use xtask::{exercise_rt0_control_fuzz_input, exercise_rt0_windows_host_verifier_fuzz_input};

use crate::{
    TaskError,
    acquisition_exposure_fuzz::exercise_fuzz_input as exercise_acquisition_exposure_fuzz_input,
    capture_fuzz::exercise_fuzz_input as exercise_capture_fuzz_input,
    capture_run_ledger_fuzz::exercise_fuzz_input as exercise_capture_run_ledger_fuzz_input,
    capture_v2_fuzz::exercise_fuzz_input as exercise_capture_v2_fuzz_input,
    config_fuzz::exercise_fuzz_input as exercise_config_fuzz_input,
    context_manifest_fuzz::exercise_fuzz_input as exercise_context_manifest_fuzz_input,
    context_package_fuzz::exercise_fuzz_input as exercise_context_package_fuzz_input,
    context_source_fuzz::exercise_fuzz_input as exercise_context_source_fuzz_input,
    provider_audit::inventory_compare::http1::exercise_fuzz_input as exercise_http_response_fuzz_input,
    provider_audit::inventory_compare::parser::exercise_fuzz_input as exercise_inventory_text_fuzz_input,
    provider_audit::parser::exercise_fuzz_input as exercise_provider_audit_fuzz_input,
    raw_capture_activation_fuzz::exercise_fuzz_input as exercise_raw_capture_activation_fuzz_input,
    stationxml_fuzz::exercise_fuzz_input as exercise_stationxml_fuzz_input,
};

fn exercise_capture_envelope_fuzz_input(data: &[u8]) {
    exercise_capture_fuzz_input(data, false);
}

fn exercise_capture_manifest_fuzz_input(data: &[u8]) {
    exercise_capture_fuzz_input(data, true);
}

const MAX_CORPUS_FILES_PER_TARGET: usize = 128;
const MAX_ENCODED_SEED_BYTES: usize = 524_292;
const MUTATION_POSITIONS: usize = 32;
const PROVIDER_AUDIT_CORPUS_FILES: [&str; 44] = [
    "greeting-bare-lf",
    "greeting-control",
    "greeting-valid-v3",
    "greeting-valid-v4",
    "header-data-over-limit",
    "header-invalid-signature",
    "header-station-over-limit",
    "header-valid-data-max",
    "header-valid-info-max",
    "header-zero-payload",
    "info-error.json",
    "info-malformed.json",
    "info-over-limit",
    "info-success.json",
    "legacy-info-invalid-marker",
    "legacy-info-missing-final",
    "legacy-info-truncated",
    "legacy-info-valid-final",
    "legacy-info-valid-multipart",
    "response-invalid-utf8",
    "response-ok",
    "response-over-limit",
    "ringserver-info-bad-blockette",
    "ringserver-info-bad-padding",
    "ringserver-info-bad-sample-count",
    "ringserver-info-bad-text",
    "ringserver-info-error-channel",
    "ringserver-info-valid-final",
    "ringserver-info-valid-multipart",
    "ringserver-streams-composed-valid",
    "ringserver-streams-xml-attribute-order",
    "ringserver-streams-xml-bad-declaration",
    "ringserver-streams-xml-bad-entity",
    "ringserver-streams-xml-bad-time",
    "ringserver-streams-xml-doctype",
    "ringserver-streams-xml-duplicate-station",
    "ringserver-streams-xml-duplicate-stream",
    "ringserver-streams-xml-invalid-utf8",
    "ringserver-streams-xml-oversize",
    "ringserver-streams-xml-stream-start-end",
    "ringserver-streams-xml-text",
    "ringserver-streams-xml-valid-empty",
    "ringserver-streams-xml-valid-station",
    "station-valid",
];
const INVENTORY_TEXT_CORPUS_FILES: [&str; 21] = [
    "duplicate-identity",
    "duplicate-time-alias",
    "empty-input",
    "error-later-lines",
    "error-long",
    "error-status-mismatch",
    "error-unsafe",
    "error-valid",
    "extra-column",
    "interior-blank",
    "invalid-numeric",
    "invalid-time",
    "invalid-time-offset",
    "response-large-over",
    "response-standard-over",
    "unsupported-header",
    "valid-comments-formal-header",
    "valid-cx",
    "valid-fdsn-time-forms",
    "valid-nz",
    "wrong-channel",
];
const HTTP_RESPONSE_CORPUS_FILES: [&str; 14] = [
    "ambiguous-framing",
    "duplicate-length",
    "empty-input",
    "forbidden-headers",
    "header-bytes-over",
    "header-fields-over",
    "invalid-chunk",
    "large-body-over",
    "oversized-length",
    "standard-body-over",
    "truncated-length",
    "valid-chunked",
    "valid-close",
    "valid-length",
];
const CAPTURE_ENVELOPE_CORPUS_FILES: [&str; 9] = [
    "empty-input",
    "fixed-prefix-only",
    "header-length-over-limit",
    "invalid-json-header",
    "invalid-magic",
    "payload-length-over-limit",
    "payload-maximum-plus-one",
    "unsupported-version",
    "valid-envelope",
];
const CAPTURE_MANIFEST_CORPUS_FILES: [&str; 8] = [
    "empty-input",
    "invalid-file-name",
    "malformed-json",
    "manifest-over-limit",
    "unknown-field",
    "unsupported-capture-version",
    "unsupported-manifest-version",
    "valid-manifest",
];
const CAPTURE_V2_CORPUS_FILES: [&str; 10] = [
    "empty-input",
    "fixed-prefix-only",
    "fixed-provisional-prefix",
    "invalid-magic",
    "malformed-manifest",
    "manifest-over-limit",
    "uncompressed-over-limit",
    "valid-fixture",
    "valid-owner",
    "valid-owner-start",
];
const CAPTURE_RUN_LEDGER_CORPUS_FILES: [&str; 12] = [
    "empty-input",
    "malformed-json",
    "object-over-limit",
    "unknown-schema",
    "valid-admission",
    "valid-final",
    "valid-resolution",
    "valid-start",
    "valid-v2-admission",
    "valid-v2-final",
    "valid-v2-resolution",
    "valid-v2-start",
];
const ACQUISITION_EXPOSURE_CORPUS_FILES: [&str; 8] = [
    "empty-input",
    "malformed-json",
    "object-over-limit",
    "unknown-field",
    "unknown-schema",
    "valid-event",
    "valid-final",
    "valid-start",
];
const RAW_CAPTURE_ACTIVATION_CORPUS_FILES: [&str; 6] = [
    "empty-input",
    "malformed-json",
    "object-over-limit",
    "unknown-field",
    "unknown-schema",
    "valid-activation",
];
const RT0_CONTROL_CORPUS_FILES: [&str; 17] = [
    "empty-input",
    "oversized-control",
    "valid-control",
    "valid-deletion-intent",
    "valid-deletion-registration",
    "valid-ordinary-log",
    "valid-reference-clock-profile",
    "valid-reference-host-observation",
    "valid-reference-host-probe-result",
    "valid-reference-host-profile",
    "valid-result",
    "valid-revocation",
    "valid-successor",
    "valid-tombstone",
    "valid-windows-host-verification-observation",
    "valid-windows-host-verification-registration",
    "valid-windows-host-verification-result",
];
const RT0_WINDOWS_HOST_VERIFIER_CORPUS_FILES: [&str; 3] =
    ["empty-input", "malformed-json", "valid-private-input"];
const CONTEXT_MANIFEST_CORPUS_FILES: [&str; 10] = [
    "duplicate-layer",
    "empty-input",
    "malformed-json",
    "manifest-over-limit",
    "path-traversal",
    "resource-over-limit",
    "rights-unknown",
    "unknown-field",
    "unsupported-schema",
    "valid-manifest",
];
const CONTEXT_SOURCE_CORPUS_FILES: [&str; 12] = [
    "duplicate-artifact",
    "empty-input",
    "inventory-over-limit",
    "malformed-json",
    "path-traversal",
    "resource-over-limit",
    "rights-unknown",
    "unknown-field",
    "unsupported-schema",
    "valid-inventory",
    "wrong-commit-url",
    "wrong-snapshot",
];
const CONTEXT_PACKAGE_CORPUS_FILES: [&str; 11] = [
    "count-drift",
    "empty-input",
    "malformed-json",
    "open-ring",
    "out-of-bounds",
    "package-over-limit",
    "skipped-index",
    "third-coordinate",
    "unknown-field",
    "unsupported-schema",
    "valid-package",
];
const STATIONXML_CORPUS_FILES: [&str; 7] = [
    "default-document-over-limit",
    "doctype",
    "malformed-root",
    "overlapping-epochs",
    "timezone-free",
    "valid-minimal",
    "wrong-namespace",
];
const CONFIGURATION_CORPUS_FILES: [&str; 7] = [
    "malformed-toml",
    "schema1-disabled",
    "schema2-disabled",
    "schema3-injected",
    "schema3-registered-shape",
    "unknown-field",
    "unknown-schema",
];

#[derive(Clone, Copy)]
struct TargetSpec {
    name: &'static str,
    corpus_directory: &'static str,
    expected_files: &'static [&'static str],
    exercise: fn(&[u8]),
}

const TARGETS: [TargetSpec; 16] = [
    TargetSpec {
        name: "configuration",
        corpus_directory: "fuzz/corpus/configuration",
        expected_files: &CONFIGURATION_CORPUS_FILES,
        exercise: exercise_config_fuzz_input,
    },
    TargetSpec {
        name: "provider_audit",
        corpus_directory: "fuzz/corpus/provider_audit",
        expected_files: &PROVIDER_AUDIT_CORPUS_FILES,
        exercise: exercise_provider_audit_fuzz_input,
    },
    TargetSpec {
        name: "inventory_text",
        corpus_directory: "fuzz/corpus/inventory_text",
        expected_files: &INVENTORY_TEXT_CORPUS_FILES,
        exercise: exercise_inventory_text_fuzz_input,
    },
    TargetSpec {
        name: "http_response",
        corpus_directory: "fuzz/corpus/http_response",
        expected_files: &HTTP_RESPONSE_CORPUS_FILES,
        exercise: exercise_http_response_fuzz_input,
    },
    TargetSpec {
        name: "capture_envelope",
        corpus_directory: "fuzz/corpus/capture_envelope",
        expected_files: &CAPTURE_ENVELOPE_CORPUS_FILES,
        exercise: exercise_capture_envelope_fuzz_input,
    },
    TargetSpec {
        name: "capture_manifest",
        corpus_directory: "fuzz/corpus/capture_manifest",
        expected_files: &CAPTURE_MANIFEST_CORPUS_FILES,
        exercise: exercise_capture_manifest_fuzz_input,
    },
    TargetSpec {
        name: "capture_v2",
        corpus_directory: "fuzz/corpus/capture_v2",
        expected_files: &CAPTURE_V2_CORPUS_FILES,
        exercise: exercise_capture_v2_fuzz_input,
    },
    TargetSpec {
        name: "capture_run_ledger",
        corpus_directory: "fuzz/corpus/capture_run_ledger",
        expected_files: &CAPTURE_RUN_LEDGER_CORPUS_FILES,
        exercise: exercise_capture_run_ledger_fuzz_input,
    },
    TargetSpec {
        name: "acquisition_exposure",
        corpus_directory: "fuzz/corpus/acquisition_exposure",
        expected_files: &ACQUISITION_EXPOSURE_CORPUS_FILES,
        exercise: exercise_acquisition_exposure_fuzz_input,
    },
    TargetSpec {
        name: "raw_capture_activation",
        corpus_directory: "fuzz/corpus/raw_capture_activation",
        expected_files: &RAW_CAPTURE_ACTIVATION_CORPUS_FILES,
        exercise: exercise_raw_capture_activation_fuzz_input,
    },
    TargetSpec {
        name: "rt0_control",
        corpus_directory: "fuzz/corpus/rt0_control",
        expected_files: &RT0_CONTROL_CORPUS_FILES,
        exercise: exercise_rt0_control_fuzz_input,
    },
    TargetSpec {
        name: "rt0_windows_host_verifier",
        corpus_directory: "fuzz/corpus/rt0_windows_host_verifier",
        expected_files: &RT0_WINDOWS_HOST_VERIFIER_CORPUS_FILES,
        exercise: exercise_rt0_windows_host_verifier_fuzz_input,
    },
    TargetSpec {
        name: "context_manifest",
        corpus_directory: "fuzz/corpus/context_manifest",
        expected_files: &CONTEXT_MANIFEST_CORPUS_FILES,
        exercise: exercise_context_manifest_fuzz_input,
    },
    TargetSpec {
        name: "context_package",
        corpus_directory: "fuzz/corpus/context_package",
        expected_files: &CONTEXT_PACKAGE_CORPUS_FILES,
        exercise: exercise_context_package_fuzz_input,
    },
    TargetSpec {
        name: "context_source_inventory",
        corpus_directory: "fuzz/corpus/context_source_inventory",
        expected_files: &CONTEXT_SOURCE_CORPUS_FILES,
        exercise: exercise_context_source_fuzz_input,
    },
    TargetSpec {
        name: "stationxml",
        corpus_directory: "fuzz/corpus/stationxml",
        expected_files: &STATIONXML_CORPUS_FILES,
        exercise: exercise_stationxml_fuzz_input,
    },
];

pub(crate) fn run(
    root: &Path,
    mut arguments: impl Iterator<Item = OsString>,
) -> Result<(), TaskError> {
    let action = arguments.next().ok_or(TaskError::Usage)?;
    if action != "smoke" || arguments.next().is_some() {
        return Err(TaskError::Usage);
    }
    let report = run_all_corpora(root)?;
    write_report(&report)
}

pub(crate) fn write_report(report: &FuzzSmokeReport) -> Result<(), TaskError> {
    let stdout = io::stdout();
    let mut output = stdout.lock();
    serde_json::to_writer_pretty(&mut output, &report)
        .map_err(|source| TaskError::Fuzz(format!("serialize fuzz-smoke report: {source}")))?;
    writeln!(output).map_err(|source| TaskError::Io("write fuzz-smoke report", source))
}

pub(crate) fn verify_committed(root: &Path) -> Result<FuzzSmokeReport, TaskError> {
    run_all_corpora(root)
}

fn run_all_corpora(root: &Path) -> Result<FuzzSmokeReport, TaskError> {
    let mut reports = Vec::with_capacity(TARGETS.len());
    let mut total_corpus_files = 0_usize;
    let mut total_corpus_bytes = 0_u64;
    let mut total_executed_cases = 0_u64;
    let mut corpus_set_hash = Sha256::new();
    for target in TARGETS {
        let report = run_corpus(&root.join(target.corpus_directory), target)?;
        total_corpus_files = total_corpus_files
            .checked_add(report.corpus_files)
            .ok_or_else(|| TaskError::Fuzz("fuzz corpus file total overflow".to_owned()))?;
        total_corpus_bytes = total_corpus_bytes
            .checked_add(report.corpus_bytes)
            .ok_or_else(|| TaskError::Fuzz("fuzz corpus byte total overflow".to_owned()))?;
        total_executed_cases = total_executed_cases
            .checked_add(report.executed_cases)
            .ok_or_else(|| TaskError::Fuzz("fuzz-smoke case total overflow".to_owned()))?;
        hash_framed(&mut corpus_set_hash, report.target.as_bytes())?;
        hash_framed(&mut corpus_set_hash, report.corpus_sha256.as_bytes())?;
        reports.push(report);
    }

    Ok(FuzzSmokeReport {
        schema_version: "eew.fuzz-smoke/15",
        targets: reports,
        total_corpus_files,
        total_corpus_bytes,
        total_executed_cases,
        corpus_set_sha256: hex::encode(corpus_set_hash.finalize()),
        network_access: false,
        raw_provider_data: false,
        external_capture_data: false,
        external_context_data: true,
        sanitizer_instrumented: false,
        interpretation: "deterministic finite smoke coverage; not a substitute for pinned sanitizer fuzz campaigns",
    })
}

fn run_corpus(corpus: &Path, target: TargetSpec) -> Result<FuzzTargetReport, TaskError> {
    let metadata = fs::symlink_metadata(corpus)
        .map_err(|source| TaskError::Io("inspect fuzz corpus directory", source))?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(TaskError::Fuzz(format!(
            "fuzz corpus `{}` must be a real directory",
            corpus.display()
        )));
    }

    let mut files = Vec::new();
    for entry in fs::read_dir(corpus)
        .map_err(|source| TaskError::Io("read fuzz corpus directory", source))?
    {
        let entry = entry.map_err(|source| TaskError::Io("read fuzz corpus entry", source))?;
        let path = entry.path();
        let entry_metadata = fs::symlink_metadata(&path)
            .map_err(|source| TaskError::Io("inspect fuzz corpus entry", source))?;
        if !entry_metadata.is_file() || entry_metadata.file_type().is_symlink() {
            return Err(TaskError::Fuzz(format!(
                "fuzz corpus entry `{}` must be a regular file",
                path.display()
            )));
        }
        files.push(path);
    }
    files.sort();
    if files.is_empty() || files.len() > MAX_CORPUS_FILES_PER_TARGET {
        return Err(TaskError::Fuzz(format!(
            "fuzz corpus file count {} is outside 1..={MAX_CORPUS_FILES_PER_TARGET}",
            files.len()
        )));
    }
    let names = files
        .iter()
        .map(|path| corpus_name(path))
        .collect::<Result<Vec<_>, _>>()?;
    if names != target.expected_files {
        return Err(TaskError::Fuzz(format!(
            "fuzz corpus for `{}` contains unreviewed or missing entries: expected {:?}, found {names:?}",
            target.name, target.expected_files
        )));
    }

    let mut corpus_hash = Sha256::new();
    let mut case_count = 0_u64;
    let mut total_seed_bytes = 0_u64;
    for path in &files {
        let name = corpus_name(path)?;
        let bytes = fs::read(path).map_err(|source| TaskError::Io("read fuzz seed", source))?;
        if bytes.len() > MAX_ENCODED_SEED_BYTES {
            return Err(TaskError::Fuzz(format!(
                "fuzz seed `{name}` has {} bytes, exceeding {MAX_ENCODED_SEED_BYTES}",
                bytes.len()
            )));
        }
        hash_framed(&mut corpus_hash, name.as_bytes())?;
        hash_framed(&mut corpus_hash, &bytes)?;
        total_seed_bytes = total_seed_bytes
            .checked_add(u64::try_from(bytes.len()).map_err(|_| {
                TaskError::Fuzz("fuzz seed length does not fit report schema".to_owned())
            })?)
            .ok_or_else(|| TaskError::Fuzz("fuzz corpus byte count overflow".to_owned()))?;
        exercise_case(&bytes, target.exercise, &mut case_count)?;
        exercise_mutations(&bytes, target.exercise, &mut case_count)?;
    }

    Ok(FuzzTargetReport {
        target: target.name,
        corpus_directory: target.corpus_directory,
        corpus_files: files.len(),
        corpus_bytes: total_seed_bytes,
        executed_cases: case_count,
        corpus_sha256: hex::encode(corpus_hash.finalize()),
    })
}

fn corpus_name(path: &Path) -> Result<&str, TaskError> {
    path.file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| TaskError::Fuzz(format!("fuzz seed path `{}` is not UTF-8", path.display())))
}

fn hash_framed(hasher: &mut Sha256, bytes: &[u8]) -> Result<(), TaskError> {
    let length = u64::try_from(bytes.len())
        .map_err(|_| TaskError::Fuzz("fuzz hash frame exceeds u64".to_owned()))?;
    hasher.update(length.to_le_bytes());
    hasher.update(bytes);
    Ok(())
}

fn exercise_mutations(
    seed: &[u8],
    exercise: fn(&[u8]),
    case_count: &mut u64,
) -> Result<(), TaskError> {
    exercise_case(&[], exercise, case_count)?;
    let boundaries = [0, 1, 2, 3, 4, 16, 17, 18, seed.len() / 2, seed.len()];
    for boundary in boundaries {
        let end = boundary.min(seed.len());
        exercise_case(&seed[..end], exercise, case_count)?;
    }

    if !seed.is_empty() {
        let position_count = seed.len().min(MUTATION_POSITIONS);
        // Reuse one exact seed copy and restore every flipped bit after the
        // exercise. This preserves byte-for-byte case order while avoiding an
        // allocation and full seed copy for every one-bit mutation.
        let mut mutated = seed.to_vec();
        for ordinal in 0..position_count {
            let position = ordinal
                .checked_mul(seed.len())
                .ok_or_else(|| TaskError::Fuzz("fuzz mutation position overflow".to_owned()))?
                / position_count;
            for bit in 0..8 {
                let mask = 1_u8 << bit;
                mutated[position] ^= mask;
                exercise_case(&mutated, exercise, case_count)?;
                mutated[position] ^= mask;
            }
        }
    }

    for suffix in [b"\0".as_slice(), b"\xff".as_slice(), b"\r\n".as_slice()] {
        let mut appended = Vec::with_capacity(seed.len().saturating_add(suffix.len()));
        appended.extend_from_slice(seed);
        appended.extend_from_slice(suffix);
        exercise_case(&appended, exercise, case_count)?;
    }
    Ok(())
}

fn exercise_case(bytes: &[u8], exercise: fn(&[u8]), case_count: &mut u64) -> Result<(), TaskError> {
    exercise(bytes);
    *case_count = case_count
        .checked_add(1)
        .ok_or_else(|| TaskError::Fuzz("fuzz-smoke case count overflow".to_owned()))?;
    Ok(())
}

#[derive(Debug, Serialize)]
pub(crate) struct FuzzSmokeReport {
    pub(crate) schema_version: &'static str,
    pub(crate) targets: Vec<FuzzTargetReport>,
    pub(crate) total_corpus_files: usize,
    pub(crate) total_corpus_bytes: u64,
    pub(crate) total_executed_cases: u64,
    pub(crate) corpus_set_sha256: String,
    pub(crate) network_access: bool,
    pub(crate) raw_provider_data: bool,
    pub(crate) external_capture_data: bool,
    pub(crate) external_context_data: bool,
    pub(crate) sanitizer_instrumented: bool,
    pub(crate) interpretation: &'static str,
}

#[derive(Debug, Serialize)]
pub(crate) struct FuzzTargetReport {
    pub(crate) target: &'static str,
    pub(crate) corpus_directory: &'static str,
    pub(crate) corpus_files: usize,
    pub(crate) corpus_bytes: u64,
    pub(crate) executed_cases: u64,
    pub(crate) corpus_sha256: String,
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::tempdir;

    use super::{TARGETS, TargetSpec, run_all_corpora, run_corpus};

    fn no_op(_data: &[u8]) {}

    const TEST_TARGET: TargetSpec = TargetSpec {
        name: "test",
        corpus_directory: "unused",
        expected_files: &["seed"],
        exercise: no_op,
    };

    #[test]
    fn committed_corpus_report_is_deterministic() {
        let root = super::super::workspace_root().expect("workspace root must resolve in tests");
        // Both complete passes are independent and read-only. Running them on
        // two bounded scoped threads preserves every executed case while
        // retaining enough wall-time margin for the unchanged CI timeout.
        let (first, second) = std::thread::scope(|scope| {
            let first = scope.spawn(|| run_all_corpora(&root));
            let second = scope.spawn(|| run_all_corpora(&root));
            (
                first
                    .join()
                    .expect("first committed corpus pass must not panic")
                    .expect("committed corpora must pass"),
                second
                    .join()
                    .expect("second committed corpus pass must not panic")
                    .expect("committed corpora must repeat"),
            )
        });
        assert_eq!(first.schema_version, "eew.fuzz-smoke/15");
        assert_eq!(first.targets.len(), TARGETS.len());
        assert_eq!(first.corpus_set_sha256, second.corpus_set_sha256);
        assert_eq!(first.total_executed_cases, second.total_executed_cases);
        assert!(first.total_executed_cases > first.total_corpus_files as u64);
        assert!(first.external_context_data);
    }

    #[test]
    fn empty_corpus_is_rejected() {
        let directory = tempdir().expect("temporary directory must be available");
        assert!(run_corpus(directory.path(), TEST_TARGET).is_err());
    }

    #[test]
    fn nested_entry_is_rejected() {
        let directory = tempdir().expect("temporary directory must be available");
        fs::create_dir(directory.path().join("nested"))
            .expect("nested test directory must be created");
        assert!(run_corpus(directory.path(), TEST_TARGET).is_err());
    }

    #[test]
    fn unreviewed_corpus_entry_is_rejected() {
        let directory = tempdir().expect("temporary directory must be available");
        fs::write(directory.path().join("unreviewed"), b"seed").expect("test seed must be created");
        assert!(run_corpus(directory.path(), TEST_TARGET).is_err());
    }
}
