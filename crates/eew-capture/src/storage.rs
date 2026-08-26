use std::{
    fmt, fs,
    io::Write,
    path::{Component, Path, PathBuf},
};

use sha2::{Digest, Sha256};
use tempfile::{Builder, NamedTempFile};

use crate::CaptureError;

/// Read-only storage/capacity observation used by the finite capture-run guard.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CaptureStorageSnapshot {
    available_bytes: u64,
    finalized_bytes: u64,
    temporary_bytes: u64,
    finalized_file_count: u64,
    temporary_file_count: u64,
}

impl CaptureStorageSnapshot {
    /// Builds an injected snapshot for deterministic policy tests.
    #[must_use]
    pub const fn new(
        available_bytes: u64,
        finalized_bytes: u64,
        temporary_bytes: u64,
        finalized_file_count: u64,
        temporary_file_count: u64,
    ) -> Self {
        Self {
            available_bytes,
            finalized_bytes,
            temporary_bytes,
            finalized_file_count,
            temporary_file_count,
        }
    }

    /// Bytes currently available to the calling identity, including quota semantics.
    #[must_use]
    pub const fn available_bytes(self) -> u64 {
        self.available_bytes
    }

    /// Logical bytes in finalized immediate files.
    #[must_use]
    pub const fn finalized_bytes(self) -> u64 {
        self.finalized_bytes
    }

    /// Logical bytes in recognized temporary immediate files.
    #[must_use]
    pub const fn temporary_bytes(self) -> u64 {
        self.temporary_bytes
    }

    /// Number of finalized immediate files.
    #[must_use]
    pub const fn finalized_file_count(self) -> u64 {
        self.finalized_file_count
    }

    /// Number of recognized temporary immediate files.
    #[must_use]
    pub const fn temporary_file_count(self) -> u64 {
        self.temporary_file_count
    }
}

/// Narrow injectable capacity and inventory seam for capture-run safety.
pub trait CaptureStorageMonitor: Send + Sync {
    /// Returns one bounded observation without exposing the configured path.
    fn snapshot(&self) -> Result<CaptureStorageSnapshot, CaptureError>;
}

/// Narrow immutable-object operations required by the capture writer and reader.
///
/// This is a failure-injection seam, not a generic storage framework.
pub trait CaptureStorage: Send + Sync {
    /// Returns a stable opaque identity for the underlying storage root.
    ///
    /// Implementations that return `None` cannot be used by boundaries that
    /// must prove two logical stores do not alias. Wrappers must forward the
    /// identity of the storage they wrap rather than inventing a new identity.
    fn storage_identity(&self) -> Option<CaptureStorageIdentity> {
        None
    }

    /// Persists bytes under a single file name without replacing an existing file.
    fn write_immutable(&self, file_name: &str, bytes: &[u8]) -> Result<(), CaptureError>;

    /// Reads a named object or reports a typed storage failure.
    fn read(&self, file_name: &str) -> Result<Vec<u8>, CaptureError>;

    /// Reads a named object when it exists.
    fn read_optional(&self, file_name: &str) -> Result<Option<Vec<u8>>, CaptureError>;

    /// Lists immediate file names in deterministic lexical order.
    fn list_file_names(&self) -> Result<Vec<String>, CaptureError>;
}

/// Opaque, process-comparable identity for one immutable storage root.
///
/// The digest is not persisted and is not evidence that a storage backend is
/// durable. Its only purpose is to reject accidental aliasing at component
/// boundaries. Implementers must use the same namespace and stable bytes for
/// all handles that address the same logical root.
#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub struct CaptureStorageIdentity([u8; 32]);

impl CaptureStorageIdentity {
    /// Derives an opaque identity from an implementation namespace and stable
    /// backend identifier bytes.
    #[must_use]
    pub fn from_stable_bytes(namespace: &str, stable_identifier: &[u8]) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(namespace.len().to_le_bytes());
        hasher.update(namespace.as_bytes());
        hasher.update(stable_identifier.len().to_le_bytes());
        hasher.update(stable_identifier);
        Self(hasher.finalize().into())
    }
}

impl fmt::Debug for CaptureStorageIdentity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("CaptureStorageIdentity(<redacted>)")
    }
}

/// Filesystem-backed immutable capture storage rooted in one directory.
#[derive(Clone, Debug)]
pub struct FilesystemCaptureStorage {
    root: PathBuf,
    identity: CaptureStorageIdentity,
}

impl FilesystemCaptureStorage {
    /// Creates the capture root if needed.
    pub fn new(root: impl Into<PathBuf>) -> Result<Self, CaptureError> {
        let root = root.into();
        fs::create_dir_all(&root)
            .map_err(|source| CaptureError::io("create_capture_directory", &root, source))?;
        let canonical_root = fs::canonicalize(&root)
            .map_err(|source| CaptureError::io("identify_capture_directory", &root, source))?;
        let identity = CaptureStorageIdentity::from_stable_bytes(
            "filesystem-canonical-root-v1",
            &path_identity_bytes(&canonical_root),
        );
        Ok(Self { root, identity })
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

    fn observe_storage(&self) -> Result<CaptureStorageSnapshot, CaptureError> {
        let entries = fs::read_dir(&self.root)
            .map_err(|source| CaptureError::io("monitor_capture_directory", &self.root, source))?;
        let mut finalized_bytes = 0_u64;
        let mut temporary_bytes = 0_u64;
        let mut finalized_file_count = 0_u64;
        let mut temporary_file_count = 0_u64;
        for entry in entries {
            let entry = entry.map_err(|source| {
                CaptureError::io("monitor_capture_directory_entry", &self.root, source)
            })?;
            let name = entry.file_name().into_string().map_err(|_| {
                CaptureError::UnexpectedStorageEntry {
                    file_name: "<non-UTF-8>".to_owned(),
                }
            })?;
            let file_type = entry.file_type().map_err(|source| {
                CaptureError::io("inspect_capture_directory_entry", entry.path(), source)
            })?;
            if !file_type.is_file() {
                return Err(CaptureError::UnexpectedStorageEntry { file_name: name });
            }
            let length = entry
                .metadata()
                .map_err(|source| {
                    CaptureError::io("measure_capture_directory_entry", entry.path(), source)
                })?
                .len();
            if is_temporary_file_name(&name) {
                temporary_bytes = temporary_bytes.checked_add(length).ok_or_else(|| {
                    CaptureError::StorageFailure {
                        operation: "sum_temporary_capture_bytes",
                        message: "temporary byte count overflowed u64".to_owned(),
                    }
                })?;
                temporary_file_count = temporary_file_count.checked_add(1).ok_or_else(|| {
                    CaptureError::StorageFailure {
                        operation: "count_temporary_capture_files",
                        message: "temporary file count overflowed u64".to_owned(),
                    }
                })?;
            } else {
                finalized_bytes = finalized_bytes.checked_add(length).ok_or_else(|| {
                    CaptureError::StorageFailure {
                        operation: "sum_finalized_capture_bytes",
                        message: "finalized byte count overflowed u64".to_owned(),
                    }
                })?;
                finalized_file_count = finalized_file_count.checked_add(1).ok_or_else(|| {
                    CaptureError::StorageFailure {
                        operation: "count_finalized_capture_files",
                        message: "finalized file count overflowed u64".to_owned(),
                    }
                })?;
            }
        }
        let available_bytes = fs4::available_space(&self.root).map_err(|source| {
            CaptureError::io("query_capture_available_space", &self.root, source)
        })?;
        Ok(CaptureStorageSnapshot::new(
            available_bytes,
            finalized_bytes,
            temporary_bytes,
            finalized_file_count,
            temporary_file_count,
        ))
    }
}

impl CaptureStorageMonitor for FilesystemCaptureStorage {
    fn snapshot(&self) -> Result<CaptureStorageSnapshot, CaptureError> {
        self.observe_storage()
    }
}

impl CaptureStorage for FilesystemCaptureStorage {
    fn storage_identity(&self) -> Option<CaptureStorageIdentity> {
        Some(self.identity)
    }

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

#[cfg(unix)]
fn path_identity_bytes(path: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;

    path.as_os_str().as_bytes().to_vec()
}

#[cfg(windows)]
fn path_identity_bytes(path: &Path) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;

    path.as_os_str()
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect()
}

#[cfg(not(any(unix, windows)))]
fn path_identity_bytes(path: &Path) -> Vec<u8> {
    path.as_os_str().to_string_lossy().into_owned().into_bytes()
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

fn is_temporary_file_name(file_name: &str) -> bool {
    file_name.ends_with(".tmp")
        && (file_name.starts_with(".eew-capture-") || file_name.starts_with(".eew-object-"))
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

    use super::{
        CaptureStorage, CaptureStorageMonitor, FilesystemCaptureStorage, ImmutableObjectWriter,
    };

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
    fn filesystem_identity_matches_for_independent_handles_to_one_root()
    -> Result<(), Box<dyn std::error::Error>> {
        let temporary = TempDir::new()?;
        let direct = FilesystemCaptureStorage::new(temporary.path())?;
        let aliased = FilesystemCaptureStorage::new(temporary.path().join("."))?;
        let distinct = TempDir::new()?;
        let distinct = FilesystemCaptureStorage::new(distinct.path())?;
        assert_eq!(direct.storage_identity(), aliased.storage_identity());
        assert_ne!(direct.storage_identity(), distinct.storage_identity());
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

    #[test]
    fn filesystem_monitor_reports_quota_aware_space_and_flat_inventory()
    -> Result<(), Box<dyn std::error::Error>> {
        let temporary = TempDir::new()?;
        let storage = FilesystemCaptureStorage::new(temporary.path())?;
        fs::write(temporary.path().join("final.eewc"), b"final")?;
        fs::write(temporary.path().join(".eew-capture-test.tmp"), b"temp")?;
        let snapshot = storage.snapshot()?;
        assert!(snapshot.available_bytes() > 0);
        assert_eq!(snapshot.finalized_bytes(), 5);
        assert_eq!(snapshot.temporary_bytes(), 4);
        assert_eq!(snapshot.finalized_file_count(), 1);
        assert_eq!(snapshot.temporary_file_count(), 1);
        Ok(())
    }

    #[test]
    fn filesystem_monitor_rejects_non_file_entries() -> Result<(), Box<dyn std::error::Error>> {
        let temporary = TempDir::new()?;
        let storage = FilesystemCaptureStorage::new(temporary.path())?;
        fs::create_dir(temporary.path().join("unexpected-directory"))?;
        assert!(storage.snapshot().is_err());
        Ok(())
    }
}
