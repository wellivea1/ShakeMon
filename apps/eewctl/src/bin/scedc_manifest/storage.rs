use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::Path,
};

use anyhow::{Context, Result, ensure};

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
    if let Some(parent) = path.parent() {
        ensure!(
            parent.as_os_str().is_empty() || parent.is_dir(),
            "output parent does not exist or is not a directory"
        );
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .with_context(|| {
            format!(
                "create manifest without replacement at {}",
                path.display()
            )
        })?;
    if let Err(error) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        drop(file);
        let _remove_result = fs::remove_file(path);
        return Err(error).with_context(|| format!("write manifest {}", path.display()));
    }
    Ok(())
}