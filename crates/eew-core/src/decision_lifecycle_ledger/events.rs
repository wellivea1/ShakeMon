//! Exact recorded event-reference binding, independent of policy and source validity.

use super::{
    Commit, DecisionLifecycleLedgerError, DecisionLifecycleLedgerHead,
    DecisionLifecycleLedgerSnapshot, Operation, hash, name, read_commit,
};
use crate::{
    DecisionBasis, DecisionLifecycleCommand, EventLifecycleChange, EventLifecycleLedgerError,
    EventLifecycleLedgerHead, EventLifecycleLedgerSnapshot, EventLifecycleProducer,
    EventLifecycleRef, EventLifecycleState,
};
use eew_domain::{ContentHash, EvidenceClass};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};
use thiserror::Error;

#[cfg(test)]
mod tests;

pub const DECISION_EVENT_BINDING_SCHEMA: &str = "eew.local-decision.event-reference-binding/1";

#[derive(Clone, Copy, Debug, Serialize)]
pub struct DecisionEventBindingLimits {
    max_unique_event_refs: usize,
    deadline_millis: u64,
}
impl DecisionEventBindingLimits {
    pub fn new(
        max_unique_event_refs: usize,
        deadline_millis: u64,
    ) -> Result<Self, DecisionEventBindingError> {
        if !(1..=16_384).contains(&max_unique_event_refs)
            || !(1..=300_000).contains(&deadline_millis)
        {
            return Err(DecisionEventBindingError::InvalidLimits);
        }
        Ok(Self {
            max_unique_event_refs,
            deadline_millis,
        })
    }
}

#[derive(Debug, Error)]
pub enum DecisionEventBindingError {
    #[error("unsupported event-reference binding limits")]
    InvalidLimits,
    #[error("decision event-reference inventory exceeds its unique-reference limit")]
    ReferenceLimit,
    #[error("event-reference binding deadline exceeded")]
    Deadline,
    #[error(transparent)]
    DecisionLedger(#[from] DecisionLifecycleLedgerError),
    #[error(transparent)]
    EventLedger(#[from] EventLifecycleLedgerError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct DecisionReferencePosition {
    pub journal_generation: u8,
    pub commit_head: DecisionLifecycleLedgerHead,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionEventBindingStatus {
    Matched,
    MissingRevision,
    OutsideSuppliedEventAuthority,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DecisionEventRevisionMatch {
    pub event_journal_generation: u8,
    pub event_commit_head: EventLifecycleLedgerHead,
    /// Relative to this journal's supplied replay-verified acknowledgement prefix.
    /// A successor does not retroactively acknowledge an older journal's tail.
    pub emission_within_acknowledged_prefix: bool,
    pub producer: EventLifecycleProducer,
    pub record_schema_version: String,
    /// Raw SHA-256 of the exact released Rust record serialization, not JCS or a signature.
    pub canonical_record_sha256: ContentHash,
    pub evidence_class: EvidenceClass,
    pub state_as_recorded: EventLifecycleState,
    pub change_as_recorded: EventLifecycleChange,
    pub clock_epoch_sha256: ContentHash,
}

#[derive(Clone, Debug, Serialize)]
pub struct DecisionEventBindingResult {
    pub reference: EventLifecycleRef,
    pub first_decision_occurrence: DecisionReferencePosition,
    pub last_decision_occurrence: DecisionReferencePosition,
    /// Submitted bases and emitted revision bases; checkpoint copies are excluded.
    /// These counts are bookkeeping, not scientific exposure or outcome metrics.
    pub submitted_basis_occurrences: u64,
    pub emitted_basis_occurrences: u64,
    pub status: DecisionEventBindingStatus,
    pub matched_revision: Option<DecisionEventRevisionMatch>,
}

#[derive(Clone, Debug, Serialize)]
pub struct DecisionEventBindingReport {
    pub schema_version: &'static str,
    pub reference_profile: &'static str,
    pub scope: &'static str,
    pub limits: DecisionEventBindingLimits,
    pub decision_journals: usize,
    pub event_journals: usize,
    pub decision_commits_scanned: usize,
    pub event_commits_scanned: usize,
    pub decision_evidence_class: EvidenceClass,
    pub event_evidence_class: EvidenceClass,
    pub supplied_event_authority_sha256: ContentHash,
    pub all_event_references_matched: bool,
    pub all_matches_within_acknowledged_prefixes: bool,
    pub references: Vec<DecisionEventBindingResult>,
}

fn add_basis(
    inventory: &mut BTreeMap<EventLifecycleRef, DecisionEventBindingResult>,
    basis: &DecisionBasis,
    position: DecisionReferencePosition,
    emitted: bool,
    limits: DecisionEventBindingLimits,
    event_authority: ContentHash,
) -> Result<(), DecisionEventBindingError> {
    for reference in &basis.event_refs {
        let row = inventory
            .entry(*reference)
            .or_insert_with(|| DecisionEventBindingResult {
                reference: *reference,
                first_decision_occurrence: position,
                last_decision_occurrence: position,
                submitted_basis_occurrences: 0,
                emitted_basis_occurrences: 0,
                status: if reference.event_id.authority_sha256 == event_authority {
                    DecisionEventBindingStatus::MissingRevision
                } else {
                    DecisionEventBindingStatus::OutsideSuppliedEventAuthority
                },
                matched_revision: None,
            });
        row.last_decision_occurrence = position;
        if emitted {
            row.emitted_basis_occurrences += 1;
        } else {
            row.submitted_basis_occurrences += 1;
        }
        if inventory.len() > limits.max_unique_event_refs {
            return Err(DecisionEventBindingError::ReferenceLimit);
        }
    }
    Ok(())
}

impl DecisionLifecycleLedgerSnapshot {
    /// Resolve every recorded event reference against explicit stopped event history.
    /// Both chains are complete, oldest-to-newest, and retain their writer locks.
    /// The supplied per-journal event heads must belong to the verified histories;
    /// a registered backend also verifies their acknowledgement control records.
    /// No clock, acknowledgement, cache, policy or scientific validity is changed.
    pub fn verify_event_references(
        &self,
        decision_predecessors: &[&Self],
        event_journals: &[(&EventLifecycleLedgerSnapshot, EventLifecycleLedgerHead)],
        limits: DecisionEventBindingLimits,
    ) -> Result<DecisionEventBindingReport, DecisionEventBindingError> {
        self.verify_event_references_started(
            decision_predecessors,
            event_journals,
            limits,
            Instant::now(),
        )
    }

    fn verify_event_references_started(
        &self,
        decision_predecessors: &[&Self],
        event_journals: &[(&EventLifecycleLedgerSnapshot, EventLifecycleLedgerHead)],
        limits: DecisionEventBindingLimits,
        started: Instant,
    ) -> Result<DecisionEventBindingReport, DecisionEventBindingError> {
        let check_deadline = || {
            if started.elapsed() >= Duration::from_millis(limits.deadline_millis) {
                Err(DecisionEventBindingError::Deadline)
            } else {
                Ok(())
            }
        };
        check_deadline()?;
        let decisions = self.retained_journals(decision_predecessors)?;
        let (last_event, _) = event_journals
            .last()
            .ok_or(EventLifecycleLedgerError::PredecessorRequired)?;
        let previous_events = event_journals[..event_journals.len() - 1]
            .iter()
            .map(|(journal, _)| *journal)
            .collect::<Vec<_>>();
        let _verified_chain = last_event.retained_journals(&previous_events)?;
        for (journal, acknowledged) in event_journals {
            if !journal.contains_head(*acknowledged) {
                return Err(EventLifecycleLedgerError::Integrity.into());
            }
        }
        let event_authority = last_event.owner().authority_sha256();
        let mut inventory = BTreeMap::new();
        let mut decision_commits_scanned = 0;
        for journal in &decisions {
            for head in &journal.heads {
                check_deadline()?;
                let bytes = read_commit(&journal.root.join(name(head.sequence)))?;
                if hash(&bytes) != head.commit_sha256 {
                    return Err(DecisionLifecycleLedgerError::Integrity.into());
                }
                let commit: Commit =
                    serde_json::from_slice(&bytes).map_err(DecisionLifecycleLedgerError::from)?;
                decision_commits_scanned += 1;
                let position = DecisionReferencePosition {
                    journal_generation: journal.generation,
                    commit_head: *head,
                };
                if let Operation::Command { command, .. } = &commit.operation {
                    let basis = match command {
                        DecisionLifecycleCommand::Issue(draft)
                        | DecisionLifecycleCommand::Revise { draft, .. } => Some(&draft.basis),
                        DecisionLifecycleCommand::Cancel { basis, .. } => Some(basis),
                        _ => None,
                    };
                    if let Some(basis) = basis {
                        add_basis(
                            &mut inventory,
                            basis,
                            position,
                            false,
                            limits,
                            event_authority,
                        )?;
                    }
                }
                for revision in &commit.revisions {
                    add_basis(
                        &mut inventory,
                        &revision.basis,
                        position,
                        true,
                        limits,
                        event_authority,
                    )?;
                }
            }
        }
        let mut event_commits_scanned = 0;
        for (journal, acknowledged) in event_journals {
            let mut batches = journal.retained_revision_batches();
            loop {
                check_deadline()?;
                let Some(batch) = batches.next() else {
                    break;
                };
                let batch = batch?;
                event_commits_scanned += 1;
                for revision in batch.revisions {
                    let Some(row) = inventory.get_mut(&revision.identity) else {
                        continue;
                    };
                    if row.matched_revision.is_some() {
                        return Err(EventLifecycleLedgerError::Integrity.into());
                    }
                    row.status = DecisionEventBindingStatus::Matched;
                    row.matched_revision = Some(DecisionEventRevisionMatch {
                        event_journal_generation: journal.generation(),
                        event_commit_head: batch.head,
                        emission_within_acknowledged_prefix: batch.head.sequence
                            <= acknowledged.sequence,
                        producer: batch.producer,
                        record_schema_version: revision.schema_version.clone(),
                        canonical_record_sha256: hash(&serde_json::to_vec(&revision)?),
                        evidence_class: revision.evidence_class,
                        state_as_recorded: revision.state,
                        change_as_recorded: revision.change,
                        clock_epoch_sha256: revision.clock_epoch_sha256,
                    });
                }
            }
        }
        check_deadline()?;
        let references = inventory.into_values().collect::<Vec<_>>();
        Ok(DecisionEventBindingReport {
            schema_version: DECISION_EVENT_BINDING_SCHEMA,
            reference_profile: "registered-event-lifecycle-revisions/1",
            scope: "all_replay_verified_retained_decision_and_event_journals_including_pruned_history_and_verified_tails",
            limits,
            decision_journals: decisions.len(),
            event_journals: event_journals.len(),
            decision_commits_scanned,
            event_commits_scanned,
            decision_evidence_class: self.owner.evidence_class(),
            event_evidence_class: last_event.owner().evidence_class(),
            supplied_event_authority_sha256: event_authority,
            all_event_references_matched: references
                .iter()
                .all(|row| row.status == DecisionEventBindingStatus::Matched),
            all_matches_within_acknowledged_prefixes: references.iter().all(|row| {
                row.matched_revision
                    .as_ref()
                    .is_some_and(|revision| revision.emission_within_acknowledged_prefix)
            }),
            references,
        })
    }
}
