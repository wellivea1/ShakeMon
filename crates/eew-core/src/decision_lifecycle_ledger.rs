//! Immutable decision batches/checkpoints with anchored deterministic replay.
//!
//! Storage and caller acknowledgement precede receipt delivery. References are
//! retained as supplied; this ledger does not resolve or qualify scientific
//! evaluations, authorize notifications, or modify event ownership. Blocking
//! filesystem work belongs on the bounded worker, outside scientific forwarding.

use eew_capture::ImmutableObjectWriter;
use eew_domain::{ContentHash, EvidenceClass};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    thread,
};
use thiserror::Error;
use tokio::sync::{mpsc, oneshot};

use crate::{
    Clock, ClockError, ClockReading, DecisionLifecycleCommand, DecisionLifecycleError,
    DecisionLifecycleLimits, DecisionLifecycleOwner, DecisionLifecycleRecord, DecisionLifecycleRef,
};

mod content;
mod continuation;
mod events;
pub use continuation::DecisionLifecycleContinuationPlan;
pub use events::{
    DECISION_EVENT_BINDING_SCHEMA, DecisionEventBindingError, DecisionEventBindingLimits,
    DecisionEventBindingReport, DecisionEventBindingResult, DecisionEventBindingStatus,
    DecisionEventRevisionMatch, DecisionReferencePosition,
};
#[cfg(test)]
mod tests;
pub use content::{
    DECISION_REFERENCE_CHAIN_CONTENT_SCHEMA, DECISION_REFERENCE_CONTENT_SCHEMA,
    DecisionReferenceContentError, DecisionReferenceContentLimits, DecisionReferenceContentReport,
    DecisionReferenceContentResult, DecisionReferenceContentStatus, DecisionReferenceRole,
};

pub const DECISION_LIFECYCLE_LEDGER_SCHEMA: &str = "eew.local-decision.commit/1";
pub const DECISION_LIFECYCLE_CONTINUATION_SCHEMA: &str = "eew.local-decision.commit/2";
pub const MAX_DECISION_LIFECYCLE_JOURNALS: u8 = 8;
pub const MAX_DECISION_LIFECYCLE_COMMIT_BYTES: usize = 16 * 1024 * 1024;
const LOCK_NAME: &str = ".eew-local-decision.lock";
const MAX_UNCOMMITTED_TEMPORARIES: usize = 16;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DecisionLifecycleLedgerLimits {
    max_commits: usize,
    max_bytes: u64,
}
impl DecisionLifecycleLedgerLimits {
    pub fn new(max_commits: usize, max_bytes: u64) -> Result<Self, DecisionLifecycleLedgerError> {
        if !(1..=4096).contains(&max_commits) || !(4096..=1_073_741_824).contains(&max_bytes) {
            return Err(DecisionLifecycleLedgerError::InvalidData("storage limits"));
        }
        Ok(Self {
            max_commits,
            max_bytes,
        })
    }
}

/// Explicit caller-supplied content identities, not inferred provenance.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionLifecycleProducer {
    pub software_sha256: ContentHash,
    pub configuration_sha256: ContentHash,
}
#[derive(Clone, Copy, Debug)]
pub struct DecisionLifecycleLedgerConfig {
    pub authority_sha256: ContentHash,
    pub evidence_class: EvidenceClass,
    pub producer: DecisionLifecycleProducer,
    pub lifecycle_limits: DecisionLifecycleLimits,
    pub storage_limits: DecisionLifecycleLedgerLimits,
}

/// Integrity/rollback anchor retained outside the ledger; not a signature.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionLifecycleLedgerHead {
    pub sequence: u64,
    pub commit_sha256: ContentHash,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DecisionLifecycleLedgerFlushBoundary {
    FileAndDirectoryFlushed,
    FileFlushedDirectoryUnqualified,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionLifecycleCommitReceipt {
    pub head: DecisionLifecycleLedgerHead,
    pub checkpoint_sha256: ContentHash,
    pub revisions: Vec<DecisionLifecycleRecord>,
    pub flush_boundary: DecisionLifecycleLedgerFlushBoundary,
    stored_bytes: u64,
    checkpoint: DecisionLifecycleOwner,
}
impl DecisionLifecycleCommitReceipt {
    /// Total bytes in the active ledger inventory after this commit.
    #[must_use]
    pub const fn stored_bytes(&self) -> u64 {
        self.stored_bytes
    }

    /// Exact committed state; worker consumers receive it only after their
    /// configured acknowledgement barrier succeeds.
    #[must_use]
    pub const fn checkpoint(&self) -> &DecisionLifecycleOwner {
        &self.checkpoint
    }
}

#[derive(Debug, Error)]
pub enum DecisionLifecycleLedgerError {
    #[error("invalid decision ledger: {0}")]
    InvalidData(&'static str),
    #[error("decision ledger integrity or trusted anchor mismatch")]
    Integrity,
    #[error("decision ledger storage capacity exceeded")]
    Capacity,
    #[error("decision ledger already has a writer, or file locking is unavailable")]
    Locked,
    #[error("decision ledger write outcome requires verified reopen")]
    NeedsRecovery,
    #[error("decision journal is closed for continuation")]
    Sealed,
    #[error("continued decision journal requires its verified predecessor")]
    PredecessorRequired,
    #[error("decision ledger queue is full (capacity {capacity})")]
    QueueFull { capacity: usize },
    #[error("decision ledger worker is closed")]
    Closed,
    #[error("decision ledger I/O during {operation}: {source}")]
    Io {
        operation: &'static str,
        #[source]
        source: std::io::Error,
    },
    #[error(transparent)]
    Lifecycle(#[from] DecisionLifecycleError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Capture(#[from] eew_capture::CaptureError),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Operation {
    Continuation {
        predecessor_head: DecisionLifecycleLedgerHead,
        predecessor_checkpoint_sha256: ContentHash,
    },
    Genesis {
        clock_epoch_sha256: ContentHash,
    },
    Command {
        command: DecisionLifecycleCommand,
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
    producer: DecisionLifecycleProducer,
    operation: Operation,
    revisions: Vec<DecisionLifecycleRecord>,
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
fn io(operation: &'static str, source: std::io::Error) -> DecisionLifecycleLedgerError {
    DecisionLifecycleLedgerError::Io { operation, source }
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
    ) -> Result<(), DecisionLifecycleLedgerError>;
}
struct FileCommitWriter;
impl CommitWriter for FileCommitWriter {
    fn persist(
        &mut self,
        root: &Path,
        name: &str,
        bytes: &[u8],
    ) -> Result<(), DecisionLifecycleLedgerError> {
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

/// Blocking owner. No drop path waits for disk or deletes retained evidence.
pub struct DecisionLifecycleLedger {
    root: PathBuf,
    _lock: File,
    config: DecisionLifecycleLedgerConfig,
    owner: DecisionLifecycleOwner,
    head: Option<DecisionLifecycleLedgerHead>,
    needs_recovery: bool,
    uncommitted_temporaries: usize,
    writer: Box<dyn CommitWriter>,
    schema: &'static str,
}

/// Replay-verified recorded state with its continuous writer lock. Inspection
/// neither evaluates a current clock nor acknowledges a verified later tail.
pub struct DecisionLifecycleLedgerSnapshot {
    root: PathBuf,
    _lock: File,
    config: DecisionLifecycleLedgerConfig,
    owner: DecisionLifecycleOwner,
    head: DecisionLifecycleLedgerHead,
    heads: Vec<DecisionLifecycleLedgerHead>,
    stored_bytes: u64,
    uncommitted_temporaries: usize,
    schema: &'static str,
    continuation: continuation::SealState,
    generation: u8,
}
impl DecisionLifecycleLedgerSnapshot {
    #[must_use]
    pub fn with_producer(mut self, producer: DecisionLifecycleProducer) -> Self {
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
    pub fn successor_head(&self) -> Option<DecisionLifecycleLedgerHead> {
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
    #[must_use]
    pub fn owner(&self) -> &DecisionLifecycleOwner {
        &self.owner
    }
    #[must_use]
    pub const fn head(&self) -> DecisionLifecycleLedgerHead {
        self.head
    }
    #[must_use]
    pub fn contains_head(&self, head: DecisionLifecycleLedgerHead) -> bool {
        head.sequence
            .checked_sub(1)
            .and_then(|value| usize::try_from(value).ok())
            .and_then(|index| self.heads.get(index))
            .is_some_and(|actual| *actual == head)
    }

    /// Read the original revisions at an exact commit of this verified journal.
    /// The caller selects the applicable acknowledged prefix.
    pub fn retained_revisions_at(
        &self,
        head: DecisionLifecycleLedgerHead,
    ) -> Result<Option<Vec<DecisionLifecycleRecord>>, DecisionLifecycleLedgerError> {
        if !self.contains_head(head) {
            return Ok(None);
        }
        let bytes = read_commit(&self.root.join(name(head.sequence)))?;
        if hash(&bytes) != head.commit_sha256 {
            return Err(DecisionLifecycleLedgerError::Integrity);
        }
        let commit: Commit = serde_json::from_slice(&bytes)?;
        Ok(Some(commit.revisions))
    }
    #[must_use]
    pub const fn stored_bytes(&self) -> u64 {
        self.stored_bytes
    }
    #[must_use]
    pub const fn uncommitted_temporaries(&self) -> usize {
        self.uncommitted_temporaries
    }

    pub fn into_writer(
        self,
        clock_epoch_sha256: ContentHash,
        clock: &dyn Clock,
    ) -> Result<
        (
            DecisionLifecycleLedger,
            Option<DecisionLifecycleCommitReceipt>,
        ),
        DecisionLifecycleLedgerError,
    > {
        let mut ledger = self.into_registered_writer()?;
        let at = clock.now().map_err(DecisionLifecycleError::from)?;
        let before = ledger.owner.checkpoint_bytes()?;
        let (recovered, revisions) = DecisionLifecycleOwner::restore_checkpoint(
            &before,
            ledger.config.lifecycle_limits,
            clock_epoch_sha256,
            &RecordedClock(at),
        )?;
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

    /// Adopt a verified continuation genesis during a live writer handoff.
    /// The caller retains its original clock and evaluates leases at the next
    /// ordinary policy cut. An existing writer restart uses `into_writer`.
    pub fn into_live_continuation_writer(
        self,
    ) -> Result<DecisionLifecycleLedger, DecisionLifecycleLedgerError> {
        if self.generation == 0 || self.head.sequence != 1 {
            return Err(DecisionLifecycleLedgerError::Integrity);
        }
        self.into_registered_writer()
    }

    fn into_registered_writer(
        self,
    ) -> Result<DecisionLifecycleLedger, DecisionLifecycleLedgerError> {
        let actual = continuation::read_seal(&self.root)?;
        actual.validate(self.head, hash(&self.owner.checkpoint_bytes()?))?;
        if actual.closed {
            return Err(DecisionLifecycleLedgerError::Sealed);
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
        Ok(DecisionLifecycleLedger {
            root,
            _lock: lock,
            config,
            owner,
            head: Some(head),
            needs_recovery: false,
            uncommitted_temporaries,
            writer: Box::new(FileCommitWriter),
            schema,
        })
    }
}

impl DecisionLifecycleLedger {
    fn genesis(
        config: DecisionLifecycleLedgerConfig,
        epoch: ContentHash,
    ) -> Result<Commit, DecisionLifecycleLedgerError> {
        let owner = DecisionLifecycleOwner::new(
            config.authority_sha256,
            epoch,
            config.evidence_class,
            config.lifecycle_limits,
        );
        Ok(Commit {
            schema_version: DECISION_LIFECYCLE_LEDGER_SCHEMA.to_owned(),
            sequence: 1,
            previous_commit_sha256: None,
            authority_sha256: config.authority_sha256,
            evidence_class: config.evidence_class,
            lifecycle_limits_sha256: hash(&serde_json::to_vec(&config.lifecycle_limits)?),
            producer: config.producer,
            operation: Operation::Genesis {
                clock_epoch_sha256: epoch,
            },
            revisions: vec![],
            checkpoint: String::from_utf8(owner.checkpoint_bytes()?)
                .map_err(|_| DecisionLifecycleLedgerError::InvalidData("checkpoint UTF-8"))?,
        })
    }
    /// Deterministic bootstrap anchor that can be registered before creation.
    pub fn expected_genesis_head(
        config: DecisionLifecycleLedgerConfig,
        epoch: ContentHash,
    ) -> Result<DecisionLifecycleLedgerHead, DecisionLifecycleLedgerError> {
        Ok(DecisionLifecycleLedgerHead {
            sequence: 1,
            commit_sha256: hash(&serde_json::to_vec(&Self::genesis(config, epoch)?)?),
        })
    }
    /// Dedicated previously absent directory; never reinitialize an existing root.
    pub fn create(
        root: impl Into<PathBuf>,
        config: DecisionLifecycleLedgerConfig,
        epoch: ContentHash,
    ) -> Result<Self, DecisionLifecycleLedgerError> {
        let root = root.into();
        fs::create_dir(&root).map_err(|source| io("create ledger directory", source))?;
        Self::initialize(root, config, epoch, false)
    }
    /// Finish only a registered genesis with no existing commits. Unknown roots
    /// and existing history must never be repaired or reset by this operation.
    pub fn finish_registered_creation(
        root: impl Into<PathBuf>,
        config: DecisionLifecycleLedgerConfig,
        epoch: ContentHash,
        anchor: DecisionLifecycleLedgerHead,
    ) -> Result<Self, DecisionLifecycleLedgerError> {
        if anchor != Self::expected_genesis_head(config, epoch)? {
            return Err(DecisionLifecycleLedgerError::Integrity);
        }
        let root = root.into();
        let ledger = if root.exists() {
            Self::initialize(root, config, epoch, true)?
        } else {
            Self::create(root, config, epoch)?
        };
        if ledger.head != Some(anchor) {
            return Err(DecisionLifecycleLedgerError::Integrity);
        }
        Ok(ledger)
    }
    fn initialize(
        root: PathBuf,
        config: DecisionLifecycleLedgerConfig,
        epoch: ContentHash,
        registered: bool,
    ) -> Result<Self, DecisionLifecycleLedgerError> {
        let root = resolve_directory(&root)?;
        let path = root.join(LOCK_NAME);
        if registered && !path.exists() {
            let before = inventory(&root, config.storage_limits)?;
            if !before.commits.is_empty() {
                return Err(DecisionLifecycleLedgerError::Integrity);
            }
        }
        let mut lock = if registered && path.exists() {
            check_regular_file(&path)?;
            OpenOptions::new().read(true).write(true).open(&path)
        } else {
            OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&path)
        }
        .map_err(|source| io("open genesis lock", source))?;
        lock.try_lock()
            .map_err(|_| DecisionLifecycleLedgerError::Locked)?;
        lock.flush()
            .and_then(|()| lock.sync_all())
            .map_err(|source| io("sync ledger lock", source))?;
        let inventory = inventory(&root, config.storage_limits)?;
        if !inventory.commits.is_empty() {
            return Err(DecisionLifecycleLedgerError::Integrity);
        }
        let owner = DecisionLifecycleOwner::new(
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
            schema: DECISION_LIFECYCLE_LEDGER_SCHEMA,
        };
        ledger.persist(
            Operation::Genesis {
                clock_epoch_sha256: epoch,
            },
            owner,
            vec![],
        )?;
        Ok(ledger)
    }

    /// Verify one immutable commit against its publication anchors while the
    /// writer may still be running. Full replay requires a stopped snapshot.
    pub fn verify_publication_commit(
        root: &Path,
        previous: DecisionLifecycleLedgerHead,
        head: DecisionLifecycleLedgerHead,
        checkpoint_sha256: ContentHash,
        revisions: &[DecisionLifecycleRecord],
        continued: bool,
    ) -> Result<(), DecisionLifecycleLedgerError> {
        Self::read_publication_commit(
            root,
            previous,
            head,
            checkpoint_sha256,
            revisions,
            continued,
        )?;
        Ok(())
    }

    /// Verify the exact acknowledged command of a retirement with no new decision revision.
    pub fn verify_publication_terminal_prune(
        root: &Path,
        previous: DecisionLifecycleLedgerHead,
        head: DecisionLifecycleLedgerHead,
        checkpoint_sha256: ContentHash,
        expected: DecisionLifecycleRef,
        checked_at: ClockReading,
        continued: bool,
    ) -> Result<(), DecisionLifecycleLedgerError> {
        let commit =
            Self::read_publication_commit(root, previous, head, checkpoint_sha256, &[], continued)?;
        if !matches!(commit.operation,
            Operation::Command {
                command: DecisionLifecycleCommand::PruneTerminal { expected: found },
                at,
            } if found == expected && at == checked_at
        ) {
            return Err(DecisionLifecycleLedgerError::Integrity);
        }
        Ok(())
    }

    fn read_publication_commit(
        root: &Path,
        previous: DecisionLifecycleLedgerHead,
        head: DecisionLifecycleLedgerHead,
        checkpoint_sha256: ContentHash,
        revisions: &[DecisionLifecycleRecord],
        continued: bool,
    ) -> Result<Commit, DecisionLifecycleLedgerError> {
        check_regular_directory(root)?;
        let bytes = read_commit(&root.join(name(head.sequence)))?;
        if hash(&bytes) != head.commit_sha256 {
            return Err(DecisionLifecycleLedgerError::Integrity);
        }
        let commit: Commit = serde_json::from_slice(&bytes)?;
        let schema = if continued {
            DECISION_LIFECYCLE_CONTINUATION_SCHEMA
        } else {
            DECISION_LIFECYCLE_LEDGER_SCHEMA
        };
        if commit.schema_version != schema
            || serde_json::to_vec(&commit)? != bytes
            || previous.sequence.checked_add(1) != Some(head.sequence)
            || commit.sequence != head.sequence
            || commit.previous_commit_sha256 != Some(previous.commit_sha256)
            || hash(commit.checkpoint.as_bytes()) != checkpoint_sha256
            || commit.revisions != revisions
        {
            return Err(DecisionLifecycleLedgerError::Integrity);
        }
        Ok(commit)
    }

    /// Stage only the immutable commits through an independently retained cut.
    /// The source writer must be stopped. Unconfirmed suffix files stay in
    /// the source, and a full registered replay must verify the staged copy.
    pub fn stage_published_prefix(
        root: &Path,
        destination: &Path,
        head: DecisionLifecycleLedgerHead,
        limits: DecisionLifecycleLedgerLimits,
    ) -> Result<(), DecisionLifecycleLedgerError> {
        let root = resolve_directory(root)?;
        let destination = resolve_directory(destination)?;
        if destination.starts_with(&root)
            || root.starts_with(&destination)
            || !(1..=limits.max_commits as u64).contains(&head.sequence)
            || fs::read_dir(&destination)
                .map_err(|source| io("read staged ledger directory", source))?
                .next()
                .is_some()
        {
            return Err(DecisionLifecycleLedgerError::Integrity);
        }
        let source_lock = root.join(LOCK_NAME);
        check_regular_file(&source_lock)?;
        let source_lock = OpenOptions::new()
            .read(true)
            .write(true)
            .open(source_lock)
            .map_err(|source| io("open original ledger lock", source))?;
        source_lock
            .try_lock()
            .map_err(|_| DecisionLifecycleLedgerError::Locked)?;
        let mut stored = 0_u64;
        for sequence in 1..=head.sequence {
            let name = name(sequence);
            let bytes = read_commit(&root.join(&name))?;
            stored = stored
                .checked_add(bytes.len() as u64)
                .filter(|total| *total <= limits.max_bytes)
                .ok_or(DecisionLifecycleLedgerError::Capacity)?;
            if sequence == head.sequence && hash(&bytes) != head.commit_sha256 {
                return Err(DecisionLifecycleLedgerError::Integrity);
            }
            let mut writer = ImmutableObjectWriter::create(&destination, &name)?;
            writer.write(&bytes)?;
            writer.promote()?;
        }
        let mut lock = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(destination.join(LOCK_NAME))
            .map_err(|source| io("create staged ledger lock", source))?;
        lock.flush()
            .and_then(|()| lock.sync_all())
            .map_err(|source| io("sync staged ledger lock", source))?;
        Ok(())
    }

    pub fn read_snapshot(
        root: impl Into<PathBuf>,
        config: DecisionLifecycleLedgerConfig,
        anchor: DecisionLifecycleLedgerHead,
    ) -> Result<DecisionLifecycleLedgerSnapshot, DecisionLifecycleLedgerError> {
        Self::read_snapshot_scoped(root, config, anchor, None)
    }

    pub fn read_continued_snapshot(
        root: impl Into<PathBuf>,
        config: DecisionLifecycleLedgerConfig,
        anchor: DecisionLifecycleLedgerHead,
        predecessor: &DecisionLifecycleLedgerSnapshot,
        registration_sha256: ContentHash,
    ) -> Result<DecisionLifecycleLedgerSnapshot, DecisionLifecycleLedgerError> {
        Self::read_snapshot_scoped(
            root,
            config,
            anchor,
            Some((predecessor, registration_sha256)),
        )
    }

    fn read_snapshot_scoped(
        root: impl Into<PathBuf>,
        config: DecisionLifecycleLedgerConfig,
        anchor: DecisionLifecycleLedgerHead,
        predecessor: Option<(&DecisionLifecycleLedgerSnapshot, ContentHash)>,
    ) -> Result<DecisionLifecycleLedgerSnapshot, DecisionLifecycleLedgerError> {
        let root = root.into();
        let root = resolve_directory(&root)?;
        check_regular_file(&root.join(LOCK_NAME))?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .open(root.join(LOCK_NAME))
            .map_err(|source| io("open ledger lock", source))?;
        lock.try_lock()
            .map_err(|_| DecisionLifecycleLedgerError::Locked)?;
        let inventory = inventory(&root, config.storage_limits)?;
        if inventory.commits.is_empty() {
            return Err(DecisionLifecycleLedgerError::InvalidData("missing genesis"));
        }
        let mut owner: Option<DecisionLifecycleOwner> = None;
        let mut head: Option<DecisionLifecycleLedgerHead> = None;
        let mut heads = Vec::with_capacity(inventory.commits.len());
        let mut anchor_seen = false;
        let mut schema = DECISION_LIFECYCLE_LEDGER_SCHEMA;
        let mut generation = 0;
        let limits_sha256 = hash(&serde_json::to_vec(&config.lifecycle_limits)?);
        for (index, file_name) in inventory.commits.iter().enumerate() {
            let sequence =
                u64::try_from(index + 1).map_err(|_| DecisionLifecycleLedgerError::Capacity)?;
            if *file_name != name(sequence) {
                return Err(DecisionLifecycleLedgerError::Integrity);
            }
            let bytes = read_commit(&root.join(file_name))?;
            let commit: Commit = serde_json::from_slice(&bytes)?;
            if sequence == 1 {
                schema = match (&commit.operation, commit.schema_version.as_str()) {
                    (Operation::Genesis { .. }, DECISION_LIFECYCLE_LEDGER_SCHEMA) => {
                        DECISION_LIFECYCLE_LEDGER_SCHEMA
                    }
                    (Operation::Continuation { .. }, DECISION_LIFECYCLE_CONTINUATION_SCHEMA) => {
                        DECISION_LIFECYCLE_CONTINUATION_SCHEMA
                    }
                    _ => return Err(DecisionLifecycleLedgerError::Integrity),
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
                return Err(DecisionLifecycleLedgerError::Integrity);
            }
            let (next, revisions) = match &commit.operation {
                Operation::Continuation {
                    predecessor_head,
                    predecessor_checkpoint_sha256,
                } if sequence == 1 => {
                    let (parent, binding) =
                        predecessor.ok_or(DecisionLifecycleLedgerError::PredecessorRequired)?;
                    generation = parent
                        .generation
                        .checked_add(1)
                        .filter(|value| *value < MAX_DECISION_LIFECYCLE_JOURNALS)
                        .ok_or(DecisionLifecycleLedgerError::Capacity)?;
                    continuation::validate_successor(
                        parent,
                        config,
                        *predecessor_head,
                        *predecessor_checkpoint_sha256,
                        DecisionLifecycleLedgerHead {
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
                        DecisionLifecycleOwner::new(
                            config.authority_sha256,
                            *clock_epoch_sha256,
                            config.evidence_class,
                            config.lifecycle_limits,
                        ),
                        Vec::new(),
                    )
                }
                Operation::Command { command, at } => {
                    config.lifecycle_limits.check_command_bounds(command)?;
                    let mut next =
                        owner
                            .take()
                            .ok_or(DecisionLifecycleLedgerError::InvalidData(
                                "command before genesis",
                            ))?;
                    let revisions = next.apply_at(command.clone(), *at)?;
                    (next, revisions)
                }
                Operation::Recovery {
                    clock_epoch_sha256,
                    at,
                } => {
                    let prior = owner
                        .as_ref()
                        .ok_or(DecisionLifecycleLedgerError::InvalidData(
                            "recovery before genesis",
                        ))?;
                    DecisionLifecycleOwner::restore_checkpoint(
                        &prior.checkpoint_bytes()?,
                        config.lifecycle_limits,
                        *clock_epoch_sha256,
                        &RecordedClock(*at),
                    )?
                }
                _ => {
                    return Err(DecisionLifecycleLedgerError::InvalidData(
                        "repeated genesis",
                    ));
                }
            };
            if revisions != commit.revisions
                || next.checkpoint_bytes()? != commit.checkpoint.as_bytes()
            {
                return Err(DecisionLifecycleLedgerError::Integrity);
            }
            let current = DecisionLifecycleLedgerHead {
                sequence,
                commit_sha256: hash(&bytes),
            };
            heads.push(current);
            if anchor.sequence == sequence {
                if anchor != current {
                    return Err(DecisionLifecycleLedgerError::Integrity);
                }
                anchor_seen = true;
            }
            owner = Some(next);
            head = Some(current);
        }
        if !anchor_seen {
            return Err(DecisionLifecycleLedgerError::Integrity);
        }
        let owner = owner.ok_or(DecisionLifecycleLedgerError::InvalidData("missing owner"))?;
        let head = head.ok_or(DecisionLifecycleLedgerError::InvalidData("missing head"))?;
        let continuation = continuation::read_seal(&root)?;
        continuation.validate(head, hash(&owner.checkpoint_bytes()?))?;
        Ok(DecisionLifecycleLedgerSnapshot {
            root,
            config,
            _lock: lock,
            owner,
            head,
            heads,
            stored_bytes: inventory
                .total_bytes
                .checked_add(continuation.stored_bytes)
                .ok_or(DecisionLifecycleLedgerError::Capacity)?,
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
        config: DecisionLifecycleLedgerConfig,
        anchor: DecisionLifecycleLedgerHead,
        epoch: ContentHash,
        clock: &dyn Clock,
    ) -> Result<(Self, Option<DecisionLifecycleCommitReceipt>), DecisionLifecycleLedgerError> {
        Self::read_snapshot(root, config, anchor)?.into_writer(epoch, clock)
    }
    #[must_use]
    pub fn owner(&self) -> &DecisionLifecycleOwner {
        &self.owner
    }
    #[must_use]
    pub const fn head(&self) -> Option<DecisionLifecycleLedgerHead> {
        self.head
    }
    #[must_use]
    pub const fn uncommitted_temporaries(&self) -> usize {
        self.uncommitted_temporaries
    }
    #[must_use]
    pub const fn flush_boundary(&self) -> DecisionLifecycleLedgerFlushBoundary {
        if cfg!(unix) {
            DecisionLifecycleLedgerFlushBoundary::FileAndDirectoryFlushed
        } else {
            DecisionLifecycleLedgerFlushBoundary::FileFlushedDirectoryUnqualified
        }
    }
    pub fn apply(
        &mut self,
        command: DecisionLifecycleCommand,
        clock: &dyn Clock,
    ) -> Result<DecisionLifecycleCommitReceipt, DecisionLifecycleLedgerError> {
        if self.needs_recovery {
            return Err(DecisionLifecycleLedgerError::NeedsRecovery);
        }
        self.config
            .lifecycle_limits
            .check_command_bounds(&command)?;
        let at = clock.now().map_err(DecisionLifecycleError::from)?;
        let mut next = self.owner.clone();
        let revisions = next.apply_at(command.clone(), at)?;
        self.persist(Operation::Command { command, at }, next, revisions)
    }
    fn persist(
        &mut self,
        operation: Operation,
        next: DecisionLifecycleOwner,
        revisions: Vec<DecisionLifecycleRecord>,
    ) -> Result<DecisionLifecycleCommitReceipt, DecisionLifecycleLedgerError> {
        if self.needs_recovery {
            return Err(DecisionLifecycleLedgerError::NeedsRecovery);
        }
        if continuation::read_seal(&self.root)?.closed {
            return Err(DecisionLifecycleLedgerError::Sealed);
        }
        let sequence = self
            .head
            .map_or(Some(1), |head| head.sequence.checked_add(1))
            .ok_or(DecisionLifecycleLedgerError::Capacity)?;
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
                .map_err(|_| DecisionLifecycleLedgerError::InvalidData("checkpoint UTF-8"))?,
        };
        let bytes = serde_json::to_vec(&commit)?;
        let inventory = inventory(&self.root, self.config.storage_limits)?;
        if inventory.commits.len() as u64 != sequence - 1 {
            return Err(DecisionLifecycleLedgerError::Integrity);
        }
        if let Some(head) = self.head
            && hash(&read_commit(&self.root.join(name(head.sequence)))?) != head.commit_sha256
        {
            return Err(DecisionLifecycleLedgerError::Integrity);
        }
        let commit_bytes =
            u64::try_from(bytes.len()).map_err(|_| DecisionLifecycleLedgerError::Capacity)?;
        let reserved = commit_bytes
            .checked_mul(2)
            .and_then(|size| size.checked_add(inventory.total_bytes));
        if bytes.len() > MAX_DECISION_LIFECYCLE_COMMIT_BYTES
            || inventory.commits.len() >= self.config.storage_limits.max_commits
            || reserved.is_none_or(|size| size > self.config.storage_limits.max_bytes)
        {
            return Err(DecisionLifecycleLedgerError::Capacity);
        }
        if let Err(error) = self.writer.persist(&self.root, &name(sequence), &bytes) {
            self.needs_recovery = true;
            return Err(error);
        }
        let head = DecisionLifecycleLedgerHead {
            sequence,
            commit_sha256: hash(&bytes),
        };
        self.owner = next;
        self.head = Some(head);
        self.uncommitted_temporaries = inventory.temporaries;
        Ok(DecisionLifecycleCommitReceipt {
            head,
            checkpoint_sha256: hash(&checkpoint),
            revisions,
            flush_boundary: self.flush_boundary(),
            stored_bytes: inventory.total_bytes + commit_bytes,
            checkpoint: self.owner.clone(),
        })
    }

    pub fn into_worker(
        self,
        capacity: usize,
    ) -> Result<DecisionLifecycleLedgerWorker, DecisionLifecycleLedgerError> {
        self.into_worker_with_acknowledger(capacity, |_| Ok(()))
    }
    pub fn into_worker_with_acknowledger<F>(
        self,
        capacity: usize,
        mut acknowledge: F,
    ) -> Result<DecisionLifecycleLedgerWorker, DecisionLifecycleLedgerError>
    where
        F: FnMut(&DecisionLifecycleCommitReceipt) -> Result<(), DecisionLifecycleLedgerError>
            + Send
            + 'static,
    {
        if !(1..=64).contains(&capacity) {
            return Err(DecisionLifecycleLedgerError::InvalidData("queue capacity"));
        }
        let limits = self.config.lifecycle_limits;
        let (sender, mut receiver) = mpsc::channel::<Request>(capacity);
        let (finished, completion) = oneshot::channel();
        thread::Builder::new()
            .name("eew-decision-ledger".to_owned())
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
            .map_err(|source| io("spawn decision storage worker", source))?;
        Ok(DecisionLifecycleLedgerWorker {
            client: DecisionLifecycleLedgerClient {
                sender,
                capacity,
                limits,
            },
            completion,
        })
    }
}
struct Request {
    command: DecisionLifecycleCommand,
    at: ClockReading,
    response: oneshot::Sender<Result<DecisionLifecycleCommitReceipt, DecisionLifecycleLedgerError>>,
}
#[derive(Clone)]
pub struct DecisionLifecycleLedgerClient {
    sender: mpsc::Sender<Request>,
    capacity: usize,
    limits: DecisionLifecycleLimits,
}
/// Dropping all clients drains accepted work. Completion acknowledges release
/// of the writer lock; dropping this handle never blocks on storage.
pub struct DecisionLifecycleLedgerWorker {
    pub client: DecisionLifecycleLedgerClient,
    pub completion: oneshot::Receiver<()>,
}
impl DecisionLifecycleLedgerClient {
    /// Stamp once at submission and refuse overload without waiting for disk.
    pub fn try_submit(
        &self,
        command: DecisionLifecycleCommand,
        clock: &dyn Clock,
    ) -> Result<
        oneshot::Receiver<Result<DecisionLifecycleCommitReceipt, DecisionLifecycleLedgerError>>,
        DecisionLifecycleLedgerError,
    > {
        self.limits.check_command_bounds(&command)?;
        let at = clock.now().map_err(DecisionLifecycleError::from)?;
        self.enqueue(command, at)
    }

    /// Submit a command derived at this same original clock boundary.
    pub fn try_submit_at(
        &self,
        command: DecisionLifecycleCommand,
        at: ClockReading,
    ) -> Result<
        oneshot::Receiver<Result<DecisionLifecycleCommitReceipt, DecisionLifecycleLedgerError>>,
        DecisionLifecycleLedgerError,
    > {
        self.limits.check_command_bounds(&command)?;
        self.enqueue(command, at)
    }

    fn enqueue(
        &self,
        command: DecisionLifecycleCommand,
        at: ClockReading,
    ) -> Result<
        oneshot::Receiver<Result<DecisionLifecycleCommitReceipt, DecisionLifecycleLedgerError>>,
        DecisionLifecycleLedgerError,
    > {
        let (response, receiver) = oneshot::channel();
        match self.sender.try_send(Request {
            command,
            at,
            response,
        }) {
            Ok(()) => Ok(receiver),
            Err(mpsc::error::TrySendError::Full(_)) => {
                Err(DecisionLifecycleLedgerError::QueueFull {
                    capacity: self.capacity,
                })
            }
            Err(mpsc::error::TrySendError::Closed(_)) => Err(DecisionLifecycleLedgerError::Closed),
        }
    }
}

fn check_regular_directory(path: &Path) -> Result<(), DecisionLifecycleLedgerError> {
    let metadata =
        fs::symlink_metadata(path).map_err(|source| io("inspect ledger directory", source))?;
    if !metadata.file_type().is_dir() {
        return Err(DecisionLifecycleLedgerError::InvalidData(
            "ledger directory type",
        ));
    }
    Ok(())
}
fn resolve_directory(path: &Path) -> Result<PathBuf, DecisionLifecycleLedgerError> {
    check_regular_directory(path)?;
    path.canonicalize()
        .map_err(|source| io("resolve ledger directory", source))
}
fn check_regular_file(path: &Path) -> Result<u64, DecisionLifecycleLedgerError> {
    let metadata =
        fs::symlink_metadata(path).map_err(|source| io("inspect ledger object", source))?;
    if !metadata.file_type().is_file() {
        return Err(DecisionLifecycleLedgerError::InvalidData(
            "ledger object type",
        ));
    }
    Ok(metadata.len())
}
fn read_commit(path: &Path) -> Result<Vec<u8>, DecisionLifecycleLedgerError> {
    let size = check_regular_file(path)?;
    if size > MAX_DECISION_LIFECYCLE_COMMIT_BYTES as u64 {
        return Err(DecisionLifecycleLedgerError::Capacity);
    }
    let mut file = File::open(path).map_err(|source| io("open ledger commit", source))?;
    let mut bytes = Vec::with_capacity(
        usize::try_from(size).map_err(|_| DecisionLifecycleLedgerError::Capacity)?,
    );
    Read::by_ref(&mut file)
        .take(MAX_DECISION_LIFECYCLE_COMMIT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|source| io("read ledger commit", source))?;
    if bytes.len() > MAX_DECISION_LIFECYCLE_COMMIT_BYTES {
        return Err(DecisionLifecycleLedgerError::Capacity);
    }
    Ok(bytes)
}
fn inventory(
    root: &Path,
    limits: DecisionLifecycleLedgerLimits,
) -> Result<Inventory, DecisionLifecycleLedgerError> {
    check_regular_directory(root)?;
    let mut result = Inventory {
        commits: vec![],
        total_bytes: 0,
        temporaries: 0,
    };
    let entries = fs::read_dir(root).map_err(|source| io("read ledger inventory", source))?;
    for (index, entry) in entries.enumerate() {
        if index > limits.max_commits + MAX_UNCOMMITTED_TEMPORARIES + 1 {
            return Err(DecisionLifecycleLedgerError::Capacity);
        }
        let entry = entry.map_err(|source| io("read ledger entry", source))?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| DecisionLifecycleLedgerError::InvalidData("object name UTF-8"))?;
        if name == continuation::DIRECTORY {
            let _bounded_control = continuation::read_seal(root)?;
            continue;
        }
        let size = check_regular_file(&entry.path())?;
        if size > MAX_DECISION_LIFECYCLE_COMMIT_BYTES as u64 {
            return Err(DecisionLifecycleLedgerError::Capacity);
        }
        result.total_bytes = result
            .total_bytes
            .checked_add(size)
            .ok_or(DecisionLifecycleLedgerError::Capacity)?;
        if result.total_bytes > limits.max_bytes {
            return Err(DecisionLifecycleLedgerError::Capacity);
        }
        if name == LOCK_NAME {
            if size != 0 {
                return Err(DecisionLifecycleLedgerError::InvalidData("lock content"));
            }
        } else if name.starts_with(".eew-object-") && name.ends_with(".tmp") {
            result.temporaries += 1;
            if result.temporaries > MAX_UNCOMMITTED_TEMPORARIES {
                return Err(DecisionLifecycleLedgerError::Capacity);
            }
        } else if name.starts_with("commit-") && name.ends_with(".json") {
            result.commits.push(name);
            if result.commits.len() > limits.max_commits {
                return Err(DecisionLifecycleLedgerError::Capacity);
            }
        } else {
            return Err(DecisionLifecycleLedgerError::InvalidData(
                "unexpected ledger object",
            ));
        }
    }
    result.commits.sort_unstable();
    Ok(result)
}
