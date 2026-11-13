//! Explicit private development replay checkpoints. Immutable input files and
//! host-clock decision/event ledgers remain separate. No power-loss claim.
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use eew_domain::ContentHash;
use eew_protocol::{MonitoredSite, Sha256Hex, Snapshot};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const SCHEMA: &str = "eew.backend.development-replay-reconstruction/1";
pub const MAX_BYTES: u64 = 17 * 1024 * 1024;
pub const QUALIFICATION: &str = "experimental private historical reconstruction; exact input and software identities required; replay resumes paused; file flush and atomic replacement only, directory flush and power-loss durability unqualified; no delivery or protective-action authority";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReconstructionCheckpoint {
    pub schema_version: String,
    pub software_sha256: ContentHash,
    pub replay: Option<RecordedReplay>,
    pub qualification: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordedReplay {
    pub descriptor_path: PathBuf,
    pub descriptor_sha256: Sha256Hex,
    pub policy_epoch: String,
    pub policy_context: Option<crate::site::policy::PolicyReconstructionContext>,
    pub sites: Vec<MonitoredSite>,
    /// Current science/replay products, with no publication observation or
    /// invented journal history. Host-clock owners and viewports are excluded.
    pub snapshot: Snapshot,
}

#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum ReconstructionError {
    #[error("invalid or incompatible replay checkpoint")]
    Invalid,
    #[error("private replay checkpoint I/O failed")]
    Storage,
    #[error("replay checkpoint already has a writer or writer is blocked")]
    WriterUnavailable,
    #[error("replay checkpoint deadline exceeded; writer latched until restart")]
    Timeout,
}

impl ReconstructionCheckpoint {
    pub fn decode(bytes: &[u8], software: ContentHash) -> Result<Self, ReconstructionError> {
        if bytes.len() as u64 > MAX_BYTES {
            return Err(ReconstructionError::Invalid);
        }
        let value: Self =
            serde_json::from_slice(bytes).map_err(|_| ReconstructionError::Invalid)?;
        if value.schema_version != SCHEMA
            || value.software_sha256 != software
            || value.qualification != QUALIFICATION
        {
            return Err(ReconstructionError::Invalid);
        }
        Ok(value)
    }
}

struct WriterState {
    previous: Option<ContentHash>,
    busy: bool,
    blocked: bool,
}

/// One bounded file writer. The OS lease stays alive in any timed-out worker,
/// preventing another process from racing an unfinished replacement.
pub struct ReconstructionFile {
    path: PathBuf,
    software: ContentHash,
    _lease: File,
    state: Mutex<WriterState>,
    // Serialize acknowledgement across connection replacement. Cancellation
    // before admission starts no disk job; an admitted job keeps this permit.
    checkpoint_serial: Arc<tokio::sync::Mutex<()>>,
}
impl ReconstructionFile {
    pub fn open(
        path: &Path,
        software: ContentHash,
    ) -> Result<(Arc<Self>, Option<ReconstructionCheckpoint>), ReconstructionError> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let parent = fs::canonicalize(parent).map_err(|_| ReconstructionError::Storage)?;
        let name = path.file_name().ok_or(ReconstructionError::Invalid)?;
        let path = parent.join(name);
        let lock_path = parent.join(format!(".{}.replay-lock", name.to_string_lossy()));
        if let Ok(metadata) = fs::symlink_metadata(&lock_path)
            && (!metadata.file_type().is_file() || metadata.len() != 0)
        {
            return Err(ReconstructionError::Invalid);
        }
        let mut options = OpenOptions::new();
        options.create(true).truncate(false).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let lease = options
            .open(&lock_path)
            .map_err(|_| ReconstructionError::Storage)?;
        lease
            .try_lock()
            .map_err(|_| ReconstructionError::WriterUnavailable)?;
        let bytes = read_optional(&path)?;
        let checkpoint = bytes
            .as_deref()
            .map(|b| ReconstructionCheckpoint::decode(b, software))
            .transpose()?;
        let file = Arc::new(Self {
            path,
            software,
            _lease: lease,
            state: Mutex::new(WriterState {
                previous: bytes.as_deref().map(digest),
                busy: false,
                blocked: false,
            }),
            checkpoint_serial: Arc::new(tokio::sync::Mutex::new(())),
        });
        Ok((file, checkpoint))
    }
    #[must_use]
    pub const fn software(&self) -> ContentHash {
        self.software
    }

    /// Refuse replacing any immutable descriptor or referenced input.
    pub fn exclude_inputs<'a>(
        &self,
        inputs: impl IntoIterator<Item = &'a Path>,
    ) -> Result<(), ReconstructionError> {
        Self::exclude_input_paths(&self.path, inputs)
    }

    /// Check configured private inputs before creating the writer's lock file.
    pub fn exclude_input_paths<'a>(
        path: &Path,
        inputs: impl IntoIterator<Item = &'a Path>,
    ) -> Result<(), ReconstructionError> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let target = match fs::canonicalize(path) {
            Ok(actual) => actual,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => fs::canonicalize(parent)
                .map_err(|_| ReconstructionError::Storage)?
                .join(path.file_name().ok_or(ReconstructionError::Invalid)?),
            Err(_) => return Err(ReconstructionError::Storage),
        };
        let lock_name = target.file_name().ok_or(ReconstructionError::Invalid)?;
        let lock_path =
            target.with_file_name(format!(".{}.replay-lock", lock_name.to_string_lossy()));
        let lock_path = if lock_path.exists() {
            fs::canonicalize(&lock_path).map_err(|_| ReconstructionError::Storage)?
        } else {
            lock_path
        };
        for path in inputs {
            let actual = match fs::canonicalize(path) {
                Ok(path) => path,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    let parent = path
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .unwrap_or(Path::new("."));
                    fs::canonicalize(parent)
                        .map_err(|_| ReconstructionError::Storage)?
                        .join(path.file_name().ok_or(ReconstructionError::Invalid)?)
                }
                Err(_) => return Err(ReconstructionError::Storage),
            };
            if actual == target || actual == lock_path {
                return Err(ReconstructionError::Invalid);
            }
        }
        Ok(())
    }

    /// Start at most one blocking operation; waiters never hold a mutex across
    /// disk I/O. The session owns a bounded wait in the explicitly separate
    /// historical development mode, which excludes host-clock authority owners.
    pub fn start(
        self: &Arc<Self>,
        checkpoint: &ReconstructionCheckpoint,
    ) -> Result<tokio::task::JoinHandle<Result<(), ReconstructionError>>, ReconstructionError> {
        let bytes = serde_json::to_vec(checkpoint).map_err(|_| ReconstructionError::Invalid)?;
        ReconstructionCheckpoint::decode(&bytes, self.software)?;
        let hash = digest(&bytes);
        let previous = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| ReconstructionError::WriterUnavailable)?;
            if state.busy || state.blocked {
                return Err(ReconstructionError::WriterUnavailable);
            }
            state.busy = true;
            state.previous
        };
        let writer = Arc::clone(self);
        Ok(tokio::task::spawn_blocking(move || {
            let result = writer.replace(&bytes, previous);
            let mut state = writer
                .state
                .lock()
                .map_err(|_| ReconstructionError::WriterUnavailable)?;
            state.busy = false;
            if result.is_ok() {
                state.previous = Some(hash);
            } else {
                state.blocked = true;
            }
            result
        }))
    }
    pub fn latch(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.blocked = true;
        }
    }
    pub(crate) async fn serial_checkpoint(&self) -> tokio::sync::OwnedMutexGuard<()> {
        self.checkpoint_serial.clone().lock_owned().await
    }
    #[cfg(test)]
    pub(crate) fn writing(&self) -> bool {
        self.state.lock().unwrap().busy
    }
    fn replace(
        &self,
        bytes: &[u8],
        previous: Option<ContentHash>,
    ) -> Result<(), ReconstructionError> {
        if read_optional(&self.path)?.as_deref().map(digest) != previous {
            return Err(ReconstructionError::Storage);
        }
        if previous == Some(digest(bytes)) {
            return Ok(());
        }
        let parent = self.path.parent().ok_or(ReconstructionError::Invalid)?;
        let mut staged =
            tempfile::NamedTempFile::new_in(parent).map_err(|_| ReconstructionError::Storage)?;
        staged
            .write_all(bytes)
            .and_then(|()| staged.as_file().sync_all())
            .map_err(|_| ReconstructionError::Storage)?;
        if previous.is_none() {
            staged
                .persist_noclobber(&self.path)
                .map_err(|_| ReconstructionError::Storage)?;
        } else {
            staged
                .persist(&self.path)
                .map_err(|_| ReconstructionError::Storage)?;
        }
        Ok(())
    }
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>, ReconstructionError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(value) => value,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(ReconstructionError::Storage),
    };
    if !metadata.file_type().is_file() || metadata.len() > MAX_BYTES {
        return Err(ReconstructionError::Invalid);
    }
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(|_| ReconstructionError::Storage)?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ReconstructionError::Storage)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(ReconstructionError::Invalid);
    }
    Ok(Some(bytes))
}
fn digest(bytes: &[u8]) -> ContentHash {
    ContentHash::from_bytes(Sha256::digest(bytes).into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn bounded_single_writer_preserves_existing_files_and_refuses_changed_owned_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("private-replay.json");
        let software = ContentHash::from_bytes([1; 32]);
        let record = ReconstructionCheckpoint {
            schema_version: SCHEMA.to_owned(),
            software_sha256: software,
            replay: None,
            qualification: QUALIFICATION.to_owned(),
        };
        let reserved = directory.path().join(".private-replay.json.replay-lock");
        assert!(ReconstructionFile::exclude_input_paths(&path, [reserved.as_path()]).is_err());
        assert!(
            !reserved.exists(),
            "path preflight must not create a private input"
        );
        let (writer, empty) = ReconstructionFile::open(&path, software).unwrap();
        assert!(empty.is_none());
        assert!(ReconstructionFile::open(&path, software).is_err());
        writer.start(&record).unwrap().await.unwrap().unwrap();
        let original = fs::read(&path).unwrap();
        #[cfg(windows)]
        {
            let alias = path.with_file_name("PRIVATE-REPLAY.JSON");
            assert!(
                ReconstructionFile::exclude_input_paths(&alias, [path.as_path()]).is_err(),
                "an existing Windows case alias must not become a mutable input"
            );
        }
        assert!(
            ReconstructionCheckpoint::decode(&original, ContentHash::from_bytes([2; 32])).is_err()
        );
        assert!(writer.exclude_inputs([path.as_path()]).is_err());
        writer.start(&record).unwrap().await.unwrap().unwrap();
        assert_eq!(fs::read(&path).unwrap(), original);
        fs::write(&path, b"externally replaced private file").unwrap();
        assert!(writer.start(&record).unwrap().await.unwrap().is_err());
        assert_eq!(
            fs::read(&path).unwrap(),
            b"externally replaced private file"
        );
        assert!(
            writer.start(&record).is_err(),
            "failed writer stays latched"
        );
        drop(writer);
        assert!(ReconstructionFile::open(&path, software).is_err());
    }

    #[test]
    fn timed_out_worker_keeps_the_exclusive_lease_until_it_finishes() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("private-replay.json");
        let software = ContentHash::from_bytes([1; 32]);
        runtime.block_on(async {
            let (entered_tx, entered_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            let occupying = tokio::task::spawn_blocking(move || {
                entered_tx.send(()).unwrap();
                release_rx
                    .recv_timeout(std::time::Duration::from_secs(10))
                    .unwrap();
            });
            entered_rx
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap();
            let (writer, _) = ReconstructionFile::open(&path, software).unwrap();
            let weak = Arc::downgrade(&writer);
            let record = ReconstructionCheckpoint {
                schema_version: SCHEMA.to_owned(),
                software_sha256: software,
                replay: None,
                qualification: QUALIFICATION.to_owned(),
            };
            let job = writer.start(&record).unwrap();
            assert!(writer.start(&record).is_err());
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(5), job)
                    .await
                    .is_err()
            );
            writer.latch();
            assert!(writer.start(&record).is_err());
            drop(writer);
            assert!(ReconstructionFile::open(&path, software).is_err());
            release_tx.send(()).unwrap();
            occupying.await.unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(2), async {
                while weak.upgrade().is_some() {
                    tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                }
            })
            .await
            .unwrap();
            let (_, recovered) = ReconstructionFile::open(&path, software).unwrap();
            assert!(
                recovered.is_some(),
                "late completion requires restart read-back"
            );
        });
    }
}
