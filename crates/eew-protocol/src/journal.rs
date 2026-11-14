//! The revision journal: every accepted mutation, in order, bounded.
//!
//! The journal exists so a client that fell behind can be caught up instead of
//! resynchronised from scratch, and so a diagnostic can replay what the backend
//! did. It is bounded because an unbounded one is a memory leak with a good
//! excuse; when a client falls further behind than the journal reaches, it is
//! told to resnapshot rather than sent a partial history.

use std::collections::VecDeque;
use std::sync::Arc;

use crate::{
    envelope::{Operation, ProductEnvelope},
    identity::{OpaqueId, Sequence},
};

/// Default finite encoded-product retention for every newly constructed journal.
/// Immutable scientific evidence and current products are separate owners.
pub const DEFAULT_RETAINED_BYTES: usize = 64 * 1024 * 1024;

/// One accepted mutation at one sequence.
#[derive(Clone, Debug, PartialEq)]
pub struct JournalEntry {
    pub sequence: Sequence,
    pub previous_sequence: Sequence,
    pub operation: Operation,
    pub product: ProductEnvelope,
}

/// Already validated bytes and sequence for one staged store mutation.
#[derive(Debug)]
pub(crate) struct PreparedJournalEntry {
    pub(crate) entry: JournalEntry,
    pub(crate) bytes: usize,
}

/// Why a journal append or read was refused.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum JournalError {
    #[error("journal capacity must be at least one entry")]
    ZeroCapacity,
    #[error("retained journal byte limit must be positive")]
    ZeroByteLimit,
    #[error("one journal entry exceeds the {maximum} byte retention limit")]
    EntryByteLimit { maximum: usize },
    #[error("journal entry cannot be encoded for byte accounting")]
    EntryEncoding,
    #[error("sequence {observed} does not advance from {last}")]
    SequenceNotAdvancing { last: Sequence, observed: Sequence },
    #[error("sequence exhausted")]
    SequenceExhausted,
    #[error("entry continues from {observed}, but the journal is at {expected}")]
    PreviousSequenceMismatch {
        expected: Sequence,
        observed: Sequence,
    },
    #[error("requested sequence {requested} is ahead of journal sequence {last}")]
    AheadOfJournal { requested: Sequence, last: Sequence },
    #[error("requested sequence {requested} is older than the retained {earliest}")]
    BeyondRetention {
        requested: Sequence,
        earliest: Sequence,
    },
}

/// An append-only ordered log with bounded retention.
#[derive(Clone, Debug)]
pub struct RevisionJournal {
    service_instance_id: OpaqueId,
    stream_epoch: OpaqueId,
    entries: VecDeque<Arc<JournalEntry>>,
    entry_bytes: VecDeque<usize>,
    retained_bytes: usize,
    byte_limit: Option<usize>,
    capacity: usize,
    last_sequence: Sequence,
    /// Retained after eviction so a catch-up request can be answered exactly.
    earliest_retained: Sequence,
}

impl RevisionJournal {
    /// Opens a journal for one service instance and stream epoch.
    ///
    /// # Errors
    ///
    /// Returns [`JournalError::ZeroCapacity`] for a journal that cannot hold
    /// anything.
    pub fn new(
        service_instance_id: OpaqueId,
        stream_epoch: OpaqueId,
        capacity: usize,
    ) -> Result<Self, JournalError> {
        if capacity == 0 {
            return Err(JournalError::ZeroCapacity);
        }
        Ok(Self {
            service_instance_id,
            stream_epoch,
            entries: VecDeque::with_capacity(capacity.min(1024)),
            entry_bytes: VecDeque::with_capacity(capacity.min(1024)),
            retained_bytes: 0,
            byte_limit: Some(DEFAULT_RETAINED_BYTES),
            capacity,
            last_sequence: Sequence::ORIGIN,
            earliest_retained: Sequence::ORIGIN,
        })
    }

    #[must_use]
    pub const fn service_instance_id(&self) -> &OpaqueId {
        &self.service_instance_id
    }

    #[must_use]
    pub const fn stream_epoch(&self) -> &OpaqueId {
        &self.stream_epoch
    }

    /// The most recently appended sequence.
    #[must_use]
    pub const fn last_sequence(&self) -> Sequence {
        self.last_sequence
    }

    /// The oldest sequence a client can still catch up from.
    #[must_use]
    pub const fn earliest_retained_sequence(&self) -> Sequence {
        self.earliest_retained
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Bound ephemeral catch-up history by serialized product bytes as well as
    /// count. Old entries are evicted whole; immutable scientific ledgers are
    /// separate. This is not an RSS measurement.
    pub fn limit_retained_bytes(&mut self, maximum: usize) -> Result<(), JournalError> {
        if maximum == 0 {
            return Err(JournalError::ZeroByteLimit);
        }
        self.byte_limit = Some(maximum);
        self.evict_over_budget();
        Ok(())
    }

    #[must_use]
    pub const fn retained_bytes(&self) -> usize {
        self.retained_bytes
    }

    pub(crate) fn prepare_append(
        &self,
        previous: Sequence,
        operation: Operation,
        product: ProductEnvelope,
    ) -> Result<PreparedJournalEntry, JournalError> {
        let sequence = previous.next().ok_or(JournalError::SequenceExhausted)?;
        let bytes = serde_json::to_vec(&product)
            .map_err(|_| JournalError::EntryEncoding)?
            .len();
        if let Some(maximum) = self.byte_limit
            && bytes > maximum
        {
            return Err(JournalError::EntryByteLimit { maximum });
        }
        Ok(PreparedJournalEntry {
            entry: JournalEntry {
                sequence,
                previous_sequence: previous,
                operation,
                product,
            },
            bytes,
        })
    }

    /// Only the store calls this after validating the whole append's byte sum.
    pub(crate) fn commit_prepared(&mut self, prepared: PreparedJournalEntry) {
        debug_assert_eq!(prepared.entry.previous_sequence, self.last_sequence);
        self.last_sequence = prepared.entry.sequence;
        if self.entries.is_empty() {
            self.earliest_retained = self.last_sequence;
        }
        self.entries.push_back(Arc::new(prepared.entry));
        self.entry_bytes.push_back(prepared.bytes);
        self.retained_bytes += prepared.bytes;
        self.evict_over_budget();
    }

    /// A bounded staged append can have retired its own oldest entries. The
    /// skipped prefix makes earlier catch-up unavailable, never a partial log.
    pub(crate) fn retire_prepared_prefix(&mut self, previous: Sequence) {
        if previous > self.last_sequence {
            self.entries.clear();
            self.entry_bytes.clear();
            self.retained_bytes = 0;
            self.last_sequence = previous;
            self.earliest_retained = previous;
        }
    }

    /// A complete presentation cut is delivered directly. Retire its entire
    /// preceding catch-up prefix, requiring a complete snapshot for laggards.
    pub(crate) fn retire_presentation_cut(&mut self, sequence: Sequence) {
        debug_assert!(sequence >= self.last_sequence);
        self.entries.clear();
        self.entry_bytes.clear();
        self.retained_bytes = 0;
        self.last_sequence = sequence;
        self.earliest_retained = sequence;
    }

    fn evict_over_budget(&mut self) {
        while self.entries.len() > self.capacity
            || self
                .byte_limit
                .is_some_and(|limit| self.retained_bytes > limit)
        {
            self.entries.pop_front();
            self.retained_bytes -= self.entry_bytes.pop_front().unwrap_or(0);
            self.earliest_retained = self
                .entries
                .front()
                .map_or(self.last_sequence, |entry| entry.sequence);
        }
    }

    /// Appends one mutation at the next sequence.
    ///
    /// # Errors
    ///
    /// Returns [`JournalError::SequenceExhausted`] at the end of the range.
    pub fn append(
        &mut self,
        operation: Operation,
        product: ProductEnvelope,
    ) -> Result<Sequence, JournalError> {
        let previous = self.last_sequence;
        let sequence = previous.next().ok_or(JournalError::SequenceExhausted)?;
        self.push(JournalEntry {
            sequence,
            previous_sequence: previous,
            operation,
            product,
        })?;
        Ok(sequence)
    }

    /// Appends an entry that already knows its sequence.
    ///
    /// # Errors
    ///
    /// Returns [`JournalError::SequenceNotAdvancing`] when the entry would go
    /// backwards or repeat.
    pub fn push(&mut self, entry: JournalEntry) -> Result<(), JournalError> {
        if entry.previous_sequence != self.last_sequence {
            return Err(JournalError::PreviousSequenceMismatch {
                expected: self.last_sequence,
                observed: entry.previous_sequence,
            });
        }
        if self.last_sequence.next() != Some(entry.sequence) {
            return Err(JournalError::SequenceNotAdvancing {
                last: self.last_sequence,
                observed: entry.sequence,
            });
        }
        let bytes = serde_json::to_vec(&entry.product)
            .map_err(|_| JournalError::EntryEncoding)?
            .len();
        if let Some(maximum) = self.byte_limit
            && bytes > maximum
        {
            return Err(JournalError::EntryByteLimit { maximum });
        }
        let total = self
            .retained_bytes
            .checked_add(bytes)
            .ok_or(JournalError::EntryEncoding)?;
        self.last_sequence = entry.sequence;
        if self.entries.is_empty() {
            self.earliest_retained = entry.sequence;
        }
        self.entries.push_back(Arc::new(entry));
        self.entry_bytes.push_back(bytes);
        self.retained_bytes = total;
        self.evict_over_budget();
        Ok(())
    }

    /// Every entry after `after`, in order.
    ///
    /// # Errors
    ///
    /// Returns [`JournalError::BeyondRetention`] when the caller has fallen
    /// further behind than the journal reaches, which is the resnapshot signal.
    pub fn entries_after(&self, after: Sequence) -> Result<Vec<&JournalEntry>, JournalError> {
        if after > self.last_sequence {
            return Err(JournalError::AheadOfJournal {
                requested: after,
                last: self.last_sequence,
            });
        }
        if after == self.last_sequence {
            return Ok(Vec::new());
        }
        if self.entries.is_empty() {
            return Err(JournalError::BeyondRetention {
                requested: after,
                earliest: self.last_sequence,
            });
        }
        // A caller at the origin has applied nothing, so anything retained is
        // reachable only if the journal has never evicted.
        if !self.entries.is_empty() {
            let earliest = self.earliest_retained;
            let reachable = after
                .next()
                .is_some_and(|first_needed| first_needed >= earliest);
            if !reachable {
                return Err(JournalError::BeyondRetention {
                    requested: after,
                    earliest,
                });
            }
        }
        Ok(self
            .entries
            .iter()
            .filter(|entry| entry.sequence > after)
            .map(Arc::as_ref)
            .collect())
    }

    /// Whether a client at `after` can be caught up from the journal.
    #[must_use]
    pub fn can_catch_up_from(&self, after: Sequence) -> bool {
        self.entries_after(after).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::{JournalEntry, JournalError, RevisionJournal};
    use crate::{
        envelope::{
            BuildIdentity, Lifecycle, Operation, PRODUCT_ENVELOPE_SCHEMA, ProducerIdentity,
            ProductEnvelope, ProductKind,
        },
        hash::Sha256Hex,
        identity::{OpaqueId, Revision, Sequence},
        time::ProtocolTimestamp,
    };

    fn id(value: &str) -> OpaqueId {
        OpaqueId::new("test", value).expect("valid identifier")
    }

    #[test]
    fn byte_eviction_is_whole_and_oversized_append_does_not_change_sequence() {
        let mut journal = RevisionJournal::new(id("service"), id("epoch"), 100).expect("journal");
        let size = serde_json::to_vec(&envelope("large", 1))
            .expect("json")
            .len();
        journal.limit_retained_bytes(size * 2).expect("budget");
        for revision in 1..=3 {
            journal
                .append(Operation::Upsert, envelope("large", revision))
                .expect("append");
        }
        assert_eq!(journal.len(), 2);
        assert_eq!(journal.retained_bytes(), size * 2);
        assert!(matches!(
            journal.entries_after(Sequence::ORIGIN),
            Err(JournalError::BeyondRetention { .. })
        ));
        assert_eq!(
            journal
                .entries_after(Sequence::new(1))
                .expect("retained")
                .len(),
            2
        );
        let before = journal.last_sequence();
        let mut oversized = envelope("large", 4);
        oversized.payload = serde_json::json!({"large": "x".repeat(size * 3)});
        assert!(matches!(
            journal.append(Operation::Upsert, oversized),
            Err(JournalError::EntryByteLimit { .. })
        ));
        assert_eq!(journal.last_sequence(), before);
        assert_eq!(journal.len(), 2);
        assert_eq!(journal.retained_bytes(), size * 2);
        journal.limit_retained_bytes(1).expect("small budget");
        assert!(journal.is_empty());
        assert!(matches!(
            journal.entries_after(Sequence::new(2)),
            Err(JournalError::BeyondRetention { .. })
        ));
        assert!(
            journal
                .entries_after(before)
                .expect("already current")
                .is_empty()
        );
    }

    fn envelope(product: &str, revision: u64) -> ProductEnvelope {
        let now = ProtocolTimestamp::parse("2026-08-19T06:50:01Z").expect("valid time");
        ProductEnvelope {
            schema_version: PRODUCT_ENVELOPE_SCHEMA.to_owned(),
            product_id: id(product),
            product_kind: ProductKind::StationState,
            payload_schema_version: "eew.product.station-state/1".to_owned(),
            revision: Revision::new(revision).expect("positive"),
            lifecycle: Lifecycle::Active,
            created_utc: now,
            effective_utc: now,
            expiry_utc: None,
            producer: ProducerIdentity {
                component: "eew-backend".to_owned(),
                build: BuildIdentity {
                    build_id: id("build.test"),
                    commit_sha: "0".repeat(40),
                    version: "0.1.0-dev".to_owned(),
                    target: "x86_64-pc-windows-msvc".to_owned(),
                    dirty: false,
                },
                configuration_sha256: Sha256Hex::parse(&"0".repeat(64)).expect("valid digest"),
            },
            lineage: Vec::new(),
            status_reason: None,
            canonical_content: None,
            payload: serde_json::json!({ "state": "reporting" }),
        }
    }

    fn journal(capacity: usize) -> RevisionJournal {
        RevisionJournal::new(id("service.1"), id("epoch.1"), capacity).expect("capacity")
    }

    #[test]
    fn appending_assigns_consecutive_sequences() {
        let mut journal = journal(8);
        assert_eq!(journal.last_sequence(), Sequence::ORIGIN);
        for revision in 1..=3 {
            let sequence = journal
                .append(Operation::Upsert, envelope("station.a", revision))
                .expect("appended");
            assert_eq!(sequence.get(), revision);
        }
        assert_eq!(journal.last_sequence(), Sequence::new(3));
        assert_eq!(journal.len(), 3);
    }

    #[test]
    fn a_client_inside_retention_is_caught_up_exactly() {
        let mut journal = journal(8);
        for revision in 1..=4 {
            journal
                .append(Operation::Upsert, envelope("station.a", revision))
                .expect("appended");
        }
        let caught_up = journal
            .entries_after(Sequence::new(2))
            .expect("inside retention");
        assert_eq!(caught_up.len(), 2);
        assert_eq!(caught_up[0].sequence, Sequence::new(3));
        assert_eq!(caught_up[1].sequence, Sequence::new(4));

        // A client that is already current gets nothing, not an error.
        assert!(
            journal
                .entries_after(Sequence::new(4))
                .expect("current")
                .is_empty()
        );
    }

    #[test]
    fn a_client_outside_retention_is_told_to_resnapshot() {
        let mut journal = journal(2);
        for revision in 1..=5 {
            journal
                .append(Operation::Upsert, envelope("station.a", revision))
                .expect("appended");
        }
        // Capacity two, five appended: sequences 4 and 5 survive.
        assert_eq!(journal.len(), 2);
        assert_eq!(journal.earliest_retained_sequence(), Sequence::new(4));
        assert!(journal.can_catch_up_from(Sequence::new(3)));
        assert_eq!(
            journal.entries_after(Sequence::new(1)),
            Err(JournalError::BeyondRetention {
                requested: Sequence::new(1),
                earliest: Sequence::new(4),
            })
        );
        // The distinction that matters: falling behind is not an error the
        // client can retry through, it is a resnapshot instruction.
        assert!(!journal.can_catch_up_from(Sequence::ORIGIN));
    }

    #[test]
    fn a_journal_must_be_able_to_hold_something() {
        assert_eq!(
            RevisionJournal::new(id("service.1"), id("epoch.1"), 0).map(|_| ()),
            Err(JournalError::ZeroCapacity)
        );
    }

    #[test]
    fn pushed_entries_must_be_exactly_contiguous() {
        let mut journal = journal(8);
        assert_eq!(
            journal.push(JournalEntry {
                sequence: Sequence::new(2),
                previous_sequence: Sequence::ORIGIN,
                operation: Operation::Upsert,
                product: envelope("station.a", 1),
            }),
            Err(JournalError::SequenceNotAdvancing {
                last: Sequence::ORIGIN,
                observed: Sequence::new(2),
            })
        );
        assert_eq!(
            journal.push(JournalEntry {
                sequence: Sequence::new(1),
                previous_sequence: Sequence::new(9),
                operation: Operation::Upsert,
                product: envelope("station.a", 1),
            }),
            Err(JournalError::PreviousSequenceMismatch {
                expected: Sequence::ORIGIN,
                observed: Sequence::new(9),
            })
        );
    }

    #[test]
    fn a_client_ahead_of_the_journal_is_not_called_caught_up() {
        let journal = journal(8);
        assert_eq!(
            journal.entries_after(Sequence::new(3)),
            Err(JournalError::AheadOfJournal {
                requested: Sequence::new(3),
                last: Sequence::ORIGIN,
            })
        );
    }
}
