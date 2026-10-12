//! Immutable lifecycle batches and checkpoints, separate from raw capture.
//!
//! One commit contains both the entire emitted batch and the resulting owner
//! checkpoint. Startup verifies the hash chain and deterministically replays
//! commands before adopting state. A failed write makes the writer unusable
//! until reopen: promotion may have succeeded before its acknowledgement failed.
//! Use the bounded worker off the scientific forwarding path. File flushing
//! follows ImmutableObjectWriter; Windows directory/power-loss qualification
//! remains outside this component's process-recovery evidence.

use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    thread,
};

use eew_capture::ImmutableObjectWriter;
use eew_domain::{ContentHash, EvidenceClass};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::sync::{mpsc, oneshot};

use crate::{
    Clock, ClockError, ClockReading, EventLifecycleCommand, EventLifecycleError,
    EventLifecycleLimits, EventLifecycleOwner, EventLifecycleRecord,
};

mod continuation;
#[cfg(test)]
mod tests;
pub use continuation::EventLifecycleContinuationPlan;

pub const EVENT_LIFECYCLE_LEDGER_SCHEMA: &str = "eew.event-lifecycle.commit/1";
pub const EVENT_LIFECYCLE_CONTINUATION_SCHEMA: &str = "eew.event-lifecycle.commit/2";
pub const MAX_EVENT_LIFECYCLE_JOURNALS: u8 = 8;
pub const MAX_EVENT_LIFECYCLE_COMMIT_BYTES: usize = 16 * 1024 * 1024;
const LOCK_NAME: &str = ".eew-event-lifecycle.lock";
const MAX_UNCOMMITTED_TEMPORARIES: usize = 16;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EventLifecycleLedgerLimits {
    max_commits: usize,
    max_bytes: u64,
}

impl EventLifecycleLedgerLimits {
    pub fn new(max_commits: usize, max_bytes: u64) -> Result<Self, EventLifecycleLedgerError> {
        if !(1..=4096).contains(&max_commits) || !(4096..=1_073_741_824).contains(&max_bytes) {
            return Err(EventLifecycleLedgerError::InvalidData("storage limits"));
        }
        Ok(Self {
            max_commits,
            max_bytes,
        })
    }
}

/// Content identities supplied by the caller, not inferred source provenance.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EventLifecycleProducer {
    pub software_sha256: ContentHash,
    pub configuration_sha256: ContentHash,
}

#[derive(Clone, Copy, Debug)]
pub struct EventLifecycleLedgerConfig {
    pub authority_sha256: ContentHash,
    pub evidence_class: EvidenceClass,
    pub producer: EventLifecycleProducer,
    pub lifecycle_limits: EventLifecycleLimits,
    pub storage_limits: EventLifecycleLedgerLimits,
}

/// An externally retainable integrity/rollback anchor. Hashes are not signatures.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EventLifecycleLedgerHead {
    pub sequence: u64,
    pub commit_sha256: ContentHash,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EventLifecycleCommitReceipt {
    pub head: EventLifecycleLedgerHead,
    pub checkpoint_sha256: ContentHash,
    pub revisions: Vec<EventLifecycleRecord>,
    pub flush_boundary: EventLifecycleLedgerFlushBoundary,
    checkpoint: EventLifecycleOwner,
}

impl EventLifecycleCommitReceipt {
    /// Exact committed state. Worker consumers receive this only after their
    /// configured acknowledgement barrier succeeds.
    #[must_use]
    pub const fn checkpoint(&self) -> &EventLifecycleOwner {
        &self.checkpoint
    }
}

/// Completed flush calls, not physical power-loss or deployment qualification.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EventLifecycleLedgerFlushBoundary {
    FileAndDirectoryFlushed,
    FileFlushedDirectoryUnqualified,
}

#[derive(Debug, Error)]
pub enum EventLifecycleLedgerError {
    #[error("invalid lifecycle ledger: {0}")]
    InvalidData(&'static str),
    #[error("lifecycle ledger integrity or trusted anchor mismatch")]
    Integrity,
    #[error("lifecycle ledger storage capacity exceeded")]
    Capacity,
    #[error("lifecycle journal is closed for continuation")]
    Sealed,
    #[error("continued lifecycle journal requires its verified predecessor")]
    PredecessorRequired,
    #[error("lifecycle ledger already has a writer, or file locking is unavailable")]
    Locked,
    #[error("lifecycle ledger write outcome requires verified reopen")]
    NeedsRecovery,
    #[error("lifecycle ledger queue is full (capacity {capacity})")]
    QueueFull { capacity: usize },
    #[error("lifecycle ledger worker is closed")]
    Closed,
    #[error("lifecycle ledger I/O during {operation}: {source}")]
    Io {
        operation: &'static str,
        #[source]
        source: std::io::Error,
    },
    #[error(transparent)]
    Lifecycle(#[from] EventLifecycleError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Capture(#[from] eew_capture::CaptureError),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Operation {
    Continuation {
        predecessor_head: EventLifecycleLedgerHead,
        predecessor_checkpoint_sha256: ContentHash,
    },
    Genesis {
        clock_epoch_sha256: ContentHash,
    },
    Command {
        command: EventLifecycleCommand,
        at: ClockReading,
    },
    Recovery {
        clock_epoch_sha256: ContentHash,
        at: ClockReading,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Commit {
    schema_version: String,
    sequence: u64,
    previous_commit_sha256: Option<ContentHash>,
    authority_sha256: ContentHash,
    evidence_class: EvidenceClass,
    lifecycle_limits_sha256: ContentHash,
    producer: EventLifecycleProducer,
    operation: Operation,
    revisions: Vec<EventLifecycleRecord>,
    checkpoint: String,
}

#[derive(Clone, Copy)]
struct RecordedClock(ClockReading);
impl Clock for RecordedClock {
    fn now(&self) -> Result<ClockReading, ClockError> {
        Ok(self.0)
    }
}

fn hash(bytes: &[u8]) -> ContentHash {
    ContentHash::from_bytes(Sha256::digest(bytes).into())
}
fn io(operation: &'static str, source: std::io::Error) -> EventLifecycleLedgerError {
    EventLifecycleLedgerError::Io { operation, source }
}
fn name(sequence: u64) -> String {
    format!("commit-{sequence:020}.json")
}

trait CommitWriter: Send {
    fn persist(
        &mut self,
        root: &Path,
        name: &str,
        bytes: &[u8],
    ) -> Result<(), EventLifecycleLedgerError>;
}
struct FileCommitWriter;
impl CommitWriter for FileCommitWriter {
    fn persist(
        &mut self,
        root: &Path,
        name: &str,
        bytes: &[u8],
    ) -> Result<(), EventLifecycleLedgerError> {
        let mut writer = ImmutableObjectWriter::create(root, name)?;
        writer.write(bytes)?;
        writer.promote()?;
        Ok(())
    }
}

struct Inventory {
    commits: Vec<String>,
    total_bytes: u64,
    temporaries: usize,
}

/// Blocking storage owner. Creation/open/commit belong on a storage thread.
/// No Drop implementation waits for persistence or deletes retained evidence.
pub struct EventLifecycleLedger {
    root: PathBuf,
    _lock: File,
    config: EventLifecycleLedgerConfig,
    owner: EventLifecycleOwner,
    head: Option<EventLifecycleLedgerHead>,
    needs_recovery: bool,
    uncommitted_temporaries: usize,
    writer: Box<dyn CommitWriter>,
    schema: &'static str,
}

/// Verified recorded state, without evaluating a new clock or writing recovery.
/// Holds the existing writer lock until dropped. Recorded leases are not a
/// statement about their present validity; a verified tail may be unacknowledged.
pub struct EventLifecycleLedgerSnapshot {
    root: PathBuf,
    config: EventLifecycleLedgerConfig,
    _lock: File,
    owner: EventLifecycleOwner,
    head: EventLifecycleLedgerHead,
    heads: Vec<EventLifecycleLedgerHead>,
    stored_bytes: u64,
    uncommitted_temporaries: usize,
    schema: &'static str,
    continuation: continuation::SealState,
    generation: u8,
}

pub(crate) struct RetainedEventRevisionBatch {
    pub head: EventLifecycleLedgerHead,
    pub producer: EventLifecycleProducer,
    pub revisions: Vec<EventLifecycleRecord>,
}

impl EventLifecycleLedgerSnapshot {
    /// Reread batches against the already replay-verified raw commit identities.
    /// Only a single bounded commit/batch is materialized at each iterator step.
    pub(crate) fn retained_revision_batches(
        &self,
    ) -> impl Iterator<Item = Result<RetainedEventRevisionBatch, EventLifecycleLedgerError>> + '_
    {
        self.heads.iter().map(|head| {
            let bytes = read_commit(&self.root.join(name(head.sequence)))?;
            if hash(&bytes) != head.commit_sha256 {
                return Err(EventLifecycleLedgerError::Integrity);
            }
            let commit: Commit = serde_json::from_slice(&bytes)?;
            Ok(RetainedEventRevisionBatch {
                head: *head,
                producer: commit.producer,
                revisions: commit.revisions,
            })
        })
    }

    /// Producer content identities remain explicitly caller supplied.
    #[must_use]
    pub fn with_producer(mut self, producer: EventLifecycleProducer) -> Self {
        self.config.producer = producer;
        self
    }
    #[must_use]
    pub const fn generation(&self) -> u8 {
        self.generation
    }
    #[must_use]
    pub const fn closed_for_continuation(&self) -> bool {
        self.continuation.closed
    }

    #[must_use]
    pub fn successor_head(&self) -> Option<EventLifecycleLedgerHead> {
        self.continuation
            .seal
            .as_ref()
            .map(|seal| seal.successor_head)
    }

    #[must_use]
    pub fn successor_registration_sha256(&self) -> Option<ContentHash> {
        self.continuation
            .seal
            .as_ref()
            .map(|seal| seal.successor_registration_sha256)
    }
    /// Whether an exact retained commit head belongs to the verified history.
    #[must_use]
    pub fn contains_head(&self, head: EventLifecycleLedgerHead) -> bool {
        head.sequence
            .checked_sub(1)
            .and_then(|index| usize::try_from(index).ok())
            .and_then(|index| self.heads.get(index))
            == Some(&head)
    }

    #[must_use]
    pub fn owner(&self) -> &EventLifecycleOwner {
        &self.owner
    }

    #[must_use]
    pub const fn head(&self) -> EventLifecycleLedgerHead {
        self.head
    }

    #[must_use]
    pub const fn stored_bytes(&self) -> u64 {
        self.stored_bytes
    }

    #[must_use]
    pub const fn uncommitted_temporaries(&self) -> usize {
        self.uncommitted_temporaries
    }

    /// Explicitly convert the locked snapshot to a writer, durably applying the
    /// existing clock-recovery rules before returning usable state. The root and
    /// configuration are those verified by read_snapshot; the lock is continuous.
    pub fn into_writer(
        self,
        clock_epoch_sha256: ContentHash,
        clock: &dyn Clock,
    ) -> Result<
        (EventLifecycleLedger, Option<EventLifecycleCommitReceipt>),
        EventLifecycleLedgerError,
    > {
        let actual = continuation::read_seal(&self.root)?;
        actual.validate(self.head, hash(&self.owner.checkpoint_bytes()?))?;
        if actual.closed {
            return Err(EventLifecycleLedgerError::Sealed);
        }
        let Self {
            root,
            config,
            _lock: lock,
            owner,
            head,
            uncommitted_temporaries,
            schema,
            ..
        } = self;
        let at = clock.now().map_err(EventLifecycleError::from)?;
        let before = owner.checkpoint_bytes()?;
        let (recovered, revisions) = EventLifecycleOwner::restore_checkpoint(
            &before,
            config.lifecycle_limits,
            clock_epoch_sha256,
            &RecordedClock(at),
        )?;
        let mut ledger = EventLifecycleLedger {
            root,
            _lock: lock,
            config,
            owner,
            head: Some(head),
            needs_recovery: false,
            uncommitted_temporaries,
            writer: Box::new(FileCommitWriter),
            schema,
        };
        let receipt = if before == recovered.checkpoint_bytes()? {
            None
        } else {
            Some(ledger.persist(
                Operation::Recovery {
                    clock_epoch_sha256,
                    at,
                },
                recovered,
                revisions,
            )?)
        };
        Ok((ledger, receipt))
    }
}

impl EventLifecycleLedger {
    /// Deterministic anchor for registration before any filesystem mutation.
    pub fn expected_genesis_head(
        config: EventLifecycleLedgerConfig,
        epoch: ContentHash,
    ) -> Result<EventLifecycleLedgerHead, EventLifecycleLedgerError> {
        let owner = EventLifecycleOwner::new(
            config.authority_sha256,
            epoch,
            config.evidence_class,
            config.lifecycle_limits,
        );
        let commit = Commit {
            schema_version: EVENT_LIFECYCLE_LEDGER_SCHEMA.to_owned(),
            sequence: 1,
            previous_commit_sha256: None,
            authority_sha256: config.authority_sha256,
            evidence_class: config.evidence_class,
            lifecycle_limits_sha256: hash(&serde_json::to_vec(&config.lifecycle_limits)?),
            producer: config.producer,
            operation: Operation::Genesis {
                clock_epoch_sha256: epoch,
            },
            revisions: Vec::new(),
            checkpoint: String::from_utf8(owner.checkpoint_bytes()?)
                .map_err(|_| EventLifecycleLedgerError::InvalidData("checkpoint UTF-8"))?,
        };
        Ok(EventLifecycleLedgerHead {
            sequence: 1,
            commit_sha256: hash(&serde_json::to_vec(&commit)?),
        })
    }

    /// Complete an interrupted, externally registered genesis. Only the exact
    /// registered genesis is allowed; existing commits are never replaced.
    pub fn finish_registered_creation(
        root: impl Into<PathBuf>,
        config: EventLifecycleLedgerConfig,
        epoch: ContentHash,
        anchor: EventLifecycleLedgerHead,
    ) -> Result<Self, EventLifecycleLedgerError> {
        if anchor != Self::expected_genesis_head(config, epoch)? {
            return Err(EventLifecycleLedgerError::Integrity);
        }
        let root = root.into();
        if !root.exists() {
            return Self::create(root, config, epoch);
        }
        let root = resolve_directory(&root)?;
        let lock_path = root.join(LOCK_NAME);
        let lock = if lock_path.exists() {
            check_regular_file(&lock_path)?;
            OpenOptions::new().read(true).write(true).open(&lock_path)
        } else {
            OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&lock_path)
        }
        .map_err(|source| io("open registered genesis lock", source))?;
        lock.try_lock()
            .map_err(|_| EventLifecycleLedgerError::Locked)?;
        let inventory = inventory(&root, config.storage_limits)?;
        if !inventory.commits.is_empty() {
            return Err(EventLifecycleLedgerError::Integrity);
        }
        let owner = EventLifecycleOwner::new(
            config.authority_sha256,
            epoch,
            config.evidence_class,
            config.lifecycle_limits,
        );
        let mut ledger = Self {
            root,
            _lock: lock,
            config,
            owner: owner.clone(),
            head: None,
            needs_recovery: false,
            uncommitted_temporaries: inventory.temporaries,
            writer: Box::new(FileCommitWriter),
            schema: EVENT_LIFECYCLE_LEDGER_SCHEMA,
        };
        let receipt = ledger.persist(
            Operation::Genesis {
                clock_epoch_sha256: epoch,
            },
            owner,
            Vec::new(),
        )?;
        if receipt.head != anchor {
            return Err(EventLifecycleLedgerError::Integrity);
        }
        Ok(ledger)
    }
    /// Creates a dedicated, previously absent directory. Never reinitializes it.
    pub fn create(
        root: impl Into<PathBuf>,
        config: EventLifecycleLedgerConfig,
        clock_epoch_sha256: ContentHash,
    ) -> Result<Self, EventLifecycleLedgerError> {
        let root = root.into();
        fs::create_dir(&root).map_err(|source| io("create ledger directory", source))?;
        let root = resolve_directory(&root)?;
        let mut lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(root.join(LOCK_NAME))
            .map_err(|source| io("create ledger lock", source))?;
        lock.try_lock()
            .map_err(|_| EventLifecycleLedgerError::Locked)?;
        lock.flush()
            .and_then(|()| lock.sync_all())
            .map_err(|source| io("sync ledger lock", source))?;
        let owner = EventLifecycleOwner::new(
            config.authority_sha256,
            clock_epoch_sha256,
            config.evidence_class,
            config.lifecycle_limits,
        );
        let mut ledger = Self {
            root,
            _lock: lock,
            config,
            owner: owner.clone(),
            head: None,
            needs_recovery: false,
            uncommitted_temporaries: 0,
            writer: Box::new(FileCommitWriter),
            schema: EVENT_LIFECYCLE_LEDGER_SCHEMA,
        };
        ledger.persist(Operation::Genesis { clock_epoch_sha256 }, owner, Vec::new())?;
        Ok(ledger)
    }

    /// Replay every retained commit against an acknowledged head retained outside
    /// this directory. This also works at capacity: it does not read a new clock,
    /// create files, acknowledge a tail, expire leases or apply recovery.
    /// An acknowledged ancestor is accepted; the returned head identifies the
    /// complete verified tail. The snapshot keeps writers excluded until dropped.
    pub fn read_snapshot(
        root: impl Into<PathBuf>,
        config: EventLifecycleLedgerConfig,
        anchor: EventLifecycleLedgerHead,
    ) -> Result<EventLifecycleLedgerSnapshot, EventLifecycleLedgerError> {
        Self::read_snapshot_scoped(root, config, anchor, None)
    }

    pub fn read_continued_snapshot(
        root: impl Into<PathBuf>,
        config: EventLifecycleLedgerConfig,
        anchor: EventLifecycleLedgerHead,
        predecessor: &EventLifecycleLedgerSnapshot,
        registration_sha256: ContentHash,
    ) -> Result<EventLifecycleLedgerSnapshot, EventLifecycleLedgerError> {
        Self::read_snapshot_scoped(
            root,
            config,
            anchor,
            Some((predecessor, registration_sha256)),
        )
    }

    fn read_snapshot_scoped(
        root: impl Into<PathBuf>,
        config: EventLifecycleLedgerConfig,
        anchor: EventLifecycleLedgerHead,
        predecessor: Option<(&EventLifecycleLedgerSnapshot, ContentHash)>,
    ) -> Result<EventLifecycleLedgerSnapshot, EventLifecycleLedgerError> {
        let root = root.into();
        let root = resolve_directory(&root)?;
        check_regular_file(&root.join(LOCK_NAME))?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .open(root.join(LOCK_NAME))
            .map_err(|source| io("open ledger lock", source))?;
        lock.try_lock()
            .map_err(|_| EventLifecycleLedgerError::Locked)?;
        let inventory = inventory(&root, config.storage_limits)?;
        if inventory.commits.is_empty() {
            return Err(EventLifecycleLedgerError::InvalidData("missing genesis"));
        }
        let mut owner: Option<EventLifecycleOwner> = None;
        let mut head: Option<EventLifecycleLedgerHead> = None;
        let mut heads = Vec::with_capacity(inventory.commits.len());
        let mut anchor_seen = false;
        let mut schema = EVENT_LIFECYCLE_LEDGER_SCHEMA;
        let mut generation = 0;
        let limits_sha256 = hash(&serde_json::to_vec(&config.lifecycle_limits)?);
        for (index, file_name) in inventory.commits.iter().enumerate() {
            let sequence =
                u64::try_from(index + 1).map_err(|_| EventLifecycleLedgerError::Capacity)?;
            if *file_name != name(sequence) {
                return Err(EventLifecycleLedgerError::Integrity);
            }
            let bytes = read_commit(&root.join(file_name))?;
            let commit: Commit = serde_json::from_slice(&bytes)?;
            if sequence == 1 {
                schema = match (&commit.operation, commit.schema_version.as_str()) {
                    (Operation::Genesis { .. }, EVENT_LIFECYCLE_LEDGER_SCHEMA) => {
                        EVENT_LIFECYCLE_LEDGER_SCHEMA
                    }
                    (Operation::Continuation { .. }, EVENT_LIFECYCLE_CONTINUATION_SCHEMA) => {
                        EVENT_LIFECYCLE_CONTINUATION_SCHEMA
                    }
                    _ => return Err(EventLifecycleLedgerError::Integrity),
                };
            }
            if serde_json::to_vec(&commit)? != bytes
                || commit.schema_version != schema
                || commit.sequence != sequence
                || commit.previous_commit_sha256 != head.map(|head| head.commit_sha256)
                || commit.authority_sha256 != config.authority_sha256
                || commit.evidence_class != config.evidence_class
                || commit.lifecycle_limits_sha256 != limits_sha256
            {
                return Err(EventLifecycleLedgerError::Integrity);
            }
            let (next, revisions) = match &commit.operation {
                Operation::Continuation {
                    predecessor_head,
                    predecessor_checkpoint_sha256,
                } if sequence == 1 => {
                    let (parent, binding) =
                        predecessor.ok_or(EventLifecycleLedgerError::PredecessorRequired)?;
                    generation = parent
                        .generation
                        .checked_add(1)
                        .filter(|value| *value < MAX_EVENT_LIFECYCLE_JOURNALS)
                        .ok_or(EventLifecycleLedgerError::Capacity)?;
                    continuation::validate_successor(
                        parent,
                        config,
                        *predecessor_head,
                        *predecessor_checkpoint_sha256,
                        EventLifecycleLedgerHead {
                            sequence,
                            commit_sha256: hash(&bytes),
                        },
                        binding,
                    )?;
                    (parent.owner.clone(), Vec::new())
                }
                Operation::Genesis { clock_epoch_sha256 }
                    if sequence == 1 && predecessor.is_none() =>
                {
                    (
                        EventLifecycleOwner::new(
                            config.authority_sha256,
                            *clock_epoch_sha256,
                            config.evidence_class,
                            config.lifecycle_limits,
                        ),
                        Vec::new(),
                    )
                }
                Operation::Command { command, at } => {
                    let mut next = owner.take().ok_or(EventLifecycleLedgerError::InvalidData(
                        "command before genesis",
                    ))?;
                    let revisions = next.apply(command.clone(), &RecordedClock(*at))?;
                    (next, revisions)
                }
                Operation::Recovery {
                    clock_epoch_sha256,
                    at,
                } => {
                    let prior = owner
                        .as_ref()
                        .ok_or(EventLifecycleLedgerError::InvalidData(
                            "recovery before genesis",
                        ))?;
                    EventLifecycleOwner::restore_checkpoint(
                        &prior.checkpoint_bytes()?,
                        config.lifecycle_limits,
                        *clock_epoch_sha256,
                        &RecordedClock(*at),
                    )?
                }
                _ => return Err(EventLifecycleLedgerError::InvalidData("repeated genesis")),
            };
            if revisions != commit.revisions
                || next.checkpoint_bytes()? != commit.checkpoint.as_bytes()
            {
                return Err(EventLifecycleLedgerError::Integrity);
            }
            let current = EventLifecycleLedgerHead {
                sequence,
                commit_sha256: hash(&bytes),
            };
            heads.push(current);
            if anchor.sequence == sequence {
                if anchor != current {
                    return Err(EventLifecycleLedgerError::Integrity);
                }
                anchor_seen = true;
            }
            owner = Some(next);
            head = Some(current);
        }
        if !anchor_seen {
            return Err(EventLifecycleLedgerError::Integrity);
        }
        let owner = owner.ok_or(EventLifecycleLedgerError::InvalidData("missing owner"))?;
        let head = head.ok_or(EventLifecycleLedgerError::InvalidData("missing head"))?;
        let continuation = continuation::read_seal(&root)?;
        continuation.validate(head, hash(&owner.checkpoint_bytes()?))?;
        Ok(EventLifecycleLedgerSnapshot {
            root,
            config,
            _lock: lock,
            owner,
            head,
            heads,
            stored_bytes: inventory
                .total_bytes
                .checked_add(continuation.stored_bytes)
                .ok_or(EventLifecycleLedgerError::Capacity)?,
            uncommitted_temporaries: inventory.temporaries,
            schema,
            continuation,
            generation,
        })
    }

    /// Verifies every retained commit, then durably records clock recovery before
    /// returning usable state. Supply the last acknowledged head retained outside
    /// this directory. It may be an acknowledged ancestor of the current tail;
    /// a valid later commit can recover an acknowledgement lost after promotion.
    pub fn open(
        root: impl Into<PathBuf>,
        config: EventLifecycleLedgerConfig,
        anchor: EventLifecycleLedgerHead,
        clock_epoch_sha256: ContentHash,
        clock: &dyn Clock,
    ) -> Result<(Self, Option<EventLifecycleCommitReceipt>), EventLifecycleLedgerError> {
        Self::read_snapshot(root, config, anchor)?.into_writer(clock_epoch_sha256, clock)
    }

    #[must_use]
    pub fn owner(&self) -> &EventLifecycleOwner {
        &self.owner
    }
    #[must_use]
    pub fn head(&self) -> Option<EventLifecycleLedgerHead> {
        self.head
    }
    #[must_use]
    pub const fn flush_boundary(&self) -> EventLifecycleLedgerFlushBoundary {
        if cfg!(unix) {
            EventLifecycleLedgerFlushBoundary::FileAndDirectoryFlushed
        } else {
            EventLifecycleLedgerFlushBoundary::FileFlushedDirectoryUnqualified
        }
    }
    /// Uncommitted temporary files are retained and counted, never replayed.
    #[must_use]
    pub fn uncommitted_temporaries(&self) -> usize {
        self.uncommitted_temporaries
    }

    pub fn apply(
        &mut self,
        command: EventLifecycleCommand,
        clock: &dyn Clock,
    ) -> Result<EventLifecycleCommitReceipt, EventLifecycleLedgerError> {
        if self.needs_recovery {
            return Err(EventLifecycleLedgerError::NeedsRecovery);
        }
        self.config
            .lifecycle_limits
            .check_command_bounds(&command)?;
        let at = clock.now().map_err(EventLifecycleError::from)?;
        let mut next = self.owner.clone();
        let revisions = next.apply(command.clone(), &RecordedClock(at))?;
        self.persist(Operation::Command { command, at }, next, revisions)
    }

    fn persist(
        &mut self,
        operation: Operation,
        next: EventLifecycleOwner,
        revisions: Vec<EventLifecycleRecord>,
    ) -> Result<EventLifecycleCommitReceipt, EventLifecycleLedgerError> {
        if self.needs_recovery {
            return Err(EventLifecycleLedgerError::NeedsRecovery);
        }
        if continuation::read_seal(&self.root)?.closed {
            return Err(EventLifecycleLedgerError::Sealed);
        }
        let sequence = self
            .head
            .map_or(Some(1), |head| head.sequence.checked_add(1))
            .ok_or(EventLifecycleLedgerError::Capacity)?;
        let checkpoint = next.checkpoint_bytes()?;
        let commit = Commit {
            schema_version: self.schema.to_owned(),
            sequence,
            previous_commit_sha256: self.head.map(|head| head.commit_sha256),
            authority_sha256: self.config.authority_sha256,
            evidence_class: self.config.evidence_class,
            lifecycle_limits_sha256: hash(&serde_json::to_vec(&self.config.lifecycle_limits)?),
            producer: self.config.producer,
            operation,
            revisions: revisions.clone(),
            checkpoint: String::from_utf8(checkpoint.clone())
                .map_err(|_| EventLifecycleLedgerError::InvalidData("checkpoint UTF-8"))?,
        };
        let bytes = serde_json::to_vec(&commit)?;
        let inventory = inventory(&self.root, self.config.storage_limits)?;
        if inventory.commits.len() as u64 != sequence - 1 {
            return Err(EventLifecycleLedgerError::Integrity);
        }
        if let Some(head) = self.head
            && hash(&read_commit(&self.root.join(name(head.sequence)))?) != head.commit_sha256
        {
            return Err(EventLifecycleLedgerError::Integrity);
        }
        // Reserve temporary + finalized logical bytes through promotion.
        let reserved = u64::try_from(bytes.len())
            .ok()
            .and_then(|size| size.checked_mul(2))
            .and_then(|size| size.checked_add(inventory.total_bytes));
        if bytes.len() > MAX_EVENT_LIFECYCLE_COMMIT_BYTES
            || inventory.commits.len() >= self.config.storage_limits.max_commits
            || reserved.is_none_or(|bytes| bytes > self.config.storage_limits.max_bytes)
        {
            return Err(EventLifecycleLedgerError::Capacity);
        }
        if let Err(error) = self.writer.persist(&self.root, &name(sequence), &bytes) {
            self.needs_recovery = true;
            return Err(error);
        }
        let head = EventLifecycleLedgerHead {
            sequence,
            commit_sha256: hash(&bytes),
        };
        self.owner = next;
        self.head = Some(head);
        self.uncommitted_temporaries = inventory.temporaries;
        Ok(EventLifecycleCommitReceipt {
            head,
            checkpoint_sha256: hash(&checkpoint),
            revisions,
            flush_boundary: self.flush_boundary(),
            checkpoint: self.owner.clone(),
        })
    }

    /// Runs this owner on a dedicated blocking storage thread. Submission never
    /// waits for disk or queue space. Accepted work survives dropped receivers.
    pub fn into_worker(
        self,
        capacity: usize,
    ) -> Result<EventLifecycleLedgerWorker, EventLifecycleLedgerError> {
        self.into_worker_with_acknowledger(capacity, |_| Ok(()))
    }

    /// The storage-thread acknowledgement barrier must succeed before a receipt
    /// becomes visible. Failure requires reopen, just like an uncertain write.
    pub fn into_worker_with_acknowledger<F>(
        self,
        capacity: usize,
        mut acknowledge: F,
    ) -> Result<EventLifecycleLedgerWorker, EventLifecycleLedgerError>
    where
        F: FnMut(&EventLifecycleCommitReceipt) -> Result<(), EventLifecycleLedgerError>
            + Send
            + 'static,
    {
        if !(1..=64).contains(&capacity) {
            return Err(EventLifecycleLedgerError::InvalidData("queue capacity"));
        }
        let limits = self.config.lifecycle_limits;
        let (sender, mut receiver) = mpsc::channel::<Request>(capacity);
        let (finished, completion) = oneshot::channel();
        thread::Builder::new()
            .name("eew-event-ledger".to_owned())
            .spawn(move || {
                let mut ledger = self;
                while let Some(request) = receiver.blocking_recv() {
                    let result = match ledger.apply(request.command, &RecordedClock(request.at)) {
                        Ok(receipt) => match acknowledge(&receipt) {
                            Ok(()) => Ok(receipt),
                            Err(error) => {
                                ledger.needs_recovery = true;
                                Err(error)
                            }
                        },
                        Err(error) => Err(error),
                    };
                    let _delivery = request.response.send(result);
                }
                drop(ledger);
                let _completion = finished.send(());
            })
            .map_err(|source| io("spawn lifecycle storage worker", source))?;
        Ok(EventLifecycleLedgerWorker {
            client: EventLifecycleLedgerClient {
                sender,
                capacity,
                limits,
            },
            completion,
        })
    }
}

struct Request {
    command: EventLifecycleCommand,
    at: ClockReading,
    response: oneshot::Sender<Result<EventLifecycleCommitReceipt, EventLifecycleLedgerError>>,
}

#[derive(Clone)]
pub struct EventLifecycleLedgerClient {
    sender: mpsc::Sender<Request>,
    capacity: usize,
    limits: EventLifecycleLimits,
}

/// Drop all client clones to drain accepted work. Completion acknowledges that
/// the worker released its writer lock. Dropping this handle never waits.
pub struct EventLifecycleLedgerWorker {
    pub client: EventLifecycleLedgerClient,
    pub completion: oneshot::Receiver<()>,
}

impl EventLifecycleLedgerClient {
    /// Obtain one coherent reading at submission; the worker never restamps it.
    /// Queue-full/closed refusal is explicit and has not accepted the command.
    pub fn try_submit(
        &self,
        command: EventLifecycleCommand,
        clock: &dyn Clock,
    ) -> Result<
        oneshot::Receiver<Result<EventLifecycleCommitReceipt, EventLifecycleLedgerError>>,
        EventLifecycleLedgerError,
    > {
        self.limits.check_command_bounds(&command)?;
        let at = clock.now().map_err(EventLifecycleError::from)?;
        let (response, receiver) = oneshot::channel();
        match self.sender.try_send(Request {
            command,
            at,
            response,
        }) {
            Ok(()) => Ok(receiver),
            Err(mpsc::error::TrySendError::Full(_)) => Err(EventLifecycleLedgerError::QueueFull {
                capacity: self.capacity,
            }),
            Err(mpsc::error::TrySendError::Closed(_)) => Err(EventLifecycleLedgerError::Closed),
        }
    }
}

fn resolve_directory(path: &Path) -> Result<PathBuf, EventLifecycleLedgerError> {
    check_regular_directory(path)?;
    path.canonicalize()
        .map_err(|source| io("resolve ledger directory", source))
}

fn check_regular_directory(path: &Path) -> Result<(), EventLifecycleLedgerError> {
    let metadata =
        fs::symlink_metadata(path).map_err(|source| io("inspect ledger directory", source))?;
    if !metadata.file_type().is_dir() {
        return Err(EventLifecycleLedgerError::InvalidData(
            "ledger directory type",
        ));
    }
    Ok(())
}
fn check_regular_file(path: &Path) -> Result<u64, EventLifecycleLedgerError> {
    let metadata =
        fs::symlink_metadata(path).map_err(|source| io("inspect ledger object", source))?;
    if !metadata.file_type().is_file() {
        return Err(EventLifecycleLedgerError::InvalidData("ledger object type"));
    }
    Ok(metadata.len())
}
fn read_commit(path: &Path) -> Result<Vec<u8>, EventLifecycleLedgerError> {
    let size = check_regular_file(path)?;
    if size > MAX_EVENT_LIFECYCLE_COMMIT_BYTES as u64 {
        return Err(EventLifecycleLedgerError::Capacity);
    }
    let mut file = File::open(path).map_err(|source| io("open ledger commit", source))?;
    let mut bytes =
        Vec::with_capacity(usize::try_from(size).map_err(|_| EventLifecycleLedgerError::Capacity)?);
    Read::by_ref(&mut file)
        .take(MAX_EVENT_LIFECYCLE_COMMIT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|source| io("read ledger commit", source))?;
    if bytes.len() > MAX_EVENT_LIFECYCLE_COMMIT_BYTES {
        return Err(EventLifecycleLedgerError::Capacity);
    }
    Ok(bytes)
}
fn inventory(
    root: &Path,
    limits: EventLifecycleLedgerLimits,
) -> Result<Inventory, EventLifecycleLedgerError> {
    check_regular_directory(root)?;
    let mut result = Inventory {
        commits: Vec::new(),
        total_bytes: 0,
        temporaries: 0,
    };
    let entries = fs::read_dir(root).map_err(|source| io("read ledger inventory", source))?;
    let mut count = 0;
    for entry in entries {
        count += 1;
        if count > limits.max_commits + MAX_UNCOMMITTED_TEMPORARIES + 2 {
            return Err(EventLifecycleLedgerError::Capacity);
        }
        let entry = entry.map_err(|source| io("read ledger entry", source))?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| EventLifecycleLedgerError::InvalidData("object name UTF-8"))?;
        if name == continuation::DIRECTORY {
            let _bounded_control = continuation::read_seal(root)?;
            continue;
        }
        let size = check_regular_file(&entry.path())?;
        if size > MAX_EVENT_LIFECYCLE_COMMIT_BYTES as u64 {
            return Err(EventLifecycleLedgerError::Capacity);
        }
        result.total_bytes = result
            .total_bytes
            .checked_add(size)
            .ok_or(EventLifecycleLedgerError::Capacity)?;
        if result.total_bytes > limits.max_bytes {
            return Err(EventLifecycleLedgerError::Capacity);
        }
        if name == LOCK_NAME {
            if size != 0 {
                return Err(EventLifecycleLedgerError::InvalidData("lock content"));
            }
        } else if name.starts_with(".eew-object-") && name.ends_with(".tmp") {
            result.temporaries += 1;
            if result.temporaries > MAX_UNCOMMITTED_TEMPORARIES {
                return Err(EventLifecycleLedgerError::Capacity);
            }
        } else if name.starts_with("commit-") && name.ends_with(".json") {
            result.commits.push(name);
            if result.commits.len() > limits.max_commits {
                return Err(EventLifecycleLedgerError::Capacity);
            }
        } else {
            return Err(EventLifecycleLedgerError::InvalidData(
                "unexpected ledger object",
            ));
        }
    }
    result.commits.sort_unstable();
    Ok(result)
}
