use std::{
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use eew_capture::{CaptureStorage, FilesystemCaptureStorage};

pub(crate) fn read_bounded(path: &Path, maximum: u64, label: &str) -> Result<Vec<u8>> {
    let metadata = fs::metadata(path)
        .with_context(|| format!("read {label} metadata from {}", path.display()))?;
    ensure!(metadata.is_file(), "{label} path is not a regular file");
    ensure!(metadata.len() <= maximum, "{label} exceeds {maximum} bytes");

    let file = File::open(path).with_context(|| format!("open {label} {}", path.display()))?;
    let mut bytes = Vec::with_capacity(usize::try_from(metadata.len())?);
    file.take(maximum.saturating_add(1))
        .read_to_end(&mut bytes)?;
    ensure!(
        u64::try_from(bytes.len())? <= maximum,
        "{label} exceeded bound while reading"
    );
    Ok(bytes)
}

pub(crate) fn write_create_new(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = output_parent(path);
    ensure!(
        parent.is_dir(),
        "output parent does not exist or is not a directory"
    );
    let file_name = path
        .file_name()
        .and_then(|value| value.to_str())
        .context("output file name must be valid UTF-8")?;
    let storage = FilesystemCaptureStorage::new(parent.as_path())
        .with_context(|| format!("open immutable output root {}", parent.display()))?;
    storage
        .write_immutable(file_name, bytes)
        .with_context(|| format!("write immutable manifest {}", path.display()))
}

fn output_parent(path: &Path) -> PathBuf {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    }
}
