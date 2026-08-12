use std::{
    ffi::OsString,
    fs,
    io::{self, Write},
    path::Path,
};

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::{TaskError, provider_audit::parser::exercise_fuzz_input};

const CORPUS_DIRECTORY: &str = "fuzz/corpus/provider_audit";
const MAX_CORPUS_FILES: usize = 128;
const MAX_SEED_BYTES: usize = 524_292;
const MUTATION_POSITIONS: usize = 32;
const EXPECTED_CORPUS_FILES: [&str; 14] = [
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
    "response-invalid-utf8",
    "response-ok",
    "response-over-limit",
    "station-valid",
];

pub(crate) fn run(
    root: &Path,
    mut arguments: impl Iterator<Item = OsString>,
) -> Result<(), TaskError> {
    let action = arguments.next().ok_or(TaskError::Usage)?;
    if action != "smoke" || arguments.next().is_some() {
        return Err(TaskError::Usage);
    }
    let report = run_corpus(&root.join(CORPUS_DIRECTORY))?;
    let stdout = io::stdout();
    let mut output = stdout.lock();
    serde_json::to_writer_pretty(&mut output, &report)
        .map_err(|source| TaskError::Fuzz(format!("serialize fuzz-smoke report: {source}")))?;
    writeln!(output).map_err(|source| TaskError::Io("write fuzz-smoke report", source))
}

fn run_corpus(corpus: &Path) -> Result<FuzzSmokeReport, TaskError> {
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
    if files.is_empty() || files.len() > MAX_CORPUS_FILES {
        return Err(TaskError::Fuzz(format!(
            "fuzz corpus file count {} is outside 1..={MAX_CORPUS_FILES}",
            files.len()
        )));
    }
    let names = files
        .iter()
        .map(|path| corpus_name(path))
        .collect::<Result<Vec<_>, _>>()?;
    if names != EXPECTED_CORPUS_FILES {
        return Err(TaskError::Fuzz(format!(
            "fuzz corpus contains unreviewed or missing entries: expected {EXPECTED_CORPUS_FILES:?}, found {names:?}"
        )));
    }

    let mut corpus_hash = Sha256::new();
    let mut case_count = 0_u64;
    let mut total_seed_bytes = 0_u64;
    for path in &files {
        let name = corpus_name(path)?;
        let bytes = fs::read(path).map_err(|source| TaskError::Io("read fuzz seed", source))?;
        if bytes.len() > MAX_SEED_BYTES {
            return Err(TaskError::Fuzz(format!(
                "fuzz seed `{name}` has {} bytes, exceeding {MAX_SEED_BYTES}",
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
        exercise_case(&bytes, &mut case_count)?;
        exercise_mutations(&bytes, &mut case_count)?;
    }

    Ok(FuzzSmokeReport {
        schema_version: "eew.fuzz-smoke/1",
        target: "provider_audit",
        corpus_directory: CORPUS_DIRECTORY,
        corpus_files: files.len(),
        corpus_bytes: total_seed_bytes,
        executed_cases: case_count,
        corpus_sha256: hex::encode(corpus_hash.finalize()),
        network_access: false,
        raw_provider_data: false,
        sanitizer_instrumented: false,
        interpretation: "deterministic finite smoke coverage; not a substitute for a nightly sanitizer fuzz campaign",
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

fn exercise_mutations(seed: &[u8], case_count: &mut u64) -> Result<(), TaskError> {
    exercise_case(&[], case_count)?;
    let boundaries = [0, 1, 2, 3, 4, 16, 17, 18, seed.len() / 2, seed.len()];
    for boundary in boundaries {
        let end = boundary.min(seed.len());
        exercise_case(&seed[..end], case_count)?;
    }

    if !seed.is_empty() {
        let position_count = seed.len().min(MUTATION_POSITIONS);
        for ordinal in 0..position_count {
            let position = ordinal
                .checked_mul(seed.len())
                .ok_or_else(|| TaskError::Fuzz("fuzz mutation position overflow".to_owned()))?
                / position_count;
            for bit in 0..8 {
                let mut mutated = seed.to_vec();
                mutated[position] ^= 1_u8 << bit;
                exercise_case(&mutated, case_count)?;
            }
        }
    }

    for suffix in [b"\0".as_slice(), b"\xff".as_slice(), b"\r\n".as_slice()] {
        let mut appended = Vec::with_capacity(seed.len().saturating_add(suffix.len()));
        appended.extend_from_slice(seed);
        appended.extend_from_slice(suffix);
        exercise_case(&appended, case_count)?;
    }
    Ok(())
}

fn exercise_case(bytes: &[u8], case_count: &mut u64) -> Result<(), TaskError> {
    exercise_fuzz_input(bytes);
    *case_count = case_count
        .checked_add(1)
        .ok_or_else(|| TaskError::Fuzz("fuzz-smoke case count overflow".to_owned()))?;
    Ok(())
}

#[derive(Debug, Serialize)]
struct FuzzSmokeReport {
    schema_version: &'static str,
    target: &'static str,
    corpus_directory: &'static str,
    corpus_files: usize,
    corpus_bytes: u64,
    executed_cases: u64,
    corpus_sha256: String,
    network_access: bool,
    raw_provider_data: bool,
    sanitizer_instrumented: bool,
    interpretation: &'static str,
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::tempdir;

    use super::{CORPUS_DIRECTORY, run_corpus};

    #[test]
    fn committed_corpus_report_is_deterministic() {
        let root = super::super::workspace_root().expect("workspace root must resolve in tests");
        let first = run_corpus(&root.join(CORPUS_DIRECTORY)).expect("committed corpus must pass");
        let second =
            run_corpus(&root.join(CORPUS_DIRECTORY)).expect("committed corpus must repeat");
        assert_eq!(first.corpus_sha256, second.corpus_sha256);
        assert_eq!(first.executed_cases, second.executed_cases);
        assert!(first.executed_cases > first.corpus_files as u64);
    }

    #[test]
    fn empty_corpus_is_rejected() {
        let directory = tempdir().expect("temporary directory must be available");
        assert!(run_corpus(directory.path()).is_err());
    }

    #[test]
    fn nested_entry_is_rejected() {
        let directory = tempdir().expect("temporary directory must be available");
        fs::create_dir(directory.path().join("nested"))
            .expect("nested test directory must be created");
        assert!(run_corpus(directory.path()).is_err());
    }

    #[test]
    fn unreviewed_corpus_entry_is_rejected() {
        let directory = tempdir().expect("temporary directory must be available");
        fs::write(directory.path().join("unreviewed"), b"seed").expect("test seed must be created");
        assert!(run_corpus(directory.path()).is_err());
    }
}
