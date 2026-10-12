use super::*;
use crate::{
    EventBirth, EventLifecycleCommand, EventLifecycleLimits, EventLifecycleOwner,
    EventLifecycleState, ManualClock,
};
use eew_domain::{EvidenceClass, UtcTimestamp};

fn hash(value: u8) -> ContentHash {
    ContentHash::from_bytes([value; 32])
}
fn limits() -> DecisionLifecycleLimits {
    DecisionLifecycleLimits::new(8, 4, 4, 4).expect("limits")
}
fn clock() -> ManualClock {
    ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1000).expect("UTC")),
        MonotonicTimestamp::from_nanos(10),
    )
}
fn owner() -> DecisionLifecycleOwner {
    DecisionLifecycleOwner::new(
        hash(1),
        hash(2),
        EvidenceClass::SyntheticFaultInjection,
        limits(),
    )
}
fn target(value: u8) -> DecisionTargetRef {
    DecisionTargetRef {
        identity_sha256: hash(value),
        snapshot_sha256: hash(value + 10),
    }
}
fn draft(level: u16, targets: &[u8]) -> DecisionDraft {
    DecisionDraft {
        basis: DecisionBasis {
            policy_sha256: hash(3),
            evaluation_sha256: hash(4),
            policy_class: DecisionPolicyClass::Human,
            targets: targets.iter().copied().map(target).collect(),
            evidence_refs: vec![hash(5)],
            event_refs: vec![],
        },
        level,
        lease: DurationNanos::from_nanos(100),
    }
}
fn issue(owner: &mut DecisionLifecycleOwner, clock: &dyn Clock) -> DecisionLifecycleRecord {
    owner
        .apply(DecisionLifecycleCommand::Issue(draft(2, &[7])), clock)
        .expect("issue")
        .remove(0)
}
fn assert_rejected(
    owner: &mut DecisionLifecycleOwner,
    command: DecisionLifecycleCommand,
    clock: &dyn Clock,
) {
    let before = owner.checkpoint_bytes().expect("checkpoint");
    assert!(owner.apply(command, clock).is_err());
    assert_eq!(
        owner.checkpoint_bytes().expect("checkpoint"),
        before,
        "rejected commands must preserve every owner field"
    );
}

#[test]
fn all_actions_keep_identity_and_policy_provenance_and_pruning_does_not_reuse_ids() {
    let mut owner = owner();
    let clock = clock();
    let mut previous = issue(&mut owner, &clock);
    for (action, level, targets) in [
        (DecisionAction::Update, 2, vec![7]),
        (DecisionAction::Escalate, 3, vec![7]),
        (DecisionAction::Downgrade, 1, vec![7]),
        (DecisionAction::ExpandTargets, 1, vec![8, 7]),
        (DecisionAction::ContractTargets, 1, vec![8]),
    ] {
        clock
            .advance(DurationNanos::from_nanos(1))
            .expect("advance");
        let mut next = draft(level, &targets);
        next.basis.evaluation_sha256 =
            hash(u8::try_from(previous.identity.revision).expect("bounded fixture revision") + 20);
        let revision = owner
            .apply(
                DecisionLifecycleCommand::Revise {
                    expected: previous.identity,
                    action,
                    draft: next.clone(),
                },
                &clock,
            )
            .expect("revise")
            .remove(0);
        assert_eq!(revision.identity.decision_id, previous.identity.decision_id);
        assert_eq!(revision.identity.revision, previous.identity.revision + 1);
        assert_eq!(
            revision.supersedes_revision,
            Some(previous.identity.revision)
        );
        assert_eq!(revision.action, action);
        assert_eq!(
            revision.basis.evaluation_sha256,
            next.basis.evaluation_sha256
        );
        previous = revision;
    }
    let cancelled = owner
        .apply(
            DecisionLifecycleCommand::Cancel {
                expected: previous.identity,
                basis: previous.basis.clone(),
            },
            &clock,
        )
        .expect("cancel")
        .remove(0);
    assert_eq!(cancelled.state, DecisionLifecycleState::Cancelled);
    assert_eq!(cancelled.action, DecisionAction::Cancel);
    assert_rejected(
        &mut owner,
        DecisionLifecycleCommand::Revise {
            expected: cancelled.identity,
            action: DecisionAction::Update,
            draft: draft(1, &[8]),
        },
        &clock,
    );
    owner
        .apply(
            DecisionLifecycleCommand::PruneTerminal {
                expected: cancelled.identity,
            },
            &clock,
        )
        .expect("prune");
    let bytes = owner.checkpoint_bytes().expect("checkpoint");
    let (mut restored, changes) =
        DecisionLifecycleOwner::restore_checkpoint(&bytes, limits(), hash(2), &clock)
            .expect("restore");
    assert!(changes.is_empty());
    assert_eq!(
        issue(&mut restored, &clock).identity.decision_id.sequence,
        2
    );
}

#[test]
fn decision_changes_and_expiry_leave_the_referenced_event_active() {
    let clock = clock();
    let mut events = EventLifecycleOwner::new(
        hash(1),
        hash(2),
        EvidenceClass::SyntheticFaultInjection,
        EventLifecycleLimits::new(8, 4, 4).expect("limits"),
    );
    let event = events
        .apply(
            EventLifecycleCommand::Birth(EventBirth {
                evidence_refs: vec![hash(6)],
                lease: DurationNanos::from_nanos(1000),
            }),
            &clock,
        )
        .expect("birth")
        .remove(0);
    let event = events
        .apply(
            EventLifecycleCommand::Transition {
                expected: event.identity,
                state: EventLifecycleState::Active,
            },
            &clock,
        )
        .expect("active")
        .remove(0);
    let unchanged_event = events.checkpoint_bytes().expect("event checkpoint");
    let mut decisions = owner();
    let mut seed = draft(2, &[7]);
    seed.basis.event_refs.push(event.identity);
    let issued = decisions
        .apply(DecisionLifecycleCommand::Issue(seed.clone()), &clock)
        .expect("issue")
        .remove(0);
    seed.level = 1;
    let downgraded = decisions
        .apply(
            DecisionLifecycleCommand::Revise {
                expected: issued.identity,
                action: DecisionAction::Downgrade,
                draft: seed,
            },
            &clock,
        )
        .expect("downgrade")
        .remove(0);
    assert_eq!(downgraded.basis.event_refs, vec![event.identity]);
    clock
        .advance(DurationNanos::from_nanos(100))
        .expect("advance");
    let expired = decisions
        .apply(DecisionLifecycleCommand::ExpireDue, &clock)
        .expect("expire");
    assert_eq!(expired[0].state, DecisionLifecycleState::Expired);
    assert_eq!(
        events.checkpoint_bytes().expect("event checkpoint"),
        unchanged_event
    );
    assert_eq!(
        events.record(event.identity.event_id).expect("event").state,
        EventLifecycleState::Active
    );
}

#[test]
fn invalid_level_scope_and_policy_changes_are_atomic() {
    let clock = clock();
    let mut owner = owner();
    let prior = issue(&mut owner, &clock);
    for (action, level, targets) in [
        (DecisionAction::Issue, 2, vec![7]),
        (DecisionAction::Cancel, 2, vec![7]),
        (DecisionAction::Expire, 2, vec![7]),
        (DecisionAction::Update, 3, vec![7]),
        (DecisionAction::Escalate, 1, vec![7]),
        (DecisionAction::Downgrade, 3, vec![7]),
        (DecisionAction::Escalate, 3, vec![8]),
        (DecisionAction::ExpandTargets, 2, vec![8]),
        (DecisionAction::ExpandTargets, 3, vec![7, 8]),
        (DecisionAction::ContractTargets, 2, vec![7]),
    ] {
        assert_rejected(
            &mut owner,
            DecisionLifecycleCommand::Revise {
                expected: prior.identity,
                action,
                draft: draft(level, &targets),
            },
            &clock,
        );
    }
    let mut changed = draft(2, &[7]);
    changed.basis.policy_sha256 = hash(99);
    assert_rejected(
        &mut owner,
        DecisionLifecycleCommand::Revise {
            expected: prior.identity,
            action: DecisionAction::Update,
            draft: changed,
        },
        &clock,
    );
    let mut changed = draft(2, &[7]);
    changed.basis.policy_class = DecisionPolicyClass::FixedAsset;
    assert_rejected(
        &mut owner,
        DecisionLifecycleCommand::Revise {
            expected: prior.identity,
            action: DecisionAction::Update,
            draft: changed,
        },
        &clock,
    );
    let mut changed = draft(2, &[7, 8]);
    changed.basis.targets[0].snapshot_sha256 = hash(99);
    assert_rejected(
        &mut owner,
        DecisionLifecycleCommand::Revise {
            expected: prior.identity,
            action: DecisionAction::ExpandTargets,
            draft: changed,
        },
        &clock,
    );
    assert_rejected(
        &mut owner,
        DecisionLifecycleCommand::Cancel {
            expected: prior.identity,
            basis: draft(2, &[8]).basis,
        },
        &clock,
    );
    assert_rejected(
        &mut owner,
        DecisionLifecycleCommand::PruneTerminal {
            expected: prior.identity,
        },
        &clock,
    );
}

#[test]
fn namespace_stale_revision_and_terminal_actions_are_refused() {
    let clock = clock();
    let mut owner = owner();
    let prior = issue(&mut owner, &clock);
    for expected in [
        DecisionLifecycleRef {
            revision: 2,
            ..prior.identity
        },
        DecisionLifecycleRef {
            decision_id: LifecycleDecisionId {
                authority_sha256: hash(9),
                ..prior.identity.decision_id
            },
            ..prior.identity
        },
        DecisionLifecycleRef {
            decision_id: LifecycleDecisionId {
                sequence: 999,
                ..prior.identity.decision_id
            },
            ..prior.identity
        },
    ] {
        assert_rejected(
            &mut owner,
            DecisionLifecycleCommand::Cancel {
                expected,
                basis: prior.basis.clone(),
            },
            &clock,
        );
    }
    clock
        .advance(DurationNanos::from_nanos(100))
        .expect("advance");
    assert!(matches!(
        owner.apply(
            DecisionLifecycleCommand::Cancel {
                expected: prior.identity,
                basis: prior.basis.clone()
            },
            &clock
        ),
        Err(DecisionLifecycleError::LeaseExpired)
    ));
    let expired = owner
        .apply(DecisionLifecycleCommand::ExpireDue, &clock)
        .expect("expire")
        .remove(0);
    assert_eq!(expired.cause, DecisionRevisionCause::LeaseExpired);
    assert_rejected(
        &mut owner,
        DecisionLifecycleCommand::Cancel {
            expected: expired.identity,
            basis: expired.basis,
        },
        &clock,
    );
    assert!(
        owner
            .apply(DecisionLifecycleCommand::ExpireDue, &clock)
            .expect("repeat")
            .is_empty()
    );
}

#[test]
fn limits_duplicate_references_and_overflow_do_not_consume_an_identity() {
    assert!(DecisionLifecycleLimits::new(129, 4, 4, 4).is_err());
    assert!(DecisionLifecycleLimits::new(8, 65, 4, 4).is_err());
    assert!(DecisionLifecycleLimits::new(8, 4, 0, 4).is_err());
    assert!(DecisionLifecycleLimits::new(8, 4, 4, 17).is_err());
    let clock = clock();
    let mut owner = owner();
    let mut invalid = vec![
        draft(0, &[7]),
        draft(2, &[]),
        draft(2, &[7, 7]),
        draft(2, &[6, 7, 8, 9, 10]),
    ];
    let mut no_lease = draft(2, &[7]);
    no_lease.lease = DurationNanos::from_nanos(0);
    invalid.push(no_lease);
    let mut no_evidence = draft(2, &[7]);
    no_evidence.basis.evidence_refs.clear();
    invalid.push(no_evidence);
    let mut duplicates = draft(2, &[7]);
    duplicates.basis.evidence_refs.push(hash(5));
    invalid.push(duplicates);
    let mut huge_lease = draft(2, &[7]);
    huge_lease.lease = DurationNanos::from_nanos(u64::MAX);
    invalid.push(huge_lease);
    let mut invalid_event = draft(2, &[7]);
    invalid_event.basis.event_refs.push(EventLifecycleRef {
        event_id: crate::LifecycleEventId {
            authority_sha256: hash(8),
            sequence: 0,
        },
        revision: 1,
    });
    invalid.push(invalid_event);
    for draft in invalid {
        assert_rejected(&mut owner, DecisionLifecycleCommand::Issue(draft), &clock);
    }
    assert_eq!(issue(&mut owner, &clock).identity.decision_id.sequence, 1);
    let mut small = DecisionLifecycleOwner::new(
        hash(1),
        hash(2),
        EvidenceClass::SyntheticFaultInjection,
        DecisionLifecycleLimits::new(1, 4, 4, 0).expect("limits"),
    );
    issue(&mut small, &clock);
    assert_rejected(
        &mut small,
        DecisionLifecycleCommand::Issue(draft(2, &[7])),
        &clock,
    );
}

#[test]
fn monotonic_time_controls_expiry_even_when_utc_moves_backwards() {
    let clock = clock();
    let mut owner = owner();
    issue(&mut owner, &clock);
    let before = owner.checkpoint_bytes().expect("checkpoint");
    let backwards = ClockReading {
        utc: clock.now().expect("clock").utc,
        monotonic: MonotonicTimestamp::from_nanos(9),
    };
    assert!(matches!(
        owner.apply_at(DecisionLifecycleCommand::ExpireDue, backwards),
        Err(DecisionLifecycleError::ClockMovedBackwards)
    ));
    assert_eq!(owner.checkpoint_bytes().expect("checkpoint"), before);
    let earlier_utc = ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1).expect("UTC"));
    assert!(
        owner
            .apply_at(
                DecisionLifecycleCommand::ExpireDue,
                ClockReading {
                    utc: earlier_utc,
                    monotonic: MonotonicTimestamp::from_nanos(109)
                }
            )
            .expect("not yet")
            .is_empty()
    );
    let expired = owner
        .apply_at(
            DecisionLifecycleCommand::ExpireDue,
            ClockReading {
                utc: earlier_utc,
                monotonic: MonotonicTimestamp::from_nanos(110),
            },
        )
        .expect("due");
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].expires_at_monotonic.nanos(), 110);
    assert_eq!(expired[0].generated_at_utc, earlier_utc);
}

#[test]
fn read_only_inspection_and_clock_recovery_preserve_terminal_state_and_allocator() {
    let clock = clock();
    let mut owner = owner();
    let first = issue(&mut owner, &clock);
    let cancelled = owner
        .apply(
            DecisionLifecycleCommand::Cancel {
                expected: first.identity,
                basis: first.basis,
            },
            &clock,
        )
        .expect("cancel")
        .remove(0);
    issue(&mut owner, &clock);
    let original = owner.checkpoint_bytes().expect("checkpoint");
    clock
        .advance(DurationNanos::from_nanos(1000))
        .expect("advance");
    let recorded =
        DecisionLifecycleOwner::read_recorded_checkpoint(&original, limits()).expect("recorded");
    assert_eq!(recorded, owner);
    let (same_clock, expired) =
        DecisionLifecycleOwner::restore_checkpoint(&original, limits(), hash(2), &clock)
            .expect("same clock");
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].cause, DecisionRevisionCause::LeaseExpired);
    assert_eq!(
        same_clock.record(cancelled.identity.decision_id),
        Some(&cancelled)
    );
    let new_clock = ManualClock::new(
        clock.now().expect("clock").utc,
        MonotonicTimestamp::from_nanos(1),
    );
    let (mut restarted, recovered) =
        DecisionLifecycleOwner::restore_checkpoint(&original, limits(), hash(99), &new_clock)
            .expect("new epoch");
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].cause, DecisionRevisionCause::ClockEpochChanged);
    assert_eq!(recovered[0].clock_epoch_sha256, hash(99));
    assert_eq!(
        restarted.record(cancelled.identity.decision_id),
        Some(&cancelled)
    );
    assert_eq!(
        issue(&mut restarted, &new_clock)
            .identity
            .decision_id
            .sequence,
        3
    );
    assert_eq!(owner.checkpoint_bytes().expect("original"), original);
}

#[test]
fn deterministic_commands_and_canonical_reference_order_reproduce_exact_bytes() {
    let clock = clock();
    let mut first = owner();
    let mut second = owner();
    let mut unordered = draft(2, &[8, 7]);
    unordered.basis.evidence_refs = vec![hash(6), hash(5)];
    let mut ordered = unordered.clone();
    ordered.basis.targets.reverse();
    ordered.basis.evidence_refs.reverse();
    assert_eq!(
        first
            .apply(DecisionLifecycleCommand::Issue(unordered), &clock)
            .expect("first"),
        second
            .apply(DecisionLifecycleCommand::Issue(ordered), &clock)
            .expect("second")
    );
    assert_eq!(
        first.checkpoint_bytes().expect("first"),
        second.checkpoint_bytes().expect("second")
    );
    let expected = first.records().next().expect("record").identity;
    let command = DecisionLifecycleCommand::Revise {
        expected,
        action: DecisionAction::Escalate,
        draft: draft(3, &[7, 8]),
    };
    let command: DecisionLifecycleCommand =
        serde_json::from_slice(&serde_json::to_vec(&command).expect("encode")).expect("decode");
    let now = clock.now().expect("stamp");
    assert_eq!(
        first.apply_at(command.clone(), now).expect("first"),
        second.apply_at(command, now).expect("second")
    );
    assert_eq!(
        first.checkpoint_bytes().expect("first"),
        second.checkpoint_bytes().expect("second")
    );
}

#[test]
fn checkpoint_reader_rejects_corrupt_invariants_without_clock_recovery() {
    let clock = clock();
    let mut owner = owner();
    issue(&mut owner, &clock);
    let bytes = owner.checkpoint_bytes().expect("checkpoint");
    let checkpoint: serde_json::Value = serde_json::from_slice(&bytes).expect("JSON");
    let mut mutations = vec![];
    for (pointer, value) in [
        ("/schema_version", serde_json::json!("unknown")),
        ("/next_sequence", serde_json::json!(1)),
        ("/last_processed_at", serde_json::json!(0)),
        ("/records/0/identity/revision", serde_json::json!(0)),
        ("/records/0/supersedes_revision", serde_json::json!(1)),
        ("/records/0/level", serde_json::json!(0)),
        ("/records/0/state", serde_json::json!("expired")),
        ("/records/0/action", serde_json::json!("cancel")),
        ("/records/0/cause", serde_json::json!("lease_expired")),
        (
            "/records/0/evidence_class",
            serde_json::json!("prospective"),
        ),
        ("/records/0/expires_at_monotonic", serde_json::json!(10)),
        (
            "/records/0/clock_epoch_sha256",
            serde_json::to_value(hash(99)).expect("hash"),
        ),
    ] {
        let mut corrupt = checkpoint.clone();
        *corrupt.pointer_mut(pointer).expect("pointer") = value;
        mutations.push(corrupt);
    }
    let mut unknown = checkpoint.clone();
    unknown["notification_permission"] = serde_json::json!(true);
    mutations.push(unknown);
    let mut missing_floor = checkpoint.clone();
    missing_floor["records"] = serde_json::json!([]);
    missing_floor["last_processed_at"] = serde_json::Value::Null;
    mutations.push(missing_floor);
    let mut duplicate = checkpoint.clone();
    duplicate["records"]
        .as_array_mut()
        .expect("records")
        .push(checkpoint["records"][0].clone());
    mutations.push(duplicate);
    let mut references = checkpoint.clone();
    references["records"][0]["basis"]["targets"]
        .as_array_mut()
        .expect("targets")
        .push(serde_json::to_value(target(7)).expect("target"));
    mutations.push(references);
    for corrupt in mutations {
        assert!(
            DecisionLifecycleOwner::read_recorded_checkpoint(
                &serde_json::to_vec(&corrupt).expect("encode"),
                limits()
            )
            .is_err(),
            "{corrupt}"
        );
    }
    assert!(matches!(
        DecisionLifecycleOwner::read_recorded_checkpoint(
            &vec![b' '; MAX_DECISION_LIFECYCLE_CHECKPOINT_BYTES + 1],
            limits()
        ),
        Err(DecisionLifecycleError::CheckpointTooLarge)
    ));
    assert_eq!(owner.checkpoint_bytes().expect("unchanged"), bytes);
}

#[test]
fn revision_overflow_rolls_back_the_entire_due_batch() {
    let clock = clock();
    let mut owner = owner();
    issue(&mut owner, &clock);
    issue(&mut owner, &clock);
    let record = owner.records.get_mut(&2).expect("record");
    record.identity.revision = u64::MAX;
    record.supersedes_revision = Some(u64::MAX - 1);
    record.action = DecisionAction::Update;
    let original = owner.checkpoint_bytes().expect("checkpoint");
    let mut recorded = DecisionLifecycleOwner::read_recorded_checkpoint(&original, limits())
        .expect("authored overflow checkpoint");
    clock
        .advance(DurationNanos::from_nanos(100))
        .expect("advance");
    assert!(matches!(
        recorded.apply(DecisionLifecycleCommand::ExpireDue, &clock),
        Err(DecisionLifecycleError::Overflow)
    ));
    assert_eq!(recorded.checkpoint_bytes().expect("unchanged"), original);
    assert!(
        DecisionLifecycleOwner::restore_checkpoint(&original, limits(), hash(99), &clock).is_err()
    );
}

#[test]
fn failed_clock_and_identity_overflow_preserve_state_and_policy_classes_are_metadata() {
    struct FailedClock;
    impl Clock for FailedClock {
        fn now(&self) -> Result<ClockReading, ClockError> {
            Err(ClockError::BeforeUnixEpoch)
        }
    }
    let clock = clock();
    let mut owner = owner();
    let before = owner.checkpoint_bytes().expect("checkpoint");
    assert!(matches!(
        owner.apply(
            DecisionLifecycleCommand::Issue(draft(2, &[7])),
            &FailedClock
        ),
        Err(DecisionLifecycleError::Clock(_))
    ));
    assert_eq!(owner.checkpoint_bytes().expect("unchanged"), before);
    for class in [
        DecisionPolicyClass::Human,
        DecisionPolicyClass::FixedAsset,
        DecisionPolicyClass::ProtectiveAction,
    ] {
        let mut seed = draft(2, &[7]);
        seed.basis.policy_class = class;
        let record = owner
            .apply(DecisionLifecycleCommand::Issue(seed), &clock)
            .expect("metadata")
            .remove(0);
        assert_eq!(record.basis.policy_class, class);
        assert!(
            record.basis.event_refs.is_empty(),
            "direct motion needs no associated source"
        );
        let json = serde_json::to_value(&record).expect("record");
        assert!(json.get("notification_permission").is_none());
        assert!(json.get("protective_action_enabled").is_none());
    }
    owner.next_sequence = u64::MAX;
    assert_rejected(
        &mut owner,
        DecisionLifecycleCommand::Issue(draft(2, &[7])),
        &clock,
    );
}
