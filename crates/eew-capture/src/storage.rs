use std::{
    fmt, fs,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
};

use sha2::{Digest, Sha256};
use tempfile::{Builder, NamedTempFile};

use eew_domain::ContentHash;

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

/// Classification of one immediate object in a bounded capture-root inventory.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CaptureStorageInventoryObjectKind {
    /// A non-temporary immediate regular file.
    Finalized,
    /// A recognized capture/object-writer temporary file.
    Temporary,
}

/// Exact name and logical size of one bounded immediate capture-root object.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CaptureStorageInventoryObject {
    file_name: String,
    size_bytes: u64,
    kind: CaptureStorageInventoryObjectKind,
}

impl CaptureStorageInventoryObject {
    /// Constructs one exact inventory object and verifies that its supplied
    /// classification agrees with the released temporary-name boundary.
    pub fn new(
        file_name: impl Into<String>,
        size_bytes: u64,
        kind: CaptureStorageInventoryObjectKind,
    ) -> Result<Self, CaptureError> {
        let file_name = file_name.into();
        validate_file_name(&file_name)?;
        let observed_kind = if is_temporary_file_name(&file_name) {
            CaptureStorageInventoryObjectKind::Temporary
        } else {
            CaptureStorageInventoryObjectKind::Finalized
        };
        if observed_kind != kind {
            return Err(CaptureError::FieldMismatch {
                field: "capture_inventory_object_kind",
                expected: inventory_kind_name(observed_kind).to_owned(),
                observed: inventory_kind_name(kind).to_owned(),
            });
        }
        Ok(Self {
            file_name,
            size_bytes,
            kind,
        })
    }

    /// Immediate file name without its storage-root path.
    #[must_use]
    pub fn file_name(&self) -> &str {
        &self.file_name
    }

    /// Exact logical file length observed during this inventory.
    #[must_use]
    pub const fn size_bytes(&self) -> u64 {
        self.size_bytes
    }

    /// Finalized or recognized-temporary classification.
    #[must_use]
    pub const fn kind(&self) -> CaptureStorageInventoryObjectKind {
        self.kind
    }
}

/// One bounded, lexically ordered detailed observation of a capture root.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CaptureStorageInventory {
    available_bytes: u64,
    objects: Vec<CaptureStorageInventoryObject>,
    snapshot: CaptureStorageSnapshot,
}

impl CaptureStorageInventory {
    /// Constructs a deterministic inventory from injected exact objects.
    ///
    /// This is the value-free construction seam for non-filesystem monitors;
    /// names are sorted, duplicate names are rejected, and aggregate counters
    /// are derived rather than caller-supplied.
    pub fn from_objects(
        available_bytes: u64,
        mut objects: Vec<CaptureStorageInventoryObject>,
    ) -> Result<Self, CaptureError> {
        objects.sort_by(|left, right| left.file_name.cmp(&right.file_name));
        if let Some(duplicate) = objects
            .windows(2)
            .find(|pair| pair[0].file_name == pair[1].file_name)
        {
            return Err(CaptureError::FieldMismatch {
                field: "capture_inventory_object_name",
                expected: "unique immediate object names".to_owned(),
                observed: duplicate[0].file_name.clone(),
            });
        }
        let mut finalized_bytes = 0_u64;
        let mut temporary_bytes = 0_u64;
        let mut finalized_file_count = 0_u64;
        let mut temporary_file_count = 0_u64;
        for object in &objects {
            let (bytes, count, operation) = match object.kind {
                CaptureStorageInventoryObjectKind::Finalized => (
                    &mut finalized_bytes,
                    &mut finalized_file_count,
                    "aggregate_inventory_finalized_objects",
                ),
                CaptureStorageInventoryObjectKind::Temporary => (
                    &mut temporary_bytes,
                    &mut temporary_file_count,
                    "aggregate_inventory_temporary_objects",
                ),
            };
            *bytes = bytes.checked_add(object.size_bytes).ok_or_else(|| {
                CaptureError::StorageFailure {
                    operation,
                    message: "inventory byte count overflowed u64".to_owned(),
                }
            })?;
            *count = count
                .checked_add(1)
                .ok_or_else(|| CaptureError::StorageFailure {
                    operation,
                    message: "inventory file count overflowed u64".to_owned(),
                })?;
        }
        let snapshot = CaptureStorageSnapshot::new(
            available_bytes,
            finalized_bytes,
            temporary_bytes,
            finalized_file_count,
            temporary_file_count,
        );
        Ok(Self {
            available_bytes,
            objects,
            snapshot,
        })
    }

    /// Caller-available bytes at the inventory boundary.
    #[must_use]
    pub const fn available_bytes(&self) -> u64 {
        self.available_bytes
    }

    /// Lexically ordered immediate objects retained within the caller's bound.
    #[must_use]
    pub fn objects(&self) -> &[CaptureStorageInventoryObject] {
        &self.objects
    }

    /// Aggregate byte/file counts derived from the same retained object set.
    #[must_use]
    pub const fn snapshot(&self) -> CaptureStorageSnapshot {
        self.snapshot
    }
}

/// Narrow bounded exact-inventory seam for reservation-aware capture.
pub trait CaptureStorageInventoryMonitor: CaptureStorageMonitor {
    /// Returns the same opaque root identity used by the corresponding writer.
    fn inventory_storage_identity(&self) -> Option<CaptureStorageIdentity>;

    /// Inventories at most `maximum_objects` immediate regular files.
    fn inventory(&self, maximum_objects: usize) -> Result<CaptureStorageInventory, CaptureError>;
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

/// Maximum bytes admitted by the exact-object deletion seam.
///
/// This exceeds the registered format-2 maximum object size while keeping a
/// corrupted caller from causing an unbounded verification read.
pub const MAX_CAPTURE_STORAGE_DELETION_OBJECT_BYTES: u64 = 32 * 1024 * 1024;

/// Exact bounded object identity accepted by the deletion-only storage seam.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CaptureStorageDeletionRequest {
    file_name: String,
    expected_bytes: u64,
    expected_sha256: ContentHash,
}

impl CaptureStorageDeletionRequest {
    /// Validates one immediate file name and bounded nonempty object identity.
    pub fn new(
        file_name: impl Into<String>,
        expected_bytes: u64,
        expected_sha256: ContentHash,
    ) -> Result<Self, CaptureError> {
        let file_name = file_name.into();
        validate_file_name(&file_name)?;
        if expected_bytes == 0 || expected_bytes > MAX_CAPTURE_STORAGE_DELETION_OBJECT_BYTES {
            return Err(CaptureError::InvalidDeletionRequest {
                reason: "expected object bytes are zero or exceed the deletion bound",
            });
        }
        Ok(Self {
            file_name,
            expected_bytes,
            expected_sha256,
        })
    }

    /// Registered immediate file name.
    #[must_use]
    pub fn file_name(&self) -> &str {
        &self.file_name
    }

    /// Registered exact logical byte length.
    #[must_use]
    pub const fn expected_bytes(&self) -> u64 {
        self.expected_bytes
    }

    /// Registered SHA-256 over the exact object bytes.
    #[must_use]
    pub const fn expected_sha256(&self) -> ContentHash {
        self.expected_sha256
    }
}

/// Exact-object presence observed through bounded verification.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CaptureStorageExactObjectState {
    /// The immediate regular object exists and matches its exact registration.
    Present,
    /// The registered name is absent.
    Missing,
}

/// Result of one exact single-object deletion call.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CaptureStorageDeletionDisposition {
    /// Exact bytes were verified, removed, and observed absent.
    Deleted,
    /// The registered name was absent before the destructive call completed.
    AlreadyMissing,
}

/// Composite bounded read/inventory seam used by protected evidence owners.
pub trait CaptureStorageEvidence: CaptureStorage + CaptureStorageInventoryMonitor {}

impl<T> CaptureStorageEvidence for T where T: CaptureStorage + CaptureStorageInventoryMonitor {}

/// Separate least-capability seam for exact registered-object removal.
///
/// Capture writers and ordinary readers do not receive this capability. The
/// interface exposes no immutable-write method and accepts no directory,
/// wildcard, recursive flag, or caller path.
pub trait CaptureStorageDeletion: CaptureStorageInventoryMonitor {
    /// Returns the identity of the root reached by the destructive seam.
    fn deletion_storage_identity(&self) -> Option<CaptureStorageIdentity>;

    /// Verifies one exact registered object without mutation.
    fn verify_exact_object(
        &self,
        request: &CaptureStorageDeletionRequest,
    ) -> Result<CaptureStorageExactObjectState, CaptureError>;

    /// Re-verifies and removes only the exact registered object.
    fn delete_exact_object(
        &self,
        request: &CaptureStorageDeletionRequest,
    ) -> Result<CaptureStorageDeletionDisposition, CaptureError>;
}

/// Opaque, process-comparable identity for one immutable storage root.
///
/// The storage layer does not persist the digest, and it is not evidence that a
/// storage backend is durable. Its purposes are to reject accidental aliasing
/// at component boundaries and to bind an authorized activation to the same
/// logical root. The registration digest is topology-sensitive evidence: do
/// not put it in ordinary logs. Implementers must use the same namespace and
/// stable bytes for all handles that address the same logical root.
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

    /// Derives the identity used by filesystem storage from an already
    /// canonicalized root path.
    #[must_use]
    pub fn from_filesystem_canonical_root(canonical_root: &Path) -> Self {
        Self::from_stable_bytes(
            "filesystem-canonical-root-v1",
            &path_identity_bytes(canonical_root),
        )
    }

    /// Returns the canonical digest used only in protected registration
    /// evidence. It must not be treated as a durability fact or ordinary-log
    /// field.
    #[must_use]
    pub const fn registration_sha256(self) -> ContentHash {
        ContentHash::from_bytes(self.0)
    }

    /// Matches an exact canonical SHA-256 registration without exposing this
    /// opaque identity. Invalid or noncanonical hexadecimal never matches.
    #[must_use]
    pub fn matches_registered_sha256(&self, registered_sha256: &str) -> bool {
        ContentHash::from_hex(registered_sha256)
            .is_ok_and(|registered| registered.as_bytes() == &self.0)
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
    operation_root: PathBuf,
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
        Ok(Self::from_roots(root, canonical_root))
    }

    /// Opens an existing capture/evidence root without creating it.
    ///
    /// Restart inspection uses this constructor after the topology layer has
    /// rejected links, aliases, and non-directory roots. A missing path remains
    /// an error and is never created as a side effect of inspection.
    pub fn open_existing(root: impl Into<PathBuf>) -> Result<Self, CaptureError> {
        let root = root.into();
        let metadata = fs::metadata(&root)
            .map_err(|source| CaptureError::io("open_existing_capture_directory", &root, source))?;
        if !metadata.is_dir() {
            return Err(CaptureError::UnexpectedStorageEntry {
                file_name: "<root-not-directory>".to_owned(),
            });
        }
        let canonical_root = fs::canonicalize(&root).map_err(|source| {
            CaptureError::io("identify_existing_capture_directory", &root, source)
        })?;
        Ok(Self::from_roots(root, canonical_root))
    }

    fn from_roots(configured_root: PathBuf, canonical_root: PathBuf) -> Self {
        let identity = CaptureStorageIdentity::from_filesystem_canonical_root(&canonical_root);
        // tempfile passes both names directly to Win32 during promotion.
        // Use the verbatim root for all Windows storage operations so the
        // temporary and final paths share the directory bound by the identity.
        let operation_root = if cfg!(windows) {
            canonical_root
        } else {
            configured_root.clone()
        };
        Self {
            root: configured_root,
            operation_root,
            identity,
        }
    }

    /// Returns the configured root.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn operation_root(&self) -> &Path {
        &self.operation_root
    }

    fn object_path(&self, file_name: &str) -> Result<PathBuf, CaptureError> {
        validate_file_name(file_name)?;
        Ok(self.operation_root.join(file_name))
    }

    fn open_verified_exact_object(
        &self,
        request: &CaptureStorageDeletionRequest,
    ) -> Result<Option<fs::File>, CaptureError> {
        let path = self.object_path(request.file_name())?;
        let path_metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(source) => {
                return Err(CaptureError::io(
                    "inspect_exact_deletion_object",
                    path,
                    source,
                ));
            }
        };
        validate_exact_deletion_metadata(&path_metadata)?;

        let mut file = fs::File::open(&path)
            .map_err(|source| CaptureError::io("open_exact_deletion_object", &path, source))?;
        let file_metadata = file
            .metadata()
            .map_err(|source| CaptureError::io("measure_exact_deletion_object", &path, source))?;
        validate_exact_deletion_metadata(&file_metadata)?;
        if file_metadata.len() != request.expected_bytes() {
            return Err(CaptureError::FieldMismatch {
                field: "exact_deletion_object_bytes",
                expected: request.expected_bytes().to_string(),
                observed: file_metadata.len().to_string(),
            });
        }

        let file_handle =
            same_file::Handle::from_file(file.try_clone().map_err(|source| {
                CaptureError::io("clone_exact_deletion_object", &path, source)
            })?)
            .map_err(|source| CaptureError::io("identify_exact_deletion_object", &path, source))?;
        let path_handle = same_file::Handle::from_path(&path).map_err(|source| {
            CaptureError::io("reidentify_exact_deletion_object", &path, source)
        })?;
        if file_handle != path_handle {
            return Err(CaptureError::UnsafeDeletionObject {
                reason: "registered name changed identity during verification",
            });
        }

        let expected_capacity = usize::try_from(request.expected_bytes()).map_err(|_| {
            CaptureError::InvalidDeletionRequest {
                reason: "expected object bytes do not fit usize",
            }
        })?;
        let read_limit = request.expected_bytes().checked_add(1).ok_or(
            CaptureError::InvalidDeletionRequest {
                reason: "expected object read bound overflowed u64",
            },
        )?;
        let mut observed = Vec::with_capacity(expected_capacity);
        Read::by_ref(&mut file)
            .take(read_limit)
            .read_to_end(&mut observed)
            .map_err(|source| CaptureError::io("read_exact_deletion_object", &path, source))?;
        let observed_bytes = u64::try_from(observed.len()).unwrap_or(u64::MAX);
        if observed_bytes != request.expected_bytes() {
            return Err(CaptureError::FieldMismatch {
                field: "exact_deletion_object_bytes",
                expected: request.expected_bytes().to_string(),
                observed: observed_bytes.to_string(),
            });
        }
        let observed_sha256 = ContentHash::from_bytes(Sha256::digest(&observed).into());
        if observed_sha256 != request.expected_sha256() {
            return Err(CaptureError::HashMismatch {
                object: "exact_deletion_object",
                expected: request.expected_sha256().to_hex(),
                observed: observed_sha256.to_hex(),
            });
        }

        let current_metadata = fs::symlink_metadata(&path)
            .map_err(|source| CaptureError::io("reinspect_exact_deletion_object", &path, source))?;
        validate_exact_deletion_metadata(&current_metadata)?;
        let current_handle = same_file::Handle::from_path(&path).map_err(|source| {
            CaptureError::io("reidentify_exact_deletion_object", &path, source)
        })?;
        if current_handle != file_handle {
            return Err(CaptureError::UnsafeDeletionObject {
                reason: "registered name changed identity after byte verification",
            });
        }
        Ok(Some(file))
    }

    fn observe_storage(&self) -> Result<CaptureStorageSnapshot, CaptureError> {
        retry_disappeared_temporary_observation(|| self.observe_storage_once())
    }

    fn observe_storage_once(&self) -> Result<CaptureStorageSnapshot, CaptureError> {
        let entries = fs::read_dir(&self.operation_root).map_err(|source| {
            CaptureError::io("monitor_capture_directory", &self.operation_root, source)
        })?;
        let mut finalized_bytes = 0_u64;
        let mut temporary_bytes = 0_u64;
        let mut finalized_file_count = 0_u64;
        let mut temporary_file_count = 0_u64;
        for entry in entries {
            let entry = entry.map_err(|source| {
                CaptureError::io(
                    "monitor_capture_directory_entry",
                    &self.operation_root,
                    source,
                )
            })?;
            let name = entry.file_name().into_string().map_err(|_| {
                CaptureError::UnexpectedStorageEntry {
                    file_name: "<non-UTF-8>".to_owned(),
                }
            })?;
            let metadata = fs::symlink_metadata(entry.path()).map_err(|source| {
                CaptureError::io("measure_capture_directory_entry", entry.path(), source)
            })?;
            if !metadata.file_type().is_file() {
                return Err(CaptureError::UnexpectedStorageEntry { file_name: name });
            }
            let length = metadata.len();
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
        let available_bytes = fs4::available_space(&self.operation_root).map_err(|source| {
            CaptureError::io(
                "query_capture_available_space",
                &self.operation_root,
                source,
            )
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

impl CaptureStorageInventoryMonitor for FilesystemCaptureStorage {
    fn inventory_storage_identity(&self) -> Option<CaptureStorageIdentity> {
        Some(self.identity)
    }

    fn inventory(&self, maximum_objects: usize) -> Result<CaptureStorageInventory, CaptureError> {
        // DirEntry metadata can be cached. Use a fresh, non-following read so
        // the type and size describe the same current object on every host.
        self.inventory_with_measurement(maximum_objects, |entry| fs::symlink_metadata(entry.path()))
    }
}

impl FilesystemCaptureStorage {
    fn inventory_with_measurement(
        &self,
        maximum_objects: usize,
        mut measure: impl FnMut(&fs::DirEntry) -> std::io::Result<fs::Metadata>,
    ) -> Result<CaptureStorageInventory, CaptureError> {
        retry_disappeared_temporary_observation(|| {
            self.inventory_once(maximum_objects, &mut measure)
        })
    }

    fn inventory_once(
        &self,
        maximum_objects: usize,
        measure: &mut impl FnMut(&fs::DirEntry) -> std::io::Result<fs::Metadata>,
    ) -> Result<CaptureStorageInventory, CaptureError> {
        if maximum_objects == 0 {
            return Err(CaptureError::InvalidInventoryLimit);
        }
        let entries = fs::read_dir(&self.operation_root).map_err(|source| {
            CaptureError::io("inventory_capture_directory", &self.operation_root, source)
        })?;
        let mut objects = Vec::with_capacity(maximum_objects.min(1_024));
        for entry in entries {
            let entry = entry.map_err(|source| {
                CaptureError::io(
                    "inventory_capture_directory_entry",
                    &self.operation_root,
                    source,
                )
            })?;
            if objects.len() == maximum_objects {
                return Err(CaptureError::StorageInventoryLimitExceeded {
                    observed_at_least: maximum_objects.saturating_add(1),
                    maximum: maximum_objects,
                });
            }
            let name = entry.file_name().into_string().map_err(|_| {
                CaptureError::UnexpectedStorageEntry {
                    file_name: "<non-UTF-8>".to_owned(),
                }
            })?;
            let metadata = measure(&entry).map_err(|source| {
                CaptureError::io("measure_capture_inventory_entry", entry.path(), source)
            })?;
            if !metadata.file_type().is_file() {
                return Err(CaptureError::UnexpectedStorageEntry { file_name: name });
            }
            let size_bytes = metadata.len();
            let kind = if is_temporary_file_name(&name) {
                CaptureStorageInventoryObjectKind::Temporary
            } else {
                CaptureStorageInventoryObjectKind::Finalized
            };
            objects.push(CaptureStorageInventoryObject {
                file_name: name,
                size_bytes,
                kind,
            });
        }
        let available_bytes = fs4::available_space(&self.operation_root).map_err(|source| {
            CaptureError::io(
                "query_capture_inventory_available_space",
                &self.operation_root,
                source,
            )
        })?;
        CaptureStorageInventory::from_objects(available_bytes, objects)
    }
}

impl CaptureStorage for FilesystemCaptureStorage {
    fn storage_identity(&self) -> Option<CaptureStorageIdentity> {
        Some(self.identity)
    }

    fn write_immutable(&self, file_name: &str, bytes: &[u8]) -> Result<(), CaptureError> {
        let final_path = self.object_path(file_name)?;
        let temporary_prefix = capture_temporary_file_prefix(file_name)?;
        let mut temporary = Builder::new()
            .prefix(&temporary_prefix)
            .suffix(".tmp")
            .tempfile_in(&self.operation_root)
            .map_err(|source| {
                CaptureError::io("create_temporary_capture", &self.operation_root, source)
            })?;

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
        sync_directory(&self.operation_root)?;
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
        let entries = fs::read_dir(&self.operation_root).map_err(|source| {
            CaptureError::io("list_capture_directory", &self.operation_root, source)
        })?;
        let mut names = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|source| {
                CaptureError::io("read_capture_directory_entry", &self.operation_root, source)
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

impl CaptureStorageDeletion for FilesystemCaptureStorage {
    fn deletion_storage_identity(&self) -> Option<CaptureStorageIdentity> {
        Some(self.identity)
    }

    fn verify_exact_object(
        &self,
        request: &CaptureStorageDeletionRequest,
    ) -> Result<CaptureStorageExactObjectState, CaptureError> {
        Ok(match self.open_verified_exact_object(request)? {
            Some(_) => CaptureStorageExactObjectState::Present,
            None => CaptureStorageExactObjectState::Missing,
        })
    }

    fn delete_exact_object(
        &self,
        request: &CaptureStorageDeletionRequest,
    ) -> Result<CaptureStorageDeletionDisposition, CaptureError> {
        let Some(file) = self.open_verified_exact_object(request)? else {
            return Ok(CaptureStorageDeletionDisposition::AlreadyMissing);
        };
        let path = self.object_path(request.file_name())?;
        let file_handle =
            same_file::Handle::from_file(file.try_clone().map_err(|source| {
                CaptureError::io("clone_exact_deletion_object", &path, source)
            })?)
            .map_err(|source| CaptureError::io("identify_exact_deletion_object", &path, source))?;
        let current_metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => {
                return Ok(CaptureStorageDeletionDisposition::AlreadyMissing);
            }
            Err(source) => {
                return Err(CaptureError::io(
                    "reinspect_exact_deletion_object",
                    path,
                    source,
                ));
            }
        };
        validate_exact_deletion_metadata(&current_metadata)?;
        let current_handle = same_file::Handle::from_path(&path).map_err(|source| {
            CaptureError::io("reidentify_exact_deletion_object", &path, source)
        })?;
        if current_handle != file_handle {
            return Err(CaptureError::UnsafeDeletionObject {
                reason: "registered name changed identity before removal",
            });
        }
        drop(file);

        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => {
                return Ok(CaptureStorageDeletionDisposition::AlreadyMissing);
            }
            Err(source) => {
                return Err(CaptureError::io(
                    "remove_exact_deletion_object",
                    path,
                    source,
                ));
            }
        }
        sync_directory(&self.operation_root)?;
        match fs::symlink_metadata(&path) {
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => {
                Ok(CaptureStorageDeletionDisposition::Deleted)
            }
            Ok(_) => Err(CaptureError::DeletionObjectStillPresent),
            Err(source) => Err(CaptureError::io(
                "observe_exact_deletion_absence",
                path,
                source,
            )),
        }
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
    publish_path: PathBuf,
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
        // tempfile uses the supplied names directly for Win32 promotion.
        // Keep the configured name for receipts and use the verbatim directory
        // for both filesystem operations, as FilesystemCaptureStorage does.
        #[cfg(windows)]
        let operation_root = fs::canonicalize(&root)
            .map_err(|e| CaptureError::io("identify_object_directory", &root, e))?;
        #[cfg(not(windows))]
        let operation_root = root.clone();
        let publish_path = operation_root.join(file_name);
        let temporary = Builder::new()
            .prefix(".eew-object-")
            .suffix(".tmp")
            .tempfile_in(&operation_root)
            .map_err(|source| CaptureError::io("create_temporary_object", &root, source))?;
        Ok(Self {
            temporary,
            final_path,
            publish_path,
            root: operation_root,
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
            .persist_noclobber(&self.publish_path)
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

pub(crate) fn validate_exact_deletion_metadata(
    metadata: &fs::Metadata,
) -> Result<(), CaptureError> {
    if !metadata.file_type().is_file() {
        return Err(CaptureError::UnsafeDeletionObject {
            reason: "registered deletion object is not an immediate regular file",
        });
    }
    if exact_deletion_link_count(metadata).is_some_and(|count| count != 1) {
        return Err(CaptureError::UnsafeDeletionObject {
            reason: "registered deletion object has multiple hard links",
        });
    }
    Ok(())
}

#[cfg(unix)]
fn exact_deletion_link_count(metadata: &fs::Metadata) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;

    Some(metadata.nlink())
}

#[cfg(windows)]
fn exact_deletion_link_count(_metadata: &fs::Metadata) -> Option<u64> {
    // Stable safe Rust does not expose Windows link count. Exact Windows ACL,
    // hard-link, and filesystem qualification remains a reference-host gate.
    None
}

#[cfg(not(any(unix, windows)))]
fn exact_deletion_link_count(_metadata: &fs::Metadata) -> Option<u64> {
    None
}

/// Returns the target-bound prefix for one format-1 temporary object.
pub fn capture_temporary_file_prefix(final_file_name: &str) -> Result<String, CaptureError> {
    validate_file_name(final_file_name)?;
    let digest = ContentHash::from_bytes(Sha256::digest(final_file_name.as_bytes()).into());
    Ok(format!(".eew-capture-{}-", digest.to_hex()))
}

/// Checks whether a recognized temporary filename is bound to one final object.
pub fn capture_temporary_file_belongs_to(
    temporary_file_name: &str,
    final_file_name: &str,
) -> Result<bool, CaptureError> {
    validate_file_name(temporary_file_name)?;
    let prefix = capture_temporary_file_prefix(final_file_name)?;
    let Some(random_and_suffix) = temporary_file_name.strip_prefix(&prefix) else {
        return Ok(false);
    };
    let Some(random) = random_and_suffix.strip_suffix(".tmp") else {
        return Ok(false);
    };
    Ok(!random.is_empty())
}

const fn inventory_kind_name(kind: CaptureStorageInventoryObjectKind) -> &'static str {
    match kind {
        CaptureStorageInventoryObjectKind::Finalized => "finalized",
        CaptureStorageInventoryObjectKind::Temporary => "temporary",
    }
}

fn is_temporary_file_name(file_name: &str) -> bool {
    file_name.ends_with(".tmp")
        && (file_name.starts_with(".eew-capture-") || file_name.starts_with(".eew-object-"))
}

/// Atomic finalization can remove a temporary entry after directory enumeration.
/// Discard the entire partial observation and retry at most twice. Never hide a
/// missing finalized object, permissions failure, or other storage error.
fn retry_disappeared_temporary_observation<T>(
    mut observe: impl FnMut() -> Result<T, CaptureError>,
) -> Result<T, CaptureError> {
    for _ in 0..2 {
        let result = observe();
        if matches!(
            &result,
            Err(CaptureError::Io {
                operation: "measure_capture_directory_entry" | "measure_capture_inventory_entry",
                path,
                source,
            }) if source.kind() == std::io::ErrorKind::NotFound
                && path.file_name().and_then(|name| name.to_str())
                    .is_some_and(is_temporary_file_name)
        ) {
            continue;
        }
        return result;
    }
    observe()
}

#[cfg(unix)]
pub(crate) fn sync_directory(root: &Path) -> Result<(), CaptureError> {
    std::fs::File::open(root)
        .and_then(|directory| directory.sync_all())
        .map_err(|source| CaptureError::io("sync_capture_directory", root, source))
}

#[cfg(not(unix))]
pub(crate) fn sync_directory(_root: &Path) -> Result<(), CaptureError> {
    // Rust's portable standard library does not expose a Windows directory handle
    // with backup semantics. Final files are flushed, and this limitation is
    // documented in the capture-format specification.
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{fs, sync::Arc};

    use eew_domain::ContentHash;
    use sha2::{Digest, Sha256};
    use tempfile::TempDir;

    use super::{
        CaptureStorage, CaptureStorageDeletion, CaptureStorageDeletionDisposition,
        CaptureStorageDeletionRequest, CaptureStorageExactObjectState, CaptureStorageIdentity,
        CaptureStorageInventory, CaptureStorageInventoryMonitor, CaptureStorageInventoryObject,
        CaptureStorageInventoryObjectKind, CaptureStorageMonitor, FilesystemCaptureStorage,
        ImmutableObjectWriter, MAX_CAPTURE_STORAGE_DELETION_OBJECT_BYTES,
        capture_temporary_file_belongs_to, capture_temporary_file_prefix,
    };

    fn deletion_request(
        file_name: &str,
        bytes: &[u8],
    ) -> Result<CaptureStorageDeletionRequest, crate::CaptureError> {
        CaptureStorageDeletionRequest::new(
            file_name,
            u64::try_from(bytes.len()).unwrap_or(u64::MAX),
            ContentHash::from_bytes(Sha256::digest(bytes).into()),
        )
    }

    #[test]
    fn immutable_write_never_replaces_existing_bytes() -> Result<(), Box<dyn std::error::Error>> {
        let temporary = TempDir::new()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(temporary.path())?);
        storage.write_immutable("object.bin", b"first")?;
        assert!(storage.write_immutable("object.bin", b"second").is_err());
        assert_eq!(storage.read("object.bin")?, b"first");
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn immutable_capture_promotes_through_a_long_temporary_path()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::os::windows::ffi::OsStrExt;

        use crate::CaptureFormatV2StagingStorage;

        let temporary = TempDir::new()?;
        let parent_length = temporary.path().as_os_str().encode_wide().count();
        let padding = 175_usize.saturating_sub(parent_length + 1).max(1);
        let configured_root = temporary.path().join("r".repeat(padding));
        let storage = FilesystemCaptureStorage::new(&configured_root)?;
        let name = format!("{}.eewc", "a".repeat(64));
        assert_eq!(storage.root(), configured_root);
        storage.write_immutable(&name, b"original bytes")?;
        assert!(matches!(
            storage.write_immutable(&name, b"attempted replacement"),
            Err(crate::CaptureError::ImmutableObjectExists { .. })
        ));
        let alias = configured_root.join(".");
        let reopened = FilesystemCaptureStorage::open_existing(&alias)?;
        assert_eq!(reopened.root(), alias);
        assert_eq!(storage.storage_identity(), reopened.storage_identity());
        assert_eq!(reopened.read(&name)?, b"original bytes");

        let mut stage = reopened.create_staging(&name)?;
        assert!(capture_temporary_file_belongs_to(stage.file_name(), &name)?);
        let staged = b"pending packet";
        let length = u64::try_from(staged.len())?;
        let append = stage.append_synced_verified(staged, length)?;
        assert_eq!(append.resulting_bytes, length);
        assert_eq!(stage.read_all_bounded(length)?, staged);
        let snapshot = reopened.inventory(2)?.snapshot();
        assert_eq!(snapshot.finalized_file_count(), 1);
        assert_eq!(snapshot.temporary_file_count(), 1);
        assert_eq!(snapshot.temporary_bytes(), length);
        stage.remove_exact(
            length,
            ContentHash::from_bytes(Sha256::digest(staged).into()),
        )?;
        assert_eq!(reopened.list_file_names()?, [name]);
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
    fn opaque_identity_matches_only_its_canonical_registered_digest() {
        let namespace = "registered-test";
        let stable = b"root-a";
        let identity = CaptureStorageIdentity::from_stable_bytes(namespace, stable);
        let registered = identity.registration_sha256().to_hex();
        assert!(identity.matches_registered_sha256(&registered));
        assert!(!identity.matches_registered_sha256(&registered.to_ascii_uppercase()));
        assert!(!identity.matches_registered_sha256(&"0".repeat(64)));
        assert!(!identity.matches_registered_sha256("not-a-hash"));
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
    fn exact_object_deletion_verifies_removes_and_observes_absence()
    -> Result<(), Box<dyn std::error::Error>> {
        let temporary = TempDir::new()?;
        let storage = FilesystemCaptureStorage::new(temporary.path())?;
        let bytes = b"registered immutable bytes";
        let request = deletion_request("registered.eewc", bytes)?;
        storage.write_immutable(request.file_name(), bytes)?;

        assert_eq!(
            storage.verify_exact_object(&request)?,
            CaptureStorageExactObjectState::Present
        );
        assert_eq!(
            storage.delete_exact_object(&request)?,
            CaptureStorageDeletionDisposition::Deleted
        );
        assert_eq!(
            storage.verify_exact_object(&request)?,
            CaptureStorageExactObjectState::Missing
        );
        assert_eq!(
            storage.delete_exact_object(&request)?,
            CaptureStorageDeletionDisposition::AlreadyMissing
        );
        assert!(storage.list_file_names()?.is_empty());
        Ok(())
    }

    #[test]
    fn exact_object_deletion_refuses_scope_and_identity_drift_without_mutation()
    -> Result<(), Box<dyn std::error::Error>> {
        let temporary = TempDir::new()?;
        let storage = FilesystemCaptureStorage::new(temporary.path())?;
        let bytes = b"registered immutable bytes";
        let request = deletion_request("registered.eewc", bytes)?;
        storage.write_immutable(request.file_name(), bytes)?;

        let wrong_length = CaptureStorageDeletionRequest::new(
            request.file_name(),
            request.expected_bytes() + 1,
            request.expected_sha256(),
        )?;
        assert!(storage.delete_exact_object(&wrong_length).is_err());
        let wrong_hash = CaptureStorageDeletionRequest::new(
            request.file_name(),
            request.expected_bytes(),
            ContentHash::from_bytes([7; 32]),
        )?;
        assert!(storage.delete_exact_object(&wrong_hash).is_err());
        assert!(
            CaptureStorageDeletionRequest::new("../escape", 1, request.expected_sha256()).is_err()
        );
        assert!(
            CaptureStorageDeletionRequest::new(
                "oversized.eewc",
                MAX_CAPTURE_STORAGE_DELETION_OBJECT_BYTES + 1,
                request.expected_sha256(),
            )
            .is_err()
        );
        assert_eq!(storage.read(request.file_name())?, bytes);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn exact_object_deletion_rejects_symlinks_and_multiple_hard_links()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::symlink;

        let temporary = TempDir::new()?;
        let storage = FilesystemCaptureStorage::new(temporary.path())?;
        let bytes = b"registered immutable bytes";
        let request = deletion_request("registered.eewc", bytes)?;
        storage.write_immutable(request.file_name(), bytes)?;
        fs::hard_link(
            temporary.path().join(request.file_name()),
            temporary.path().join("alias.eewc"),
        )?;
        assert!(storage.delete_exact_object(&request).is_err());
        assert_eq!(storage.read(request.file_name())?, bytes);

        let target = temporary.path().join("target.eewc");
        fs::write(&target, bytes)?;
        symlink(&target, temporary.path().join("link.eewc"))?;
        let link_request = deletion_request("link.eewc", bytes)?;
        assert!(storage.delete_exact_object(&link_request).is_err());
        assert_eq!(fs::read(target)?, bytes);
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn long_station_policy_path_publishes_without_changing_the_configured_receipt()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let mut root = temp.path().to_path_buf();
        while root.as_os_str().len() < 240 {
            root = root.join("nested-station-directory");
        }
        fs::create_dir_all(&root)?;
        let name = format!("{}.bin", "a".repeat(64));
        let mut w = ImmutableObjectWriter::create(&root, &name)?;
        w.write(b"original station proof")?;
        let receipt = w.promote()?;
        assert_eq!(receipt, root.join(&name));
        assert_eq!(fs::read(&receipt)?, b"original station proof");
        assert!(ImmutableObjectWriter::create(&root, &name).is_err());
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
    fn detailed_inventory_is_bounded_sorted_and_exact() -> Result<(), Box<dyn std::error::Error>> {
        let temporary = TempDir::new()?;
        let storage = FilesystemCaptureStorage::new(temporary.path())?;
        let final_name = "planned.eewc";
        let temporary_name = format!("{}fixture.tmp", capture_temporary_file_prefix(final_name)?);
        fs::write(temporary.path().join(final_name), b"final")?;
        fs::write(temporary.path().join(&temporary_name), b"temp")?;

        let inventory = storage.inventory(2)?;
        assert_eq!(inventory.objects().len(), 2);
        assert!(
            inventory
                .objects()
                .windows(2)
                .all(|pair| pair[0].file_name() < pair[1].file_name())
        );
        assert_eq!(inventory.snapshot().finalized_bytes(), 5);
        assert_eq!(inventory.snapshot().temporary_bytes(), 4);
        assert_eq!(inventory.snapshot().finalized_file_count(), 1);
        assert_eq!(inventory.snapshot().temporary_file_count(), 1);
        assert!(inventory.available_bytes() > 0);
        assert!(inventory.objects().iter().any(|object| {
            object.file_name() == final_name
                && object.size_bytes() == 5
                && object.kind() == CaptureStorageInventoryObjectKind::Finalized
        }));
        assert!(inventory.objects().iter().any(|object| {
            object.file_name() == temporary_name
                && object.size_bytes() == 4
                && object.kind() == CaptureStorageInventoryObjectKind::Temporary
        }));
        assert!(matches!(
            storage.inventory(1),
            Err(crate::CaptureError::StorageInventoryLimitExceeded {
                observed_at_least: 2,
                maximum: 1
            })
        ));
        assert!(matches!(
            storage.inventory(0),
            Err(crate::CaptureError::InvalidInventoryLimit)
        ));
        Ok(())
    }

    #[test]
    fn inventory_restarts_after_atomic_temporary_finalization()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDir::new()?;
        let storage = FilesystemCaptureStorage::new(directory.path())?;
        let final_name = "new.eewc";
        let temporary_name = format!("{}fixture.tmp", capture_temporary_file_prefix(final_name)?);
        fs::write(directory.path().join("old.eewc"), b"retained")?;
        fs::write(directory.path().join(&temporary_name), b"new")?;
        let mut finalized = false;
        let inventory = storage.inventory_with_measurement(2, |entry| {
            if entry.file_name() == temporary_name.as_str() && !finalized {
                fs::rename(entry.path(), directory.path().join(final_name))?;
                finalized = true;
            }
            fs::symlink_metadata(entry.path())
        })?;
        assert!(
            finalized,
            "must exercise the actual vanished-entry boundary"
        );
        assert_eq!(inventory.objects().len(), 2);
        assert_eq!(inventory.snapshot().finalized_bytes(), 11);
        assert_eq!(inventory.snapshot().finalized_file_count(), 2);
        assert_eq!(inventory.snapshot().temporary_bytes(), 0);
        assert_eq!(inventory.snapshot().temporary_file_count(), 0);
        assert!(
            inventory
                .objects()
                .iter()
                .all(|object| { object.kind() == CaptureStorageInventoryObjectKind::Finalized })
        );
        assert_eq!(storage.read(final_name)?, b"new");
        assert_eq!(storage.read("old.eewc")?, b"retained");
        Ok(())
    }

    #[test]
    fn inventory_refuses_a_disappeared_finalized_object_without_retry()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDir::new()?;
        let storage = FilesystemCaptureStorage::new(directory.path())?;
        fs::write(directory.path().join("final.eewc"), b"durable")?;
        let mut measurements = 0;
        let result = storage.inventory_with_measurement(1, |entry| {
            measurements += 1;
            fs::remove_file(entry.path())?;
            fs::symlink_metadata(entry.path())
        });
        assert_eq!(measurements, 1);
        assert!(matches!(result, Err(crate::CaptureError::Io { source, .. })
            if source.kind() == std::io::ErrorKind::NotFound));
        Ok(())
    }

    #[test]
    fn inventory_temporary_retries_are_bounded_and_preserve_other_io_failures()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDir::new()?;
        let storage = FilesystemCaptureStorage::new(directory.path())?;
        let name = format!(
            "{}fixture.tmp",
            capture_temporary_file_prefix("final.eewc")?
        );
        fs::write(directory.path().join(&name), b"pending")?;
        for (kind, expected_measurements) in [
            (std::io::ErrorKind::NotFound, 3),
            (std::io::ErrorKind::PermissionDenied, 1),
        ] {
            let mut measurements = 0;
            let result = storage.inventory_with_measurement(1, |_| {
                measurements += 1;
                Err(std::io::Error::new(kind, "injected metadata failure"))
            });
            assert_eq!(measurements, expected_measurements);
            assert!(matches!(result, Err(crate::CaptureError::Io { source, .. })
                if source.kind() == kind));
        }
        assert_eq!(storage.inventory(1)?.snapshot().temporary_bytes(), 7);
        Ok(())
    }

    #[test]
    fn inventory_refuses_a_replacement_directory_from_fresh_metadata()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDir::new()?;
        let storage = FilesystemCaptureStorage::new(directory.path())?;
        fs::write(directory.path().join("final.eewc"), b"durable")?;
        let result = storage.inventory_with_measurement(1, |entry| {
            fs::remove_file(entry.path())?;
            fs::create_dir(entry.path())?;
            fs::symlink_metadata(entry.path())
        });
        assert!(
            matches!(result, Err(crate::CaptureError::UnexpectedStorageEntry { file_name })
            if file_name == "final.eewc")
        );
        Ok(())
    }

    #[test]
    fn injected_inventory_derives_sorted_exact_aggregates_and_rejects_ambiguity()
    -> Result<(), Box<dyn std::error::Error>> {
        let temporary_name = format!(
            "{}fixture.tmp",
            capture_temporary_file_prefix("planned.eewc")?
        );
        let inventory = CaptureStorageInventory::from_objects(
            123,
            vec![
                CaptureStorageInventoryObject::new(
                    "z-final.eewc",
                    3,
                    CaptureStorageInventoryObjectKind::Finalized,
                )?,
                CaptureStorageInventoryObject::new(
                    &temporary_name,
                    4,
                    CaptureStorageInventoryObjectKind::Temporary,
                )?,
                CaptureStorageInventoryObject::new(
                    "a-final.json",
                    2,
                    CaptureStorageInventoryObjectKind::Finalized,
                )?,
            ],
        )?;
        assert!(
            inventory
                .objects()
                .windows(2)
                .all(|pair| pair[0].file_name() < pair[1].file_name())
        );
        assert_eq!(inventory.snapshot().available_bytes(), 123);
        assert_eq!(inventory.snapshot().finalized_bytes(), 5);
        assert_eq!(inventory.snapshot().temporary_bytes(), 4);
        assert_eq!(inventory.snapshot().finalized_file_count(), 2);
        assert_eq!(inventory.snapshot().temporary_file_count(), 1);
        assert!(
            CaptureStorageInventoryObject::new(
                temporary_name,
                4,
                CaptureStorageInventoryObjectKind::Finalized,
            )
            .is_err()
        );
        assert!(
            CaptureStorageInventory::from_objects(
                123,
                vec![
                    CaptureStorageInventoryObject::new(
                        "duplicate.eewc",
                        1,
                        CaptureStorageInventoryObjectKind::Finalized,
                    )?,
                    CaptureStorageInventoryObject::new(
                        "duplicate.eewc",
                        1,
                        CaptureStorageInventoryObjectKind::Finalized,
                    )?,
                ],
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn capture_temporary_identity_is_bound_to_its_final_target()
    -> Result<(), Box<dyn std::error::Error>> {
        let chunk = "00.eewc";
        let manifest = "11.manifest.json";
        let name = format!("{}random.tmp", capture_temporary_file_prefix(chunk)?);
        assert!(capture_temporary_file_belongs_to(&name, chunk)?);
        assert!(!capture_temporary_file_belongs_to(&name, manifest)?);
        assert!(!capture_temporary_file_belongs_to(
            ".eew-capture-legacy.tmp",
            chunk
        )?);
        assert!(!capture_temporary_file_belongs_to(
            &capture_temporary_file_prefix(chunk)?,
            chunk
        )?);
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
