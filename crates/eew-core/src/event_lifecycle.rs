//! Bounded event identity and lifecycle bookkeeping, separate from alert action.
//!
//! Callers supply references to immutable association evidence. This owner does
//! not score picks, locate sources, estimate magnitude, or authorize warnings.
//! Returned revisions must be retained by the consuming decision ledger; this
//! cache keeps only the latest revision. Split/merge create new identities.

use std::collections::{BTreeMap, BTreeSet};

use eew_domain::{
    ContentHash, DurationNanos, EvidenceClass, MonotonicTimestamp, ServerReceiptTimestamp,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{Clock, ClockError, ClockReading};

#[cfg(test)]
mod tests;

pub const EVENT_LIFECYCLE_RECORD_SCHEMA: &str = "eew.event-lifecycle.revision/1";
pub const EVENT_LIFECYCLE_CHECKPOINT_SCHEMA: &str = "eew.event-lifecycle.checkpoint/1";
pub const MAX_EVENT_LIFECYCLE_CHECKPOINT_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EventLifecycleLimits {
    max_events: usize,
    max_evidence_refs: usize,
    max_lineage_refs: usize,
}

impl EventLifecycleLimits {
    pub fn new(
        max_events: usize,
        max_evidence_refs: usize,
        max_lineage_refs: usize,
    ) -> Result<Self, EventLifecycleError> {
        if !(1..=128).contains(&max_events)
            || !(1..=64).contains(&max_evidence_refs)
            || !(2..=16).contains(&max_lineage_refs)
        {
            return Err(EventLifecycleError::InvalidInput(
                "lifecycle limits exceed supported bounds",
            ));
        }
        Ok(Self {
            max_events,
            max_evidence_refs,
            max_lineage_refs,
        })
    }
}

/// Authority namespace plus a never-reused sequence, retained across recovery.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LifecycleEventId {
    pub authority_sha256: ContentHash,
    pub sequence: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EventLifecycleRef {
    pub event_id: LifecycleEventId,
    pub revision: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EventLifecycleState {
    Tentative,
    Active,
    Stable,
    Finalized,
    Cancelled,
    Superseded,
    Retired,
    Expired,
}

impl EventLifecycleState {
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Cancelled | Self::Superseded | Self::Retired | Self::Expired
        )
    }

    const fn may_revise(self) -> bool {
        matches!(self, Self::Tentative | Self::Active | Self::Stable)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EventLifecycleChange {
    Birth,
    EvidenceRevised,
    StateChanged,
    Split,
    Merge,
    Supersession,
    LeaseExpired,
    ClockEpochChanged,
}

/// An immutable statement about event bookkeeping, not a source solution.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EventLifecycleRecord {
    pub schema_version: String,
    pub identity: EventLifecycleRef,
    pub supersedes_revision: Option<u64>,
    pub state: EventLifecycleState,
    pub change: EventLifecycleChange,
    pub evidence_class: EvidenceClass,
    /// Hashes of caller-owned immutable assignment/observation evidence.
    /// Scoring and assignment uncertainty stay in those referenced records.
    pub evidence_refs: Vec<ContentHash>,
    pub parents: Vec<EventLifecycleRef>,
    pub creation_lineage: Option<EventReplacementKind>,
    pub replacements: Vec<EventLifecycleRef>,
    pub replacement_kind: Option<EventReplacementKind>,
    /// Reported host UTC, never used as the expiry clock or an origin estimate.
    pub generated_at_utc: ServerReceiptTimestamp,
    pub generated_at_monotonic: MonotonicTimestamp,
    pub expires_at_monotonic: MonotonicTimestamp,
    pub clock_epoch_sha256: ContentHash,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EventBirth {
    pub evidence_refs: Vec<ContentHash>,
    pub lease: DurationNanos,
}

/// Replacement operation cardinalities are checked before any state changes.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EventReplacementKind {
    Split,
    Merge,
    Supersession,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum EventLifecycleCommand {
    Birth(EventBirth),
    Revise {
        expected: EventLifecycleRef,
        evidence_refs: Vec<ContentHash>,
        lease: DurationNanos,
    },
    Transition {
        expected: EventLifecycleRef,
        state: EventLifecycleState,
    },
    Replace {
        kind: EventReplacementKind,
        parents: Vec<EventLifecycleRef>,
        children: Vec<EventBirth>,
    },
    ExpireDue,
    /// Explicit cache reclamation; the consuming ledger retains old revisions.
    PruneTerminal {
        expected: EventLifecycleRef,
    },
}

impl EventLifecycleLimits {
    pub(crate) fn check_command_bounds(
        self,
        command: &EventLifecycleCommand,
    ) -> Result<(), EventLifecycleError> {
        let valid = match command {
            EventLifecycleCommand::Birth(seed) => {
                seed.evidence_refs.len() <= self.max_evidence_refs
            }
            EventLifecycleCommand::Revise { evidence_refs, .. } => {
                evidence_refs.len() <= self.max_evidence_refs
            }
            EventLifecycleCommand::Replace {
                parents, children, ..
            } => {
                parents.len() <= self.max_lineage_refs
                    && children.len() <= self.max_lineage_refs
                    && children
                        .iter()
                        .all(|seed| seed.evidence_refs.len() <= self.max_evidence_refs)
            }
            _ => true,
        };
        if valid {
            Ok(())
        } else {
            Err(EventLifecycleError::CapacityExceeded)
        }
    }
}

#[derive(Debug, Error)]
pub enum EventLifecycleError {
    #[error("invalid event lifecycle input: {0}")]
    InvalidInput(&'static str),
    #[error("event lifecycle capacity exceeded")]
    CapacityExceeded,
    #[error("unknown event identity")]
    UnknownEvent,
    #[error("stale event revision")]
    StaleRevision,
    #[error("event lifecycle transition is not allowed")]
    InvalidTransition,
    #[error("event lease has expired")]
    LeaseExpired,
    #[error("lifecycle monotonic clock moved backwards")]
    ClockMovedBackwards,
    #[error("event identity, revision or deadline overflow")]
    Overflow,
    #[error("event checkpoint exceeds its byte bound")]
    CheckpointTooLarge,
    #[error(transparent)]
    Clock(#[from] ClockError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Checkpoint {
    schema_version: String,
    authority_sha256: ContentHash,
    clock_epoch_sha256: ContentHash,
    evidence_class: EvidenceClass,
    next_sequence: u64,
    last_processed_at: Option<MonotonicTimestamp>,
    records: Vec<EventLifecycleRecord>,
}

/// One canonical owner per authority namespace. Clone permits caller-side
/// persist-before-adopt integration without rewriting emitted revisions.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EventLifecycleOwner {
    limits: EventLifecycleLimits,
    authority_sha256: ContentHash,
    clock_epoch_sha256: ContentHash,
    evidence_class: EvidenceClass,
    next_sequence: u64,
    last_processed_at: Option<MonotonicTimestamp>,
    records: BTreeMap<u64, EventLifecycleRecord>,
}

impl EventLifecycleOwner {
    /// Start a fresh authority namespace. Existing namespaces must be restored
    /// from their checkpoint to avoid reusing identities.
    #[must_use]
    pub fn new(
        authority_sha256: ContentHash,
        clock_epoch_sha256: ContentHash,
        evidence_class: EvidenceClass,
        limits: EventLifecycleLimits,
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
    pub const fn recorded_clock_epoch_sha256(&self) -> ContentHash {
        self.clock_epoch_sha256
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
    pub const fn last_processed_monotonic(&self) -> Option<MonotonicTimestamp> {
        self.last_processed_at
    }

    #[must_use]
    pub fn records(&self) -> impl ExactSizeIterator<Item = &EventLifecycleRecord> {
        self.records.values()
    }

    #[must_use]
    pub fn record(&self, id: LifecycleEventId) -> Option<&EventLifecycleRecord> {
        (id.authority_sha256 == self.authority_sha256)
            .then(|| self.records.get(&id.sequence))
            .flatten()
    }

    /// Every failure leaves identities, revisions, deadlines and clocks unchanged.
    pub fn apply(
        &mut self,
        command: EventLifecycleCommand,
        clock: &dyn Clock,
    ) -> Result<Vec<EventLifecycleRecord>, EventLifecycleError> {
        let now = clock.now()?;
        self.check_clock(now)?;
        let mut staged = self.clone();
        let revisions = staged.apply_inner(command, now)?;
        staged.last_processed_at = Some(now.monotonic);
        *self = staged;
        Ok(revisions)
    }

    pub fn checkpoint_bytes(&self) -> Result<Vec<u8>, EventLifecycleError> {
        let value = Checkpoint {
            schema_version: EVENT_LIFECYCLE_CHECKPOINT_SCHEMA.to_owned(),
            authority_sha256: self.authority_sha256,
            clock_epoch_sha256: self.clock_epoch_sha256,
            evidence_class: self.evidence_class,
            next_sequence: self.next_sequence,
            last_processed_at: self.last_processed_at,
            records: self.records.values().cloned().collect(),
        };
        let bytes = serde_json::to_vec(&value)?;
        if bytes.len() > MAX_EVENT_LIFECYCLE_CHECKPOINT_BYTES {
            return Err(EventLifecycleError::CheckpointTooLarge);
        }
        Ok(bytes)
    }

    /// Validate recorded state without a clock, recovery or lease evaluation.
    /// This reader does not establish the external custody of the checkpoint.
    pub fn read_recorded_checkpoint(
        bytes: &[u8],
        limits: EventLifecycleLimits,
    ) -> Result<Self, EventLifecycleError> {
        if bytes.len() > MAX_EVENT_LIFECYCLE_CHECKPOINT_BYTES {
            return Err(EventLifecycleError::CheckpointTooLarge);
        }
        let value: Checkpoint = serde_json::from_slice(bytes)?;
        if value.schema_version != EVENT_LIFECYCLE_CHECKPOINT_SCHEMA
            || value.next_sequence == 0
            || value.records.len() > limits.max_events
        {
            return Err(EventLifecycleError::InvalidInput(
                "checkpoint schema, cursor or capacity",
            ));
        }
        let mut owner = Self {
            limits,
            authority_sha256: value.authority_sha256,
            clock_epoch_sha256: value.clock_epoch_sha256,
            evidence_class: value.evidence_class,
            next_sequence: value.next_sequence,
            last_processed_at: value.last_processed_at,
            records: BTreeMap::new(),
        };
        for record in value.records {
            owner.validate_record(&record)?;
            if owner
                .records
                .insert(record.identity.event_id.sequence, record)
                .is_some()
            {
                return Err(EventLifecycleError::InvalidInput(
                    "duplicate checkpoint event",
                ));
            }
        }
        for record in owner.records.values() {
            for reference in record.parents.iter().chain(&record.replacements) {
                if owner
                    .record(reference.event_id)
                    .is_some_and(|target| reference.revision > target.identity.revision)
                {
                    return Err(EventLifecycleError::InvalidInput("future lineage revision"));
                }
            }
        }
        Ok(owner)
    }

    /// Same-clock replay retains leases. A new process clock conservatively
    /// expires all nonterminal records and emits explicit recovery revisions;
    /// elapsed downtime is not inferred from unqualified host UTC.
    pub fn restore_checkpoint(
        bytes: &[u8],
        limits: EventLifecycleLimits,
        clock_epoch_sha256: ContentHash,
        clock: &dyn Clock,
    ) -> Result<(Self, Vec<EventLifecycleRecord>), EventLifecycleError> {
        let mut owner = Self::read_recorded_checkpoint(bytes, limits)?;
        let now = clock.now()?;
        let changed = clock_epoch_sha256 != owner.clock_epoch_sha256;
        if !changed {
            owner.check_clock(now)?;
        }
        owner.clock_epoch_sha256 = clock_epoch_sha256;
        let mut revisions = Vec::new();
        for record in owner.records.values_mut() {
            if !record.state.is_terminal()
                && (changed || now.monotonic >= record.expires_at_monotonic)
            {
                Self::advance(record, now, clock_epoch_sha256)?;
                record.state = EventLifecycleState::Expired;
                record.change = if changed {
                    EventLifecycleChange::ClockEpochChanged
                } else {
                    EventLifecycleChange::LeaseExpired
                };
                record.expires_at_monotonic = now.monotonic;
                revisions.push(record.clone());
            }
        }
        owner.last_processed_at = Some(now.monotonic);
        Ok((owner, revisions))
    }

    fn check_clock(&self, now: ClockReading) -> Result<(), EventLifecycleError> {
        if self
            .last_processed_at
            .is_some_and(|last| now.monotonic < last)
        {
            return Err(EventLifecycleError::ClockMovedBackwards);
        }
        Ok(())
    }

    fn current(
        &self,
        expected: EventLifecycleRef,
    ) -> Result<&EventLifecycleRecord, EventLifecycleError> {
        let record = self
            .record(expected.event_id)
            .ok_or(EventLifecycleError::UnknownEvent)?;
        if record.identity != expected {
            return Err(EventLifecycleError::StaleRevision);
        }
        Ok(record)
    }

    fn check_live(
        record: &EventLifecycleRecord,
        now: ClockReading,
    ) -> Result<(), EventLifecycleError> {
        if !record.state.may_revise() {
            return Err(EventLifecycleError::InvalidTransition);
        }
        if now.monotonic >= record.expires_at_monotonic {
            return Err(EventLifecycleError::LeaseExpired);
        }
        Ok(())
    }

    fn evidence(
        &self,
        mut refs: Vec<ContentHash>,
    ) -> Result<Vec<ContentHash>, EventLifecycleError> {
        if refs.is_empty() || refs.len() > self.limits.max_evidence_refs {
            return Err(EventLifecycleError::CapacityExceeded);
        }
        refs.sort_unstable();
        if refs.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(EventLifecycleError::InvalidInput(
                "duplicate evidence reference",
            ));
        }
        Ok(refs)
    }

    fn deadline(
        now: ClockReading,
        lease: DurationNanos,
    ) -> Result<MonotonicTimestamp, EventLifecycleError> {
        if lease.nanos() == 0 {
            return Err(EventLifecycleError::InvalidInput("zero event lease"));
        }
        now.monotonic
            .nanos()
            .checked_add(lease.nanos())
            .map(MonotonicTimestamp::from_nanos)
            .ok_or(EventLifecycleError::Overflow)
    }

    fn birth(
        &mut self,
        seed: EventBirth,
        parents: Vec<EventLifecycleRef>,
        change: EventLifecycleChange,
        now: ClockReading,
    ) -> Result<EventLifecycleRecord, EventLifecycleError> {
        if self.records.len() >= self.limits.max_events {
            return Err(EventLifecycleError::CapacityExceeded);
        }
        let evidence_refs = self.evidence(seed.evidence_refs)?;
        let deadline = Self::deadline(now, seed.lease)?;
        let sequence = self.next_sequence;
        self.next_sequence = sequence
            .checked_add(1)
            .ok_or(EventLifecycleError::Overflow)?;
        let record = EventLifecycleRecord {
            schema_version: EVENT_LIFECYCLE_RECORD_SCHEMA.to_owned(),
            identity: EventLifecycleRef {
                event_id: LifecycleEventId {
                    authority_sha256: self.authority_sha256,
                    sequence,
                },
                revision: 1,
            },
            supersedes_revision: None,
            state: EventLifecycleState::Tentative,
            change,
            evidence_class: self.evidence_class,
            evidence_refs,
            parents,
            creation_lineage: match change {
                EventLifecycleChange::Split => Some(EventReplacementKind::Split),
                EventLifecycleChange::Merge => Some(EventReplacementKind::Merge),
                EventLifecycleChange::Supersession => Some(EventReplacementKind::Supersession),
                _ => None,
            },
            replacements: Vec::new(),
            replacement_kind: None,
            generated_at_utc: now.utc,
            generated_at_monotonic: now.monotonic,
            expires_at_monotonic: deadline,
            clock_epoch_sha256: self.clock_epoch_sha256,
        };
        self.records.insert(sequence, record.clone());
        Ok(record)
    }

    fn advance(
        record: &mut EventLifecycleRecord,
        now: ClockReading,
        epoch: ContentHash,
    ) -> Result<(), EventLifecycleError> {
        let previous = record.identity.revision;
        record.identity.revision = previous
            .checked_add(1)
            .ok_or(EventLifecycleError::Overflow)?;
        record.supersedes_revision = Some(previous);
        record.generated_at_utc = now.utc;
        record.generated_at_monotonic = now.monotonic;
        record.clock_epoch_sha256 = epoch;
        Ok(())
    }

    fn apply_inner(
        &mut self,
        command: EventLifecycleCommand,
        now: ClockReading,
    ) -> Result<Vec<EventLifecycleRecord>, EventLifecycleError> {
        match command {
            EventLifecycleCommand::Birth(seed) => Ok(vec![self.birth(
                seed,
                Vec::new(),
                EventLifecycleChange::Birth,
                now,
            )?]),
            EventLifecycleCommand::Revise {
                expected,
                evidence_refs,
                lease,
            } => {
                Self::check_live(self.current(expected)?, now)?;
                let refs = self.evidence(evidence_refs)?;
                let deadline = Self::deadline(now, lease)?;
                let record = self
                    .records
                    .get_mut(&expected.event_id.sequence)
                    .ok_or(EventLifecycleError::UnknownEvent)?;
                Self::advance(record, now, self.clock_epoch_sha256)?;
                record.evidence_refs = refs;
                record.expires_at_monotonic = deadline;
                record.change = EventLifecycleChange::EvidenceRevised;
                Ok(vec![record.clone()])
            }
            EventLifecycleCommand::Transition { expected, state } => {
                let prior = self.current(expected)?;
                let allowed = match prior.state {
                    EventLifecycleState::Tentative => matches!(
                        state,
                        EventLifecycleState::Active
                            | EventLifecycleState::Cancelled
                            | EventLifecycleState::Retired
                    ),
                    EventLifecycleState::Active => matches!(
                        state,
                        EventLifecycleState::Stable
                            | EventLifecycleState::Finalized
                            | EventLifecycleState::Cancelled
                            | EventLifecycleState::Retired
                    ),
                    EventLifecycleState::Stable => matches!(
                        state,
                        EventLifecycleState::Active
                            | EventLifecycleState::Finalized
                            | EventLifecycleState::Cancelled
                            | EventLifecycleState::Retired
                    ),
                    EventLifecycleState::Finalized => state == EventLifecycleState::Retired,
                    _ => false,
                };
                if !allowed {
                    return Err(EventLifecycleError::InvalidTransition);
                }
                if now.monotonic >= prior.expires_at_monotonic {
                    return Err(EventLifecycleError::LeaseExpired);
                }
                let record = self
                    .records
                    .get_mut(&expected.event_id.sequence)
                    .ok_or(EventLifecycleError::UnknownEvent)?;
                Self::advance(record, now, self.clock_epoch_sha256)?;
                record.state = state;
                record.change = EventLifecycleChange::StateChanged;
                Ok(vec![record.clone()])
            }
            EventLifecycleCommand::Replace {
                kind,
                mut parents,
                children,
            } => {
                let cardinality = match kind {
                    EventReplacementKind::Split => parents.len() == 1 && children.len() >= 2,
                    EventReplacementKind::Merge => parents.len() >= 2 && children.len() == 1,
                    EventReplacementKind::Supersession => parents.len() == 1 && children.len() == 1,
                };
                if !cardinality
                    || parents.len() > self.limits.max_lineage_refs
                    || children.len() > self.limits.max_lineage_refs
                {
                    return Err(EventLifecycleError::InvalidInput("replacement cardinality"));
                }
                parents.sort_unstable();
                if parents
                    .windows(2)
                    .any(|pair| pair[0].event_id == pair[1].event_id)
                {
                    return Err(EventLifecycleError::InvalidInput(
                        "duplicate replacement parent",
                    ));
                }
                for parent in &parents {
                    Self::check_live(self.current(*parent)?, now)?;
                }
                let change = match kind {
                    EventReplacementKind::Split => EventLifecycleChange::Split,
                    EventReplacementKind::Merge => EventLifecycleChange::Merge,
                    EventReplacementKind::Supersession => EventLifecycleChange::Supersession,
                };
                let mut revisions = Vec::new();
                for child in children {
                    revisions.push(self.birth(child, parents.clone(), change, now)?);
                }
                let replacements = revisions
                    .iter()
                    .map(|record| record.identity)
                    .collect::<Vec<_>>();
                let mut parent_revisions = Vec::new();
                for parent in parents {
                    let record = self
                        .records
                        .get_mut(&parent.event_id.sequence)
                        .ok_or(EventLifecycleError::UnknownEvent)?;
                    Self::advance(record, now, self.clock_epoch_sha256)?;
                    record.state = EventLifecycleState::Superseded;
                    record.change = change;
                    record.replacement_kind = Some(kind);
                    record.replacements.clone_from(&replacements);
                    parent_revisions.push(record.clone());
                }
                // One atomic batch: terminal parent revisions precede child births.
                parent_revisions.extend(revisions);
                Ok(parent_revisions)
            }
            EventLifecycleCommand::ExpireDue => {
                let mut revisions = Vec::new();
                for record in self.records.values_mut() {
                    if !record.state.is_terminal() && now.monotonic >= record.expires_at_monotonic {
                        Self::advance(record, now, self.clock_epoch_sha256)?;
                        record.state = EventLifecycleState::Expired;
                        record.change = EventLifecycleChange::LeaseExpired;
                        revisions.push(record.clone());
                    }
                }
                Ok(revisions)
            }
            EventLifecycleCommand::PruneTerminal { expected } => {
                if !self.current(expected)?.state.is_terminal() {
                    return Err(EventLifecycleError::InvalidTransition);
                }
                self.records.remove(&expected.event_id.sequence);
                Ok(Vec::new())
            }
        }
    }

    fn validate_record(&self, record: &EventLifecycleRecord) -> Result<(), EventLifecycleError> {
        let id = record.identity;
        if record.schema_version != EVENT_LIFECYCLE_RECORD_SCHEMA
            || id.event_id.authority_sha256 != self.authority_sha256
            || id.event_id.sequence == 0
            || id.event_id.sequence >= self.next_sequence
            || id.revision == 0
            || record.evidence_class != self.evidence_class
            || record.supersedes_revision != (id.revision > 1).then_some(id.revision - 1)
            || record.parents.len() > self.limits.max_lineage_refs
            || record.replacements.len() > self.limits.max_lineage_refs
            || self.evidence(record.evidence_refs.clone())? != record.evidence_refs
        {
            return Err(EventLifecycleError::InvalidInput(
                "checkpoint record invariant",
            ));
        }
        for refs in [&record.parents, &record.replacements] {
            if refs.iter().any(|item| {
                item.event_id.authority_sha256 != self.authority_sha256
                    || item.event_id.sequence == 0
                    || item.event_id.sequence >= self.next_sequence
                    || item.event_id == id.event_id
                    || item.revision == 0
            }) || refs
                .iter()
                .map(|item| item.event_id)
                .collect::<BTreeSet<_>>()
                .len()
                != refs.len()
            {
                return Err(EventLifecycleError::InvalidInput(
                    "checkpoint lineage invariant",
                ));
            }
        }
        if record
            .parents
            .iter()
            .any(|parent| parent.event_id.sequence >= id.event_id.sequence)
            || record
                .replacements
                .iter()
                .any(|child| child.event_id.sequence <= id.event_id.sequence || child.revision != 1)
            || record.parents.is_empty() != record.creation_lineage.is_none()
            || record.replacements.is_empty() != record.replacement_kind.is_none()
            || (record.state == EventLifecycleState::Superseded)
                != record.replacement_kind.is_some()
        {
            return Err(EventLifecycleError::InvalidInput(
                "checkpoint replacement lineage",
            ));
        }
        let creation_valid = match record.creation_lineage {
            None => record.parents.is_empty(),
            Some(EventReplacementKind::Split | EventReplacementKind::Supersession) => {
                record.parents.len() == 1
            }
            Some(EventReplacementKind::Merge) => record.parents.len() >= 2,
        };
        let replacement_valid = match record.replacement_kind {
            None => record.replacements.is_empty(),
            Some(EventReplacementKind::Split) => record.replacements.len() >= 2,
            Some(EventReplacementKind::Merge | EventReplacementKind::Supersession) => {
                record.replacements.len() == 1
            }
        };
        let replacement_change = |kind| match kind {
            EventReplacementKind::Split => EventLifecycleChange::Split,
            EventReplacementKind::Merge => EventLifecycleChange::Merge,
            EventReplacementKind::Supersession => EventLifecycleChange::Supersession,
        };
        let state_valid = if id.revision == 1 {
            record.state == EventLifecycleState::Tentative
                && record.change
                    == record
                        .creation_lineage
                        .map_or(EventLifecycleChange::Birth, replacement_change)
        } else {
            match record.state {
                EventLifecycleState::Tentative => {
                    record.change == EventLifecycleChange::EvidenceRevised
                }
                EventLifecycleState::Active | EventLifecycleState::Stable => matches!(
                    record.change,
                    EventLifecycleChange::StateChanged | EventLifecycleChange::EvidenceRevised
                ),
                EventLifecycleState::Finalized
                | EventLifecycleState::Cancelled
                | EventLifecycleState::Retired => {
                    record.change == EventLifecycleChange::StateChanged
                }
                EventLifecycleState::Expired => matches!(
                    record.change,
                    EventLifecycleChange::LeaseExpired | EventLifecycleChange::ClockEpochChanged
                ),
                EventLifecycleState::Superseded => record
                    .replacement_kind
                    .is_some_and(|kind| record.change == replacement_change(kind)),
            }
        };
        let deadline_valid = if record.state == EventLifecycleState::Expired {
            record.expires_at_monotonic <= record.generated_at_monotonic
        } else {
            record.expires_at_monotonic > record.generated_at_monotonic
        };
        if !creation_valid || !replacement_valid || !state_valid || !deadline_valid {
            return Err(EventLifecycleError::InvalidInput(
                "checkpoint lifecycle invariant",
            ));
        }
        if record.clock_epoch_sha256 == self.clock_epoch_sha256
            && !self
                .last_processed_at
                .is_some_and(|last| last >= record.generated_at_monotonic)
        {
            return Err(EventLifecycleError::InvalidInput(
                "checkpoint processing clock invariant",
            ));
        }
        if !record.state.is_terminal()
            && (record.clock_epoch_sha256 != self.clock_epoch_sha256
                || record.expires_at_monotonic <= record.generated_at_monotonic
                || !self
                    .last_processed_at
                    .is_some_and(|last| last >= record.generated_at_monotonic))
        {
            return Err(EventLifecycleError::InvalidInput(
                "checkpoint live clock invariant",
            ));
        }
        Ok(())
    }
}
