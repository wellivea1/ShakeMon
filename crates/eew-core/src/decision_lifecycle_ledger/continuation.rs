//! Explicit bounded handoff; the predecessor checkpoint is always replay-verified.

use super::{
    Commit, ContentHash, DECISION_LIFECYCLE_CONTINUATION_SCHEMA, DecisionLifecycleLedger,
    DecisionLifecycleLedgerConfig, DecisionLifecycleLedgerError, DecisionLifecycleLedgerHead,
    DecisionLifecycleLedgerLimits, DecisionLifecycleLedgerSnapshot, DecisionLifecycleOwner,
    DecisionLifecycleProducer, Deserialize, FileCommitWriter, ImmutableObjectWriter, LOCK_NAME,
    MAX_DECISION_LIFECYCLE_JOURNALS, MAX_UNCOMMITTED_TEMPORARIES, Operation, Serialize,
    check_regular_directory, check_regular_file, hash, inventory, io, name, read_commit,
    resolve_directory,
};
use std::{
    fs::{self, OpenOptions},
    path::{Path, PathBuf},
};

pub(super) const DIRECTORY: &str = "continuation";
const SEAL_NAME: &str = "seal.json";
const SEAL_SCHEMA: &str = "eew.local-decision.continuation-seal/1";
const MAX_CONTROL_BYTES: u64 = 4096;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Seal {
    schema_version: String,
    predecessor_head: DecisionLifecycleLedgerHead,
    predecessor_checkpoint_sha256: ContentHash,
    pub successor_head: DecisionLifecycleLedgerHead,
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
        head: DecisionLifecycleLedgerHead,
        checkpoint: ContentHash,
    ) -> Result<(), DecisionLifecycleLedgerError> {
        if self.seal.as_ref().is_some_and(|seal| {
            seal.schema_version != SEAL_SCHEMA
                || seal.predecessor_head != head
                || seal.predecessor_checkpoint_sha256 != checkpoint
                || seal.successor_head.sequence != 1
        }) {
            return Err(DecisionLifecycleLedgerError::Integrity);
        }
        Ok(())
    }
}

pub(super) fn read_seal(root: &Path) -> Result<SealState, DecisionLifecycleLedgerError> {
    let directory = root.join(DIRECTORY);
    match fs::symlink_metadata(&directory) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SealState::default());
        }
        Err(source) => return Err(io("inspect continuation controls", source)),
        Ok(metadata) if !metadata.file_type().is_dir() => {
            return Err(DecisionLifecycleLedgerError::InvalidData(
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
            return Err(DecisionLifecycleLedgerError::Capacity);
        }
        let entry = entry.map_err(|source| io("read continuation control entry", source))?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| DecisionLifecycleLedgerError::InvalidData("continuation name UTF-8"))?;
        let size = check_regular_file(&entry.path())?;
        if size > MAX_CONTROL_BYTES {
            return Err(DecisionLifecycleLedgerError::Capacity);
        }
        state.stored_bytes = state
            .stored_bytes
            .checked_add(size)
            .ok_or(DecisionLifecycleLedgerError::Capacity)?;
        if name == SEAL_NAME {
            let bytes = read_commit(&entry.path())?;
            let seal: Seal = serde_json::from_slice(&bytes)?;
            if serde_json::to_vec(&seal)? != bytes {
                return Err(DecisionLifecycleLedgerError::Integrity);
            }
            state.seal = Some(seal);
        } else if !name.starts_with(".eew-object-") || !name.ends_with(".tmp") {
            return Err(DecisionLifecycleLedgerError::InvalidData(
                "unexpected continuation control",
            ));
        }
    }
    if state.seal.is_none() && count > MAX_UNCOMMITTED_TEMPORARIES {
        return Err(DecisionLifecycleLedgerError::Capacity);
    }
    Ok(state)
}

/// Deterministic successor genesis, minted from a verified predecessor snapshot.
pub struct DecisionLifecycleContinuationPlan {
    config: DecisionLifecycleLedgerConfig,
    commit: Commit,
    head: DecisionLifecycleLedgerHead,
}

impl DecisionLifecycleContinuationPlan {
    #[must_use]
    pub const fn head(&self) -> DecisionLifecycleLedgerHead {
        self.head
    }
}

impl DecisionLifecycleLedgerSnapshot {
    pub(super) fn retained_journals<'a>(
        &'a self,
        predecessors: &[&'a Self],
    ) -> Result<Vec<&'a Self>, DecisionLifecycleLedgerError> {
        if predecessors.len() != usize::from(self.generation) {
            return Err(DecisionLifecycleLedgerError::PredecessorRequired);
        }
        let journals = predecessors
            .iter()
            .copied()
            .chain(std::iter::once(self))
            .collect::<Vec<_>>();
        for (generation, journal) in journals.iter().enumerate() {
            if usize::from(journal.generation) != generation {
                return Err(DecisionLifecycleLedgerError::Integrity);
            }
            if let Some(parent) = generation
                .checked_sub(1)
                .and_then(|index| journals.get(index))
            {
                super::continuation::validate_successor(
                    parent,
                    journal.config,
                    parent.head,
                    hash(
                        &parent
                            .owner
                            .checkpoint_bytes()
                            .map_err(DecisionLifecycleLedgerError::from)?,
                    ),
                    *journal
                        .heads
                        .first()
                        .ok_or(DecisionLifecycleLedgerError::Integrity)?,
                    parent
                        .successor_registration_sha256()
                        .ok_or(DecisionLifecycleLedgerError::Integrity)?,
                )?;
            }
        }
        Ok(journals)
    }

    fn refresh_continuation(&mut self) -> Result<(), DecisionLifecycleLedgerError> {
        let next = read_seal(&self.root)?;
        self.stored_bytes = self
            .stored_bytes
            .checked_sub(self.continuation.stored_bytes)
            .and_then(|bytes| bytes.checked_add(next.stored_bytes))
            .ok_or(DecisionLifecycleLedgerError::Capacity)?;
        self.continuation = next;
        Ok(())
    }

    pub fn plan_continuation(
        &self,
        producer: DecisionLifecycleProducer,
    ) -> Result<DecisionLifecycleContinuationPlan, DecisionLifecycleLedgerError> {
        if self.generation >= MAX_DECISION_LIFECYCLE_JOURNALS - 1 {
            return Err(DecisionLifecycleLedgerError::Capacity);
        }
        let mut config = self.config;
        config.producer = producer;
        let commit = continuation_commit(config, self.head, &self.owner)?;
        let head = DecisionLifecycleLedgerHead {
            sequence: 1,
            commit_sha256: hash(&serde_json::to_vec(&commit)?),
        };
        Ok(DecisionLifecycleContinuationPlan {
            config,
            commit,
            head,
        })
    }

    /// Register the successor before calling this. A control-directory intent
    /// closes the predecessor even if promotion/flush fails. Retry is explicit.
    pub fn seal_continuation(
        &mut self,
        plan: &DecisionLifecycleContinuationPlan,
        successor_registration_sha256: ContentHash,
    ) -> Result<(), DecisionLifecycleLedgerError> {
        let expected = self.plan_continuation(plan.config.producer)?;
        if expected.head != plan.head {
            return Err(DecisionLifecycleLedgerError::Integrity);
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
                return Err(DecisionLifecycleLedgerError::Integrity);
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
            return Err(DecisionLifecycleLedgerError::Capacity);
        }
        let entries = fs::read_dir(&directory)
            .map_err(|source| io("count continuation controls", source))?
            .count();
        if entries >= MAX_UNCOMMITTED_TEMPORARIES {
            return Err(DecisionLifecycleLedgerError::Capacity);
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

fn continuation_commit(
    config: DecisionLifecycleLedgerConfig,
    predecessor_head: DecisionLifecycleLedgerHead,
    owner: &DecisionLifecycleOwner,
) -> Result<Commit, DecisionLifecycleLedgerError> {
    let checkpoint = owner.checkpoint_bytes()?;
    Ok(Commit {
        schema_version: DECISION_LIFECYCLE_CONTINUATION_SCHEMA.to_owned(),
        sequence: 1,
        previous_commit_sha256: None,
        authority_sha256: config.authority_sha256,
        evidence_class: config.evidence_class,
        lifecycle_limits_sha256: hash(&serde_json::to_vec(&config.lifecycle_limits)?),
        producer: config.producer,
        operation: Operation::Continuation {
            predecessor_head,
            predecessor_checkpoint_sha256: hash(&checkpoint),
        },
        revisions: Vec::new(),
        checkpoint: String::from_utf8(checkpoint)
            .map_err(|_| DecisionLifecycleLedgerError::InvalidData("checkpoint UTF-8"))?,
    })
}

impl DecisionLifecycleLedger {
    /// Stage an already sealed segment and its exact binding to the next registration.
    pub fn stage_sealed_publication(
        root: &Path,
        destination: &Path,
        head: DecisionLifecycleLedgerHead,
        limits: DecisionLifecycleLedgerLimits,
        successor_registration: ContentHash,
    ) -> Result<(), DecisionLifecycleLedgerError> {
        let root = resolve_directory(root)?;
        let destination = resolve_directory(destination)?;
        let seal = read_seal(&root)?
            .seal
            .ok_or(DecisionLifecycleLedgerError::Integrity)?;
        if seal.predecessor_head != head
            || seal.successor_registration_sha256 != successor_registration
        {
            return Err(DecisionLifecycleLedgerError::Integrity);
        }
        Self::stage_published_prefix(&root, &destination, head, limits)?;
        let controls = destination.join(DIRECTORY);
        fs::create_dir(&controls)
            .map_err(|source| io("create staged continuation controls", source))?;
        let mut writer = ImmutableObjectWriter::create(controls, SEAL_NAME)?;
        writer.write(&serde_json::to_vec(&seal)?)?;
        writer.promote()?;
        Ok(())
    }

    /// Verify an exact published continuation without acquiring the active writer lock.
    pub fn verify_live_publication_continuation(
        predecessor_root: &Path,
        predecessor_head: DecisionLifecycleLedgerHead,
        predecessor_owner: &DecisionLifecycleOwner,
        successor_root: &Path,
        successor_head: DecisionLifecycleLedgerHead,
        successor_registration_sha256: ContentHash,
        config: DecisionLifecycleLedgerConfig,
    ) -> Result<(), DecisionLifecycleLedgerError> {
        check_regular_directory(predecessor_root)?;
        check_regular_directory(successor_root)?;
        let seal = read_seal(predecessor_root)?;
        let checkpoint_sha256 = hash(&predecessor_owner.checkpoint_bytes()?);
        seal.validate(predecessor_head, checkpoint_sha256)?;
        let seal = seal.seal.ok_or(DecisionLifecycleLedgerError::Integrity)?;
        let next = read_commit(&successor_root.join(name(1)))?;
        let expected = continuation_commit(config, predecessor_head, predecessor_owner)?;
        if seal.successor_head != successor_head
            || seal.successor_registration_sha256 != successor_registration_sha256
            || successor_head.commit_sha256 != hash(&next)
            || next != serde_json::to_vec(&expected)?
        {
            return Err(DecisionLifecycleLedgerError::Integrity);
        }
        Ok(())
    }
}

pub(super) fn validate_successor(
    predecessor: &DecisionLifecycleLedgerSnapshot,
    config: DecisionLifecycleLedgerConfig,
    predecessor_head: DecisionLifecycleLedgerHead,
    checkpoint_sha256: ContentHash,
    successor_head: DecisionLifecycleLedgerHead,
    registration_sha256: ContentHash,
) -> Result<(), DecisionLifecycleLedgerError> {
    let actual = read_seal(&predecessor.root)?;
    actual.validate(
        predecessor.head,
        hash(&predecessor.owner.checkpoint_bytes()?),
    )?;
    let seal = actual.seal.ok_or(DecisionLifecycleLedgerError::Integrity)?;
    if predecessor_head != predecessor.head
        || checkpoint_sha256 != hash(&predecessor.owner.checkpoint_bytes()?)
        || seal.successor_head != successor_head
        || seal.successor_registration_sha256 != registration_sha256
        || config.authority_sha256 != predecessor.config.authority_sha256
        || config.evidence_class != predecessor.config.evidence_class
        || config.lifecycle_limits != predecessor.config.lifecycle_limits
        || config.storage_limits != predecessor.config.storage_limits
    {
        return Err(DecisionLifecycleLedgerError::Integrity);
    }
    Ok(())
}

impl DecisionLifecycleLedger {
    /// Finish only the exact registered, sealed handoff. Returns recorded state;
    /// explicit into_writer applies clock recovery before writable adoption.
    pub fn finish_registered_continuation(
        root: impl Into<PathBuf>,
        predecessor: &DecisionLifecycleLedgerSnapshot,
        plan: &DecisionLifecycleContinuationPlan,
        registration_sha256: ContentHash,
    ) -> Result<DecisionLifecycleLedgerSnapshot, DecisionLifecycleLedgerError> {
        let Operation::Continuation {
            predecessor_head,
            predecessor_checkpoint_sha256,
        } = plan.commit.operation
        else {
            return Err(DecisionLifecycleLedgerError::Integrity);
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
            .map_err(|_| DecisionLifecycleLedgerError::Locked)?;
        let inventory = inventory(&root, plan.config.storage_limits)?;
        if !inventory.commits.is_empty() {
            return Err(DecisionLifecycleLedgerError::Integrity);
        }
        if read_seal(&root)?.closed {
            return Err(DecisionLifecycleLedgerError::Sealed);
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
            schema: DECISION_LIFECYCLE_CONTINUATION_SCHEMA,
        };
        let receipt = ledger.persist(
            plan.commit.operation.clone(),
            predecessor.owner.clone(),
            Vec::new(),
        )?;
        if receipt.head != plan.head {
            return Err(DecisionLifecycleLedgerError::Integrity);
        }
        let bytes = inventory
            .total_bytes
            .checked_add(serde_json::to_vec(&plan.commit)?.len() as u64)
            .ok_or(DecisionLifecycleLedgerError::Capacity)?;
        let Self {
            root,
            _lock,
            config,
            owner,
            uncommitted_temporaries,
            ..
        } = ledger;
        Ok(DecisionLifecycleLedgerSnapshot {
            root,
            config,
            _lock,
            owner,
            head: plan.head,
            heads: vec![plan.head],
            stored_bytes: bytes,
            uncommitted_temporaries,
            schema: DECISION_LIFECYCLE_CONTINUATION_SCHEMA,
            continuation: SealState::default(),
            generation: predecessor.generation + 1,
        })
    }
}
