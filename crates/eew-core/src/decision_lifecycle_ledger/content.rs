//! Opt-in byte verification for references in every replay-verified retained commit.
//!
//! The caller declares a flat local raw-SHA-256 artifact profile. Content matching
//! establishes the bytes read, not custody, schema meaning, policy/science validity
//! or logical target/event identities. This reader never writes or adopts state.

use super::{
    Commit, DecisionLifecycleLedgerError, DecisionLifecycleLedgerSnapshot, Operation, hash, name,
    read_commit,
};
use crate::{DecisionBasis, DecisionLifecycleCommand, EventLifecycleRef};
use eew_domain::ContentHash;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::Read,
    path::Path,
    time::{Duration, Instant},
};
use thiserror::Error;

#[cfg(test)]
mod tests;

pub const DECISION_REFERENCE_CHAIN_CONTENT_SCHEMA: &str = "eew.local-decision.reference-content/2";

pub const DECISION_REFERENCE_CONTENT_SCHEMA: &str = "eew.local-decision.reference-content/1";

#[derive(Clone, Copy, Debug, Serialize)]
pub struct DecisionReferenceContentLimits {
    max_unique_references: usize,
    max_object_bytes: u64,
    max_total_content_bytes: u64,
    deadline_millis: u64,
}
impl DecisionReferenceContentLimits {
    pub fn new(
        max_unique_references: usize,
        max_object_bytes: u64,
        max_total_content_bytes: u64,
        deadline_millis: u64,
    ) -> Result<Self, DecisionReferenceContentError> {
        if !(1..=65_536).contains(&max_unique_references)
            || !(1..=1_073_741_824).contains(&max_object_bytes)
            || !(1..=4_294_967_296).contains(&max_total_content_bytes)
            || !(1..=300_000).contains(&deadline_millis)
        {
            return Err(DecisionReferenceContentError::InvalidLimits);
        }
        Ok(Self {
            max_unique_references,
            max_object_bytes,
            max_total_content_bytes,
            deadline_millis,
        })
    }
}

#[derive(Debug, Error)]
pub enum DecisionReferenceContentError {
    #[error("unsupported decision reference-content limits")]
    InvalidLimits,
    #[error("decision reference inventory exceeds its unique-reference limit")]
    ReferenceLimit,
    #[error("decision reference inventory deadline exceeded")]
    InventoryDeadline,
    #[error("reference artifact root must be an existing regular directory")]
    InvalidRoot,
    #[error("reference artifact root cannot be resolved or inspected")]
    RootIo,
    #[error(transparent)]
    Ledger(#[from] DecisionLifecycleLedgerError),
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionReferenceRole {
    ProducerSoftware,
    ProducerConfiguration,
    Policy,
    Evaluation,
    TargetSnapshot,
    Evidence,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionReferenceContentStatus {
    Matched,
    Missing,
    HashMismatch,
    NonRegularObject,
    ObjectTooLarge,
    TotalByteLimit,
    Deadline,
    ReadFailure,
    ChangedDuringRead,
}
#[derive(Clone, Debug, Serialize)]
pub struct DecisionReferenceContentResult {
    pub sha256: ContentHash,
    pub roles: BTreeSet<DecisionReferenceRole>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_journal_generation: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_journal_generation: Option<u8>,
    pub first_commit_sequence: u64,
    pub last_commit_sequence: u64,
    /// Producer fields, submitted bases and emitted revision bases; repeated
    /// checkpoint copies are not counted. This is not a scientific denominator.
    pub recorded_occurrences: u64,
    pub status: DecisionReferenceContentStatus,
    pub bytes_read: u64,
    pub actual_sha256: Option<ContentHash>,
}
#[derive(Clone, Debug, Serialize)]
pub struct DecisionReferenceContentReport {
    pub schema_version: &'static str,
    pub content_hash_profile: &'static str,
    pub scope: &'static str,
    pub limits: DecisionReferenceContentLimits,
    pub retained_commits: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retained_journals: Option<usize>,
    pub all_content_digests_match: bool,
    pub total_content_bytes_read: u64,
    pub references: Vec<DecisionReferenceContentResult>,
    pub unverified_target_identities: BTreeSet<ContentHash>,
    pub unverified_event_revisions: BTreeSet<EventLifecycleRef>,
}

#[derive(Default)]
struct Inventory {
    contents: BTreeMap<ContentHash, DecisionReferenceContentResult>,
    targets: BTreeSet<ContentHash>,
    events: BTreeSet<EventLifecycleRef>,
}
impl Inventory {
    fn check_bound(
        &self,
        limits: DecisionReferenceContentLimits,
    ) -> Result<(), DecisionReferenceContentError> {
        if self.contents.len() + self.targets.len() + self.events.len()
            > limits.max_unique_references
        {
            return Err(DecisionReferenceContentError::ReferenceLimit);
        }
        Ok(())
    }
    fn add(
        &mut self,
        sha256: ContentHash,
        role: DecisionReferenceRole,
        sequence: u64,
        generation: Option<u8>,
        limits: DecisionReferenceContentLimits,
    ) -> Result<(), DecisionReferenceContentError> {
        let row = self
            .contents
            .entry(sha256)
            .or_insert_with(|| DecisionReferenceContentResult {
                sha256,
                roles: BTreeSet::new(),
                first_journal_generation: generation,
                last_journal_generation: generation,
                first_commit_sequence: sequence,
                last_commit_sequence: sequence,
                recorded_occurrences: 0,
                status: DecisionReferenceContentStatus::Missing,
                bytes_read: 0,
                actual_sha256: None,
            });
        row.roles.insert(role);
        row.last_commit_sequence = sequence;
        row.last_journal_generation = generation;
        row.recorded_occurrences += 1;
        self.check_bound(limits)
    }
    fn basis(
        &mut self,
        basis: &DecisionBasis,
        sequence: u64,
        generation: Option<u8>,
        limits: DecisionReferenceContentLimits,
    ) -> Result<(), DecisionReferenceContentError> {
        self.add(
            basis.policy_sha256,
            DecisionReferenceRole::Policy,
            sequence,
            generation,
            limits,
        )?;
        self.add(
            basis.evaluation_sha256,
            DecisionReferenceRole::Evaluation,
            sequence,
            generation,
            limits,
        )?;
        for target in &basis.targets {
            self.targets.insert(target.identity_sha256);
            self.add(
                target.snapshot_sha256,
                DecisionReferenceRole::TargetSnapshot,
                sequence,
                generation,
                limits,
            )?;
        }
        for evidence in &basis.evidence_refs {
            self.add(
                *evidence,
                DecisionReferenceRole::Evidence,
                sequence,
                generation,
                limits,
            )?;
        }
        for event in &basis.event_refs {
            self.events.insert(*event);
            self.check_bound(limits)?;
        }
        Ok(())
    }
}

impl DecisionLifecycleLedgerSnapshot {
    /// Check raw SHA-256 artifact bytes in `<lowercase sha256>.bin` files.
    /// Includes genesis/all historical producers, submitted bases and every
    /// emitted revision, including pruned decisions and the verified later tail.
    /// The snapshot's writer lock remains held. Deadlines are checked between
    /// local reads; blocking filesystem calls have no hard cancellation guarantee.
    pub fn verify_reference_content(
        &self,
        artifact_root: &Path,
        limits: DecisionReferenceContentLimits,
    ) -> Result<DecisionReferenceContentReport, DecisionReferenceContentError> {
        self.verify_reference_content_started(artifact_root, limits, Instant::now())
    }
    /// Audit every retained journal under its held writer lock. Omitting a
    /// predecessor from a continued journal is an error, never a partial success.
    pub fn verify_reference_content_with_predecessors(
        &self,
        artifact_root: &Path,
        limits: DecisionReferenceContentLimits,
        predecessors: &[&Self],
    ) -> Result<DecisionReferenceContentReport, DecisionReferenceContentError> {
        self.verify_reference_content_scoped(artifact_root, limits, Instant::now(), predecessors)
    }
    fn verify_reference_content_started(
        &self,
        artifact_root: &Path,
        limits: DecisionReferenceContentLimits,
        started: Instant,
    ) -> Result<DecisionReferenceContentReport, DecisionReferenceContentError> {
        self.verify_reference_content_scoped(artifact_root, limits, started, &[])
    }
    fn verify_reference_content_scoped(
        &self,
        artifact_root: &Path,
        limits: DecisionReferenceContentLimits,
        started: Instant,
        predecessors: &[&Self],
    ) -> Result<DecisionReferenceContentReport, DecisionReferenceContentError> {
        if predecessors.len() != usize::from(self.generation) {
            return Err(DecisionLifecycleLedgerError::PredecessorRequired.into());
        }
        let journals = predecessors
            .iter()
            .copied()
            .chain(std::iter::once(self))
            .collect::<Vec<_>>();
        for (generation, journal) in journals.iter().enumerate() {
            if usize::from(journal.generation) != generation {
                return Err(DecisionLifecycleLedgerError::Integrity.into());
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
        let metadata = fs::symlink_metadata(artifact_root)
            .map_err(|_| DecisionReferenceContentError::RootIo)?;
        if !metadata.file_type().is_dir() {
            return Err(DecisionReferenceContentError::InvalidRoot);
        }
        let root = artifact_root
            .canonicalize()
            .map_err(|_| DecisionReferenceContentError::RootIo)?;
        let expired = || started.elapsed() >= Duration::from_millis(limits.deadline_millis);
        let mut inventory = Inventory::default();
        for journal in &journals {
            let generation = (journals.len() > 1).then_some(journal.generation);
            for head in &journal.heads {
                if expired() {
                    return Err(DecisionReferenceContentError::InventoryDeadline);
                }
                let bytes = read_commit(&journal.root.join(name(head.sequence)))?;
                if hash(&bytes) != head.commit_sha256 {
                    return Err(DecisionLifecycleLedgerError::Integrity.into());
                }
                let commit: Commit =
                    serde_json::from_slice(&bytes).map_err(DecisionLifecycleLedgerError::from)?;
                inventory.add(
                    commit.producer.software_sha256,
                    DecisionReferenceRole::ProducerSoftware,
                    head.sequence,
                    generation,
                    limits,
                )?;
                inventory.add(
                    commit.producer.configuration_sha256,
                    DecisionReferenceRole::ProducerConfiguration,
                    head.sequence,
                    generation,
                    limits,
                )?;
                if let Operation::Command { command, .. } = &commit.operation {
                    match command {
                        DecisionLifecycleCommand::Issue(draft)
                        | DecisionLifecycleCommand::Revise { draft, .. } => {
                            inventory.basis(&draft.basis, head.sequence, generation, limits)?
                        }
                        DecisionLifecycleCommand::Cancel { basis, .. } => {
                            inventory.basis(basis, head.sequence, generation, limits)?
                        }
                        _ => {}
                    }
                }
                for revision in &commit.revisions {
                    inventory.basis(&revision.basis, head.sequence, generation, limits)?;
                }
            }
        }
        let mut bytes_read = 0;
        let mut references = Vec::with_capacity(inventory.contents.len());
        for mut row in inventory.contents.into_values() {
            let (status, bytes, actual) = read_content(
                &root.join(format!("{}.bin", row.sha256.to_hex())),
                row.sha256,
                limits,
                limits.max_total_content_bytes - bytes_read,
                &expired,
            );
            row.status = status;
            row.bytes_read = bytes;
            row.actual_sha256 = actual;
            bytes_read += bytes;
            references.push(row);
        }
        Ok(DecisionReferenceContentReport {
            schema_version: if journals.len() > 1 {
                DECISION_REFERENCE_CHAIN_CONTENT_SCHEMA
            } else {
                DECISION_REFERENCE_CONTENT_SCHEMA
            },
            content_hash_profile: "raw-sha256-bytes/1",
            scope: if journals.len() > 1 {
                "all_replay_verified_retained_journals_including_pruned_history_and_verified_tail"
            } else {
                "all_replay_verified_retained_commits_including_pruned_history_and_verified_tail"
            },
            limits,
            retained_commits: journals.iter().map(|journal| journal.heads.len()).sum(),
            retained_journals: (journals.len() > 1).then_some(journals.len()),
            all_content_digests_match: references
                .iter()
                .all(|row| row.status == DecisionReferenceContentStatus::Matched),
            total_content_bytes_read: bytes_read,
            references,
            unverified_target_identities: inventory.targets,
            unverified_event_revisions: inventory.events,
        })
    }
}

fn read_content(
    path: &Path,
    expected: ContentHash,
    limits: DecisionReferenceContentLimits,
    remaining_total: u64,
    expired: &impl Fn() -> bool,
) -> (DecisionReferenceContentStatus, u64, Option<ContentHash>) {
    use DecisionReferenceContentStatus as Status;
    if expired() {
        return (Status::Deadline, 0, None);
    }
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return (Status::Missing, 0, None);
        }
        Err(_) => return (Status::ReadFailure, 0, None),
    };
    if !metadata.file_type().is_file() {
        return (Status::NonRegularObject, 0, None);
    }
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(_) => return (Status::ReadFailure, 0, None),
    };
    let before = match file.metadata() {
        Ok(metadata) if metadata.file_type().is_file() => metadata,
        _ => return (Status::NonRegularObject, 0, None),
    };
    let size = before.len();
    if size > limits.max_object_bytes {
        return (Status::ObjectTooLarge, 0, None);
    }
    if size > remaining_total {
        return (Status::TotalByteLimit, 0, None);
    }
    let (status, bytes, actual) = hash_content_reader(&mut file, expected, size, expired);
    if status == Status::Matched || status == Status::HashMismatch {
        let after = match file.metadata() {
            Ok(metadata) => metadata,
            Err(_) => return (Status::ReadFailure, bytes, actual),
        };
        if after.len() != size || after.modified().ok() != before.modified().ok() {
            return (Status::ChangedDuringRead, bytes, actual);
        }
    }
    (status, bytes, actual)
}

fn hash_content_reader(
    reader: &mut impl Read,
    expected: ContentHash,
    size: u64,
    expired: &impl Fn() -> bool,
) -> (DecisionReferenceContentStatus, u64, Option<ContentHash>) {
    use DecisionReferenceContentStatus as Status;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    let mut bytes = 0;
    while bytes < size {
        if expired() {
            return (Status::Deadline, bytes, None);
        }
        let count =
            usize::try_from((size - bytes).min(buffer.len() as u64)).unwrap_or(buffer.len());
        let read = match reader.read(&mut buffer[..count]) {
            Ok(0) | Err(_) => return (Status::ReadFailure, bytes, None),
            Ok(read) => read,
        };
        hasher.update(&buffer[..read]);
        bytes += read as u64;
    }
    if expired() {
        return (Status::Deadline, bytes, None);
    }
    let actual = ContentHash::from_bytes(hasher.finalize().into());
    (
        if actual == expected {
            Status::Matched
        } else {
            Status::HashMismatch
        },
        bytes,
        Some(actual),
    )
}
