//! Verify exact source tar bytes through the repository's existing Git exporter.

use std::{
    ffi::OsString,
    fs::{self, File},
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use serde::Serialize;
use sha2::{Digest, Sha256};

use super::TaskError;

const USAGE: &str = "usage: cargo xtask provenance verify-source-tar COMMIT --archive FILE|-";

#[derive(Serialize)]
struct Receipt {
    schema_version: &'static str,
    verification: &'static str,
    source_commit: String,
    source_tree: String,
    git_version: String,
    bytes: u64,
    sha256: String,
}

pub(super) fn run(
    root: &Path,
    mut arguments: impl Iterator<Item = OsString>,
) -> Result<(), TaskError> {
    let (Some(commit), Some(flag), Some(archive), None) = (
        arguments.next(),
        arguments.next(),
        arguments.next(),
        arguments.next(),
    ) else {
        return Err(error(USAGE));
    };
    let commit = commit
        .to_str()
        .filter(|_| flag == "--archive")
        .ok_or_else(|| error(USAGE))?;
    let receipt = if archive == "-" {
        verify(root, commit, io::stdin().lock())?
    } else {
        let path = root.join(PathBuf::from(archive));
        if !fs::metadata(&path)
            .map_err(|source| error(format!("could not inspect source tar: {source}")))?
            .is_file()
        {
            return Err(error("source tar input must be a regular file"));
        }
        let file = File::open(path)
            .map_err(|source| error(format!("could not open source tar: {source}")))?;
        verify(root, commit, BufReader::new(file))?
    };

    let mut output = io::stdout().lock();
    serde_json::to_writer_pretty(&mut output, &receipt)
        .map_err(|source| error(format!("could not write source tar receipt: {source}")))?;
    writeln!(output)
        .map_err(|source| error(format!("could not finish source tar receipt: {source}")))
}

fn verify(root: &Path, commit: &str, input: impl BufRead) -> Result<Receipt, TaskError> {
    if !matches!(commit.len(), 40 | 64)
        || !commit
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(error(
            "source tar requires a full lowercase Git commit object ID",
        ));
    }
    let source_commit = git_text(
        root,
        &["rev-parse", "--verify", &format!("{commit}^{{commit}}")],
    )?;
    if source_commit != commit {
        return Err(error(
            "source tar object ID does not name the commit directly",
        ));
    }
    let source_tree = git_text(
        root,
        &["rev-parse", "--verify", &format!("{commit}^{{tree}}")],
    )?;
    let git_version = git_text(root, &["--version"])?;

    let mut archive = git(root)
        .args(["archive", "--format=tar", commit])
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|source| error(format!("could not start Git source tar export: {source}")))?;
    let matched = archive
        .stdout
        .take()
        .ok_or_else(|| error("Git source tar export is missing stdout"))
        .and_then(|stdout| compare(BufReader::new(stdout), input));
    if matched.is_err() {
        let _kill = archive.kill();
    }
    let status = archive.wait().map_err(|source| {
        error(format!(
            "could not wait for Git source tar export: {source}"
        ))
    })?;
    let (bytes, sha256) = matched?;
    if !status.success() {
        return Err(error(format!("Git source tar export failed with {status}")));
    }

    Ok(Receipt {
        schema_version: "eew.provenance.source-tar-verification/1",
        verification: "exact_local_git_archive",
        source_commit,
        source_tree,
        git_version,
        bytes,
        sha256,
    })
}

fn compare(
    mut expected: impl BufRead,
    mut input: impl BufRead,
) -> Result<(u64, String), TaskError> {
    let mut bytes = 0_u64;
    let mut digest = Sha256::new();
    loop {
        let original = input
            .fill_buf()
            .map_err(|source| error(format!("could not read source tar: {source}")))?;
        let generated = expected
            .fill_buf()
            .map_err(|source| error(format!("could not read Git source tar export: {source}")))?;
        let length = original.len().min(generated.len());
        if length == 0 {
            if original.len() != generated.len() {
                return Err(error(format!(
                    "source tar has a different length at byte {bytes}"
                )));
            }
            return Ok((bytes, format!("{:x}", digest.finalize())));
        }
        let chunk = &original[..length];
        if chunk != &generated[..length] {
            return Err(error(format!(
                "source tar differs from Git export in the block at byte {bytes}"
            )));
        }
        digest.update(chunk);
        bytes += length as u64;
        expected.consume(length);
        input.consume(length);
    }
}

fn git(root: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(root)
        .stdin(Stdio::null())
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1");
    command
}

fn git_text(root: &Path, args: &[&str]) -> Result<String, TaskError> {
    let output = git(root)
        .args(args)
        .output()
        .map_err(|source| error(format!("could not start Git: {source}")))?;
    if !output.status.success() {
        return Err(error(format!(
            "Git could not resolve source identity: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    String::from_utf8(output.stdout)
        .map(|text| text.trim().to_owned())
        .map_err(|source| error(format!("could not read Git source identity: {source}")))
}

fn error(message: impl Into<String>) -> TaskError {
    TaskError::Provenance(message.into())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::io::Cursor;

    use super::{BufReader, Path, compare, fs, git, git_text, verify};
    use crate::provenance::sha256_bytes;

    const PHASE_FIXTURE: &[u8] =
        include_bytes!("../../../tests/fixtures/stp-phase-reference/current.phase");
    const EXCLUDED: &[u8] = b"authored export-ignore control";

    #[test]
    fn checks_the_exact_archive_of_the_pinned_commit() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        fixture_git(root, &["init", "--quiet", "--template="]);
        fs::write(
            root.join(".gitattributes"),
            "/AGENTS.md export-ignore\n/docs export-ignore\n/docs/** export-ignore\n/*.phase binary\n",
        )
        .unwrap();
        fs::write(root.join("current.phase"), PHASE_FIXTURE).unwrap();
        fs::write(root.join("AGENTS.md"), EXCLUDED).unwrap();
        fs::create_dir(root.join("docs")).unwrap();
        fs::write(root.join("docs/review.md"), EXCLUDED).unwrap();
        fixture_git(root, &["add", "."]);
        fixture_git(root, &["commit", "--quiet", "-m", "first archive"]);
        let commit = git_text(root, &["rev-parse", "--verify", "HEAD"]).unwrap();
        let tree = git_text(root, &["rev-parse", "--verify", "HEAD^{tree}"]).unwrap();
        let original = fixture_git(root, &["archive", "--format=tar", &commit]);
        assert!(
            original
                .windows(PHASE_FIXTURE.len())
                .any(|row| row == PHASE_FIXTURE)
        );
        assert!(!original.windows(EXCLUDED.len()).any(|row| row == EXCLUDED));

        // A modified worktree and advanced HEAD cannot change the pinned export.
        fs::write(root.join("current.phase"), b"different fixture bytes").unwrap();
        fixture_git(root, &["commit", "--quiet", "-am", "second archive"]);
        let other = git_text(root, &["rev-parse", "--verify", "HEAD"]).unwrap();
        fs::write(root.join("current.phase"), b"uncommitted fixture change").unwrap();
        let verified = verify(root, &commit, original.as_slice()).unwrap();
        assert_eq!(verified.source_commit, commit);
        assert_eq!(verified.source_tree, tree);
        assert_eq!(verified.bytes, original.len() as u64);
        assert_eq!(verified.sha256, sha256_bytes(&original));
        assert!(verify(root, &other, original.as_slice()).is_err());
        assert!(verify(root, "HEAD", original.as_slice()).is_err());
    }

    #[test]
    fn compares_uneven_reads_and_refuses_mutation_or_length_change() {
        let original = b"one authored tar stream";
        let expected = || BufReader::with_capacity(3, Cursor::new(original));
        assert_eq!(
            compare(
                expected(),
                BufReader::with_capacity(7, Cursor::new(original))
            )
            .unwrap(),
            (original.len() as u64, sha256_bytes(original))
        );
        let mut changed = original.to_vec();
        changed[3] ^= 1;
        assert!(compare(expected(), changed.as_slice()).is_err());
        assert!(compare(expected(), &original[..original.len() - 1]).is_err());
        let mut appended = original.to_vec();
        appended.push(0);
        assert!(compare(expected(), appended.as_slice()).is_err());
    }

    fn fixture_git(root: &Path, args: &[&str]) -> Vec<u8> {
        let result = git(root)
            .args([
                "-c",
                "user.name=Source Tar Test",
                "-c",
                "user.email=source-tar@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        result.stdout
    }
}
