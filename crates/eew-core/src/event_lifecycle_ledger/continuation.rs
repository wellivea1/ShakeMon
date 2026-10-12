//! Explicit bounded handoff; the predecessor checkpoint is always replay-verified.

use super::{
    Commit, ContentHash, Deserialize, EVENT_LIFECYCLE_CONTINUATION_SCHEMA, EventLifecycleLedger,
    EventLifecycleLedgerConfig, EventLifecycleLedgerError, EventLifecycleLedgerHead,
    EventLifecycleLedgerSnapshot, EventLifecycleProducer, FileCommitWriter, ImmutableObjectWriter,
    LOCK_NAME, MAX_EVENT_LIFECYCLE_JOURNALS, MAX_UNCOMMITTED_TEMPORARIES, Operation, Serialize,
    check_regular_file, hash, inventory, io, read_commit, resolve_directory,
};
use std::{
    fs::{self, OpenOptions},
    path::{Path, PathBuf},
};

pub(super) const DIRECTORY: &str = "continuation";
const SEAL_NAME: &str = "seal.json";
const SEAL_SCHEMA: &str = "eew.event-lifecycle.continuation-seal/1";
const MAX_CONTROL_BYTES: u64 = 4096;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Seal {
    schema_version: String,
    predecessor_head: EventLifecycleLedgerHead,
    predecessor_checkpoint_sha256: ContentHash,
    pub successor_head: EventLifecycleLedgerHead,
    pub successor_registration_sha256: ContentHash,
}

#[derive(Default)]
pub(super) struct SealState {
    pub closed: bool,
    pub seal: Option<Seal>,
    pub stored_bytes: u64,
}

impl SealState {
    pub fn validate(
        &self,
        head: EventLifecycleLedgerHead,
        checkpoint: ContentHash,
    ) -> Result<(), EventLifecycleLedgerError> {
        if self.seal.as_ref().is_some_and(|seal| {
            seal.schema_version != SEAL_SCHEMA
                || seal.predecessor_head != head
                || seal.predecessor_checkpoint_sha256 != checkpoint
                || seal.successor_head.sequence != 1
        }) {
            return Err(EventLifecycleLedgerError::Integrity);
        }
        Ok(())
    }
}

pub(super) fn read_seal(root: &Path) -> Result<SealState, EventLifecycleLedgerError> {
    let directory = root.join(DIRECTORY);
    match fs::symlink_metadata(&directory) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SealState::default());
        }
        Err(source) => return Err(io("inspect continuation controls", source)),
        Ok(metadata) if !metadata.file_type().is_dir() => {
            return Err(EventLifecycleLedgerError::InvalidData(
                "continuation directory type",
            ));
        }
        Ok(_) => {}
    }
    let mut state = SealState {
        closed: true,
        ..SealState::default()
    };
    let mut count = 0;
    for entry in
        fs::read_dir(&directory).map_err(|source| io("read continuation controls", source))?
    {
        count += 1;
        if count > MAX_UNCOMMITTED_TEMPORARIES + 1 {
            return Err(EventLifecycleLedgerError::Capacity);
        }
        let entry = entry.map_err(|source| io("read continuation control entry", source))?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| EventLifecycleLedgerError::InvalidData("continuation name UTF-8"))?;
        let size = check_regular_file(&entry.path())?;
        if size > MAX_CONTROL_BYTES {
            return Err(EventLifecycleLedgerError::Capacity);
        }
        state.stored_bytes = state
            .stored_bytes
            .checked_add(size)
            .ok_or(EventLifecycleLedgerError::Capacity)?;
        if name == SEAL_NAME {
            let bytes = read_commit(&entry.path())?;
            let seal: Seal = serde_json::from_slice(&bytes)?;
            if serde_json::to_vec(&seal)? != bytes {
                return Err(EventLifecycleLedgerError::Integrity);
            }
            state.seal = Some(seal);
        } else if !name.starts_with(".eew-object-") || !name.ends_with(".tmp") {
            return Err(EventLifecycleLedgerError::InvalidData(
                "unexpected continuation control",
            ));
        }
    }
    if state.seal.is_none() && count > MAX_UNCOMMITTED_TEMPORARIES {
        return Err(EventLifecycleLedgerError::Capacity);
    }
    Ok(state)
}

/// Deterministic successor genesis, minted from a verified predecessor snapshot.
pub struct EventLifecycleContinuationPlan {
    config: EventLifecycleLedgerConfig,
    commit: Commit,
    head: EventLifecycleLedgerHead,
}

impl EventLifecycleContinuationPlan {
    #[must_use]
    pub const fn head(&self) -> EventLifecycleLedgerHead {
        self.head
    }
}

impl EventLifecycleLedgerSnapshot {
    pub(crate) fn retained_journals<'a>(
        &'a self,
        predecessors: &[&'a Self],
    ) -> Result<Vec<&'a Self>, EventLifecycleLedgerError> {
        if predecessors.len() != usize::from(self.generation) {
            return Err(EventLifecycleLedgerError::PredecessorRequired);
        }
        let journals = predecessors
            .iter()
            .copied()
            .chain(std::iter::once(self))
            .collect::<Vec<_>>();
        for (generation, journal) in journals.iter().enumerate() {
            if usize::from(journal.generation) != generation {
                return Err(EventLifecycleLedgerError::Integrity);
            }
            if let Some(parent) = generation
                .checked_sub(1)
                .and_then(|index| journals.get(index))
            {
                validate_successor(
                    parent,
                    journal.config,
                    parent.head,
                    hash(
                        &parent
                            .owner
                            .checkpoint_bytes()
                            .map_err(EventLifecycleLedgerError::from)?,
                    ),
                    *journal
                        .heads
                        .first()
                        .ok_or(EventLifecycleLedgerError::Integrity)?,
                    parent
                        .successor_registration_sha256()
                        .ok_or(EventLifecycleLedgerError::Integrity)?,
                )?;
            }
        }
        Ok(journals)
    }

    fn refresh_continuation(&mut self) -> Result<(), EventLifecycleLedgerError> {
        let next = read_seal(&self.root)?;
        self.stored_bytes = self
            .stored_bytes
            .checked_sub(self.continuation.stored_bytes)
            .and_then(|bytes| bytes.checked_add(next.stored_bytes))
            .ok_or(EventLifecycleLedgerError::Capacity)?;
        self.continuation = next;
        Ok(())
    }

    pub fn plan_continuation(
        &self,
        producer: EventLifecycleProducer,
    ) -> Result<EventLifecycleContinuationPlan, EventLifecycleLedgerError> {
        if self.generation >= MAX_EVENT_LIFECYCLE_JOURNALS - 1 {
            return Err(EventLifecycleLedgerError::Capacity);
        }
        let mut config = self.config;
        config.producer = producer;
        let checkpoint = self.owner.checkpoint_bytes()?;
        let commit = Commit {
            schema_version: EVENT_LIFECYCLE_CONTINUATION_SCHEMA.to_owned(),
            sequence: 1,
            previous_commit_sha256: None,
            authority_sha256: config.authority_sha256,
            evidence_class: config.evidence_class,
            lifecycle_limits_sha256: hash(&serde_json::to_vec(&config.lifecycle_limits)?),
            producer,
            operation: Operation::Continuation {
                predecessor_head: self.head,
                predecessor_checkpoint_sha256: hash(&checkpoint),
            },
            revisions: Vec::new(),
            checkpoint: String::from_utf8(checkpoint)
                .map_err(|_| EventLifecycleLedgerError::InvalidData("checkpoint UTF-8"))?,
        };
        let head = EventLifecycleLedgerHead {
            sequence: 1,
            commit_sha256: hash(&serde_json::to_vec(&commit)?),
        };
        Ok(EventLifecycleContinuationPlan {
            config,
            commit,
            head,
        })
    }

    /// Register the successor before calling this. A control-directory intent
    /// closes the predecessor even if promotion/flush fails. Retry is explicit.
    pub fn seal_continuation(
        &mut self,
        plan: &EventLifecycleContinuationPlan,
        successor_registration_sha256: ContentHash,
    ) -> Result<(), EventLifecycleLedgerError> {
        let expected = self.plan_continuation(plan.config.producer)?;
        if expected.head != plan.head {
            return Err(EventLifecycleLedgerError::Integrity);
        }
        let seal = Seal {
            schema_version: SEAL_SCHEMA.to_owned(),
            predecessor_head: self.head,
            predecessor_checkpoint_sha256: hash(&self.owner.checkpoint_bytes()?),
            successor_head: plan.head,
            successor_registration_sha256,
        };
        let directory = self.root.join(DIRECTORY);
        let current = read_seal(&self.root)?;
        current.validate(self.head, seal.predecessor_checkpoint_sha256)?;
        if let Some(existing) = current.seal {
            if existing != seal {
                return Err(EventLifecycleLedgerError::Integrity);
            }
            self.refresh_continuation()?;
            return Ok(());
        }
        if !current.closed {
            fs::create_dir(&directory)
                .map_err(|source| io("create continuation controls", source))?;
        }
        self.refresh_continuation()?;
        #[cfg(unix)]
        std::fs::File::open(&self.root)
            .and_then(|directory| directory.sync_all())
            .map_err(|source| io("flush continuation parent", source))?;
        let bytes = serde_json::to_vec(&seal)?;
        if bytes.len() as u64 > MAX_CONTROL_BYTES {
            return Err(EventLifecycleLedgerError::Capacity);
        }
        let entries = fs::read_dir(&directory)
            .map_err(|source| io("count continuation controls", source))?
            .count();
        if entries >= MAX_UNCOMMITTED_TEMPORARIES {
            return Err(EventLifecycleLedgerError::Capacity);
        }
        let mut writer = ImmutableObjectWriter::create(&directory, SEAL_NAME)?;
        writer.write(&bytes)?;
        writer.promote()?;
        self.refresh_continuation()?;
        self.continuation
            .validate(self.head, seal.predecessor_checkpoint_sha256)?;
        Ok(())
    }
}

pub(super) fn validate_successor(
    predecessor: &EventLifecycleLedgerSnapshot,
    config: EventLifecycleLedgerConfig,
    predecessor_head: EventLifecycleLedgerHead,
    checkpoint_sha256: ContentHash,
    successor_head: EventLifecycleLedgerHead,
    registration_sha256: ContentHash,
) -> Result<(), EventLifecycleLedgerError> {
    let actual = read_seal(&predecessor.root)?;
    actual.validate(
        predecessor.head,
        hash(&predecessor.owner.checkpoint_bytes()?),
    )?;
    let seal = actual.seal.ok_or(EventLifecycleLedgerError::Integrity)?;
    if predecessor_head != predecessor.head
        || checkpoint_sha256 != hash(&predecessor.owner.checkpoint_bytes()?)
        || seal.successor_head != successor_head
        || seal.successor_registration_sha256 != registration_sha256
        || config.authority_sha256 != predecessor.config.authority_sha256
        || config.evidence_class != predecessor.config.evidence_class
        || config.lifecycle_limits != predecessor.config.lifecycle_limits
        || config.storage_limits != predecessor.config.storage_limits
    {
        return Err(EventLifecycleLedgerError::Integrity);
    }
    Ok(())
}

impl EventLifecycleLedger {
    /// Finish only the exact registered, sealed handoff. Returns recorded state;
    /// explicit into_writer applies clock recovery before writable adoption.
    pub fn finish_registered_continuation(
        root: impl Into<PathBuf>,
        predecessor: &EventLifecycleLedgerSnapshot,
        plan: &EventLifecycleContinuationPlan,
        registration_sha256: ContentHash,
    ) -> Result<EventLifecycleLedgerSnapshot, EventLifecycleLedgerError> {
        let Operation::Continuation {
            predecessor_head,
            predecessor_checkpoint_sha256,
        } = plan.commit.operation
        else {
            return Err(EventLifecycleLedgerError::Integrity);
        };
        validate_successor(
            predecessor,
            plan.config,
            predecessor_head,
            predecessor_checkpoint_sha256,
            plan.head,
            registration_sha256,
        )?;
        let root = root.into();
        if !root.exists() {
            fs::create_dir(&root).map_err(|source| io("create continuation ledger", source))?;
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
        .map_err(|source| io("open continuation ledger lock", source))?;
        lock.try_lock()
            .map_err(|_| EventLifecycleLedgerError::Locked)?;
        let inventory = inventory(&root, plan.config.storage_limits)?;
        if !inventory.commits.is_empty() {
            return Err(EventLifecycleLedgerError::Integrity);
        }
        if read_seal(&root)?.closed {
            return Err(EventLifecycleLedgerError::Sealed);
        }
        let mut ledger = Self {
            root,
            _lock: lock,
            config: plan.config,
            owner: predecessor.owner.clone(),
            head: None,
            needs_recovery: false,
            uncommitted_temporaries: inventory.temporaries,
            writer: Box::new(FileCommitWriter),
            schema: EVENT_LIFECYCLE_CONTINUATION_SCHEMA,
        };
        let receipt = ledger.persist(
            plan.commit.operation.clone(),
            predecessor.owner.clone(),
            Vec::new(),
        )?;
        if receipt.head != plan.head {
            return Err(EventLifecycleLedgerError::Integrity);
        }
        let bytes = inventory
            .total_bytes
            .checked_add(serde_json::to_vec(&plan.commit)?.len() as u64)
            .ok_or(EventLifecycleLedgerError::Capacity)?;
        let Self {
            root,
            _lock,
            config,
            owner,
            uncommitted_temporaries,
            ..
        } = ledger;
        Ok(EventLifecycleLedgerSnapshot {
            root,
            config,
            _lock,
            owner,
            head: plan.head,
            heads: vec![plan.head],
            stored_bytes: bytes,
            uncommitted_temporaries,
            schema: EVENT_LIFECYCLE_CONTINUATION_SCHEMA,
            continuation: SealState::default(),
            generation: predecessor.generation + 1,
        })
    }
}
