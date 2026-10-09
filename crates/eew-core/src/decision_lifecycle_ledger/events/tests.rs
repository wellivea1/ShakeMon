use super::*;
use crate::{
    DecisionDraft, DecisionLifecycleLedger, DecisionLifecycleLedgerConfig,
    DecisionLifecycleLedgerLimits, DecisionLifecycleLimits, DecisionLifecycleProducer,
    DecisionPolicyClass, DecisionTargetRef, EventBirth, EventLifecycleCommand,
    EventLifecycleLedger, EventLifecycleLedgerConfig, EventLifecycleLedgerLimits,
    EventLifecycleLimits, EventLifecycleRecord, ManualClock,
};
use eew_domain::{DurationNanos, MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp};
use std::{
    error::Error,
    fs,
    path::{Path, PathBuf},
};
use tempfile::TempDir;

fn digest(value: u8) -> ContentHash {
    ContentHash::from_bytes([value; 32])
}
fn clock() -> Result<ManualClock, Box<dyn Error>> {
    Ok(ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1000)?),
        MonotonicTimestamp::from_nanos(10),
    ))
}
fn limits() -> Result<DecisionEventBindingLimits, DecisionEventBindingError> {
    DecisionEventBindingLimits::new(128, 60_000)
}
fn draft(refs: Vec<EventLifecycleRef>) -> DecisionDraft {
    DecisionDraft {
        level: 1,
        lease: DurationNanos::from_nanos(100),
        basis: DecisionBasis {
            policy_sha256: digest(6),
            evaluation_sha256: digest(7),
            policy_class: DecisionPolicyClass::Human,
            targets: vec![DecisionTargetRef {
                identity_sha256: digest(8),
                snapshot_sha256: digest(9),
            }],
            evidence_refs: vec![digest(10)],
            event_refs: refs,
        },
    }
}
struct Fixture {
    temp: TempDir,
    decision_root: PathBuf,
    event_root: PathBuf,
    decisions: DecisionLifecycleLedgerSnapshot,
    events: EventLifecycleLedgerSnapshot,
    birth: EventLifecycleRecord,
    cancelled: EventLifecycleRecord,
    event_config: EventLifecycleLedgerConfig,
}
fn fixture(kind: &str) -> Result<Fixture, Box<dyn Error>> {
    let temp = TempDir::new()?;
    let event_root = temp.path().join("events");
    let decision_root = temp.path().join("decisions");
    let clock = clock()?;
    let event_config = EventLifecycleLedgerConfig {
        authority_sha256: digest(1),
        evidence_class: if kind == "mixed" {
            EvidenceClass::HistoricalScientificReplay
        } else {
            EvidenceClass::SyntheticFaultInjection
        },
        producer: EventLifecycleProducer {
            software_sha256: digest(3),
            configuration_sha256: digest(4),
        },
        lifecycle_limits: EventLifecycleLimits::new(4, 4, 4)?,
        storage_limits: EventLifecycleLedgerLimits::new(64, 4 * 1024 * 1024)?,
    };
    let mut events = EventLifecycleLedger::create(&event_root, event_config, digest(2))?;
    let birth = events
        .apply(
            EventLifecycleCommand::Birth(EventBirth {
                evidence_refs: vec![digest(5)],
                lease: DurationNanos::from_nanos(100),
            }),
            &clock,
        )?
        .revisions[0]
        .clone();
    let cancelled = events
        .apply(
            EventLifecycleCommand::Transition {
                expected: birth.identity,
                state: EventLifecycleState::Cancelled,
            },
            &clock,
        )?
        .revisions[0]
        .clone();
    events.apply(
        EventLifecycleCommand::PruneTerminal {
            expected: cancelled.identity,
        },
        &clock,
    )?;
    let event_head = events.head().ok_or("event head")?;
    drop(events);
    let decision_config = DecisionLifecycleLedgerConfig {
        authority_sha256: digest(11),
        evidence_class: EvidenceClass::SyntheticFaultInjection,
        producer: DecisionLifecycleProducer {
            software_sha256: digest(12),
            configuration_sha256: digest(13),
        },
        lifecycle_limits: DecisionLifecycleLimits::new(4, 4, 4, 4)?,
        storage_limits: DecisionLifecycleLedgerLimits::new(64, 4 * 1024 * 1024)?,
    };
    let mut decisions =
        DecisionLifecycleLedger::create(&decision_root, decision_config, digest(2))?;
    let first_refs = if kind == "empty" {
        vec![]
    } else {
        vec![birth.identity]
    };
    let mut first_draft = draft(first_refs);
    let issued = decisions
        .apply(DecisionLifecycleCommand::Issue(first_draft.clone()), &clock)?
        .revisions[0]
        .clone();
    first_draft.basis.event_refs = match kind {
        "empty" => vec![],
        "missing" => vec![
            EventLifecycleRef {
                revision: 99,
                ..birth.identity
            },
            EventLifecycleRef {
                event_id: crate::LifecycleEventId {
                    authority_sha256: digest(99),
                    sequence: 1,
                },
                revision: 1,
            },
        ],
        _ => vec![cancelled.identity],
    };
    first_draft.basis.evaluation_sha256 = digest(17);
    let revised = decisions
        .apply(
            DecisionLifecycleCommand::Revise {
                expected: issued.identity,
                action: crate::DecisionAction::Update,
                draft: first_draft.clone(),
            },
            &clock,
        )?
        .revisions[0]
        .identity;
    let withdrawn = decisions
        .apply(
            DecisionLifecycleCommand::Cancel {
                expected: revised,
                basis: first_draft.basis,
            },
            &clock,
        )?
        .revisions[0]
        .identity;
    decisions.apply(
        DecisionLifecycleCommand::PruneTerminal {
            expected: withdrawn,
        },
        &clock,
    )?;
    let decision_head = decisions.head().ok_or("decision head")?;
    drop(decisions);
    Ok(Fixture {
        temp,
        decision_root: decision_root.clone(),
        event_root: event_root.clone(),
        decisions: DecisionLifecycleLedger::read_snapshot(
            decision_root,
            decision_config,
            decision_head,
        )?,
        events: EventLifecycleLedger::read_snapshot(event_root, event_config, event_head)?,
        birth,
        cancelled,
        event_config,
    })
}
type RetainedFiles = Vec<(PathBuf, Vec<u8>)>;
fn retained(root: &Path) -> Result<RetainedFiles, Box<dyn Error>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            files.extend(retained(&entry.path())?);
        } else if !entry.file_name().to_string_lossy().ends_with(".lock") {
            files.push((entry.path(), fs::read(entry.path())?));
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(files)
}

#[test]
fn exact_pruned_revisions_and_provenance_bind_without_state_or_byte_changes()
-> Result<(), Box<dyn Error>> {
    let f = fixture("complete")?;
    assert_eq!(f.events.owner().records().count(), 0);
    assert_eq!(f.decisions.owner().records().count(), 0);
    let before = retained(f.temp.path())?;
    let decision_checkpoint = f.decisions.owner().checkpoint_bytes()?;
    let event_checkpoint = f.events.owner().checkpoint_bytes()?;
    let report =
        f.decisions
            .verify_event_references(&[], &[(&f.events, f.events.head())], limits()?)?;
    assert_eq!(report.schema_version, DECISION_EVENT_BINDING_SCHEMA);
    assert_eq!(report.decision_commits_scanned, 5);
    assert_eq!(report.event_commits_scanned, 4);
    assert!(report.all_event_references_matched);
    assert!(report.all_matches_within_acknowledged_prefixes);
    assert_eq!(report.references.len(), 2);
    for (row, original) in report.references.iter().zip([&f.birth, &f.cancelled]) {
        assert_eq!(row.reference, original.identity);
        let (occurrences, first, last) = if original.identity == f.birth.identity {
            (1, 2, 2)
        } else {
            (2, 3, 4)
        };
        assert_eq!(row.submitted_basis_occurrences, occurrences);
        assert_eq!(row.emitted_basis_occurrences, occurrences);
        assert_eq!(row.first_decision_occurrence.commit_head.sequence, first);
        assert_eq!(row.last_decision_occurrence.commit_head.sequence, last);
        let matched = row.matched_revision.as_ref().ok_or("match")?;
        assert_eq!(
            matched.canonical_record_sha256,
            hash(&serde_json::to_vec(original)?)
        );
        assert_eq!(
            matched.record_schema_version,
            crate::EVENT_LIFECYCLE_RECORD_SCHEMA
        );
        assert_eq!(matched.state_as_recorded, original.state);
        assert_eq!(matched.clock_epoch_sha256, original.clock_epoch_sha256);
        assert_eq!(matched.producer, f.event_config.producer);
    }
    assert_eq!(retained(f.temp.path())?, before);
    assert_eq!(f.decisions.owner().checkpoint_bytes()?, decision_checkpoint);
    assert_eq!(f.events.owner().checkpoint_bytes()?, event_checkpoint);
    Ok(())
}

#[test]
fn missing_foreign_and_unacknowledged_references_are_explicit_and_classes_remain_recorded()
-> Result<(), Box<dyn Error>> {
    let f = fixture("missing")?;
    let report =
        f.decisions
            .verify_event_references(&[], &[(&f.events, f.events.head())], limits()?)?;
    assert!(!report.all_event_references_matched);
    assert!(!report.all_matches_within_acknowledged_prefixes);
    assert_eq!(
        report.references[0].status,
        DecisionEventBindingStatus::Matched
    );
    assert_eq!(
        report.references[1].status,
        DecisionEventBindingStatus::MissingRevision
    );
    assert_eq!(
        report.references[2].status,
        DecisionEventBindingStatus::OutsideSuppliedEventAuthority
    );
    assert!(report.references[1].matched_revision.is_none());
    let f = fixture("mixed")?;
    let genesis = f
        .events
        .retained_revision_batches()
        .next()
        .ok_or("genesis")??
        .head;
    let report = f
        .decisions
        .verify_event_references(&[], &[(&f.events, genesis)], limits()?)?;
    assert!(report.all_event_references_matched);
    assert!(!report.all_matches_within_acknowledged_prefixes);
    assert_eq!(
        report.decision_evidence_class,
        EvidenceClass::SyntheticFaultInjection
    );
    assert_eq!(
        report.event_evidence_class,
        EvidenceClass::HistoricalScientificReplay
    );
    assert!(report.references.iter().all(|row| {
        row.matched_revision.as_ref().is_some_and(|revision| {
            !revision.emission_within_acknowledged_prefix
                && revision.evidence_class == EvidenceClass::HistoricalScientificReplay
        })
    }));
    let bad = EventLifecycleLedgerHead {
        commit_sha256: digest(99),
        ..genesis
    };
    assert!(
        f.decisions
            .verify_event_references(&[], &[(&f.events, bad)], limits()?)
            .is_err()
    );
    Ok(())
}

#[test]
fn no_event_basis_limits_and_deadlines_refuse_incomplete_inventories() -> Result<(), Box<dyn Error>>
{
    let f = fixture("empty")?;
    let report =
        f.decisions
            .verify_event_references(&[], &[(&f.events, f.events.head())], limits()?)?;
    assert!(report.references.is_empty());
    assert!(report.all_event_references_matched);
    for (count, millis) in [(0, 100), (16385, 100), (1, 0), (1, 300001)] {
        assert!(DecisionEventBindingLimits::new(count, millis).is_err());
    }
    let f = fixture("complete")?;
    assert!(matches!(
        f.decisions.verify_event_references(
            &[],
            &[(&f.events, f.events.head())],
            DecisionEventBindingLimits::new(1, 60000)?
        ),
        Err(DecisionEventBindingError::ReferenceLimit)
    ));
    let started = Instant::now()
        .checked_sub(Duration::from_secs(1))
        .ok_or("instant")?;
    assert!(matches!(
        f.decisions.verify_event_references_started(
            &[],
            &[(&f.events, f.events.head())],
            DecisionEventBindingLimits::new(128, 1)?,
            started
        ),
        Err(DecisionEventBindingError::Deadline)
    ));
    assert!(
        f.decisions
            .verify_event_references(&[], &[], limits()?)
            .is_err()
    );
    Ok(())
}

#[test]
fn changed_decision_or_event_bytes_refuse_after_snapshot_replay() -> Result<(), Box<dyn Error>> {
    for event in [false, true] {
        let f = fixture("complete")?;
        let path = if event {
            &f.event_root
        } else {
            &f.decision_root
        };
        fs::write(path.join(name(1)), b"changed after replay")?;
        let before = retained(f.temp.path())?;
        assert!(
            f.decisions
                .verify_event_references(&[], &[(&f.events, f.events.head())], limits()?)
                .is_err()
        );
        assert_eq!(retained(f.temp.path())?, before);
    }
    Ok(())
}

#[test]
fn both_continued_histories_preserve_pruned_bindings_old_producers_and_tail_prefixes()
-> Result<(), Box<dyn Error>> {
    let f = fixture("complete")?;
    let mut events = f.events;
    let mut decisions = f.decisions;
    let old_event_head = events.head();
    let event_producer = EventLifecycleProducer {
        software_sha256: digest(20),
        configuration_sha256: digest(21),
    };
    let event_plan = events.plan_continuation(event_producer)?;
    events.seal_continuation(&event_plan, digest(22))?;
    let event_root = f.temp.path().join("event-successor");
    let child = EventLifecycleLedger::finish_registered_continuation(
        &event_root,
        &events,
        &event_plan,
        digest(22),
    )?;
    let (mut child, _) = child.into_writer(digest(2), &clock()?)?;
    let new_birth = child.apply(
        EventLifecycleCommand::Birth(EventBirth {
            evidence_refs: vec![digest(23)],
            lease: DurationNanos::from_nanos(100),
        }),
        &clock()?,
    )?;
    drop(child);
    let mut event_config = f.event_config;
    event_config.producer = event_producer;
    let child_event = EventLifecycleLedger::read_continued_snapshot(
        &event_root,
        event_config,
        event_plan.head(),
        &events,
        digest(22),
    )?;
    let decision_plan = decisions.plan_continuation(decisions.config.producer)?;
    decisions.seal_continuation(&decision_plan, digest(24))?;
    let decision_root = f.temp.path().join("decision-successor");
    let child = DecisionLifecycleLedger::finish_registered_continuation(
        &decision_root,
        &decisions,
        &decision_plan,
        digest(24),
    )?;
    let (mut child, _) = child.into_writer(digest(2), &clock()?)?;
    child.apply(
        DecisionLifecycleCommand::Issue(draft(vec![
            f.birth.identity,
            new_birth.revisions[0].identity,
        ])),
        &clock()?,
    )?;
    drop(child);
    let child_decision = DecisionLifecycleLedger::read_continued_snapshot(
        &decision_root,
        decisions.config,
        decision_plan.head(),
        &decisions,
        digest(24),
    )?;
    let before = retained(f.temp.path())?;
    let chain = [(&events, old_event_head), (&child_event, event_plan.head())];
    let report = child_decision.verify_event_references(&[&decisions], &chain, limits()?)?;
    assert_eq!(report.decision_journals, 2);
    assert_eq!(report.event_journals, 2);
    assert_eq!(report.decision_commits_scanned, 7);
    assert_eq!(report.event_commits_scanned, 6);
    assert_eq!(report.references.len(), 3);
    assert!(report.all_event_references_matched);
    assert!(!report.all_matches_within_acknowledged_prefixes);
    let old = &report.references[0];
    assert_eq!(old.first_decision_occurrence.journal_generation, 0);
    assert_eq!(old.last_decision_occurrence.journal_generation, 1);
    assert_eq!(
        old.matched_revision.as_ref().ok_or("old")?.producer,
        f.event_config.producer
    );
    let new = report.references[2]
        .matched_revision
        .as_ref()
        .ok_or("new")?;
    assert_eq!(new.event_journal_generation, 1);
    assert_eq!(new.producer, event_producer);
    assert!(!new.emission_within_acknowledged_prefix);
    assert!(
        child_decision
            .verify_event_references(&[], &chain, limits()?)
            .is_err()
    );
    assert!(
        child_decision
            .verify_event_references(
                &[&decisions],
                &[(&child_event, event_plan.head())],
                limits()?
            )
            .is_err()
    );
    assert_eq!(retained(f.temp.path())?, before);
    Ok(())
}
