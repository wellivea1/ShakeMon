//! The client reducer: the console's projection of backend state.
//!
//! Deliberately free of any GUI dependency. Two reasons. The rules it enforces
//! — initialise only from a coherent snapshot, apply only the next sequence,
//! never guess at a gap — are exactly the rules that are hard to test through a
//! window, and a diagnostic tool should be able to hold the same state the
//! console does without linking a renderer.
//!
//! The reducer never invents state. When it cannot know something it says so
//! and asks to be told, which is why every failure here carries a recovery.

use std::collections::BTreeMap;

use crate::{
    envelope::{Lifecycle, Operation, ProductEnvelope, ProductKind},
    identity::{OpaqueId, Revision, Sequence},
    message::{Change, Delta, Limits, MessageError, Snapshot},
    time::ClockState,
};

/// What the client should do to become consistent again.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Recovery {
    /// Ask for the entries between what was applied and what arrived.
    CatchUp,
    /// Ask for a fresh coherent snapshot.
    Resnapshot,
    /// Drop the connection and start again.
    Reconnect,
}

/// Why the reducer refused a message.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum ReducerError {
    #[error("the reducer has no snapshot yet")]
    NotInitialized,
    #[error("delta continues from {expected}, but the reducer is at {applied}")]
    SequenceGap {
        applied: Sequence,
        expected: Sequence,
        recovery: Recovery,
    },
    #[error("service instance changed from {expected} to {observed}")]
    ServiceInstanceChanged {
        expected: OpaqueId,
        observed: OpaqueId,
        recovery: Recovery,
    },
    #[error("stream epoch changed from {expected} to {observed}")]
    StreamEpochChanged {
        expected: OpaqueId,
        observed: OpaqueId,
        recovery: Recovery,
    },
    #[error("delta {sequence} was already applied with different content")]
    ConflictingDuplicate {
        sequence: Sequence,
        recovery: Recovery,
    },
    #[error("delta repeats product {product_id} without advancing its revision")]
    DuplicateMutation { product_id: OpaqueId },
    #[error("product {product_id} revision {observed} does not advance from {current}")]
    RevisionNotAdvancing {
        product_id: OpaqueId,
        current: Revision,
        observed: Revision,
    },
    #[error("product {product_id} changed kind")]
    ProductKindChanged { product_id: OpaqueId },
    #[error("product {product_id} changed payload schema")]
    PayloadSchemaChanged { product_id: OpaqueId },
    #[error("product {product_id} is terminal and cannot be revised")]
    TerminalProduct { product_id: OpaqueId },
    #[error("{operation:?} names unknown product {product_id}")]
    UnknownProduct {
        operation: Operation,
        product_id: OpaqueId,
    },
    #[error("message: {0}")]
    Message(#[from] MessageError),
}

impl ReducerError {
    /// What to do about it, when there is something to do.
    #[must_use]
    pub const fn recovery(&self) -> Option<Recovery> {
        match self {
            Self::SequenceGap { recovery, .. }
            | Self::ServiceInstanceChanged { recovery, .. }
            | Self::StreamEpochChanged { recovery, .. }
            | Self::ConflictingDuplicate { recovery, .. } => Some(*recovery),
            Self::DuplicateMutation { .. }
            | Self::RevisionNotAdvancing { .. }
            | Self::ProductKindChanged { .. }
            | Self::PayloadSchemaChanged { .. }
            | Self::TerminalProduct { .. }
            | Self::UnknownProduct { .. } => Some(Recovery::Resnapshot),
            Self::NotInitialized | Self::Message(_) => None,
        }
    }
}

/// Where the reducer is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReducerState {
    /// No snapshot yet; nothing may be shown as scientific state.
    AwaitingSnapshot,
    /// Coherent at a sequence, applying deltas.
    Coherent,
    /// Coherent, but the backend has been lost and the view is frozen.
    Stale,
}

/// The console's authoritative-input projection.
#[derive(Debug)]
pub struct ClientReducer {
    state: ReducerState,
    limits: Limits,
    service_instance_id: Option<OpaqueId>,
    stream_epoch: Option<OpaqueId>,
    applied_sequence: Sequence,
    /// The delta that produced `applied_sequence`, so an exact resend can be
    /// recognised as one rather than mistaken for state this client invented.
    last_applied: Option<AppliedDelta>,
    /// The oldest sequence the backend said it could still serve, as of the
    /// last snapshot. A lower bound: the journal only ever moves forward, so a
    /// gap below this can never be caught up and must be resnapshotted.
    earliest_available: Sequence,
    clock: Option<ClockState>,
    products: BTreeMap<OpaqueId, ProductEnvelope>,
}

/// What was applied at one sequence, for recognising an exact resend.
#[derive(Clone, Debug, PartialEq)]
struct AppliedDelta {
    previous_sequence: Sequence,
    changes: Vec<Change>,
}

impl ClientReducer {
    /// A reducer that has seen nothing.
    #[must_use]
    pub const fn new(limits: Limits) -> Self {
        Self {
            state: ReducerState::AwaitingSnapshot,
            limits,
            service_instance_id: None,
            stream_epoch: None,
            applied_sequence: Sequence::ORIGIN,
            last_applied: None,
            earliest_available: Sequence::ORIGIN,
            clock: None,
            products: BTreeMap::new(),
        }
    }

    #[must_use]
    pub const fn state(&self) -> ReducerState {
        self.state
    }

    #[must_use]
    pub const fn applied_sequence(&self) -> Sequence {
        self.applied_sequence
    }

    #[must_use]
    pub const fn clock(&self) -> Option<ClockState> {
        self.clock
    }

    #[must_use]
    pub const fn service_instance_id(&self) -> Option<&OpaqueId> {
        self.service_instance_id.as_ref()
    }

    #[must_use]
    pub const fn stream_epoch(&self) -> Option<&OpaqueId> {
        self.stream_epoch.as_ref()
    }

    /// One product, whatever its lifecycle.
    #[must_use]
    pub fn get(&self, product_id: &OpaqueId) -> Option<&ProductEnvelope> {
        self.products.get(product_id)
    }

    /// Every product held, in identity order.
    #[must_use]
    pub fn products(&self) -> Vec<&ProductEnvelope> {
        self.products.values().collect()
    }

    /// Every product still presented as current.
    #[must_use]
    pub fn current_products(&self) -> Vec<&ProductEnvelope> {
        self.products
            .values()
            .filter(|envelope| envelope.lifecycle.is_current())
            .collect()
    }

    /// Current products of one kind.
    #[must_use]
    pub fn current_of_kind(&self, kind: ProductKind) -> Vec<&ProductEnvelope> {
        self.products
            .values()
            .filter(|envelope| envelope.product_kind == kind && envelope.lifecycle.is_current())
            .collect()
    }

    /// Replaces everything with one coherent snapshot.
    ///
    /// This is the only way a reducer becomes usable, and the only way it
    /// recovers from a gap. There is no partial initialisation: a projection
    /// assembled from deltas alone would be missing whatever happened before
    /// the client connected, with no way to know what.
    ///
    /// # Errors
    ///
    /// Returns [`ReducerError`] when the snapshot is not one this client can
    /// accept.
    pub fn apply_snapshot(&mut self, snapshot: &Snapshot) -> Result<(), ReducerError> {
        snapshot.validate(self.limits)?;
        self.service_instance_id = Some(snapshot.service_instance_id.clone());
        self.stream_epoch = Some(snapshot.stream_epoch.clone());
        self.applied_sequence = snapshot.sequence;
        self.last_applied = None;
        self.earliest_available = snapshot.earliest_journal_sequence_available;
        self.clock = Some(snapshot.clock);
        self.products = snapshot
            .products
            .iter()
            .map(|product| (product.product_id.clone(), product.clone()))
            .collect();
        self.state = ReducerState::Coherent;
        Ok(())
    }

    /// Applies the next delta.
    ///
    /// # Errors
    ///
    /// Returns [`ReducerError`] carrying the recovery the client should take.
    /// The reducer is left untouched on every error, so a rejected delta cannot
    /// half-apply.
    pub fn apply_delta(&mut self, delta: &Delta) -> Result<(), ReducerError> {
        if self.state == ReducerState::AwaitingSnapshot {
            return Err(ReducerError::NotInitialized);
        }
        delta.validate(self.limits)?;

        // A different backend process is not a continuation of this stream,
        // however plausible its sequence numbers look.
        if let Some(expected) = &self.service_instance_id
            && *expected != delta.service_instance_id
        {
            return Err(ReducerError::ServiceInstanceChanged {
                expected: expected.clone(),
                observed: delta.service_instance_id.clone(),
                recovery: Recovery::Reconnect,
            });
        }
        if let Some(expected) = &self.stream_epoch
            && *expected != delta.stream_epoch
        {
            return Err(ReducerError::StreamEpochChanged {
                expected: expected.clone(),
                observed: delta.stream_epoch.clone(),
                recovery: Recovery::Resnapshot,
            });
        }
        if delta.previous_sequence != self.applied_sequence {
            // An exact resend of the delta already applied. A producer that
            // retried after a timeout, or a transport that duplicated a frame,
            // must not create a second revision -- and must not be mistaken
            // for a client that has drifted ahead of its backend.
            if delta.sequence == self.applied_sequence
                && let Some(applied) = &self.last_applied
                && applied.previous_sequence == delta.previous_sequence
            {
                return if applied.changes == delta.changes {
                    Ok(())
                } else {
                    // Same sequence, different content. Two producers disagree
                    // about what happened at this position in history, and
                    // taking whichever arrived second would make the client's
                    // state depend on delivery order.
                    Err(ReducerError::ConflictingDuplicate {
                        sequence: delta.sequence,
                        recovery: Recovery::Resnapshot,
                    })
                };
            }
            return Err(ReducerError::SequenceGap {
                applied: self.applied_sequence,
                expected: delta.previous_sequence,
                recovery: self.recovery_for_gap(delta.previous_sequence),
            });
        }

        let mut next_products = self.products.clone();
        for change in &delta.changes {
            apply_change(&mut next_products, change.operation, &change.product)?;
        }
        self.products = next_products;
        self.applied_sequence = delta.sequence;
        self.last_applied = Some(AppliedDelta {
            previous_sequence: delta.previous_sequence,
            changes: delta.changes.clone(),
        });
        self.clock = Some(delta.clock);
        self.state = ReducerState::Coherent;
        Ok(())
    }

    /// Which recovery a gap calls for.
    ///
    /// Catching up is the better answer whenever it is possible, because it
    /// preserves the client's state and costs one bounded reply instead of a
    /// whole projection. It is possible only when the entries this client is
    /// missing might still be in the journal, and the snapshot's
    /// `earliest_journal_sequence_available` is what says so -- as a lower
    /// bound, since the journal has only moved on since. Below that floor
    /// catching up is known to be impossible and asking would waste a round
    /// trip to be told the same thing.
    ///
    /// A client that is somehow *ahead* of the backend has state the backend
    /// never sent, and nothing in the journal can reconcile that.
    const fn recovery_for_gap(&self, expected: Sequence) -> Recovery {
        if expected.get() < self.applied_sequence.get() {
            return Recovery::Resnapshot;
        }
        match self.applied_sequence.next() {
            Some(first_missing) if first_missing.get() >= self.earliest_available.get() => {
                Recovery::CatchUp
            }
            _ => Recovery::Resnapshot,
        }
    }

    /// Marks the projection frozen because the backend was lost.
    ///
    /// The products keep their values. What changes is that the client stops
    /// claiming they are current, which is the difference between a console
    /// that is honestly out of date and one that looks healthy because its last
    /// frame was.
    pub const fn mark_stale(&mut self) {
        if matches!(self.state, ReducerState::Coherent) {
            self.state = ReducerState::Stale;
        }
    }

    /// The highest revision held for one product, for tests and diagnostics.
    #[must_use]
    pub fn revision_of(&self, product_id: &OpaqueId) -> Option<Revision> {
        self.products.get(product_id).map(|held| held.revision)
    }

    /// Every product that is retained but no longer current, with its reason.
    ///
    /// What the console shows to explain an absence.
    #[must_use]
    pub fn explained_absences(&self) -> Vec<(&ProductEnvelope, Lifecycle)> {
        self.products
            .values()
            .filter(|envelope| !envelope.lifecycle.is_current())
            .map(|envelope| (envelope, envelope.lifecycle))
            .collect()
    }
}

fn apply_change(
    products: &mut BTreeMap<OpaqueId, ProductEnvelope>,
    operation: Operation,
    product: &ProductEnvelope,
) -> Result<(), ReducerError> {
    if let Some(held) = products.get(&product.product_id) {
        if held.product_kind != product.product_kind {
            return Err(ReducerError::ProductKindChanged {
                product_id: product.product_id.clone(),
            });
        }
        if held.payload_schema_version != product.payload_schema_version {
            return Err(ReducerError::PayloadSchemaChanged {
                product_id: product.product_id.clone(),
            });
        }
        if held.revision == product.revision {
            return Err(ReducerError::DuplicateMutation {
                product_id: product.product_id.clone(),
            });
        }
        if held.revision > product.revision {
            return Err(ReducerError::RevisionNotAdvancing {
                product_id: product.product_id.clone(),
                current: held.revision,
                observed: product.revision,
            });
        }
        if !held.lifecycle.accepts_revision() {
            return Err(ReducerError::TerminalProduct {
                product_id: product.product_id.clone(),
            });
        }
        if operation == Operation::Upsert && product.lifecycle == Lifecycle::Final {
            return Err(ReducerError::TerminalProduct {
                product_id: product.product_id.clone(),
            });
        }
    } else if operation != Operation::Upsert {
        return Err(ReducerError::UnknownProduct {
            operation,
            product_id: product.product_id.clone(),
        });
    }
    products.insert(product.product_id.clone(), product.clone());
    Ok(())
}

#[cfg(test)]
mod tests {
    use eew_domain::MonotonicTimestamp;

    use super::{ClientReducer, Recovery, ReducerError, ReducerState};
    use crate::{
        BackendPublication,
        envelope::{
            BuildIdentity, Lifecycle, Operation, PRODUCT_ENVELOPE_SCHEMA, ProducerIdentity,
            ProductEnvelope, ProductKind,
        },
        hash::Sha256Hex,
        identity::{OpaqueId, Revision, Sequence},
        message::{
            BackendMode, Capabilities, Change, DELTA_SCHEMA, Delta, Limits, MessageError,
            PROTOCOL_VERSION, SNAPSHOT_SCHEMA, Snapshot,
        },
        time::{ClockRunState, ClockState, ProtocolTimestamp, Rate},
    };

    fn id(value: &str) -> OpaqueId {
        OpaqueId::new("test", value).expect("valid identifier")
    }

    fn now() -> ProtocolTimestamp {
        ProtocolTimestamp::parse("2026-08-19T06:50:01Z").expect("valid time")
    }

    fn publication() -> BackendPublication {
        BackendPublication::host_unqualified(now(), MonotonicTimestamp::from_nanos(1))
    }

    fn limits() -> Limits {
        Limits {
            maximum_message_bytes: 8_388_608,
            maximum_snapshot_products: 4_096,
            maximum_delta_changes: 256,
            maximum_waveform_viewport_samples: 8_192,
            journal_capacity: 4_096,
            maximum_monitored_sites: 32,
        }
    }

    fn clock() -> ClockState {
        ClockState {
            state: ClockRunState::Running,
            observed_at_utc: now(),
            data_time_utc: None,
            replay_position_ns: Some(0),
            clock_uncertainty_ns: 250_000_000,
            rate: Rate::ORIGINAL,
        }
    }

    fn envelope(product: &str, revision: u64, lifecycle: Lifecycle) -> ProductEnvelope {
        ProductEnvelope {
            schema_version: PRODUCT_ENVELOPE_SCHEMA.to_owned(),
            product_id: id(product),
            product_kind: ProductKind::StationState,
            payload_schema_version: "eew.product.station-state/1".to_owned(),
            revision: Revision::new(revision).expect("positive"),
            lifecycle,
            created_utc: now(),
            effective_utc: now(),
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
                configuration_sha256: Sha256Hex::parse(&"0".repeat(64)).expect("valid"),
            },
            lineage: Vec::new(),
            status_reason: matches!(lifecycle, Lifecycle::Cancelled | Lifecycle::Expired)
                .then(|| "superseded by a later revision".to_owned()),
            canonical_content: None,
            payload: serde_json::json!({ "state": "reporting" }),
        }
    }

    fn capabilities() -> Capabilities {
        Capabilities {
            protocol_versions: vec![PROTOCOL_VERSION.to_owned()],
            product_schema_versions: vec!["eew.product.station-state/1".to_owned()],
            commands: Vec::new(),
            modes: vec![BackendMode::OfflineDemo],
            limits: limits(),
        }
    }

    fn snapshot(sequence: u64, products: Vec<ProductEnvelope>) -> Snapshot {
        Snapshot {
            schema_version: SNAPSHOT_SCHEMA.to_owned(),
            protocol_version: PROTOCOL_VERSION.to_owned(),
            message_id: id("message.snapshot"),
            generated_utc: now(),
            backend_publication: Some(publication()),
            service_instance_id: id("service.1"),
            stream_epoch: id("epoch.1"),
            mode: BackendMode::OfflineDemo,
            sequence: Sequence::new(sequence),
            earliest_journal_sequence_available: Sequence::new(1),
            clock: clock(),
            capabilities: capabilities(),
            products,
            qualification: Some("EXPERIMENTAL REPLAY / RESEARCH SOFTWARE".to_owned()),
        }
    }

    fn delta(previous: u64, sequence: u64, changes: Vec<Change>) -> Delta {
        Delta {
            schema_version: DELTA_SCHEMA.to_owned(),
            protocol_version: PROTOCOL_VERSION.to_owned(),
            message_id: id("message.delta"),
            generated_utc: now(),
            backend_publication: Some(publication()),
            service_instance_id: id("service.1"),
            stream_epoch: id("epoch.1"),
            previous_sequence: Sequence::new(previous),
            sequence: Sequence::new(sequence),
            clock: clock(),
            coalesced: false,
            coalesced_from_sequence: None,
            changes,
        }
    }

    fn upsert(product: &str, revision: u64) -> Change {
        Change {
            operation: Operation::Upsert,
            product: envelope(product, revision, Lifecycle::Active),
        }
    }

    #[test]
    fn nothing_is_shown_before_a_snapshot_arrives() {
        let mut reducer = ClientReducer::new(limits());
        assert_eq!(reducer.state(), ReducerState::AwaitingSnapshot);
        // A delta before a snapshot cannot be applied to anything, and
        // guessing an empty starting state would silently discard whatever the
        // backend had before this client connected.
        assert_eq!(
            reducer.apply_delta(&delta(0, 1, vec![upsert("station.a", 1)])),
            Err(ReducerError::NotInitialized)
        );
        assert!(reducer.products().is_empty());
    }

    #[test]
    fn a_snapshot_then_ordered_deltas_reach_the_expected_state() {
        let mut reducer = ClientReducer::new(limits());
        reducer
            .apply_snapshot(&snapshot(
                100,
                vec![envelope("station.a", 1, Lifecycle::Active)],
            ))
            .expect("coherent");
        assert_eq!(reducer.state(), ReducerState::Coherent);
        assert_eq!(reducer.applied_sequence(), Sequence::new(100));

        reducer
            .apply_delta(&delta(100, 101, vec![upsert("station.a", 2)]))
            .expect("ordered");
        reducer
            .apply_delta(&delta(101, 102, vec![upsert("station.b", 1)]))
            .expect("ordered");

        assert_eq!(reducer.applied_sequence(), Sequence::new(102));
        assert_eq!(
            reducer.revision_of(&id("station.a")),
            Some(Revision::new(2).expect("positive"))
        );
        assert_eq!(reducer.current_products().len(), 2);
    }

    #[test]
    fn a_gap_is_reported_with_the_recovery_it_needs() {
        let mut reducer = ClientReducer::new(limits());
        reducer
            .apply_snapshot(&snapshot(100, Vec::new()))
            .expect("coherent");

        // 101 was lost. The client is behind, so the journal may still have it.
        let error = reducer
            .apply_delta(&delta(101, 102, vec![upsert("station.a", 1)]))
            .expect_err("gap");
        assert_eq!(error.recovery(), Some(Recovery::CatchUp));

        // Nothing was applied: a rejected delta must not half-land.
        assert_eq!(reducer.applied_sequence(), Sequence::new(100));
        assert!(reducer.products().is_empty());
    }

    #[test]
    fn an_exact_resend_is_idempotent_and_a_conflicting_one_is_not() {
        let mut reducer = ClientReducer::new(limits());
        reducer
            .apply_snapshot(&snapshot(100, Vec::new()))
            .expect("coherent");
        reducer
            .apply_delta(&delta(100, 101, vec![upsert("station.a", 1)]))
            .expect("ordered");

        // The same delta again, byte for byte. A producer that retried after a
        // timeout must not create a second revision, and the client must not
        // mistake the resend for state it invented.
        reducer
            .apply_delta(&delta(100, 101, vec![upsert("station.a", 1)]))
            .expect("idempotent");
        assert_eq!(reducer.applied_sequence(), Sequence::new(101));
        assert_eq!(reducer.revision_of(&id("station.a")), Some(Revision::FIRST));

        // The same sequence carrying something else is a disagreement about
        // history, and no ordering rule can settle it.
        let error = reducer
            .apply_delta(&delta(100, 101, vec![upsert("station.a", 7)]))
            .expect_err("conflicting");
        assert!(matches!(
            error,
            ReducerError::ConflictingDuplicate {
                recovery: Recovery::Resnapshot,
                ..
            }
        ));
    }

    #[test]
    fn a_snapshot_cannot_advertise_a_retention_floor_ahead_of_itself() {
        let mut reducer = ClientReducer::new(limits());
        let mut behind = snapshot(100, Vec::new());
        behind.earliest_journal_sequence_available = Sequence::new(500);
        assert!(matches!(
            reducer.apply_snapshot(&behind),
            Err(ReducerError::Message(
                MessageError::RetentionFloorAhead { .. }
            ))
        ));
    }

    #[test]
    fn a_restarted_backend_is_not_a_continuation() {
        let mut reducer = ClientReducer::new(limits());
        reducer
            .apply_snapshot(&snapshot(100, Vec::new()))
            .expect("coherent");

        let mut restarted = delta(100, 101, vec![upsert("station.a", 1)]);
        restarted.service_instance_id = id("service.2");
        let error = reducer.apply_delta(&restarted).expect_err("new instance");
        assert_eq!(error.recovery(), Some(Recovery::Reconnect));

        let mut new_epoch = delta(100, 101, vec![upsert("station.a", 1)]);
        new_epoch.stream_epoch = id("epoch.2");
        let error = reducer.apply_delta(&new_epoch).expect_err("new epoch");
        assert_eq!(error.recovery(), Some(Recovery::Resnapshot));
    }

    #[test]
    fn a_bad_change_cannot_partially_apply_a_delta() {
        let mut reducer = ClientReducer::new(limits());
        reducer
            .apply_snapshot(&snapshot(
                100,
                vec![
                    envelope("station.a", 1, Lifecycle::Active),
                    envelope("station.b", 1, Lifecycle::Active),
                ],
            ))
            .expect("coherent");
        let mut bad = upsert("station.b", 2);
        bad.product.product_kind = ProductKind::IntensityGrid;
        let error = reducer
            .apply_delta(&delta(100, 102, vec![upsert("station.a", 2), bad]))
            .expect_err("kind changed");
        assert!(matches!(error, ReducerError::ProductKindChanged { .. }));
        assert_eq!(reducer.applied_sequence(), Sequence::new(100));
        assert_eq!(reducer.revision_of(&id("station.a")), Some(Revision::FIRST));
        assert_eq!(reducer.revision_of(&id("station.b")), Some(Revision::FIRST));
    }

    #[test]
    fn cancellation_survives_and_explains_the_absence() {
        let mut reducer = ClientReducer::new(limits());
        reducer
            .apply_snapshot(&snapshot(
                100,
                vec![envelope("station.a", 1, Lifecycle::Active)],
            ))
            .expect("coherent");
        reducer
            .apply_delta(&delta(
                100,
                101,
                vec![Change {
                    operation: Operation::Cancel,
                    product: envelope("station.a", 2, Lifecycle::Cancelled),
                }],
            ))
            .expect("ordered");

        assert!(reducer.current_products().is_empty());
        let absences = reducer.explained_absences();
        assert_eq!(absences.len(), 1);
        assert_eq!(absences[0].1, Lifecycle::Cancelled);
        assert!(absences[0].0.status_reason.is_some());
    }

    #[test]
    fn a_stale_reducer_keeps_its_values_and_stops_claiming_they_are_current() {
        let mut reducer = ClientReducer::new(limits());
        reducer
            .apply_snapshot(&snapshot(
                100,
                vec![envelope("station.a", 1, Lifecycle::Active)],
            ))
            .expect("coherent");
        reducer.mark_stale();
        assert_eq!(reducer.state(), ReducerState::Stale);
        // The last coherent view is frozen, not discarded: an operator needs to
        // see what was true when contact was lost.
        assert_eq!(reducer.current_products().len(), 1);
        assert_eq!(reducer.applied_sequence(), Sequence::new(100));
    }

    #[test]
    fn a_snapshot_replaces_rather_than_merges() {
        let mut reducer = ClientReducer::new(limits());
        reducer
            .apply_snapshot(&snapshot(
                100,
                vec![envelope("station.a", 1, Lifecycle::Active)],
            ))
            .expect("coherent");
        reducer
            .apply_snapshot(&snapshot(
                200,
                vec![envelope("station.b", 1, Lifecycle::Active)],
            ))
            .expect("coherent");

        // Station A is gone because the backend's coherent view no longer has
        // it. Merging would keep a product the backend has forgotten, with
        // nothing to ever remove it.
        assert!(reducer.get(&id("station.a")).is_none());
        assert_eq!(reducer.applied_sequence(), Sequence::new(200));
    }
}
