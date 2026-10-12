//! Strict schema-3 filesystem topology preparation before transport contact.
//!
//! This boundary creates or verifies only dedicated empty roots. It never
//! deletes, moves, truncates, promotes, or chooses an existing object. Any
//! nonempty or ambiguous state becomes an inspect/recover boundary.

use std::{
    ffi::OsString,
    fs::{self, Metadata},
    io::ErrorKind,
    path::{Path, PathBuf},
};

use eew_capture::CaptureStorageIdentity;
use thiserror::Error;

use crate::{
    ACQUISITION_EXPOSURE_CHILD_IDENTITY, APPLICATION_DIAGNOSTICS_CHILD_IDENTITY,
    CAPTURE_RUN_LEDGER_CHILD_IDENTITY, ValidatedCaptureStorageTopology,
};

/// Prior result identity retained for compatibility.
pub const CAPTURE_STORAGE_TOPOLOGY_SCHEMA_V1: &str = "eew.capture-storage-topology/1";
/// Versioned result identity including the fixed Package-D diagnostics child.
pub const CAPTURE_STORAGE_TOPOLOGY_SCHEMA: &str = "eew.capture-storage-topology/2";

const LEGACY_CHILDREN: [&str; 2] = [
    ACQUISITION_EXPOSURE_CHILD_IDENTITY,
    CAPTURE_RUN_LEDGER_CHILD_IDENTITY,
];
const EXPECTED_CHILDREN: [&str; 3] = [
    ACQUISITION_EXPOSURE_CHILD_IDENTITY,
    APPLICATION_DIAGNOSTICS_CHILD_IDENTITY,
    CAPTURE_RUN_LEDGER_CHILD_IDENTITY,
];

/// Whether this call created the fixed empty topology or verified it unchanged.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CaptureStorageTopologyDisposition {
    Created,
    Verified,
}

/// Prepared roots and opaque identities; paths remain process-local.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreparedCaptureStorageTopology {
    disposition: CaptureStorageTopologyDisposition,
    raw_capture_root: PathBuf,
    ledger_parent_root: PathBuf,
    capture_run_ledger_root: PathBuf,
    acquisition_exposure_root: PathBuf,
    application_diagnostics_root: PathBuf,
    raw_capture_identity: CaptureStorageIdentity,
    ledger_parent_identity: CaptureStorageIdentity,
    capture_run_ledger_identity: CaptureStorageIdentity,
    acquisition_exposure_identity: CaptureStorageIdentity,
    application_diagnostics_identity: CaptureStorageIdentity,
}

impl PreparedCaptureStorageTopology {
    #[must_use]
    pub const fn schema_version(&self) -> &'static str {
        CAPTURE_STORAGE_TOPOLOGY_SCHEMA
    }

    #[must_use]
    pub const fn disposition(&self) -> CaptureStorageTopologyDisposition {
        self.disposition
    }

    #[must_use]
    pub fn raw_capture_root(&self) -> &Path {
        &self.raw_capture_root
    }

    #[must_use]
    pub fn ledger_parent_root(&self) -> &Path {
        &self.ledger_parent_root
    }

    #[must_use]
    pub fn capture_run_ledger_root(&self) -> &Path {
        &self.capture_run_ledger_root
    }

    #[must_use]
    pub fn acquisition_exposure_root(&self) -> &Path {
        &self.acquisition_exposure_root
    }

    #[must_use]
    pub fn application_diagnostics_root(&self) -> &Path {
        &self.application_diagnostics_root
    }

    #[must_use]
    pub const fn raw_capture_identity(&self) -> CaptureStorageIdentity {
        self.raw_capture_identity
    }

    #[must_use]
    pub const fn ledger_parent_identity(&self) -> CaptureStorageIdentity {
        self.ledger_parent_identity
    }

    #[must_use]
    pub const fn capture_run_ledger_identity(&self) -> CaptureStorageIdentity {
        self.capture_run_ledger_identity
    }

    #[must_use]
    pub const fn acquisition_exposure_identity(&self) -> CaptureStorageIdentity {
        self.acquisition_exposure_identity
    }

    #[must_use]
    pub const fn application_diagnostics_identity(&self) -> CaptureStorageIdentity {
        self.application_diagnostics_identity
    }

    #[must_use]
    pub const fn provider_contacted(&self) -> bool {
        false
    }

    #[must_use]
    pub const fn complete_exposure(&self) -> bool {
        false
    }
}

/// Existing exact topology identified without creating, deleting, or rewriting
/// any object. Strict ledger/raw inspection remains a separate Package-D step.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InspectedCaptureStorageTopology {
    raw_capture_root: PathBuf,
    ledger_parent_root: PathBuf,
    capture_run_ledger_root: PathBuf,
    acquisition_exposure_root: PathBuf,
    application_diagnostics_root: PathBuf,
    raw_capture_identity: CaptureStorageIdentity,
    ledger_parent_identity: CaptureStorageIdentity,
    capture_run_ledger_identity: CaptureStorageIdentity,
    acquisition_exposure_identity: CaptureStorageIdentity,
    application_diagnostics_identity: CaptureStorageIdentity,
}

impl InspectedCaptureStorageTopology {
    #[must_use]
    pub const fn schema_version(&self) -> &'static str {
        CAPTURE_STORAGE_TOPOLOGY_SCHEMA
    }

    #[must_use]
    pub fn raw_capture_root(&self) -> &Path {
        &self.raw_capture_root
    }

    #[must_use]
    pub fn ledger_parent_root(&self) -> &Path {
        &self.ledger_parent_root
    }

    #[must_use]
    pub fn capture_run_ledger_root(&self) -> &Path {
        &self.capture_run_ledger_root
    }

    #[must_use]
    pub fn acquisition_exposure_root(&self) -> &Path {
        &self.acquisition_exposure_root
    }

    #[must_use]
    pub fn application_diagnostics_root(&self) -> &Path {
        &self.application_diagnostics_root
    }

    #[must_use]
    pub const fn raw_capture_identity(&self) -> CaptureStorageIdentity {
        self.raw_capture_identity
    }

    #[must_use]
    pub const fn ledger_parent_identity(&self) -> CaptureStorageIdentity {
        self.ledger_parent_identity
    }

    #[must_use]
    pub const fn capture_run_ledger_identity(&self) -> CaptureStorageIdentity {
        self.capture_run_ledger_identity
    }

    #[must_use]
    pub const fn acquisition_exposure_identity(&self) -> CaptureStorageIdentity {
        self.acquisition_exposure_identity
    }

    #[must_use]
    pub const fn application_diagnostics_identity(&self) -> CaptureStorageIdentity {
        self.application_diagnostics_identity
    }

    #[must_use]
    pub const fn provider_contacted(&self) -> bool {
        false
    }
}

#[derive(Debug)]
struct DirectoryIdentity {
    canonical_path: PathBuf,
    handle: same_file::Handle,
    storage_identity: CaptureStorageIdentity,
}

/// Strict topology-preparation failures with path-free stable categories.
#[derive(Debug, Error)]
pub enum CaptureStorageTopologyError {
    #[error("filesystem operation `{operation}` failed for `{root}`: {source}")]
    Io {
        operation: &'static str,
        root: &'static str,
        #[source]
        source: std::io::Error,
    },
    #[error("`{root}` is not a regular directory")]
    NotDirectory { root: &'static str },
    #[error("`{root}` or one of its ancestors is a symlink, junction, or reparse point")]
    LinkOrReparsePoint { root: &'static str },
    #[error("`{root}` is read-only")]
    ReadOnly { root: &'static str },
    #[error("`{root}` lacks a stable filesystem identity")]
    UnstableIdentity { root: &'static str },
    #[error("`{left}` and `{right}` resolve to the same filesystem identity")]
    AliasedIdentity {
        left: &'static str,
        right: &'static str,
    },
    #[error("raw-capture and ledger roots alias or contain one another")]
    AliasedOrNestedRoots,
    #[error("`{root}` resolves to or overlaps the repository/worktree")]
    RepositoryRoot { root: &'static str },
    #[error("`{root}` contains a non-UTF-8 entry")]
    NonUtf8Entry { root: &'static str },
    #[error("`{root}` contains an unexpected or non-regular entry")]
    UnexpectedEntry { root: &'static str },
    #[error("`{root}` is nonempty and requires inspect/recover handling")]
    RecoveryRequired { root: &'static str },
    #[error("ledger parent contains only one fixed child; partial creation requires inspection")]
    PartialChildTopology,
    #[error("`{root}` identity changed during preparation")]
    IdentityChanged { root: &'static str },
}

/// Creates or verifies one exact empty schema-3 topology without provider contact.
pub fn prepare_capture_storage_topology(
    plan: &ValidatedCaptureStorageTopology,
) -> Result<PreparedCaptureStorageTopology, CaptureStorageTopologyError> {
    prepare_capture_storage_topology_with_hook(plan, || Ok(()))
}

/// Identifies one existing Package-D topology without mutating it.
///
/// Missing roots, partial legacy topology, nonregular entries, aliases, and
/// repository overlap remain typed failures for the restart classifier.
pub fn inspect_capture_storage_topology(
    plan: &ValidatedCaptureStorageTopology,
) -> Result<InspectedCaptureStorageTopology, CaptureStorageTopologyError> {
    let raw = identify_directory("raw_capture", plan.raw_capture_root(), false)?;
    let parent = identify_directory("ledger_parent", plan.ledger_parent_root(), false)?;
    require_separate_roots(&raw.canonical_path, &parent.canonical_path)?;
    if raw.handle == parent.handle {
        return Err(CaptureStorageTopologyError::AliasedIdentity {
            left: "raw_capture",
            right: "ledger_parent",
        });
    }
    if let Some(repository_root) = plan.repository_root() {
        let repository = identify_directory("repository", repository_root, false)?;
        for (identity, root) in [(&raw, "raw_capture"), (&parent, "ledger_parent")] {
            if paths_overlap(&identity.canonical_path, &repository.canonical_path)
                || identity.handle == repository.handle
            {
                return Err(CaptureStorageTopologyError::RepositoryRoot { root });
            }
        }
    }
    require_regular_immediate_entries("raw_capture", plan.raw_capture_root())?;
    verify_fixed_child_directories(plan)?;
    require_regular_immediate_entries("capture_run_ledger", plan.capture_run_ledger_root())?;
    require_regular_immediate_entries("acquisition_exposure", plan.acquisition_exposure_root())?;
    require_regular_immediate_entries(
        "application_diagnostics",
        plan.application_diagnostics_root(),
    )?;
    let tee = identify_directory("capture_run_ledger", plan.capture_run_ledger_root(), false)?;
    let exposure = identify_directory(
        "acquisition_exposure",
        plan.acquisition_exposure_root(),
        false,
    )?;
    let diagnostics = identify_directory(
        "application_diagnostics",
        plan.application_diagnostics_root(),
        false,
    )?;
    require_pairwise_distinct_identities([
        (&raw, "raw_capture"),
        (&parent, "ledger_parent"),
        (&tee, "capture_run_ledger"),
        (&exposure, "acquisition_exposure"),
        (&diagnostics, "application_diagnostics"),
    ])?;
    Ok(InspectedCaptureStorageTopology {
        raw_capture_root: plan.raw_capture_root().to_path_buf(),
        ledger_parent_root: plan.ledger_parent_root().to_path_buf(),
        capture_run_ledger_root: plan.capture_run_ledger_root().to_path_buf(),
        acquisition_exposure_root: plan.acquisition_exposure_root().to_path_buf(),
        application_diagnostics_root: plan.application_diagnostics_root().to_path_buf(),
        raw_capture_identity: raw.storage_identity,
        ledger_parent_identity: parent.storage_identity,
        capture_run_ledger_identity: tee.storage_identity,
        acquisition_exposure_identity: exposure.storage_identity,
        application_diagnostics_identity: diagnostics.storage_identity,
    })
}

fn prepare_capture_storage_topology_with_hook<F>(
    plan: &ValidatedCaptureStorageTopology,
    hook: F,
) -> Result<PreparedCaptureStorageTopology, CaptureStorageTopologyError>
where
    F: FnOnce() -> Result<(), CaptureStorageTopologyError>,
{
    let raw_created = ensure_directory("raw_capture", plan.raw_capture_root())?;
    let initial_raw = identify_directory("raw_capture", plan.raw_capture_root(), true)?;
    let repository = plan
        .repository_root()
        .map(|root| identify_directory("repository", root, false))
        .transpose()?;
    if let Some(repository) = repository.as_ref()
        && (paths_overlap(&initial_raw.canonical_path, &repository.canonical_path)
            || initial_raw.handle == repository.handle)
    {
        return Err(CaptureStorageTopologyError::RepositoryRoot {
            root: "raw_capture",
        });
    }
    require_empty_directory("raw_capture", plan.raw_capture_root())?;

    let parent_created = ensure_directory("ledger_parent", plan.ledger_parent_root())?;
    let initial_parent = identify_directory("ledger_parent", plan.ledger_parent_root(), true)?;
    require_separate_roots(&initial_raw.canonical_path, &initial_parent.canonical_path)?;
    if initial_raw.handle == initial_parent.handle {
        return Err(CaptureStorageTopologyError::AliasedIdentity {
            left: "raw_capture",
            right: "ledger_parent",
        });
    }
    if let Some(repository) = repository.as_ref()
        && (paths_overlap(&initial_parent.canonical_path, &repository.canonical_path)
            || initial_parent.handle == repository.handle)
    {
        return Err(CaptureStorageTopologyError::RepositoryRoot {
            root: "ledger_parent",
        });
    }
    let children_created = prepare_or_verify_children(plan)?;
    let initial_tee =
        identify_directory("capture_run_ledger", plan.capture_run_ledger_root(), true)?;
    let initial_exposure = identify_directory(
        "acquisition_exposure",
        plan.acquisition_exposure_root(),
        true,
    )?;
    let initial_diagnostics = identify_directory(
        "application_diagnostics",
        plan.application_diagnostics_root(),
        true,
    )?;
    require_pairwise_distinct_identities([
        (&initial_raw, "raw_capture"),
        (&initial_parent, "ledger_parent"),
        (&initial_tee, "capture_run_ledger"),
        (&initial_exposure, "acquisition_exposure"),
        (&initial_diagnostics, "application_diagnostics"),
    ])?;

    hook()?;

    require_empty_directory("raw_capture", plan.raw_capture_root())?;
    verify_existing_children(plan)?;
    let final_raw = identify_directory("raw_capture", plan.raw_capture_root(), true)?;
    let final_parent = identify_directory("ledger_parent", plan.ledger_parent_root(), true)?;
    let final_tee = identify_directory("capture_run_ledger", plan.capture_run_ledger_root(), true)?;
    let final_exposure = identify_directory(
        "acquisition_exposure",
        plan.acquisition_exposure_root(),
        true,
    )?;
    let final_diagnostics = identify_directory(
        "application_diagnostics",
        plan.application_diagnostics_root(),
        true,
    )?;
    require_unchanged("raw_capture", &initial_raw, &final_raw)?;
    require_unchanged("ledger_parent", &initial_parent, &final_parent)?;
    require_unchanged("capture_run_ledger", &initial_tee, &final_tee)?;
    require_unchanged("acquisition_exposure", &initial_exposure, &final_exposure)?;
    require_unchanged(
        "application_diagnostics",
        &initial_diagnostics,
        &final_diagnostics,
    )?;
    require_separate_roots(&final_raw.canonical_path, &final_parent.canonical_path)?;
    require_pairwise_distinct_identities([
        (&final_raw, "raw_capture"),
        (&final_parent, "ledger_parent"),
        (&final_tee, "capture_run_ledger"),
        (&final_exposure, "acquisition_exposure"),
        (&final_diagnostics, "application_diagnostics"),
    ])?;

    Ok(PreparedCaptureStorageTopology {
        disposition: if raw_created || parent_created || children_created {
            CaptureStorageTopologyDisposition::Created
        } else {
            CaptureStorageTopologyDisposition::Verified
        },
        raw_capture_root: plan.raw_capture_root().to_path_buf(),
        ledger_parent_root: plan.ledger_parent_root().to_path_buf(),
        capture_run_ledger_root: plan.capture_run_ledger_root().to_path_buf(),
        acquisition_exposure_root: plan.acquisition_exposure_root().to_path_buf(),
        application_diagnostics_root: plan.application_diagnostics_root().to_path_buf(),
        raw_capture_identity: final_raw.storage_identity,
        ledger_parent_identity: final_parent.storage_identity,
        capture_run_ledger_identity: final_tee.storage_identity,
        acquisition_exposure_identity: final_exposure.storage_identity,
        application_diagnostics_identity: final_diagnostics.storage_identity,
    })
}

fn ensure_directory(root: &'static str, path: &Path) -> Result<bool, CaptureStorageTopologyError> {
    let mut missing = Vec::<OsString>::new();
    let mut cursor = path.to_path_buf();
    loop {
        match fs::symlink_metadata(&cursor) {
            Ok(metadata) => {
                require_directory_metadata(root, &metadata)?;
                break;
            }
            Err(source) if source.kind() == ErrorKind::NotFound => {
                let name = cursor
                    .file_name()
                    .ok_or(CaptureStorageTopologyError::NotDirectory { root })?;
                missing.push(name.to_os_string());
                cursor = cursor
                    .parent()
                    .ok_or(CaptureStorageTopologyError::NotDirectory { root })?
                    .to_path_buf();
            }
            Err(source) => {
                return Err(CaptureStorageTopologyError::Io {
                    operation: "inspect_root",
                    root,
                    source,
                });
            }
        }
    }
    verify_existing_chain(root, &cursor)?;
    let created = !missing.is_empty();
    while let Some(name) = missing.pop() {
        cursor.push(name);
        fs::create_dir(&cursor).map_err(|source| CaptureStorageTopologyError::Io {
            operation: "create_root_component",
            root,
            source,
        })?;
        let metadata =
            fs::symlink_metadata(&cursor).map_err(|source| CaptureStorageTopologyError::Io {
                operation: "verify_created_root_component",
                root,
                source,
            })?;
        require_directory_metadata(root, &metadata)?;
    }
    verify_existing_chain(root, path)?;
    Ok(created)
}

fn verify_existing_chain(
    root: &'static str,
    path: &Path,
) -> Result<(), CaptureStorageTopologyError> {
    for ancestor in path.ancestors() {
        let metadata =
            fs::symlink_metadata(ancestor).map_err(|source| CaptureStorageTopologyError::Io {
                operation: "inspect_root_ancestor",
                root,
                source,
            })?;
        require_directory_metadata(root, &metadata)?;
    }
    Ok(())
}

fn prepare_or_verify_children(
    plan: &ValidatedCaptureStorageTopology,
) -> Result<bool, CaptureStorageTopologyError> {
    require_writable_directory("ledger_parent", plan.ledger_parent_root())?;
    let entries = directory_entries("ledger_parent", plan.ledger_parent_root())?;
    if entries.is_empty() {
        create_fixed_child("capture_run_ledger", plan.capture_run_ledger_root())?;
        create_fixed_child("acquisition_exposure", plan.acquisition_exposure_root())?;
        create_fixed_child(
            "application_diagnostics",
            plan.application_diagnostics_root(),
        )?;
        verify_existing_children(plan)?;
        return Ok(true);
    }
    let observed = entries
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>();
    if observed == LEGACY_CHILDREN {
        for (_, metadata) in &entries {
            require_directory_metadata("ledger_parent_child", metadata)?;
        }
        require_empty_directory("capture_run_ledger", plan.capture_run_ledger_root())?;
        require_empty_directory("acquisition_exposure", plan.acquisition_exposure_root())?;
        create_fixed_child(
            "application_diagnostics",
            plan.application_diagnostics_root(),
        )?;
        verify_existing_children(plan)?;
        return Ok(true);
    }
    if observed.len() < EXPECTED_CHILDREN.len()
        && observed.iter().all(|name| EXPECTED_CHILDREN.contains(name))
    {
        return Err(CaptureStorageTopologyError::PartialChildTopology);
    }
    if observed != EXPECTED_CHILDREN {
        return Err(CaptureStorageTopologyError::UnexpectedEntry {
            root: "ledger_parent",
        });
    }
    for (_, metadata) in &entries {
        require_directory_metadata("ledger_parent_child", metadata)?;
    }
    verify_existing_children(plan)?;
    Ok(false)
}

fn create_fixed_child(root: &'static str, path: &Path) -> Result<(), CaptureStorageTopologyError> {
    fs::create_dir(path).map_err(|source| CaptureStorageTopologyError::Io {
        operation: "create_fixed_ledger_child",
        root,
        source,
    })?;
    let metadata =
        fs::symlink_metadata(path).map_err(|source| CaptureStorageTopologyError::Io {
            operation: "verify_fixed_ledger_child",
            root,
            source,
        })?;
    require_directory_metadata(root, &metadata)
}

fn verify_existing_children(
    plan: &ValidatedCaptureStorageTopology,
) -> Result<(), CaptureStorageTopologyError> {
    require_empty_directory("capture_run_ledger", plan.capture_run_ledger_root())?;
    require_empty_directory("acquisition_exposure", plan.acquisition_exposure_root())?;
    require_empty_directory(
        "application_diagnostics",
        plan.application_diagnostics_root(),
    )?;
    verify_fixed_child_directories(plan)
}

fn verify_fixed_child_directories(
    plan: &ValidatedCaptureStorageTopology,
) -> Result<(), CaptureStorageTopologyError> {
    let entries = directory_entries("ledger_parent", plan.ledger_parent_root())?;
    let observed = entries
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>();
    if observed != EXPECTED_CHILDREN {
        return Err(CaptureStorageTopologyError::UnexpectedEntry {
            root: "ledger_parent",
        });
    }
    for (_, metadata) in &entries {
        require_directory_metadata("ledger_parent_child", metadata)?;
    }
    Ok(())
}

fn require_regular_immediate_entries(
    root: &'static str,
    path: &Path,
) -> Result<(), CaptureStorageTopologyError> {
    let entries = directory_entries(root, path)?;
    if entries.iter().any(|(_, metadata)| !metadata.is_file()) {
        return Err(CaptureStorageTopologyError::UnexpectedEntry { root });
    }
    Ok(())
}

fn require_empty_directory(
    root: &'static str,
    path: &Path,
) -> Result<(), CaptureStorageTopologyError> {
    require_writable_directory(root, path)?;
    let entries = directory_entries(root, path)?;
    if entries.is_empty() {
        Ok(())
    } else {
        if entries.iter().any(|(_, metadata)| !metadata.is_file()) {
            return Err(CaptureStorageTopologyError::UnexpectedEntry { root });
        }
        Err(CaptureStorageTopologyError::RecoveryRequired { root })
    }
}

fn directory_entries(
    root: &'static str,
    path: &Path,
) -> Result<Vec<(String, Metadata)>, CaptureStorageTopologyError> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(path).map_err(|source| CaptureStorageTopologyError::Io {
        operation: "read_root",
        root,
        source,
    })? {
        let entry = entry.map_err(|source| CaptureStorageTopologyError::Io {
            operation: "read_root_entry",
            root,
            source,
        })?;
        let name = decode_entry_name(root, entry.file_name())?;
        let metadata = fs::symlink_metadata(entry.path()).map_err(|source| {
            CaptureStorageTopologyError::Io {
                operation: "inspect_root_entry",
                root,
                source,
            }
        })?;
        if is_link_or_reparse(&metadata) {
            return Err(CaptureStorageTopologyError::LinkOrReparsePoint { root });
        }
        entries.push((name, metadata));
    }
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(entries)
}

fn decode_entry_name(
    root: &'static str,
    name: OsString,
) -> Result<String, CaptureStorageTopologyError> {
    name.into_string()
        .map_err(|_| CaptureStorageTopologyError::NonUtf8Entry { root })
}

fn identify_directory(
    root: &'static str,
    path: &Path,
    require_writable: bool,
) -> Result<DirectoryIdentity, CaptureStorageTopologyError> {
    verify_existing_chain(root, path)?;
    let metadata =
        fs::symlink_metadata(path).map_err(|source| CaptureStorageTopologyError::Io {
            operation: "identify_root",
            root,
            source,
        })?;
    require_directory_metadata(root, &metadata)?;
    if require_writable {
        require_writable_metadata(root, &metadata)?;
    }
    let canonical_path =
        fs::canonicalize(path).map_err(|source| CaptureStorageTopologyError::Io {
            operation: "canonicalize_root",
            root,
            source,
        })?;
    let handle = same_file::Handle::from_path(path)
        .map_err(|_| CaptureStorageTopologyError::UnstableIdentity { root })?;
    canonical_path
        .to_str()
        .ok_or(CaptureStorageTopologyError::NonUtf8Entry { root })?;
    let storage_identity = CaptureStorageIdentity::from_filesystem_canonical_root(&canonical_path);
    Ok(DirectoryIdentity {
        canonical_path,
        handle,
        storage_identity,
    })
}

fn require_directory_metadata(
    root: &'static str,
    metadata: &Metadata,
) -> Result<(), CaptureStorageTopologyError> {
    if is_link_or_reparse(metadata) {
        return Err(CaptureStorageTopologyError::LinkOrReparsePoint { root });
    }
    if !metadata.file_type().is_dir() {
        return Err(CaptureStorageTopologyError::NotDirectory { root });
    }
    Ok(())
}

fn require_writable_directory(
    root: &'static str,
    path: &Path,
) -> Result<(), CaptureStorageTopologyError> {
    let metadata =
        fs::symlink_metadata(path).map_err(|source| CaptureStorageTopologyError::Io {
            operation: "inspect_root_permissions",
            root,
            source,
        })?;
    require_directory_metadata(root, &metadata)?;
    require_writable_metadata(root, &metadata)
}

fn require_writable_metadata(
    root: &'static str,
    metadata: &Metadata,
) -> Result<(), CaptureStorageTopologyError> {
    if metadata.permissions().readonly() || !platform_has_write_bit(metadata) {
        return Err(CaptureStorageTopologyError::ReadOnly { root });
    }
    Ok(())
}

#[cfg(unix)]
fn platform_has_write_bit(metadata: &Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o222 != 0
}

#[cfg(not(unix))]
fn platform_has_write_bit(_metadata: &Metadata) -> bool {
    true
}

fn require_separate_roots(
    raw: &Path,
    ledger_parent: &Path,
) -> Result<(), CaptureStorageTopologyError> {
    if paths_overlap(raw, ledger_parent) {
        return Err(CaptureStorageTopologyError::AliasedOrNestedRoots);
    }
    Ok(())
}

fn require_pairwise_distinct_identities<const N: usize>(
    identities: [(&DirectoryIdentity, &'static str); N],
) -> Result<(), CaptureStorageTopologyError> {
    for left in 0..identities.len() {
        for right in (left + 1)..identities.len() {
            if identities[left].0.handle == identities[right].0.handle {
                return Err(CaptureStorageTopologyError::AliasedIdentity {
                    left: identities[left].1,
                    right: identities[right].1,
                });
            }
        }
    }
    Ok(())
}

fn require_unchanged(
    root: &'static str,
    initial: &DirectoryIdentity,
    final_identity: &DirectoryIdentity,
) -> Result<(), CaptureStorageTopologyError> {
    if initial.canonical_path != final_identity.canonical_path
        || initial.handle != final_identity.handle
    {
        return Err(CaptureStorageTopologyError::IdentityChanged { root });
    }
    Ok(())
}

#[cfg(windows)]
fn is_link_or_reparse(metadata: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    metadata.file_type().is_symlink()
        || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_link_or_reparse(metadata: &Metadata) -> bool {
    metadata.file_type().is_symlink()
}

#[cfg(windows)]
fn path_is_within(path: &Path, root: &Path) -> bool {
    let path = path.to_string_lossy().replace('/', "\\").to_lowercase();
    let root = root.to_string_lossy().replace('/', "\\").to_lowercase();
    let root = root.trim_end_matches('\\');
    path == root || path.starts_with(&format!("{root}\\"))
}

fn paths_overlap(left: &Path, right: &Path) -> bool {
    path_is_within(left, right) || path_is_within(right, left)
}

#[cfg(not(windows))]
fn path_is_within(path: &Path, root: &Path) -> bool {
    path.starts_with(root)
}

#[cfg(test)]
mod tests {
    use std::{ffi::OsString, fs, path::Path};

    use eew_capture::{CaptureStorage, FilesystemCaptureStorage};
    use tempfile::TempDir;

    use crate::{
        ACQUISITION_EXPOSURE_CHILD_IDENTITY, CAPTURE_RUN_LEDGER_CHILD_IDENTITY,
        ConfigValidationContext, ValidatedConfig,
    };

    use super::{
        CaptureStorageTopologyDisposition, CaptureStorageTopologyError, decode_entry_name,
        prepare_capture_storage_topology, prepare_capture_storage_topology_with_hook,
    };

    fn toml_path(path: &Path) -> String {
        path.display().to_string().replace('\\', "/")
    }

    fn config(
        raw_root: &Path,
        ledger_parent: &Path,
    ) -> Result<ValidatedConfig, Box<dyn std::error::Error>> {
        let text = format!(
            r#"
schema_version = 3
[runtime]
channel_capacity = 8
[capture]
max_payload_bytes = 2048
[capture.run_safety]
max_duration_millis = 60000
capacity_check_interval_millis = 1000
max_records = 4
max_original_payload_bytes = 1048576
max_finalized_bytes = 1048576
max_temporary_bytes = 131072
max_file_count = 8
max_staging_bytes = 131072
warning_free_bytes = 3145728
stop_free_bytes = 2097152
reserved_operator_bytes = 1048576
[capture.data_directory]
kind = "absolute"
path = "{}"
[capture.ledger_parent]
kind = "absolute"
path = "{}"
[capture.integration]
mode = "reserved_multi_inflight"
maximum_in_flight_records = 2
priority_queue_capacity = 2
persistence_queue_capacity = 2
admission_timeout_millis = 1000
shutdown_drain_timeout_millis = 5000
maximum_exposure_events = 64
maximum_exposure_object_bytes = 4096
capture_run_ledger_child_identity = "capture-run-ledger-v2"
acquisition_exposure_child_identity = "acquisition-exposure-v1"
execution_mode = "injected_local_fixture"
evidence_class = "component_only"
[provider]
enabled = false
"#,
            toml_path(raw_root),
            toml_path(ledger_parent)
        );
        Ok(ValidatedConfig::from_toml_bytes(
            text.as_bytes(),
            &ConfigValidationContext::new(None, raw_root.join("platform")),
        )?)
    }

    #[test]
    fn creates_then_verifies_the_fixed_empty_topology() -> Result<(), Box<dyn std::error::Error>> {
        let temporary = TempDir::new()?;
        let raw = temporary.path().join("raw");
        let ledger = temporary.path().join("ledger");
        let config = config(&raw, &ledger)?;
        let plan = config.reserved_multi_inflight().unwrap().storage_topology();
        let created = prepare_capture_storage_topology(plan)?;
        assert_eq!(
            created.disposition(),
            CaptureStorageTopologyDisposition::Created
        );
        assert!(created.capture_run_ledger_root().is_dir());
        assert!(created.acquisition_exposure_root().is_dir());
        assert!(created.application_diagnostics_root().is_dir());
        assert!(!created.provider_contacted());
        assert!(!created.complete_exposure());
        let verified = prepare_capture_storage_topology(plan)?;
        assert_eq!(
            verified.disposition(),
            CaptureStorageTopologyDisposition::Verified
        );
        assert_eq!(
            created.raw_capture_identity(),
            verified.raw_capture_identity()
        );
        let raw_storage = FilesystemCaptureStorage::new(created.raw_capture_root())?;
        assert_eq!(
            raw_storage.storage_identity(),
            Some(created.raw_capture_identity())
        );
        Ok(())
    }

    #[test]
    fn empty_two_child_topology_upgrades_additively_for_package_d()
    -> Result<(), Box<dyn std::error::Error>> {
        let temporary = TempDir::new()?;
        let raw = temporary.path().join("raw");
        let ledger = temporary.path().join("ledger");
        fs::create_dir(&raw)?;
        fs::create_dir(&ledger)?;
        fs::create_dir(ledger.join(ACQUISITION_EXPOSURE_CHILD_IDENTITY))?;
        fs::create_dir(ledger.join(CAPTURE_RUN_LEDGER_CHILD_IDENTITY))?;
        let config = config(&raw, &ledger)?;
        let plan = config.reserved_multi_inflight().unwrap().storage_topology();
        let prepared = prepare_capture_storage_topology(plan)?;
        assert_eq!(
            prepared.disposition(),
            CaptureStorageTopologyDisposition::Created
        );
        assert!(plan.application_diagnostics_root().is_dir());
        assert!(
            fs::read_dir(plan.capture_run_ledger_root())?
                .next()
                .is_none()
        );
        assert!(
            fs::read_dir(plan.acquisition_exposure_root())?
                .next()
                .is_none()
        );
        Ok(())
    }

    #[test]
    fn nonempty_raw_and_partial_children_are_recovery_boundaries()
    -> Result<(), Box<dyn std::error::Error>> {
        let temporary = TempDir::new()?;
        let raw = temporary.path().join("raw");
        let ledger = temporary.path().join("ledger");
        fs::create_dir(&raw)?;
        fs::write(raw.join("retained-object"), b"retained")?;
        fs::create_dir(&ledger)?;
        let config = config(&raw, &ledger)?;
        let plan = config.reserved_multi_inflight().unwrap().storage_topology();
        assert!(matches!(
            prepare_capture_storage_topology(plan),
            Err(CaptureStorageTopologyError::RecoveryRequired {
                root: "raw_capture"
            })
        ));
        fs::remove_file(raw.join("retained-object"))?;
        fs::create_dir(ledger.join("capture-run-ledger-v2"))?;
        assert!(matches!(
            prepare_capture_storage_topology(plan),
            Err(CaptureStorageTopologyError::PartialChildTopology)
        ));
        assert!(!ledger.join("acquisition-exposure-v1").exists());
        Ok(())
    }

    #[test]
    fn unexpected_nonregular_entries_fail_without_mutating_them()
    -> Result<(), Box<dyn std::error::Error>> {
        let temporary = TempDir::new()?;
        let raw = temporary.path().join("raw");
        let ledger = temporary.path().join("ledger");
        fs::create_dir(&raw)?;
        let unexpected = raw.join("unexpected-directory");
        fs::create_dir(&unexpected)?;
        let config = config(&raw, &ledger)?;
        let plan = config.reserved_multi_inflight().unwrap().storage_topology();
        assert!(matches!(
            prepare_capture_storage_topology(plan),
            Err(CaptureStorageTopologyError::UnexpectedEntry {
                root: "raw_capture"
            })
        ));
        assert!(unexpected.is_dir());
        assert!(!ledger.exists());
        Ok(())
    }

    #[test]
    fn nonempty_fixed_child_is_an_inspect_recover_boundary()
    -> Result<(), Box<dyn std::error::Error>> {
        let temporary = TempDir::new()?;
        let raw = temporary.path().join("raw");
        let ledger = temporary.path().join("ledger");
        let config = config(&raw, &ledger)?;
        let plan = config.reserved_multi_inflight().unwrap().storage_topology();
        prepare_capture_storage_topology(plan)?;
        let retained = plan.capture_run_ledger_root().join("retained.json");
        fs::write(&retained, b"retained")?;
        assert!(matches!(
            prepare_capture_storage_topology(plan),
            Err(CaptureStorageTopologyError::RecoveryRequired {
                root: "capture_run_ledger"
            })
        ));
        assert_eq!(fs::read(retained)?, b"retained");
        Ok(())
    }

    #[test]
    fn root_that_is_not_a_directory_is_rejected_without_replacement()
    -> Result<(), Box<dyn std::error::Error>> {
        let temporary = TempDir::new()?;
        let raw = temporary.path().join("raw");
        let ledger = temporary.path().join("ledger");
        fs::write(&raw, b"retained")?;
        let config = config(&raw, &ledger)?;
        let plan = config.reserved_multi_inflight().unwrap().storage_topology();
        assert!(matches!(
            prepare_capture_storage_topology(plan),
            Err(CaptureStorageTopologyError::NotDirectory {
                root: "raw_capture"
            })
        ));
        assert_eq!(fs::read(raw)?, b"retained");
        assert!(!ledger.exists());
        Ok(())
    }

    #[test]
    fn replacement_between_identity_observations_fails_closed()
    -> Result<(), Box<dyn std::error::Error>> {
        let temporary = TempDir::new()?;
        let raw = temporary.path().join("raw");
        let ledger = temporary.path().join("ledger");
        let config = config(&raw, &ledger)?;
        let plan = config.reserved_multi_inflight().unwrap().storage_topology();
        let replaced = temporary.path().join("replaced-raw");
        let error = prepare_capture_storage_topology_with_hook(plan, || {
            fs::rename(&raw, &replaced).map_err(|source| CaptureStorageTopologyError::Io {
                operation: "test_replace_raw",
                root: "raw_capture",
                source,
            })?;
            fs::create_dir(&raw).map_err(|source| CaptureStorageTopologyError::Io {
                operation: "test_recreate_raw",
                root: "raw_capture",
                source,
            })?;
            Ok(())
        })
        .expect_err("replaced root identity must fail");
        assert!(matches!(
            error,
            CaptureStorageTopologyError::IdentityChanged {
                root: "raw_capture"
            } | CaptureStorageTopologyError::Io {
                operation: "test_replace_raw",
                root: "raw_capture",
                ..
            }
        ));
        Ok(())
    }

    #[test]
    fn read_only_root_is_rejected_without_deleting_it() -> Result<(), Box<dyn std::error::Error>> {
        let temporary = TempDir::new()?;
        let raw = temporary.path().join("raw");
        let ledger = temporary.path().join("ledger");
        fs::create_dir(&raw)?;
        fs::create_dir(&ledger)?;
        let config = config(&raw, &ledger)?;
        let plan = config.reserved_multi_inflight().unwrap().storage_topology();
        let original = fs::metadata(&raw)?.permissions();
        let mut read_only = original.clone();
        read_only.set_readonly(true);
        fs::set_permissions(&raw, read_only)?;
        let result = prepare_capture_storage_topology(plan);
        fs::set_permissions(&raw, original)?;
        assert!(matches!(
            result,
            Err(CaptureStorageTopologyError::ReadOnly {
                root: "raw_capture"
            })
        ));
        assert!(raw.is_dir());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_root_is_rejected() -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::symlink;
        let temporary = TempDir::new()?;
        let target = temporary.path().join("target");
        let raw = temporary.path().join("raw-link");
        let ledger = temporary.path().join("ledger");
        fs::create_dir(&target)?;
        symlink(&target, &raw)?;
        let config = config(&raw, &ledger)?;
        let plan = config.reserved_multi_inflight().unwrap().storage_topology();
        assert!(matches!(
            prepare_capture_storage_topology(plan),
            Err(CaptureStorageTopologyError::LinkOrReparsePoint {
                root: "raw_capture"
            })
        ));
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn windows_directory_reparse_link_is_rejected_when_host_can_create_it()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::os::windows::fs::symlink_dir;

        let temporary = TempDir::new()?;
        let target = temporary.path().join("target");
        let raw = temporary.path().join("raw-link");
        let ledger = temporary.path().join("ledger");
        fs::create_dir(&target)?;
        if let Err(error) = symlink_dir(&target, &raw) {
            if error.kind() == std::io::ErrorKind::PermissionDenied
                || error.raw_os_error() == Some(1_314)
            {
                return Ok(());
            }
            return Err(error.into());
        }
        let config = config(&raw, &ledger)?;
        let plan = config.reserved_multi_inflight().unwrap().storage_topology();
        assert!(matches!(
            prepare_capture_storage_topology(plan),
            Err(CaptureStorageTopologyError::LinkOrReparsePoint {
                root: "raw_capture"
            })
        ));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_entry_is_rejected_without_removal() -> Result<(), Box<dyn std::error::Error>> {
        use std::{ffi::OsString, os::unix::ffi::OsStringExt};

        let temporary = TempDir::new()?;
        let raw = temporary.path().join("raw");
        let ledger = temporary.path().join("ledger");
        fs::create_dir(&raw)?;
        let invalid_name = OsString::from_vec(vec![0xff]);
        // Exercise the exact production conversion even on a filesystem that
        // cannot represent this entry, rather than treating OS refusal as proof
        // that the Rust guard ran.
        assert!(matches!(
            decode_entry_name("raw_capture", invalid_name.clone()),
            Err(CaptureStorageTopologyError::NonUtf8Entry {
                root: "raw_capture"
            })
        ));
        let non_utf8 = raw.join(invalid_name);
        if let Err(error) = fs::write(&non_utf8, b"retained") {
            #[cfg(target_os = "macos")]
            if error.raw_os_error() == Some(92) {
                // Darwin reports EILSEQ before an invalid name can be created.
                // No entry exists to remove and the ledger must remain absent.
                assert!(fs::read_dir(&raw)?.next().is_none());
                assert!(!ledger.exists());
                return Ok(());
            }
            return Err(error.into());
        }
        let config = config(&raw, &ledger)?;
        let plan = config.reserved_multi_inflight().unwrap().storage_topology();
        assert!(matches!(
            prepare_capture_storage_topology(plan),
            Err(CaptureStorageTopologyError::NonUtf8Entry {
                root: "raw_capture"
            })
        ));
        assert_eq!(fs::read(non_utf8)?, b"retained");
        Ok(())
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn native_non_utf8_entry_name_refusal_preserves_root_and_valid_unicode() {
        #[cfg(unix)]
        let invalid = {
            use std::os::unix::ffi::OsStringExt;
            OsString::from_vec(vec![0xff])
        };
        #[cfg(windows)]
        let invalid = {
            use std::os::windows::ffi::OsStringExt;
            OsString::from_wide(&[0xd800])
        };
        for root in ["raw_capture", "ledger_parent"] {
            assert!(matches!(
                decode_entry_name(root, invalid.clone()),
                Err(CaptureStorageTopologyError::NonUtf8Entry { root: actual }) if actual == root
            ));
            assert_eq!(
                decode_entry_name(root, OsString::from("retained-Δ.eewc")).unwrap(),
                "retained-Δ.eewc"
            );
        }
    }
}
