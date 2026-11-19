//! Revisioned local-decision bookkeeping, independent of events and delivery.
//!
//! Trusted producers supply immutable policy/evaluation and applicability
//! references. Those evaluations own thresholds, probabilities, lead-time
//! distributions, disagreement and decision reasons. This component does not
//! evaluate their scientific validity, select a policy, or enable notifications
//! or protective action. Its revisions need a consuming immutable ledger.

use std::collections::BTreeMap;

use eew_domain::{
    ContentHash, DurationNanos, EvidenceClass, MonotonicTimestamp, ServerReceiptTimestamp,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{Clock, ClockError, ClockReading, EventLifecycleRef};

#[cfg(test)]
mod tests;

pub const DECISION_LIFECYCLE_RECORD_SCHEMA: &str = "eew.local-decision.revision/1";
pub const DECISION_LIFECYCLE_CHECKPOINT_SCHEMA: &str = "eew.local-decision.checkpoint/1";
pub const MAX_DECISION_LIFECYCLE_CHECKPOINT_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionLifecycleLimits {
    max_decisions: usize,
    max_targets: usize,
    max_evidence_refs: usize,
    max_event_refs: usize,
}

impl DecisionLifecycleLimits {
    pub fn new(
        max_decisions: usize,
        max_targets: usize,
        max_evidence_refs: usize,
        max_event_refs: usize,
    ) -> Result<Self, DecisionLifecycleError> {
        if !(1..=128).contains(&max_decisions)
            || !(1..=64).contains(&max_targets)
            || !(1..=64).contains(&max_evidence_refs)
            || max_event_refs > 16
        {
            return Err(DecisionLifecycleError::InvalidInput("unsupported limits"));
        }
        Ok(Self {
            max_decisions,
            max_targets,
            max_evidence_refs,
            max_event_refs,
        })
    }

    pub(crate) fn check_command_bounds(
        self,
        command: &DecisionLifecycleCommand,
    ) -> Result<(), DecisionLifecycleError> {
        let basis = match command {
            DecisionLifecycleCommand::Issue(draft)
            | DecisionLifecycleCommand::Revise { draft, .. } => Some(&draft.basis),
            DecisionLifecycleCommand::Cancel { basis, .. } => Some(basis),
            _ => None,
        };
        if basis.is_some_and(|basis| {
            basis.targets.len() > self.max_targets
                || basis.evidence_refs.len() > self.max_evidence_refs
                || basis.event_refs.len() > self.max_event_refs
        }) {
            return Err(DecisionLifecycleError::CapacityExceeded);
        }
        Ok(())
    }
}

/// A distinct identity type; event IDs are references rather than decision IDs.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LifecycleDecisionId {
    pub authority_sha256: ContentHash,
    pub sequence: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionLifecycleRef {
    pub decision_id: LifecycleDecisionId,
    pub revision: u64,
}

/// Metadata about the caller's policy, never an execution capability.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionPolicyClass {
    Human,
    FixedAsset,
    ProtectiveAction,
}

/// The identity and exact immutable configuration/geometry of an applicable
/// target. This cache contains no location or polygon inference.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionTargetRef {
    pub identity_sha256: ContentHash,
    pub snapshot_sha256: ContentHash,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionBasis {
    /// Exact policy profile/version defining the ordinal levels for this episode.
    pub policy_sha256: ContentHash,
    /// Immutable evaluation: reason/conditions, cost class, threshold/probability,
    /// lead-time distribution, scientific inputs and visible disagreement.
    pub evaluation_sha256: ContentHash,
    pub policy_class: DecisionPolicyClass,
    pub targets: Vec<DecisionTargetRef>,
    pub evidence_refs: Vec<ContentHash>,
    /// Empty is allowed for direct observed motion without an associated source.
    pub event_refs: Vec<EventLifecycleRef>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionDraft {
    pub basis: DecisionBasis,
    /// Positive ordinal defined by the referenced policy; no universal severity
    /// or probability meaning is inferred by this owner.
    pub level: u16,
    pub lease: DurationNanos,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionLifecycleState {
    Active,
    Cancelled,
    Expired,
}
impl DecisionLifecycleState {
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        !matches!(self, Self::Active)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionAction {
    Issue,
    Update,
    Escalate,
    Downgrade,
    ExpandTargets,
    ContractTargets,
    Cancel,
    Expire,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionRevisionCause {
    ProducerAction,
    LeaseExpired,
    ClockEpochChanged,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionLifecycleRecord {
    pub schema_version: String,
    pub identity: DecisionLifecycleRef,
    pub supersedes_revision: Option<u64>,
    pub state: DecisionLifecycleState,
    pub action: DecisionAction,
    pub cause: DecisionRevisionCause,
    pub evidence_class: EvidenceClass,
    pub basis: DecisionBasis,
    pub level: u16,
    /// Reported host UTC; never an expiry clock or a qualified data age.
    pub generated_at_utc: ServerReceiptTimestamp,
    pub generated_at_monotonic: MonotonicTimestamp,
    pub expires_at_monotonic: MonotonicTimestamp,
    pub clock_epoch_sha256: ContentHash,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum DecisionLifecycleCommand {
    Issue(DecisionDraft),
    Revise {
        expected: DecisionLifecycleRef,
        action: DecisionAction,
        draft: DecisionDraft,
    },
    Cancel {
        expected: DecisionLifecycleRef,
        basis: DecisionBasis,
    },
    ExpireDue,
    /// Reclaim a terminal cache entry only; historical revisions must be retained
    /// separately. Allocation survives pruning and restoration.
    PruneTerminal {
        expected: DecisionLifecycleRef,
    },
}

#[derive(Debug, Error)]
pub enum DecisionLifecycleError {
    #[error("invalid local-decision input: {0}")]
    InvalidInput(&'static str),
    #[error("local-decision capacity exceeded")]
    CapacityExceeded,
    #[error("unknown decision identity")]
    UnknownDecision,
    #[error("stale decision revision")]
    StaleRevision,
    #[error("decision action is not allowed")]
    InvalidTransition,
    #[error("decision lease has expired")]
    LeaseExpired,
    #[error("decision monotonic clock moved backwards")]
    ClockMovedBackwards,
    #[error("decision identity, revision or deadline overflow")]
    Overflow,
    #[error("decision checkpoint exceeds its byte bound")]
    CheckpointTooLarge,
    #[error(transparent)]
    Clock(#[from] ClockError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Checkpoint {
    schema_version: String,
    authority_sha256: ContentHash,
    clock_epoch_sha256: ContentHash,
    evidence_class: EvidenceClass,
    next_sequence: u64,
    last_processed_at: Option<MonotonicTimestamp>,
    records: Vec<DecisionLifecycleRecord>,
}

/// Latest-state owner, independent of event ownership and notification delivery.
/// A caller can clone, persist revisions/checkpoint, then adopt the candidate.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionLifecycleOwner {
    limits: DecisionLifecycleLimits,
    authority_sha256: ContentHash,
    clock_epoch_sha256: ContentHash,
    evidence_class: EvidenceClass,
    next_sequence: u64,
    last_processed_at: Option<MonotonicTimestamp>,
    records: BTreeMap<u64, DecisionLifecycleRecord>,
}

impl DecisionLifecycleOwner {
    /// Existing namespaces must restore their checkpoint, never reinitialize.
    #[must_use]
    pub fn new(
        authority_sha256: ContentHash,
        clock_epoch_sha256: ContentHash,
        evidence_class: EvidenceClass,
        limits: DecisionLifecycleLimits,
    ) -> Self {
        Self {
            limits,
            authority_sha256,
            clock_epoch_sha256,
            evidence_class,
            next_sequence: 1,
            last_processed_at: None,
            records: BTreeMap::new(),
        }
    }

    #[must_use]
    pub const fn authority_sha256(&self) -> ContentHash {
        self.authority_sha256
    }
    #[must_use]
    pub const fn evidence_class(&self) -> EvidenceClass {
        self.evidence_class
    }
    #[must_use]
    pub const fn recorded_clock_epoch_sha256(&self) -> ContentHash {
        self.clock_epoch_sha256
    }
    #[must_use]
    pub const fn last_processed_monotonic(&self) -> Option<MonotonicTimestamp> {
        self.last_processed_at
    }
    #[must_use]
    pub fn records(&self) -> impl ExactSizeIterator<Item = &DecisionLifecycleRecord> {
        self.records.values()
    }

    /// Allocation frontier retained even when a terminal identity is pruned.
    #[must_use]
    pub const fn next_decision_sequence(&self) -> u64 {
        self.next_sequence
    }
    #[must_use]
    pub fn record(&self, id: LifecycleDecisionId) -> Option<&DecisionLifecycleRecord> {
        if id.authority_sha256 != self.authority_sha256 {
            return None;
        }
        self.records.get(&id.sequence)
    }

    pub fn apply(
        &mut self,
        command: DecisionLifecycleCommand,
        clock: &dyn Clock,
    ) -> Result<Vec<DecisionLifecycleRecord>, DecisionLifecycleError> {
        self.apply_at(command, clock.now()?)
    }

    /// Explicitly stamped command seam for deterministic ledger/replay callers.
    pub fn apply_at(
        &mut self,
        command: DecisionLifecycleCommand,
        now: ClockReading,
    ) -> Result<Vec<DecisionLifecycleRecord>, DecisionLifecycleError> {
        self.check_clock(now)?;
        let mut candidate = self.clone();
        let revisions = candidate.apply_inner(command, now)?;
        candidate.last_processed_at = Some(now.monotonic);
        candidate.checkpoint_bytes()?;
        *self = candidate;
        Ok(revisions)
    }

    pub fn checkpoint_bytes(&self) -> Result<Vec<u8>, DecisionLifecycleError> {
        let bytes = serde_json::to_vec(&Checkpoint {
            schema_version: DECISION_LIFECYCLE_CHECKPOINT_SCHEMA.to_owned(),
            authority_sha256: self.authority_sha256,
            clock_epoch_sha256: self.clock_epoch_sha256,
            evidence_class: self.evidence_class,
            next_sequence: self.next_sequence,
            last_processed_at: self.last_processed_at,
            records: self.records.values().cloned().collect(),
        })?;
        if bytes.len() > MAX_DECISION_LIFECYCLE_CHECKPOINT_BYTES {
            return Err(DecisionLifecycleError::CheckpointTooLarge);
        }
        Ok(bytes)
    }

    /// Clock-free validation of recorded state. This establishes no custody,
    /// policy/scientific qualification, notification permission or present lease validity.
    pub fn read_recorded_checkpoint(
        bytes: &[u8],
        limits: DecisionLifecycleLimits,
    ) -> Result<Self, DecisionLifecycleError> {
        if bytes.len() > MAX_DECISION_LIFECYCLE_CHECKPOINT_BYTES {
            return Err(DecisionLifecycleError::CheckpointTooLarge);
        }
        let checkpoint: Checkpoint = serde_json::from_slice(bytes)?;
        if checkpoint.schema_version != DECISION_LIFECYCLE_CHECKPOINT_SCHEMA
            || checkpoint.next_sequence == 0
            || (checkpoint.next_sequence > 1 && checkpoint.last_processed_at.is_none())
            || checkpoint.records.len() > limits.max_decisions
        {
            return Err(DecisionLifecycleError::InvalidInput(
                "checkpoint header/capacity",
            ));
        }
        let mut owner = Self::new(
            checkpoint.authority_sha256,
            checkpoint.clock_epoch_sha256,
            checkpoint.evidence_class,
            limits,
        );
        owner.next_sequence = checkpoint.next_sequence;
        owner.last_processed_at = checkpoint.last_processed_at;
        let mut previous_sequence = 0;
        for record in checkpoint.records {
            owner.validate_record(&record)?;
            let sequence = record.identity.decision_id.sequence;
            if sequence <= previous_sequence {
                return Err(DecisionLifecycleError::InvalidInput(
                    "checkpoint record ordering/identity",
                ));
            }
            previous_sequence = sequence;
            owner.records.insert(sequence, record);
        }
        Ok(owner)
    }

    /// Validate a historical revision against this recorded authority,
    /// allocator, limits and clock boundary without applying it.
    pub fn validate_recorded_revision(
        &self,
        record: &DecisionLifecycleRecord,
    ) -> Result<(), DecisionLifecycleError> {
        self.validate_record(record)
    }

    /// New process epochs conservatively expire every active decision. Downtime
    /// is not estimated from host UTC; terminal records and allocation survive.
    pub fn restore_checkpoint(
        bytes: &[u8],
        limits: DecisionLifecycleLimits,
        clock_epoch_sha256: ContentHash,
        clock: &dyn Clock,
    ) -> Result<(Self, Vec<DecisionLifecycleRecord>), DecisionLifecycleError> {
        let mut owner = Self::read_recorded_checkpoint(bytes, limits)?;
        let now = clock.now()?;
        let changed = owner.clock_epoch_sha256 != clock_epoch_sha256;
        if !changed {
            owner.check_clock(now)?;
        }
        owner.clock_epoch_sha256 = clock_epoch_sha256;
        let revisions = owner.expire(now, changed)?;
        owner.last_processed_at = Some(now.monotonic);
        owner.checkpoint_bytes()?;
        Ok((owner, revisions))
    }

    fn check_clock(&self, now: ClockReading) -> Result<(), DecisionLifecycleError> {
        if self
            .last_processed_at
            .is_some_and(|last| now.monotonic < last)
        {
            return Err(DecisionLifecycleError::ClockMovedBackwards);
        }
        Ok(())
    }

    fn basis(&self, mut basis: DecisionBasis) -> Result<DecisionBasis, DecisionLifecycleError> {
        if basis.targets.is_empty()
            || basis.evidence_refs.is_empty()
            || basis.targets.len() > self.limits.max_targets
            || basis.evidence_refs.len() > self.limits.max_evidence_refs
            || basis.event_refs.len() > self.limits.max_event_refs
        {
            return Err(DecisionLifecycleError::CapacityExceeded);
        }
        basis.targets.sort_unstable();
        basis.evidence_refs.sort_unstable();
        basis.event_refs.sort_unstable();
        if basis
            .targets
            .windows(2)
            .any(|pair| pair[0].identity_sha256 == pair[1].identity_sha256)
            || basis
                .evidence_refs
                .windows(2)
                .any(|pair| pair[0] == pair[1])
            || basis
                .event_refs
                .windows(2)
                .any(|pair| pair[0].event_id == pair[1].event_id)
            || basis
                .event_refs
                .iter()
                .any(|reference| reference.event_id.sequence == 0 || reference.revision == 0)
        {
            return Err(DecisionLifecycleError::InvalidInput(
                "duplicate or invalid reference",
            ));
        }
        Ok(basis)
    }

    fn deadline(
        now: ClockReading,
        draft: &DecisionDraft,
    ) -> Result<MonotonicTimestamp, DecisionLifecycleError> {
        if draft.level == 0 || draft.lease.nanos() == 0 {
            return Err(DecisionLifecycleError::InvalidInput("zero level or lease"));
        }
        now.monotonic
            .nanos()
            .checked_add(draft.lease.nanos())
            .map(MonotonicTimestamp::from_nanos)
            .ok_or(DecisionLifecycleError::Overflow)
    }

    fn current(
        &self,
        expected: DecisionLifecycleRef,
    ) -> Result<&DecisionLifecycleRecord, DecisionLifecycleError> {
        let record = self
            .record(expected.decision_id)
            .ok_or(DecisionLifecycleError::UnknownDecision)?;
        if record.identity != expected {
            return Err(DecisionLifecycleError::StaleRevision);
        }
        Ok(record)
    }
    fn live(
        &self,
        expected: DecisionLifecycleRef,
        now: ClockReading,
    ) -> Result<&DecisionLifecycleRecord, DecisionLifecycleError> {
        let record = self.current(expected)?;
        if record.state.is_terminal() {
            return Err(DecisionLifecycleError::InvalidTransition);
        }
        if now.monotonic >= record.expires_at_monotonic {
            return Err(DecisionLifecycleError::LeaseExpired);
        }
        Ok(record)
    }

    fn advance(
        record: &mut DecisionLifecycleRecord,
        now: ClockReading,
        epoch: ContentHash,
    ) -> Result<(), DecisionLifecycleError> {
        let previous = record.identity.revision;
        record.identity.revision = previous
            .checked_add(1)
            .ok_or(DecisionLifecycleError::Overflow)?;
        record.supersedes_revision = Some(previous);
        record.generated_at_utc = now.utc;
        record.generated_at_monotonic = now.monotonic;
        record.clock_epoch_sha256 = epoch;
        Ok(())
    }

    fn compatible_policy(prior: &DecisionBasis, next: &DecisionBasis) -> bool {
        prior.policy_sha256 == next.policy_sha256 && prior.policy_class == next.policy_class
    }
    fn same_target_ids(prior: &DecisionBasis, next: &DecisionBasis) -> bool {
        prior
            .targets
            .iter()
            .map(|target| target.identity_sha256)
            .eq(next.targets.iter().map(|target| target.identity_sha256))
    }
    fn strict_subset(subset: &[DecisionTargetRef], superset: &[DecisionTargetRef]) -> bool {
        subset.len() < superset.len()
            && subset
                .iter()
                .all(|target| superset.binary_search(target).is_ok())
    }

    fn apply_inner(
        &mut self,
        command: DecisionLifecycleCommand,
        now: ClockReading,
    ) -> Result<Vec<DecisionLifecycleRecord>, DecisionLifecycleError> {
        match command {
            DecisionLifecycleCommand::Issue(draft) => {
                if self.records.len() >= self.limits.max_decisions {
                    return Err(DecisionLifecycleError::CapacityExceeded);
                }
                let deadline = Self::deadline(now, &draft)?;
                let basis = self.basis(draft.basis)?;
                let sequence = self.next_sequence;
                self.next_sequence = sequence
                    .checked_add(1)
                    .ok_or(DecisionLifecycleError::Overflow)?;
                let record = DecisionLifecycleRecord {
                    schema_version: DECISION_LIFECYCLE_RECORD_SCHEMA.to_owned(),
                    identity: DecisionLifecycleRef {
                        decision_id: LifecycleDecisionId {
                            authority_sha256: self.authority_sha256,
                            sequence,
                        },
                        revision: 1,
                    },
                    supersedes_revision: None,
                    state: DecisionLifecycleState::Active,
                    action: DecisionAction::Issue,
                    cause: DecisionRevisionCause::ProducerAction,
                    evidence_class: self.evidence_class,
                    basis,
                    level: draft.level,
                    generated_at_utc: now.utc,
                    generated_at_monotonic: now.monotonic,
                    expires_at_monotonic: deadline,
                    clock_epoch_sha256: self.clock_epoch_sha256,
                };
                self.records.insert(sequence, record.clone());
                Ok(vec![record])
            }
            DecisionLifecycleCommand::Revise {
                expected,
                action,
                draft,
            } => {
                let deadline = Self::deadline(now, &draft)?;
                let basis = self.basis(draft.basis)?;
                let prior = self.live(expected, now)?;
                if !Self::compatible_policy(&prior.basis, &basis) {
                    return Err(DecisionLifecycleError::InvalidInput(
                        "policy version/class changed within an episode",
                    ));
                }
                let allowed = match action {
                    DecisionAction::Update => {
                        draft.level == prior.level && Self::same_target_ids(&prior.basis, &basis)
                    }
                    DecisionAction::Escalate => {
                        draft.level > prior.level && Self::same_target_ids(&prior.basis, &basis)
                    }
                    DecisionAction::Downgrade => {
                        draft.level < prior.level && Self::same_target_ids(&prior.basis, &basis)
                    }
                    DecisionAction::ExpandTargets => {
                        draft.level == prior.level
                            && Self::strict_subset(&prior.basis.targets, &basis.targets)
                    }
                    DecisionAction::ContractTargets => {
                        draft.level == prior.level
                            && Self::strict_subset(&basis.targets, &prior.basis.targets)
                    }
                    _ => false,
                };
                if !allowed {
                    return Err(DecisionLifecycleError::InvalidTransition);
                }
                let record = self
                    .records
                    .get_mut(&expected.decision_id.sequence)
                    .ok_or(DecisionLifecycleError::UnknownDecision)?;
                Self::advance(record, now, self.clock_epoch_sha256)?;
                record.action = action;
                record.basis = basis;
                record.level = draft.level;
                record.expires_at_monotonic = deadline;
                Ok(vec![record.clone()])
            }
            DecisionLifecycleCommand::Cancel { expected, basis } => {
                let basis = self.basis(basis)?;
                let prior = self.live(expected, now)?;
                if !Self::compatible_policy(&prior.basis, &basis)
                    || !Self::same_target_ids(&prior.basis, &basis)
                {
                    return Err(DecisionLifecycleError::InvalidTransition);
                }
                let record = self
                    .records
                    .get_mut(&expected.decision_id.sequence)
                    .ok_or(DecisionLifecycleError::UnknownDecision)?;
                Self::advance(record, now, self.clock_epoch_sha256)?;
                record.state = DecisionLifecycleState::Cancelled;
                record.action = DecisionAction::Cancel;
                record.basis = basis;
                Ok(vec![record.clone()])
            }
            DecisionLifecycleCommand::ExpireDue => self.expire(now, false),
            DecisionLifecycleCommand::PruneTerminal { expected } => {
                if !self.current(expected)?.state.is_terminal() {
                    return Err(DecisionLifecycleError::InvalidTransition);
                }
                self.records.remove(&expected.decision_id.sequence);
                Ok(vec![])
            }
        }
    }

    fn expire(
        &mut self,
        now: ClockReading,
        changed_epoch: bool,
    ) -> Result<Vec<DecisionLifecycleRecord>, DecisionLifecycleError> {
        let mut revisions = vec![];
        for record in self.records.values_mut() {
            if !record.state.is_terminal()
                && (changed_epoch || now.monotonic >= record.expires_at_monotonic)
            {
                Self::advance(record, now, self.clock_epoch_sha256)?;
                record.state = DecisionLifecycleState::Expired;
                record.action = DecisionAction::Expire;
                record.cause = if changed_epoch {
                    DecisionRevisionCause::ClockEpochChanged
                } else {
                    DecisionRevisionCause::LeaseExpired
                };
                record.expires_at_monotonic = now.monotonic;
                revisions.push(record.clone());
            }
        }
        Ok(revisions)
    }

    fn validate_record(
        &self,
        record: &DecisionLifecycleRecord,
    ) -> Result<(), DecisionLifecycleError> {
        let id = record.identity;
        if record.schema_version != DECISION_LIFECYCLE_RECORD_SCHEMA
            || id.decision_id.authority_sha256 != self.authority_sha256
            || id.decision_id.sequence == 0
            || id.decision_id.sequence >= self.next_sequence
            || id.revision == 0
            || record.evidence_class != self.evidence_class
            || record.level == 0
            || record.supersedes_revision
                != if id.revision == 1 {
                    None
                } else {
                    Some(id.revision - 1)
                }
            || self.basis(record.basis.clone())? != record.basis
        {
            return Err(DecisionLifecycleError::InvalidInput(
                "checkpoint revision/reference invariant",
            ));
        }
        let action_valid = match record.state {
            DecisionLifecycleState::Active => {
                record.cause == DecisionRevisionCause::ProducerAction
                    && if id.revision == 1 {
                        record.action == DecisionAction::Issue
                    } else {
                        matches!(
                            record.action,
                            DecisionAction::Update
                                | DecisionAction::Escalate
                                | DecisionAction::Downgrade
                                | DecisionAction::ExpandTargets
                                | DecisionAction::ContractTargets
                        )
                    }
            }
            DecisionLifecycleState::Cancelled => {
                id.revision > 1
                    && record.action == DecisionAction::Cancel
                    && record.cause == DecisionRevisionCause::ProducerAction
            }
            DecisionLifecycleState::Expired => {
                id.revision > 1
                    && record.action == DecisionAction::Expire
                    && record.cause != DecisionRevisionCause::ProducerAction
            }
        };
        let deadline_valid = if record.state == DecisionLifecycleState::Expired {
            record.expires_at_monotonic <= record.generated_at_monotonic
        } else {
            record.expires_at_monotonic > record.generated_at_monotonic
        };
        if !action_valid
            || !deadline_valid
            || (record.clock_epoch_sha256 == self.clock_epoch_sha256
                && !self
                    .last_processed_at
                    .is_some_and(|last| last >= record.generated_at_monotonic))
            || (!record.state.is_terminal() && record.clock_epoch_sha256 != self.clock_epoch_sha256)
        {
            return Err(DecisionLifecycleError::InvalidInput(
                "checkpoint state/clock invariant",
            ));
        }
        Ok(())
    }
}
