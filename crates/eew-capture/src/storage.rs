use std::{
    fs,
    io::Write,
    path::{Component, Path, PathBuf},
};

use tempfile::{Builder, NamedTempFile};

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

/// Incremental writer for one immutable object that is too large to buffer.
///
/// Follows the same durability contract as [`CaptureStorage::write_immutable`] —
/// same-directory temporary file, flush, `sync_all`, no-clobber promotion, and a
/// containing-directory sync where the platform permits it — but accepts bytes
/// in runs so the payload never exists in memory in full.
///
/// Dropping the writer without promoting removes the temporary file, so an
/// abandoned or failed transfer leaves nothing behind and never presents a
/// partial object as complete.
#[derive(Debug)]
pub struct ImmutableObjectWriter {
    temporary: NamedTempFile,
    final_path: PathBuf,
    root: PathBuf,
    bytes_written: u64,
}

impl ImmutableObjectWriter {
    /// Opens a temporary file beside the eventual object.
    ///
    /// Fails immediately when the destination already exists, so a caller does
    /// not transfer an object only to be refused at promotion.
    pub fn create(root: impl Into<PathBuf>, file_name: &str) -> Result<Self, CaptureError> {
        let root = root.into();
        validate_file_name(file_name)?;
        let final_path = root.join(file_name);
        if final_path.exists() {
            return Err(CaptureError::ImmutableObjectExists { path: final_path });
        }
        let temporary = Builder::new()
            .prefix(".eew-object-")
            .suffix(".tmp")
            .tempfile_in(&root)
            .map_err(|source| CaptureError::io("create_temporary_object", &root, source))?;
        Ok(Self {
            temporary,
            final_path,
            root,
            bytes_written: 0,
        })
    }

    /// Appends one run of bytes to the temporary file.
    pub fn write(&mut self, bytes: &[u8]) -> Result<(), CaptureError> {
        self.temporary
            .as_file_mut()
            .write_all(bytes)
            .map_err(|source| {
                CaptureError::io("write_temporary_object", self.temporary.path(), source)
            })?;
        let count = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        self.bytes_written = self.bytes_written.saturating_add(count);
        Ok(())
    }

    /// Bytes accepted so far.
    #[must_use]
    pub fn bytes_written(&self) -> u64 {
        self.bytes_written
    }

    /// The path this object will occupy once promoted.
    #[must_use]
    pub fn final_path(&self) -> &Path {
        &self.final_path
    }

    /// Durably promotes the temporary file to its final name.
    pub fn promote(mut self) -> Result<PathBuf, CaptureError> {
        self.temporary.as_file_mut().flush().map_err(|source| {
            CaptureError::io("flush_temporary_object", self.temporary.path(), source)
        })?;
        self.temporary.as_file().sync_all().map_err(|source| {
            CaptureError::io("sync_temporary_object", self.temporary.path(), source)
        })?;
        let final_path = self.final_path.clone();
        let finalized = self
            .temporary
            .persist_noclobber(&final_path)
            .map_err(|error| {
                if error.error.kind() == std::io::ErrorKind::AlreadyExists {
                    CaptureError::ImmutableObjectExists {
                        path: final_path.clone(),
                    }
                } else {
                    CaptureError::io("finalize_immutable_object", &final_path, error.error)
                }
            })?;
        finalized
            .sync_all()
            .map_err(|source| CaptureError::io("sync_final_object", &final_path, source))?;
        sync_directory(&self.root)?;
        Ok(final_path)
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
    use std::{fs, sync::Arc};

    use tempfile::TempDir;

    use super::{CaptureStorage, FilesystemCaptureStorage, ImmutableObjectWriter};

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

    #[test]
    fn an_incrementally_written_object_promotes_its_exact_bytes()
    -> Result<(), Box<dyn std::error::Error>> {
        let temporary = TempDir::new()?;
        let mut writer = ImmutableObjectWriter::create(temporary.path(), "object.ms")?;
        writer.write(b"first ")?;
        writer.write(b"second ")?;
        writer.write(b"third")?;
        assert_eq!(writer.bytes_written(), 18);
        let promoted = writer.promote()?;
        assert_eq!(fs::read(&promoted)?, b"first second third");
        Ok(())
    }

    /// An abandoned transfer must leave nothing behind, so a partial object can
    /// never be mistaken for a complete one.
    #[test]
    fn an_abandoned_writer_removes_its_temporary_file() -> Result<(), Box<dyn std::error::Error>> {
        let temporary = TempDir::new()?;
        let before = fs::read_dir(temporary.path())?.count();
        {
            let mut writer = ImmutableObjectWriter::create(temporary.path(), "object.ms")?;
            writer.write(b"partial payload")?;
            assert_eq!(fs::read_dir(temporary.path())?.count(), before + 1);
            // Dropped without promotion.
        }
        assert_eq!(fs::read_dir(temporary.path())?.count(), before);
        assert!(!temporary.path().join("object.ms").exists());
        Ok(())
    }

    #[test]
    fn an_existing_destination_is_refused_before_any_transfer()
    -> Result<(), Box<dyn std::error::Error>> {
        let temporary = TempDir::new()?;
        let storage = FilesystemCaptureStorage::new(temporary.path())?;
        storage.write_immutable("object.ms", b"original")?;
        let error = ImmutableObjectWriter::create(temporary.path(), "object.ms")
            .expect_err("an existing destination must be refused");
        assert!(format!("{error}").contains("object.ms"), "{error}");
        assert_eq!(storage.read("object.ms")?, b"original");
        Ok(())
    }

    /// The pre-flight check is not the only guard: a destination that appears
    /// between `create` and `promote` must still not be replaced.
    #[test]
    fn promotion_never_clobbers_a_destination_created_mid_transfer()
    -> Result<(), Box<dyn std::error::Error>> {
        let temporary = TempDir::new()?;
        let storage = FilesystemCaptureStorage::new(temporary.path())?;
        let mut writer = ImmutableObjectWriter::create(temporary.path(), "object.ms")?;
        writer.write(b"streamed")?;
        storage.write_immutable("object.ms", b"raced")?;
        assert!(writer.promote().is_err());
        assert_eq!(storage.read("object.ms")?, b"raced");
        Ok(())
    }

    #[test]
    fn object_writer_rejects_path_traversal() -> Result<(), Box<dyn std::error::Error>> {
        let temporary = TempDir::new()?;
        assert!(ImmutableObjectWriter::create(temporary.path(), "../escape").is_err());
        assert!(ImmutableObjectWriter::create(temporary.path(), "nested/file").is_err());
        Ok(())
    }
}
