use std::{
    fs,
    io::Write,
    path::{Component, Path, PathBuf},
};

use tempfile::Builder;

use crate::CaptureError;

/// Narrow immutable-object operations required by the capture writer and reader.
///
/// This is a failure-injection seam, not a generic storage framework.
pub trait CaptureStorage: Send + Sync {
    /// Persists bytes under a single file name without replacing an existing file.
    fn write_immutable(&self, file_name: &str, bytes: &[u8]) -> Result<(), CaptureError>;

    /// Reads a named object or reports a typed storage failure.
    fn read(&self, file_name: &str) -> Result<Vec<u8>, CaptureError>;

    /// Reads a named object when it exists.
    fn read_optional(&self, file_name: &str) -> Result<Option<Vec<u8>>, CaptureError>;

    /// Lists immediate file names in deterministic lexical order.
    fn list_file_names(&self) -> Result<Vec<String>, CaptureError>;
}

/// Filesystem-backed immutable capture storage rooted in one directory.
#[derive(Clone, Debug)]
pub struct FilesystemCaptureStorage {
    root: PathBuf,
}

impl FilesystemCaptureStorage {
    /// Creates the capture root if needed.
    pub fn new(root: impl Into<PathBuf>) -> Result<Self, CaptureError> {
        let root = root.into();
        fs::create_dir_all(&root)
            .map_err(|source| CaptureError::io("create_capture_directory", &root, source))?;
        Ok(Self { root })
    }

    /// Returns the configured root.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn object_path(&self, file_name: &str) -> Result<PathBuf, CaptureError> {
        validate_file_name(file_name)?;
        Ok(self.root.join(file_name))
    }
}

impl CaptureStorage for FilesystemCaptureStorage {
    fn write_immutable(&self, file_name: &str, bytes: &[u8]) -> Result<(), CaptureError> {
        let final_path = self.object_path(file_name)?;
        let mut temporary = Builder::new()
            .prefix(".eew-capture-")
            .suffix(".tmp")
            .tempfile_in(&self.root)
            .map_err(|source| CaptureError::io("create_temporary_capture", &self.root, source))?;

        temporary.as_file_mut().write_all(bytes).map_err(|source| {
            CaptureError::io("write_temporary_capture", temporary.path(), source)
        })?;
        temporary.as_file_mut().flush().map_err(|source| {
            CaptureError::io("flush_temporary_capture", temporary.path(), source)
        })?;
        temporary.as_file().sync_all().map_err(|source| {
            CaptureError::io("sync_temporary_capture", temporary.path(), source)
        })?;

        let finalized = temporary.persist_noclobber(&final_path).map_err(|error| {
            if error.error.kind() == std::io::ErrorKind::AlreadyExists {
                CaptureError::ImmutableObjectExists {
                    path: final_path.clone(),
                }
            } else {
                CaptureError::io("finalize_immutable_capture", &final_path, error.error)
            }
        })?;
        finalized
            .sync_all()
            .map_err(|source| CaptureError::io("sync_final_capture", &final_path, source))?;
        sync_directory(&self.root)?;
        Ok(())
    }

    fn read(&self, file_name: &str) -> Result<Vec<u8>, CaptureError> {
        let path = self.object_path(file_name)?;
        fs::read(&path).map_err(|source| CaptureError::io("read_capture_object", path, source))
    }

    fn read_optional(&self, file_name: &str) -> Result<Option<Vec<u8>>, CaptureError> {
        let path = self.object_path(file_name)?;
        match fs::read(&path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(source) => Err(CaptureError::io("read_capture_object", path, source)),
        }
    }

    fn list_file_names(&self) -> Result<Vec<String>, CaptureError> {
        let entries = fs::read_dir(&self.root)
            .map_err(|source| CaptureError::io("list_capture_directory", &self.root, source))?;
        let mut names = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|source| {
                CaptureError::io("read_capture_directory_entry", &self.root, source)
            })?;
            let file_type = entry.file_type().map_err(|source| {
                CaptureError::io("inspect_capture_directory_entry", entry.path(), source)
            })?;
            if file_type.is_file() {
                let name =
                    entry
                        .file_name()
                        .into_string()
                        .map_err(|_| CaptureError::InvalidFileName {
                            name: "<non-UTF-8>".to_owned(),
                        })?;
                names.push(name);
            }
        }
        names.sort();
        Ok(names)
    }
}

fn validate_file_name(file_name: &str) -> Result<(), CaptureError> {
    let path = Path::new(file_name);
    let mut components = path.components();
    let first = components.next();
    if file_name.is_empty()
        || components.next().is_some()
        || !matches!(first, Some(Component::Normal(_)))
    {
        return Err(CaptureError::InvalidFileName {
            name: file_name.to_owned(),
        });
    }
    Ok(())
}

#[cfg(unix)]
fn sync_directory(root: &Path) -> Result<(), CaptureError> {
    std::fs::File::open(root)
        .and_then(|directory| directory.sync_all())
        .map_err(|source| CaptureError::io("sync_capture_directory", root, source))
}

#[cfg(not(unix))]
fn sync_directory(_root: &Path) -> Result<(), CaptureError> {
    // Rust's portable standard library does not expose a Windows directory handle
    // with backup semantics. Final files are flushed, and this limitation is
    // documented in the capture-format specification.
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tempfile::TempDir;

    use super::{CaptureStorage, FilesystemCaptureStorage};

    #[test]
    fn immutable_write_never_replaces_existing_bytes() -> Result<(), Box<dyn std::error::Error>> {
        let temporary = TempDir::new()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(temporary.path())?);
        storage.write_immutable("object.bin", b"first")?;
        assert!(storage.write_immutable("object.bin", b"second").is_err());
        assert_eq!(storage.read("object.bin")?, b"first");
        Ok(())
    }

    #[test]
    fn path_traversal_is_rejected() -> Result<(), Box<dyn std::error::Error>> {
        let temporary = TempDir::new()?;
        let storage = FilesystemCaptureStorage::new(temporary.path())?;
        assert!(storage.write_immutable("../escape", b"no").is_err());
        assert!(storage.read("nested/file").is_err());
        Ok(())
    }
}
