//! Shared local transport location; no network or scientific authority.

use std::io;

/// The daemon and console use the same platform-local default.
/// Unix endpoints live in a per-effective-user private runtime directory.
///
/// # Errors
/// Refuses an unsafe existing Unix runtime directory or a non-UTF-8 path.
#[cfg_attr(
    windows,
    allow(
        clippy::unnecessary_wraps,
        reason = "Unix validation can fail; callers share one platform-neutral signature"
    )
)]
pub fn default_endpoint() -> io::Result<String> {
    #[cfg(windows)]
    {
        Ok(r"\\.\pipe\eew-local-client".to_owned())
    }
    #[cfg(unix)]
    {
        let base = std::env::var_os("XDG_RUNTIME_DIR")
            .map(std::path::PathBuf::from)
            .filter(|path| path.is_absolute())
            .unwrap_or_else(std::env::temp_dir);
        let path = base
            .join(format!("eew-{}", rustix::process::geteuid().as_raw()))
            .join("client.sock");
        validate_existing_parent(&path)?;
        path.into_os_string().into_string().map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "local endpoint path must be UTF-8",
            )
        })
    }
}

#[cfg(unix)]
fn validate_directory(path: &std::path::Path) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.file_type().is_dir()
        || metadata.uid() != rustix::process::geteuid().as_raw()
        || metadata.permissions().mode() & 0o777 != 0o700
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "local endpoint requires a non-symlink 0700 directory owned by the current user",
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn validate_existing_parent(path: &std::path::Path) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "local endpoint needs a private parent directory",
            )
        })?;
    match validate_directory(parent) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// Create only missing directories; never repair permissions or follow a
/// pre-existing leaf-directory symlink on behalf of an endpoint configuration.
///
/// # Errors
/// Returns filesystem errors or refuses a parent with unsafe ownership/type/mode.
#[cfg(unix)]
pub fn prepare_parent(path: &std::path::Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    validate_existing_parent(path)?;
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "local endpoint needs a parent directory",
        )
    })?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)?;
    validate_directory(parent)
}
