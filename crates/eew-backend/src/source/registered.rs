//! Registered event ownership for the finite conditional source lane.

use std::{
    path::Path,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use eew_core::{
    Clock, EventLifecycleCommand, EventLifecycleLedgerHead, EventLifecycleOwner,
    EventLifecycleProducer, EventLifecycleRecord,
};
use eew_domain::ContentHash;
use serde::Serialize;

use super::{EVENT_CAPACITY, EVENT_EVIDENCE_CAPACITY, EVENT_LINEAGE_CAPACITY, error};
use crate::{
    BackendError,
    lifecycle::{BackendLifecycle, BackendLifecycleSettings},
};

#[derive(Clone, Copy, Debug, Serialize)]
pub struct RegisteredSourceEventAnchor {
    pub registration_sha256: ContentHash,
    pub acknowledged_head: EventLifecycleLedgerHead,
}

pub(super) struct Registered {
    backend: BackendLifecycle,
    deadline: Option<Instant>,
    unconfirmed: bool,
}

impl Registered {
    pub(super) fn open(
        root: &Path,
        original: &mut EventLifecycleOwner,
        producer: EventLifecycleProducer,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, BackendError> {
        if root.try_exists().map_err(error)? || original.records().len() != 0 {
            return Err(error(
                "regional registration requires a fresh event owner and ledger root",
            ));
        }
        let backend = BackendLifecycle::open_or_create(
            root,
            BackendLifecycleSettings {
                evidence_class: original.evidence_class(),
                producer,
                max_events: EVENT_CAPACITY,
                max_evidence_refs: EVENT_EVIDENCE_CAPACITY,
                max_lineage_refs: EVENT_LINEAGE_CAPACITY,
                max_commits: 4096,
                max_storage_bytes: 128 * 1024 * 1024,
            },
            original.authority_sha256(),
            original.recorded_clock_epoch_sha256(),
            clock,
        )
        .map_err(error)?;
        // The registered startup applies the existing empty-owner clock recovery.
        // Adopt that acknowledged checkpoint before the first source command.
        *original = backend.owner().clone();
        Ok(Self {
            backend,
            deadline: None,
            unconfirmed: false,
        })
    }

    pub(super) fn begin(&mut self, deadline: Instant) {
        self.deadline = Some(deadline);
    }

    pub(super) fn anchor(&self) -> RegisteredSourceEventAnchor {
        RegisteredSourceEventAnchor {
            registration_sha256: self.backend.registration_sha256(),
            acknowledged_head: self.backend.head(),
        }
    }

    pub(super) fn apply(
        &mut self,
        command: EventLifecycleCommand,
        clock: &dyn Clock,
        owner: &mut EventLifecycleOwner,
    ) -> Result<Vec<EventLifecycleRecord>, BackendError> {
        if self.unconfirmed {
            return Err(error(
                "registered source event acknowledgement requires recovery",
            ));
        }
        let deadline = self
            .deadline
            .ok_or_else(|| error("registered source update lacks a deadline"))?;
        if deadline <= Instant::now() {
            return Err(error(
                "registered source event deadline elapsed before submission",
            ));
        }
        self.backend
            .submit_with_clock(command, clock)
            .map_err(error)?;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                self.unconfirmed = true;
                return Err(error(
                    "registered source event acknowledgement deadline elapsed",
                ));
            }
            match self.backend.poll().map_err(error)? {
                Some(receipt) => {
                    *owner = receipt.checkpoint().clone();
                    return Ok(receipt.revisions);
                }
                None => thread::sleep(remaining.min(Duration::from_millis(1))),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eew_core::{EventBirth, EventLifecycleLimits, ManualClock};
    use eew_domain::{
        DurationNanos, EvidenceClass, MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp,
    };

    #[tokio::test]
    async fn source_adopts_only_the_acknowledged_original_event_batch()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("events");
        let digest = |byte| ContentHash::from_bytes([byte; 32]);
        let time =
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_795_000_000_000_000_000)?);
        let startup_clock = Arc::new(ManualClock::new(time, MonotonicTimestamp::from_nanos(0)));
        let original_clock = ManualClock::new(time, MonotonicTimestamp::from_nanos(20));
        let mut owner = EventLifecycleOwner::new(
            digest(1),
            digest(2),
            EvidenceClass::ComponentOnly,
            EventLifecycleLimits::new(
                EVENT_CAPACITY,
                EVENT_EVIDENCE_CAPACITY,
                EVENT_LINEAGE_CAPACITY,
            )?,
        );
        let mut events = Registered::open(
            &root,
            &mut owner,
            EventLifecycleProducer {
                software_sha256: digest(3),
                configuration_sha256: digest(4),
            },
            startup_clock,
        )?;
        let command = || {
            EventLifecycleCommand::Birth(EventBirth {
                evidence_refs: vec![digest(5)],
                lease: DurationNanos::from_nanos(1_000),
            })
        };
        let startup = events.anchor().acknowledged_head;
        events.begin(Instant::now());
        assert!(
            events
                .apply(command(), &original_clock, &mut owner)
                .is_err()
        );
        assert_eq!(events.anchor().acknowledged_head, startup);
        events.begin(Instant::now() + Duration::from_secs(2));
        let first = events.apply(command(), &original_clock, &mut owner)?;
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].generated_at_monotonic.nanos(), 20);
        assert_eq!(
            owner.records().collect::<Vec<_>>(),
            first.iter().collect::<Vec<_>>()
        );

        let acknowledged = events.anchor();
        // One acknowledgement covers startup and the next covers the first birth.
        let blocker = root.join("ack-0003.json");
        std::fs::create_dir(&blocker)?;
        assert!(
            events
                .apply(command(), &original_clock, &mut owner)
                .is_err()
        );
        assert_eq!(
            owner.records().collect::<Vec<_>>(),
            first.iter().collect::<Vec<_>>()
        );
        assert_eq!(
            events.anchor().acknowledged_head,
            acknowledged.acknowledged_head
        );
        events.backend.close().await?;
        std::fs::remove_dir(blocker)?;
        let verified = BackendLifecycle::read_snapshot(
            root,
            acknowledged.registration_sha256,
            acknowledged.acknowledged_head,
        )?;
        assert!(verified.has_retained_unacknowledged_tail());
        assert_eq!(verified.acknowledged_head(), acknowledged.acknowledged_head);
        assert_eq!(
            verified.ledger().head().sequence,
            acknowledged.acknowledged_head.sequence + 1
        );
        Ok(())
    }
}
