use std::error::Error;

use eew_domain::UtcTimestamp;

use super::*;
use crate::ManualClock;

fn hash(value: u8) -> ContentHash {
    ContentHash::from_bytes([value; 32])
}

#[test]
fn recorded_checkpoint_reader_preserves_overdue_state_without_recovery()
-> Result<(), Box<dyn Error>> {
    let mut owner = owner(4)?;
    let initial = clock(1000, 10)?;
    owner.apply(EventLifecycleCommand::Birth(seed(5)), &initial)?;
    let bytes = owner.checkpoint_bytes()?;
    let recorded = EventLifecycleOwner::read_recorded_checkpoint(&bytes, owner.limits)?;
    assert_eq!(recorded, owner);
    assert_eq!(recorded.checkpoint_bytes()?, bytes);
    assert_eq!(
        recorded.records().next().ok_or("record")?.state,
        EventLifecycleState::Tentative
    );
    let (recovered, revisions) =
        EventLifecycleOwner::restore_checkpoint(&bytes, owner.limits, hash(2), &clock(1200, 210)?)?;
    assert_eq!(revisions.len(), 1);
    assert_eq!(
        recovered.records().next().ok_or("expired")?.state,
        EventLifecycleState::Expired
    );
    assert_eq!(recorded.checkpoint_bytes()?, bytes);
    Ok(())
}

fn clock(utc: i64, monotonic: u64) -> Result<ManualClock, Box<dyn Error>> {
    Ok(ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(utc)?),
        MonotonicTimestamp::from_nanos(monotonic),
    ))
}

fn owner(capacity: usize) -> Result<EventLifecycleOwner, EventLifecycleError> {
    Ok(EventLifecycleOwner::new(
        hash(1),
        hash(2),
        EvidenceClass::SyntheticFaultInjection,
        EventLifecycleLimits::new(capacity, 4, 4)?,
    ))
}

fn seed(value: u8) -> EventBirth {
    EventBirth {
        evidence_refs: vec![hash(value)],
        lease: DurationNanos::from_nanos(100),
    }
}

fn birth(
    owner: &mut EventLifecycleOwner,
    value: u8,
    clock: &dyn Clock,
) -> Result<EventLifecycleRef, EventLifecycleError> {
    Ok(owner.apply(EventLifecycleCommand::Birth(seed(value)), clock)?[0].identity)
}

fn transition(
    owner: &mut EventLifecycleOwner,
    expected: EventLifecycleRef,
    state: EventLifecycleState,
    clock: &dyn Clock,
) -> Result<EventLifecycleRef, EventLifecycleError> {
    Ok(owner.apply(EventLifecycleCommand::Transition { expected, state }, clock)?[0].identity)
}

#[test]
fn concurrent_events_have_stable_ids_and_immutable_revisions() -> Result<(), Box<dyn Error>> {
    let clock = clock(1_000, 10)?;
    let mut owner = owner(8)?;
    let first = birth(&mut owner, 3, &clock)?;
    let second = birth(&mut owner, 4, &clock)?;
    assert_ne!(first.event_id, second.event_id);
    let original = owner.record(first.event_id).ok_or("first")?.clone();
    let active = transition(&mut owner, first, EventLifecycleState::Active, &clock)?;
    let updated = owner.apply(
        EventLifecycleCommand::Revise {
            expected: active,
            evidence_refs: vec![hash(5), hash(3)],
            lease: DurationNanos::from_nanos(200),
        },
        &clock,
    )?;
    assert_eq!(updated[0].identity.event_id, first.event_id);
    assert_eq!(updated[0].identity.revision, 3);
    assert_eq!(updated[0].supersedes_revision, Some(2));
    assert_eq!(updated[0].evidence_refs, vec![hash(3), hash(5)]);
    assert_eq!(original.identity.revision, 1);
    assert_eq!(original.state, EventLifecycleState::Tentative);
    assert_eq!(
        owner.record(second.event_id).ok_or("second")?.identity,
        second
    );
    let before = owner.checkpoint_bytes()?;
    assert!(matches!(
        owner.apply(
            EventLifecycleCommand::Transition {
                expected: first,
                state: EventLifecycleState::Active
            },
            &clock
        ),
        Err(EventLifecycleError::StaleRevision)
    ));
    assert_eq!(owner.checkpoint_bytes()?, before);
    Ok(())
}

#[test]
fn split_merge_and_supersession_keep_explicit_bidirectional_lineage() -> Result<(), Box<dyn Error>>
{
    let clock = clock(1_000, 10)?;
    let mut owner = owner(12)?;
    let parent = birth(&mut owner, 3, &clock)?;
    let split = owner.apply(
        EventLifecycleCommand::Replace {
            kind: EventReplacementKind::Split,
            parents: vec![parent],
            children: vec![seed(3), seed(4)],
        },
        &clock,
    )?;
    assert_eq!(split.len(), 3);
    assert_eq!(split[0].state, EventLifecycleState::Superseded);
    let a = split[1].identity;
    let b = split[2].identity;
    assert_eq!(split[0].replacement_kind, Some(EventReplacementKind::Split));
    assert_eq!(split[0].replacements, vec![a, b]);
    for child in &split[1..] {
        assert_eq!(child.parents, vec![parent]);
        assert_eq!(child.creation_lineage, Some(EventReplacementKind::Split));
        assert_eq!(child.state, EventLifecycleState::Tentative);
    }
    let a2 = owner.apply(
        EventLifecycleCommand::Revise {
            expected: a,
            evidence_refs: vec![hash(7)],
            lease: DurationNanos::from_nanos(100),
        },
        &clock,
    )?[0]
        .identity;
    assert_eq!(
        owner.record(a.event_id).ok_or("a")?.creation_lineage,
        Some(EventReplacementKind::Split)
    );
    let merged = owner.apply(
        EventLifecycleCommand::Replace {
            kind: EventReplacementKind::Merge,
            parents: vec![b, a2],
            children: vec![seed(8)],
        },
        &clock,
    )?;
    assert_eq!(merged.len(), 3);
    assert!(
        merged[..2]
            .iter()
            .all(|item| item.state == EventLifecycleState::Superseded)
    );
    let child = &merged[2];
    assert_eq!(child.parents, vec![a2, b]);
    assert_eq!(child.creation_lineage, Some(EventReplacementKind::Merge));
    assert_ne!(child.identity.event_id, a.event_id);
    let superseded = owner.apply(
        EventLifecycleCommand::Replace {
            kind: EventReplacementKind::Supersession,
            parents: vec![child.identity],
            children: vec![seed(9)],
        },
        &clock,
    )?;
    assert_eq!(superseded.len(), 2);
    assert_eq!(
        superseded[1].creation_lineage,
        Some(EventReplacementKind::Supersession)
    );
    assert_ne!(superseded[1].identity.event_id, child.identity.event_id);
    let bytes = owner.checkpoint_bytes()?;
    let (restored, revisions) =
        EventLifecycleOwner::restore_checkpoint(&bytes, owner.limits, hash(2), &clock)?;
    assert!(revisions.is_empty());
    assert_eq!(restored.checkpoint_bytes()?, bytes);
    Ok(())
}

#[test]
fn replacement_failure_rolls_back_all_children_parents_and_identity_cursor()
-> Result<(), Box<dyn Error>> {
    let clock = clock(1_000, 10)?;
    let mut owner = owner(3)?;
    let parent = birth(&mut owner, 3, &clock)?;
    let before = owner.checkpoint_bytes()?;
    let mut invalid = seed(5);
    invalid.lease = DurationNanos::from_nanos(u64::MAX);
    assert!(matches!(
        owner.apply(
            EventLifecycleCommand::Replace {
                kind: EventReplacementKind::Split,
                parents: vec![parent],
                children: vec![seed(4), invalid]
            },
            &clock
        ),
        Err(EventLifecycleError::Overflow)
    ));
    assert_eq!(owner.checkpoint_bytes()?, before);
    assert!(matches!(
        owner.apply(
            EventLifecycleCommand::Replace {
                kind: EventReplacementKind::Split,
                parents: vec![parent],
                children: vec![seed(4), seed(5), seed(6)]
            },
            &clock
        ),
        Err(EventLifecycleError::CapacityExceeded)
    ));
    assert_eq!(owner.checkpoint_bytes()?, before);
    let second = birth(&mut owner, 4, &clock)?;
    assert_eq!(second.event_id.sequence, 2);
    let before = owner.checkpoint_bytes()?;
    assert!(
        owner
            .apply(
                EventLifecycleCommand::Replace {
                    kind: EventReplacementKind::Merge,
                    parents: vec![parent, parent],
                    children: vec![seed(8)]
                },
                &clock
            )
            .is_err()
    );
    assert_eq!(owner.checkpoint_bytes()?, before);
    Ok(())
}

#[test]
fn state_graph_keeps_finalized_and_terminal_events_immutable() -> Result<(), Box<dyn Error>> {
    let clock = clock(1_000, 10)?;
    let mut owner = owner(8)?;
    let first = birth(&mut owner, 3, &clock)?;
    assert!(transition(&mut owner, first, EventLifecycleState::Finalized, &clock).is_err());
    let active = transition(&mut owner, first, EventLifecycleState::Active, &clock)?;
    let stable = transition(&mut owner, active, EventLifecycleState::Stable, &clock)?;
    let active = transition(&mut owner, stable, EventLifecycleState::Active, &clock)?;
    let final_ref = transition(&mut owner, active, EventLifecycleState::Finalized, &clock)?;
    assert!(
        owner
            .apply(
                EventLifecycleCommand::Revise {
                    expected: final_ref,
                    evidence_refs: vec![hash(9)],
                    lease: DurationNanos::from_nanos(200)
                },
                &clock
            )
            .is_err()
    );
    let retired = transition(&mut owner, final_ref, EventLifecycleState::Retired, &clock)?;
    assert!(transition(&mut owner, retired, EventLifecycleState::Active, &clock).is_err());
    let other = birth(&mut owner, 4, &clock)?;
    let cancelled = transition(&mut owner, other, EventLifecycleState::Cancelled, &clock)?;
    assert!(transition(&mut owner, cancelled, EventLifecycleState::Active, &clock).is_err());
    Ok(())
}

#[test]
fn expiry_uses_monotonic_deadlines_and_rejects_late_evidence_updates() -> Result<(), Box<dyn Error>>
{
    let mut owner = owner(8)?;
    let first = birth(&mut owner, 3, &clock(1_000, 10)?)?;
    assert!(
        owner
            .apply(EventLifecycleCommand::ExpireDue, &clock(1_000_000, 109)?)?
            .is_empty()
    );
    let before = owner.checkpoint_bytes()?;
    assert!(matches!(
        owner.apply(
            EventLifecycleCommand::Revise {
                expected: first,
                evidence_refs: vec![hash(9)],
                lease: DurationNanos::from_nanos(10)
            },
            &clock(500, 110)?
        ),
        Err(EventLifecycleError::LeaseExpired)
    ));
    assert_eq!(owner.checkpoint_bytes()?, before);
    let expired = owner.apply(EventLifecycleCommand::ExpireDue, &clock(500, 110)?)?;
    assert_eq!(expired[0].state, EventLifecycleState::Expired);
    assert_eq!(expired[0].change, EventLifecycleChange::LeaseExpired);
    assert_eq!(expired[0].generated_at_utc.utc().unix_nanos(), 500);
    assert!(
        owner
            .apply(EventLifecycleCommand::ExpireDue, &clock(600, 111)?)?
            .is_empty()
    );
    let before = owner.checkpoint_bytes()?;
    assert!(matches!(
        owner.apply(
            EventLifecycleCommand::Birth(seed(4)),
            &clock(1_000_000, 109)?
        ),
        Err(EventLifecycleError::ClockMovedBackwards)
    ));
    assert_eq!(owner.checkpoint_bytes()?, before);
    Ok(())
}

#[test]
fn checkpoint_clock_epoch_change_expires_live_events_and_never_reuses_ids()
-> Result<(), Box<dyn Error>> {
    let mut owner = owner(8)?;
    let clock = clock(1_000, 10)?;
    let first = birth(&mut owner, 3, &clock)?;
    let second = birth(&mut owner, 4, &clock)?;
    let cancelled = transition(&mut owner, second, EventLifecycleState::Cancelled, &clock)?;
    let bytes = owner.checkpoint_bytes()?;
    let new_clock = super::tests::clock(1_000_000, 1)?;
    let (mut restored, changes) =
        EventLifecycleOwner::restore_checkpoint(&bytes, owner.limits, hash(9), &new_clock)?;
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].identity.event_id, first.event_id);
    assert_eq!(changes[0].change, EventLifecycleChange::ClockEpochChanged);
    assert_eq!(changes[0].state, EventLifecycleState::Expired);
    assert_eq!(changes[0].clock_epoch_sha256, hash(9));
    assert_eq!(
        restored
            .record(second.event_id)
            .ok_or("cancelled")?
            .identity,
        cancelled
    );
    restored.apply(
        EventLifecycleCommand::PruneTerminal {
            expected: changes[0].identity,
        },
        &new_clock,
    )?;
    let restored_bytes = restored.checkpoint_bytes()?;
    let (mut restored, changes) = EventLifecycleOwner::restore_checkpoint(
        &restored_bytes,
        owner.limits,
        hash(9),
        &new_clock,
    )?;
    assert!(changes.is_empty());
    let third = birth(&mut restored, 8, &new_clock)?;
    assert_eq!(third.event_id.sequence, 3);
    Ok(())
}

#[test]
fn malformed_or_over_limit_checkpoints_fail_closed() -> Result<(), Box<dyn Error>> {
    let clock = clock(1_000, 10)?;
    let mut owner = owner(8)?;
    birth(&mut owner, 3, &clock)?;
    let original: serde_json::Value = serde_json::from_slice(&owner.checkpoint_bytes()?)?;
    for defect in [
        "schema",
        "cursor",
        "revision",
        "scope",
        "deadline",
        "hash_width",
        "unknown_field",
        "self_lineage",
        "duplicate_event",
        "birth_state",
        "birth_change",
        "creation_kind",
        "hash_long",
        "hash_byte",
    ] {
        let mut altered = original.clone();
        match defect {
            "schema" => altered["schema_version"] = serde_json::json!("unknown/1"),
            "cursor" => altered["next_sequence"] = serde_json::json!(1),
            "revision" => altered["records"][0]["identity"]["revision"] = serde_json::json!(0),
            "scope" => altered["records"][0]["clock_epoch_sha256"] = serde_json::json!(vec![9; 32]),
            "deadline" => altered["records"][0]["expires_at_monotonic"] = serde_json::json!(9),
            "hash_width" => altered["authority_sha256"] = serde_json::json!(vec![1; 31]),
            "hash_long" => altered["authority_sha256"] = serde_json::json!(vec![1; 33]),
            "hash_byte" => altered["authority_sha256"][0] = serde_json::json!(256),
            "birth_state" => altered["records"][0]["state"] = serde_json::json!("active"),
            "birth_change" => altered["records"][0]["change"] = serde_json::json!("state_changed"),
            "creation_kind" => {
                altered["records"][0]["creation_lineage"] = serde_json::json!("merge")
            }
            "unknown_field" => altered["invented"] = serde_json::json!(true),
            "self_lineage" => {
                altered["records"][0]["parents"] =
                    serde_json::json!([altered["records"][0]["identity"].clone()])
            }
            "duplicate_event" => {
                let record = altered["records"][0].clone();
                altered["records"]
                    .as_array_mut()
                    .ok_or("records")?
                    .push(record);
            }
            _ => return Err("unknown test defect".into()),
        }
        let bytes = serde_json::to_vec(&altered)?;
        assert!(
            EventLifecycleOwner::restore_checkpoint(&bytes, owner.limits, hash(2), &clock).is_err(),
            "{defect}"
        );
    }
    assert!(matches!(
        EventLifecycleOwner::restore_checkpoint(
            &vec![b' '; MAX_EVENT_LIFECYCLE_CHECKPOINT_BYTES + 1],
            owner.limits,
            hash(2),
            &clock
        ),
        Err(EventLifecycleError::CheckpointTooLarge)
    ));
    Ok(())
}

#[test]
fn same_epoch_overdue_recovery_expires_finalized_events() -> Result<(), Box<dyn Error>> {
    let mut owner = owner(8)?;
    let first = birth(&mut owner, 3, &clock(1_000, 10)?)?;
    let active = transition(
        &mut owner,
        first,
        EventLifecycleState::Active,
        &clock(1_000, 10)?,
    )?;
    let finalized = transition(
        &mut owner,
        active,
        EventLifecycleState::Finalized,
        &clock(1_000, 10)?,
    )?;
    let bytes = owner.checkpoint_bytes()?;
    assert!(
        EventLifecycleOwner::restore_checkpoint(&bytes, owner.limits, hash(2), &clock(1_000, 9)?)
            .is_err()
    );
    let (restored, changes) =
        EventLifecycleOwner::restore_checkpoint(&bytes, owner.limits, hash(2), &clock(500, 110)?)?;
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].identity.revision, finalized.revision + 1);
    assert_eq!(changes[0].state, EventLifecycleState::Expired);
    assert_eq!(changes[0].change, EventLifecycleChange::LeaseExpired);
    EventLifecycleOwner::restore_checkpoint(
        &restored.checkpoint_bytes()?,
        owner.limits,
        hash(2),
        &clock(500, 110)?,
    )?;
    Ok(())
}

#[test]
fn invalid_inputs_and_live_pruning_leave_the_owner_unchanged() -> Result<(), Box<dyn Error>> {
    assert!(EventLifecycleLimits::new(0, 4, 4).is_err());
    assert!(EventLifecycleLimits::new(129, 4, 4).is_err());
    assert!(EventLifecycleLimits::new(8, 65, 4).is_err());
    assert!(EventLifecycleLimits::new(8, 4, 17).is_err());
    let clock = clock(1_000, 10)?;
    let mut owner = owner(1)?;
    for seed in [
        EventBirth {
            evidence_refs: vec![],
            lease: DurationNanos::from_nanos(100),
        },
        EventBirth {
            evidence_refs: vec![hash(3), hash(3)],
            lease: DurationNanos::from_nanos(100),
        },
        EventBirth {
            evidence_refs: vec![hash(3)],
            lease: DurationNanos::from_nanos(0),
        },
    ] {
        let before = owner.checkpoint_bytes()?;
        assert!(
            owner
                .apply(EventLifecycleCommand::Birth(seed), &clock)
                .is_err()
        );
        assert_eq!(owner.checkpoint_bytes()?, before);
    }
    let first = birth(&mut owner, 3, &clock)?;
    let before = owner.checkpoint_bytes()?;
    assert!(
        owner
            .apply(
                EventLifecycleCommand::PruneTerminal { expected: first },
                &clock
            )
            .is_err()
    );
    assert!(birth(&mut owner, 4, &clock).is_err());
    let foreign = EventLifecycleRef {
        event_id: LifecycleEventId {
            authority_sha256: hash(9),
            sequence: first.event_id.sequence,
        },
        revision: first.revision,
    };
    assert!(matches!(
        owner.apply(
            EventLifecycleCommand::Transition {
                expected: foreign,
                state: EventLifecycleState::Active
            },
            &clock
        ),
        Err(EventLifecycleError::UnknownEvent)
    ));
    assert_eq!(owner.checkpoint_bytes()?, before);
    Ok(())
}

#[test]
fn deterministic_replay_and_same_epoch_recovery_have_identical_bytes() -> Result<(), Box<dyn Error>>
{
    let clock = clock(1_000, 10)?;
    let mut first = owner(8)?;
    let mut second = owner(8)?;
    let commands = vec![
        EventLifecycleCommand::Birth(seed(3)),
        EventLifecycleCommand::Birth(seed(4)),
        EventLifecycleCommand::ExpireDue,
    ];
    for command in commands {
        assert_eq!(
            first.apply(command.clone(), &clock)?,
            second.apply(command, &clock)?
        );
    }
    let bytes = first.checkpoint_bytes()?;
    let (restored, changes) =
        EventLifecycleOwner::restore_checkpoint(&bytes, first.limits, hash(2), &clock)?;
    assert!(changes.is_empty());
    assert_eq!(restored.checkpoint_bytes()?, bytes);
    assert_eq!(second.checkpoint_bytes()?, bytes);
    Ok(())
}

#[test]
fn expiry_overflow_and_clock_failure_are_atomic() -> Result<(), Box<dyn Error>> {
    struct FailedClock;
    impl Clock for FailedClock {
        fn now(&self) -> Result<ClockReading, ClockError> {
            Err(ClockError::Poisoned)
        }
    }
    let clock = clock(1_000, 10)?;
    let mut owner = owner(8)?;
    birth(&mut owner, 3, &clock)?;
    let second = birth(&mut owner, 4, &clock)?;
    let record = owner
        .records
        .get_mut(&second.event_id.sequence)
        .ok_or("second")?;
    record.identity.revision = u64::MAX;
    record.supersedes_revision = Some(u64::MAX - 1);
    let before = owner.checkpoint_bytes()?;
    assert!(matches!(
        owner.apply(
            EventLifecycleCommand::ExpireDue,
            &super::tests::clock(2_000, 110)?
        ),
        Err(EventLifecycleError::Overflow)
    ));
    assert_eq!(owner.checkpoint_bytes()?, before);
    assert!(matches!(
        owner.apply(EventLifecycleCommand::Birth(seed(8)), &FailedClock),
        Err(EventLifecycleError::Clock(ClockError::Poisoned))
    ));
    assert_eq!(owner.checkpoint_bytes()?, before);
    Ok(())
}
