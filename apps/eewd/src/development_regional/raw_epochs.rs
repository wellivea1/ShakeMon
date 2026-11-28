//! Store one capture grant in bounded raw directories without changing its
//! writer, session, receive counters, or acknowledged receipt format.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};

use anyhow::{Result, ensure};
use eew_capture::{
    CaptureError, CaptureStorage, CaptureStorageIdentity, CaptureStorageInventoryMonitor,
    CaptureStorageMonitor, CaptureStorageSnapshot, FilesystemCaptureStorage, verify_manifest_file,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const MAX_EPOCHS: u8 = 64;
const MAX_RECORDS_PER_EPOCH: u16 = 4096;
const MANIFEST: &str = ".manifest.json";
const CHUNK: &str = ".eewc";

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Layout {
    records_per_epoch: u16,
    maximum_epochs: u8,
}

impl Layout {
    pub(super) fn validate(self, max_records: u64) -> Result<()> {
        ensure!(
            (1..=MAX_RECORDS_PER_EPOCH).contains(&self.records_per_epoch)
                && (2..=MAX_EPOCHS).contains(&self.maximum_epochs)
                && u64::from(self.records_per_epoch) * u64::from(self.maximum_epochs)
                    >= max_records,
            "raw capture epoch layout does not cover the original capture record bound"
        );
        Ok(())
    }
}

struct Active {
    stores: Vec<Arc<FilesystemCaptureStorage>>,
    manifests_written: u16,
    sealed_objects: BTreeMap<String, usize>,
    sealed_bytes: u64,
}

impl Active {
    fn seal(&mut self, epoch: SealedEpoch) -> Result<(), CaptureError> {
        if epoch
            .names
            .iter()
            .any(|name| self.sealed_objects.contains_key(name))
        {
            return Err(storage_failure(
                "seal_capture_epoch",
                "raw capture object appears in multiple epochs",
            ));
        }
        let ordinal = self.stores.len() - 1;
        self.sealed_objects
            .extend(epoch.names.into_iter().map(|name| (name, ordinal)));
        self.sealed_bytes += epoch.bytes;
        Ok(())
    }
}

struct SealedEpoch {
    names: BTreeSet<String>,
    bytes: u64,
}

pub(super) struct RawEpochStorage {
    root: PathBuf,
    identity: Option<CaptureStorageIdentity>,
    layout: Layout,
    active: Mutex<Active>,
    writable: bool,
}

impl RawEpochStorage {
    pub(super) fn create(root: &Path, layout: Layout) -> Result<Self> {
        let base = FilesystemCaptureStorage::new(root)?;
        let first = Arc::new(create_epoch(root, 0)?);
        if let Some(parent) = root.parent() {
            sync_epoch_parent(parent)?;
        }
        Ok(Self {
            root: root.to_owned(),
            identity: base.storage_identity(),
            layout,
            active: Mutex::new(Active {
                stores: vec![first],
                manifests_written: 0,
                sealed_objects: BTreeMap::new(),
                sealed_bytes: 0,
            }),
            writable: true,
        })
    }

    fn open(root: &Path, layout: Layout, verified: &dyn Fn()) -> Result<Self> {
        layout.validate(0)?;
        let base = FilesystemCaptureStorage::open_existing(root)?;
        let mut directories = fs::read_dir(root)?
            .take(usize::from(layout.maximum_epochs) + 1)
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<std::io::Result<Vec<_>>>()?;
        directories.sort();
        ensure!(
            (1..=usize::from(layout.maximum_epochs)).contains(&directories.len()),
            "raw epoch layout directory count differs"
        );
        let last = directories.len() - 1;
        let mut active = Active {
            stores: Vec::with_capacity(directories.len()),
            manifests_written: 0,
            sealed_objects: BTreeMap::new(),
            sealed_bytes: 0,
        };
        for (ordinal, path) in directories.into_iter().enumerate() {
            ensure!(
                path == epoch_path(root, ordinal) && fs::symlink_metadata(&path)?.is_dir(),
                "raw epoch directories must be contiguous without links"
            );
            let storage = Arc::new(FilesystemCaptureStorage::open_existing(path)?);
            active.stores.push(storage.clone());
            if ordinal != last {
                active.seal(verify_closed_epoch(
                    &storage,
                    layout.records_per_epoch,
                    verified,
                )?)?;
            } else {
                let inventory = storage.inventory(usize::from(layout.records_per_epoch) * 2)?;
                ensure!(
                    inventory
                        .objects()
                        .iter()
                        .all(|object| !active.sealed_objects.contains_key(object.file_name())),
                    "raw capture object appears in multiple epochs"
                );
                verified();
            }
        }
        Ok(Self {
            root: root.to_owned(),
            identity: base.storage_identity(),
            layout,
            active: Mutex::new(active),
            writable: false,
        })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Active>, CaptureError> {
        self.active
            .lock()
            .map_err(|_| storage_failure("lock_capture_epoch", "capture epoch state unavailable"))
    }

    // The normal capture worker serializes each chunk, manifest and read-back.
    // Select the next directory only at the start of a new record.
    fn destination(&self, chunk: bool) -> Result<Arc<FilesystemCaptureStorage>, CaptureError> {
        let active = self.lock()?;
        let prior = active.stores[active.stores.len() - 1].clone();
        if !chunk || active.manifests_written < self.layout.records_per_epoch {
            return Ok(prior);
        }
        let ordinal = active.stores.len();
        if ordinal >= usize::from(self.layout.maximum_epochs) {
            return Err(storage_failure(
                "rotate_capture_epoch",
                "raw capture epoch capacity",
            ));
        }
        drop(active);
        let sealed = verify_closed_epoch(&prior, self.layout.records_per_epoch, || {})?;
        let successor = Arc::new(create_epoch(&self.root, ordinal)?);
        let mut active = self.lock()?;
        active.seal(sealed)?;
        active.stores.push(successor.clone());
        active.manifests_written = 0;
        Ok(successor)
    }
}

pub(crate) fn open_recorded(root: &Path) -> Result<Box<dyn CaptureStorage>> {
    open_recorded_with_progress(root, &|| {})
}

pub(super) fn open_recorded_with_progress(
    root: &Path,
    verified: &dyn Fn(),
) -> Result<Box<dyn CaptureStorage>> {
    match fs::symlink_metadata(epoch_path(root, 0)) {
        Ok(metadata) => ensure!(metadata.is_dir(), "invalid first raw capture epoch"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Box::new(FilesystemCaptureStorage::open_existing(root)?));
        }
        Err(error) => return Err(error.into()),
    }
    let start = root
        .parent()
        .ok_or_else(|| anyhow::anyhow!("missing raw epoch owner directory"))?
        .join("start.json");
    let start: Value = serde_json::from_slice(&crate::recorded_regional::read_bounded(
        &start,
        super::MAX_RESULT_BYTES,
    )?)?;
    let layout = serde_json::from_value(start["verified_raw_capture_epochs"].clone())?;
    Ok(Box::new(RawEpochStorage::open(root, layout, verified)?))
}

fn storage_failure(operation: &'static str, message: impl Into<String>) -> CaptureError {
    CaptureError::StorageFailure {
        operation,
        message: message.into(),
    }
}

fn epoch_path(root: &Path, ordinal: usize) -> PathBuf {
    root.join(format!("epoch-{ordinal:04}"))
}

fn create_epoch(root: &Path, ordinal: usize) -> Result<FilesystemCaptureStorage, CaptureError> {
    let path = epoch_path(root, ordinal);
    fs::create_dir(&path)
        .map_err(|error| storage_failure("create_capture_epoch", error.to_string()))?;
    sync_epoch_parent(root)?;
    FilesystemCaptureStorage::open_existing(path)
}

fn sync_epoch_parent(path: &Path) -> Result<(), CaptureError> {
    #[cfg(unix)]
    fs::File::open(path)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| storage_failure("sync_capture_epoch_parent", error.to_string()))?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn verify_closed_epoch(
    storage: &FilesystemCaptureStorage,
    count: u16,
    record_verified: impl Fn(),
) -> Result<SealedEpoch, CaptureError> {
    let inventory = storage.inventory(usize::from(count) * 2)?;
    let names: BTreeSet<_> = inventory
        .objects()
        .iter()
        .map(|object| object.file_name().to_owned())
        .collect();
    let mut verified = BTreeSet::new();
    let mut no_of_manifests = 0;
    for name in names.iter().filter(|name| name.ends_with(MANIFEST)) {
        if no_of_manifests == count {
            return Err(storage_failure(
                "seal_capture_epoch",
                "too many manifests in raw capture epoch",
            ));
        }
        let raw = verify_manifest_file(storage, name)?;
        verified.insert(raw.receipt().manifest_file.clone());
        verified.insert(raw.receipt().chunk_file.clone());
        no_of_manifests += 1;
        record_verified();
    }
    if no_of_manifests != count || verified != names {
        return Err(storage_failure(
            "seal_capture_epoch",
            "raw capture epoch has incomplete or unexpected objects",
        ));
    }
    Ok(SealedEpoch {
        names,
        bytes: inventory.snapshot().finalized_bytes(),
    })
}

impl CaptureStorage for RawEpochStorage {
    fn storage_identity(&self) -> Option<CaptureStorageIdentity> {
        self.identity
    }

    fn write_immutable(&self, name: &str, bytes: &[u8]) -> Result<(), CaptureError> {
        if !self.writable {
            return Err(storage_failure(
                "write_capture_epoch",
                "closed raw capture epoch cannot be written",
            ));
        }
        let is_chunk = name.ends_with(CHUNK);
        if !is_chunk && !name.ends_with(MANIFEST) {
            return Err(storage_failure(
                "write_capture_epoch",
                "unsupported raw capture object name",
            ));
        }
        self.destination(is_chunk)?.write_immutable(name, bytes)?;
        if !is_chunk {
            self.lock()?.manifests_written += 1;
        }
        Ok(())
    }

    fn read(&self, name: &str) -> Result<Vec<u8>, CaptureError> {
        self.read_optional(name)?
            .ok_or_else(|| storage_failure("read_capture_epoch", "raw capture object not found"))
    }

    fn read_optional(&self, name: &str) -> Result<Option<Vec<u8>>, CaptureError> {
        let active = self.lock()?;
        let storage = match active.sealed_objects.get(name) {
            Some(ordinal) => {
                let storage = active.stores[*ordinal].clone();
                drop(active);
                return storage.read(name).map(Some);
            }
            None => active.stores[active.stores.len() - 1].clone(),
        };
        drop(active);
        storage.read_optional(name)
    }

    fn list_file_names(&self) -> Result<Vec<String>, CaptureError> {
        let mut names = BTreeSet::new();
        let stores = self.lock()?.stores.clone();
        for storage in stores {
            let inventory = storage.inventory(usize::from(self.layout.records_per_epoch) * 2)?;
            for name in inventory.objects().iter().map(|object| object.file_name()) {
                let name = name.to_owned();
                if !names.insert(name) {
                    return Err(storage_failure(
                        "read_capture_epochs",
                        "raw capture object appears in multiple epochs",
                    ));
                }
            }
        }
        Ok(names.into_iter().collect())
    }
}

impl CaptureStorageMonitor for RawEpochStorage {
    fn snapshot(&self) -> Result<CaptureStorageSnapshot, CaptureError> {
        // Prior directories contain verified immutable objects. The active
        // directory provides current quota and temporary-write observations.
        let active = self.lock()?;
        let storage = active.stores[active.stores.len() - 1].clone();
        let sealed_bytes = active.sealed_bytes;
        let sealed_files = active.sealed_objects.len() as u64;
        drop(active);
        let observed = storage.snapshot()?;
        Ok(CaptureStorageSnapshot::new(
            observed.available_bytes(),
            sealed_bytes.saturating_add(observed.finalized_bytes()),
            observed.temporary_bytes(),
            sealed_files.saturating_add(observed.finalized_file_count()),
            observed.temporary_file_count(),
        ))
    }
}
