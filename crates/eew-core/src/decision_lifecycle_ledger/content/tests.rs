use super::*;
use crate::{
    DecisionAction, DecisionDraft, DecisionLifecycleLedger, DecisionLifecycleLedgerConfig,
    DecisionLifecycleLedgerLimits, DecisionLifecycleLimits, DecisionLifecycleProducer,
    DecisionPolicyClass, DecisionTargetRef, LifecycleEventId, ManualClock,
};
use eew_domain::{
    DurationNanos, EvidenceClass, MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp,
};
use std::{cell::Cell, error::Error, io, path::PathBuf};
use tempfile::TempDir;

struct Fixture {
    _temp: TempDir,
    root: PathBuf,
    artifacts: PathBuf,
    snapshot: DecisionLifecycleLedgerSnapshot,
    contents: BTreeMap<ContentHash, Vec<u8>>,
}
fn limits() -> Result<DecisionReferenceContentLimits, DecisionReferenceContentError> {
    DecisionReferenceContentLimits::new(128, 1024, 65536, 60000)
}
fn basis(label: &str, contents: &mut BTreeMap<ContentHash, Vec<u8>>) -> DecisionBasis {
    let mut content = |kind: &str| {
        let bytes = format!("{kind}-{label}").into_bytes();
        let digest = hash(&bytes);
        contents.insert(digest, bytes);
        digest
    };
    DecisionBasis {
        policy_sha256: content("policy"),
        evaluation_sha256: content("evaluation"),
        policy_class: DecisionPolicyClass::Human,
        targets: vec![DecisionTargetRef {
            identity_sha256: hash(b"logical target identity"),
            snapshot_sha256: content("snapshot"),
        }],
        evidence_refs: vec![content("evidence")],
        event_refs: vec![EventLifecycleRef {
            event_id: LifecycleEventId {
                authority_sha256: hash(b"event authority"),
                sequence: 1,
            },
            revision: 2,
        }],
    }
}
fn producer(
    label: &str,
    contents: &mut BTreeMap<ContentHash, Vec<u8>>,
) -> DecisionLifecycleProducer {
    let software = format!("software-{label}").into_bytes();
    let config = format!("config-{label}").into_bytes();
    let result = DecisionLifecycleProducer {
        software_sha256: hash(&software),
        configuration_sha256: hash(&config),
    };
    contents.insert(hash(&software), software);
    contents.insert(hash(&config), config);
    result
}
fn fixture() -> Result<Fixture, Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path().join("ledger");
    let artifacts = temp.path().join("artifacts");
    fs::create_dir(&artifacts)?;
    let mut contents = BTreeMap::new();
    let mut config = DecisionLifecycleLedgerConfig {
        authority_sha256: hash(b"decision authority"),
        evidence_class: EvidenceClass::SyntheticFaultInjection,
        producer: producer("old", &mut contents),
        lifecycle_limits: DecisionLifecycleLimits::new(4, 4, 4, 4)?,
        storage_limits: DecisionLifecycleLedgerLimits::new(32, 1048576)?,
    };
    let epoch = hash(b"epoch");
    let clock = ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1000)?),
        MonotonicTimestamp::from_nanos(10),
    );
    let mut ledger = DecisionLifecycleLedger::create(&root, config, epoch)?;
    let genesis = ledger.head().ok_or("genesis")?;
    let issue = ledger.apply(
        DecisionLifecycleCommand::Issue(DecisionDraft {
            basis: basis("old", &mut contents),
            level: 1,
            lease: DurationNanos::from_nanos(100),
        }),
        &clock,
    )?;
    let mut updated = basis("new", &mut contents);
    updated.policy_sha256 = hash(b"policy-old");
    let revised = ledger.apply(
        DecisionLifecycleCommand::Revise {
            expected: issue.revisions[0].identity,
            action: DecisionAction::Update,
            draft: DecisionDraft {
                basis: updated.clone(),
                level: 1,
                lease: DurationNanos::from_nanos(100),
            },
        },
        &clock,
    )?;
    let cancelled = ledger.apply(
        DecisionLifecycleCommand::Cancel {
            expected: revised.revisions[0].identity,
            basis: updated,
        },
        &clock,
    )?;
    ledger.apply(
        DecisionLifecycleCommand::PruneTerminal {
            expected: cancelled.revisions[0].identity,
        },
        &clock,
    )?;
    let second = ledger.apply(
        DecisionLifecycleCommand::Issue(DecisionDraft {
            basis: basis("new", &mut contents),
            level: 1,
            lease: DurationNanos::from_nanos(100),
        }),
        &clock,
    )?;
    let second_cancelled = ledger.apply(
        DecisionLifecycleCommand::Cancel {
            expected: second.revisions[0].identity,
            basis: basis("new", &mut contents),
        },
        &clock,
    )?;
    ledger.apply(
        DecisionLifecycleCommand::PruneTerminal {
            expected: second_cancelled.revisions[0].identity,
        },
        &clock,
    )?;
    drop(ledger);
    config.producer = producer("new", &mut contents);
    let (mut ledger, recovery) =
        DecisionLifecycleLedger::open(&root, config, genesis, epoch, &clock)?;
    assert!(recovery.is_none());
    ledger.apply(DecisionLifecycleCommand::ExpireDue, &clock)?;
    drop(ledger);
    for (digest, bytes) in &contents {
        fs::write(artifacts.join(format!("{}.bin", digest.to_hex())), bytes)?;
    }
    let snapshot = DecisionLifecycleLedger::read_snapshot(&root, config, genesis)?;
    Ok(Fixture {
        _temp: temp,
        root,
        artifacts,
        snapshot,
        contents,
    })
}
fn files(root: &Path) -> Result<BTreeMap<String, Vec<u8>>, Box<dyn Error>> {
    let mut files = BTreeMap::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_file() && entry.file_name() != super::super::LOCK_NAME {
            files.insert(
                entry.file_name().to_string_lossy().into_owned(),
                fs::read(entry.path())?,
            );
        }
    }
    Ok(files)
}

#[test]
fn complete_content_audit_retains_pruned_bases_and_all_producer_versions_without_writes()
-> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    assert_eq!(fixture.snapshot.owner().records().count(), 0);
    let original = files(&fixture.root)?;
    let original_artifacts = files(&fixture.artifacts)?;
    let report = fixture
        .snapshot
        .verify_reference_content(&fixture.artifacts, limits()?)?;
    assert_eq!(report.schema_version, DECISION_REFERENCE_CONTENT_SCHEMA);
    assert_eq!(report.retained_commits, 9);
    assert_eq!(report.references.len(), 12);
    assert!(report.all_content_digests_match);
    assert_eq!(
        report.total_content_bytes_read,
        fixture
            .contents
            .values()
            .map(|v| v.len() as u64)
            .sum::<u64>()
    );
    for row in &report.references {
        assert_eq!(row.status, DecisionReferenceContentStatus::Matched);
        assert_eq!(row.actual_sha256, Some(row.sha256));
        assert_eq!(row.bytes_read, fixture.contents[&row.sha256].len() as u64);
    }
    let old = report
        .references
        .iter()
        .find(|r| r.sha256 == hash(b"policy-old"))
        .ok_or("old policy")?;
    assert_eq!(
        (
            old.first_commit_sequence,
            old.last_commit_sequence,
            old.recorded_occurrences
        ),
        (2, 4, 6)
    );
    let old_software = report
        .references
        .iter()
        .find(|r| r.sha256 == hash(b"software-old"))
        .ok_or("old producer")?;
    assert_eq!(
        (
            old_software.first_commit_sequence,
            old_software.last_commit_sequence
        ),
        (1, 8)
    );
    let new_software = report
        .references
        .iter()
        .find(|r| r.sha256 == hash(b"software-new"))
        .ok_or("new producer")?;
    assert_eq!(
        (
            new_software.first_commit_sequence,
            new_software.last_commit_sequence
        ),
        (9, 9)
    );
    assert_eq!(
        report.unverified_target_identities,
        BTreeSet::from([hash(b"logical target identity")])
    );
    assert_eq!(report.unverified_event_revisions.len(), 1);
    assert_eq!(files(&fixture.root)?, original);
    assert_eq!(files(&fixture.artifacts)?, original_artifacts);
    Ok(())
}

#[test]
fn missing_corrupt_nonregular_and_oversized_objects_remain_individual_failures()
-> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let path = |bytes: &[u8]| {
        fixture
            .artifacts
            .join(format!("{}.bin", hash(bytes).to_hex()))
    };
    fs::remove_file(path(b"software-old"))?;
    fs::write(path(b"config-old"), b"corruption")?;
    fs::remove_file(path(b"policy-old"))?;
    fs::create_dir(path(b"policy-old"))?;
    fs::write(path(b"evaluation-old"), vec![0; 1025])?;
    let original = files(&fixture.root)?;
    let report = fixture
        .snapshot
        .verify_reference_content(&fixture.artifacts, limits()?)?;
    assert!(!report.all_content_digests_match);
    assert_eq!(report.references.len(), 12);
    for (bytes, status) in [
        (
            b"software-old".as_slice(),
            DecisionReferenceContentStatus::Missing,
        ),
        (b"config-old", DecisionReferenceContentStatus::HashMismatch),
        (
            b"policy-old",
            DecisionReferenceContentStatus::NonRegularObject,
        ),
        (
            b"evaluation-old",
            DecisionReferenceContentStatus::ObjectTooLarge,
        ),
    ] {
        assert_eq!(
            report
                .references
                .iter()
                .find(|r| r.sha256 == hash(bytes))
                .ok_or("reference")?
                .status,
            status
        );
    }
    assert_eq!(files(&fixture.root)?, original);
    Ok(())
}

#[test]
fn inventory_and_total_limits_are_explicit_and_never_overread() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    assert!(matches!(
        fixture.snapshot.verify_reference_content(
            &fixture.artifacts,
            DecisionReferenceContentLimits::new(1, 1024, 65536, 60000)?
        ),
        Err(DecisionReferenceContentError::ReferenceLimit)
    ));
    let total = fixture
        .contents
        .values()
        .map(|v| v.len() as u64)
        .sum::<u64>()
        - 1;
    let report = fixture.snapshot.verify_reference_content(
        &fixture.artifacts,
        DecisionReferenceContentLimits::new(128, 1024, total, 60000)?,
    )?;
    assert!(!report.all_content_digests_match);
    assert!(report.total_content_bytes_read <= total);
    assert_eq!(
        report.total_content_bytes_read,
        report.references.iter().map(|r| r.bytes_read).sum::<u64>()
    );
    assert!(
        report
            .references
            .iter()
            .any(|r| r.status == DecisionReferenceContentStatus::TotalByteLimit)
    );
    for parameters in [
        (0, 1, 1, 1),
        (65537, 1, 1, 1),
        (1, 0, 1, 1),
        (1, 1073741825, 1, 1),
        (1, 1, 0, 1),
        (1, 1, 4294967297, 1),
        (1, 1, 1, 0),
        (1, 1, 1, 300001),
    ] {
        assert!(
            DecisionReferenceContentLimits::new(
                parameters.0,
                parameters.1,
                parameters.2,
                parameters.3
            )
            .is_err()
        );
    }
    Ok(())
}

#[test]
fn deadline_unavailable_roots_and_changed_commit_refuse_without_initialization()
-> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let earlier = Instant::now()
        .checked_sub(Duration::from_secs(1))
        .ok_or("instant")?;
    assert!(matches!(
        fixture.snapshot.verify_reference_content_started(
            &fixture.artifacts,
            DecisionReferenceContentLimits::new(128, 1024, 65536, 1)?,
            earlier
        ),
        Err(DecisionReferenceContentError::InventoryDeadline)
    ));
    let absent = fixture.artifacts.join("absent");
    assert!(
        fixture
            .snapshot
            .verify_reference_content(&absent, limits()?)
            .is_err()
    );
    assert!(!absent.exists());
    let file = fixture.artifacts.join("not-a-directory");
    fs::write(&file, b"x")?;
    assert!(matches!(
        fixture.snapshot.verify_reference_content(&file, limits()?),
        Err(DecisionReferenceContentError::InvalidRoot)
    ));
    let commit = fixture.root.join(name(2));
    let mut bytes = fs::read(&commit)?;
    bytes.push(b' ');
    fs::write(&commit, &bytes)?;
    assert!(matches!(
        fixture
            .snapshot
            .verify_reference_content(&fixture.artifacts, limits()?),
        Err(DecisionReferenceContentError::Ledger(
            DecisionLifecycleLedgerError::Integrity
        ))
    ));
    assert_eq!(fs::read(&commit)?, bytes);
    Ok(())
}

#[test]
fn streaming_hash_uses_exact_bytes_and_exposes_partial_read_failure_and_deadline()
-> Result<(), Box<dyn Error>> {
    let expected =
        ContentHash::from_hex("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")?;
    let (status, count, actual) =
        hash_content_reader(&mut b"abc trailing".as_slice(), expected, 3, &|| false);
    assert_eq!(
        (status, count, actual),
        (DecisionReferenceContentStatus::Matched, 3, Some(expected))
    );
    let (status, count, _) = hash_content_reader(&mut b"ab".as_slice(), expected, 3, &|| false);
    assert_eq!(
        (status, count),
        (DecisionReferenceContentStatus::ReadFailure, 2)
    );
    struct Failing;
    impl Read for Failing {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("authored failure"))
        }
    }
    assert_eq!(
        hash_content_reader(&mut Failing, expected, 3, &|| false).0,
        DecisionReferenceContentStatus::ReadFailure
    );
    let checks = Cell::new(0);
    let expired = || {
        let value = checks.get();
        checks.set(value + 1);
        value >= 1
    };
    let bytes = vec![0_u8; 131072];
    let (status, count, actual) =
        hash_content_reader(&mut bytes.as_slice(), expected, 131072, &expired);
    assert_eq!(
        (status, count, actual),
        (DecisionReferenceContentStatus::Deadline, 65536, None)
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn reference_file_symlinks_are_not_followed() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let digest = hash(b"policy-old");
    let path = fixture.artifacts.join(format!("{}.bin", digest.to_hex()));
    fs::remove_file(&path)?;
    let outside = fixture.artifacts.join("outside");
    fs::write(&outside, b"policy-old")?;
    std::os::unix::fs::symlink(&outside, &path)?;
    let report = fixture
        .snapshot
        .verify_reference_content(&fixture.artifacts, limits()?)?;
    assert_eq!(
        report
            .references
            .iter()
            .find(|r| r.sha256 == digest)
            .ok_or("policy")?
            .status,
        DecisionReferenceContentStatus::NonRegularObject
    );
    assert!(!report.all_content_digests_match);
    Ok(())
}

#[test]
fn continued_content_audit_covers_pruned_predecessors_and_requires_complete_chain()
-> Result<(), Box<dyn Error>> {
    let mut fixture = fixture()?;
    let producer = producer("successor", &mut fixture.contents);
    for (digest, bytes) in &fixture.contents {
        fs::write(
            fixture.artifacts.join(format!("{}.bin", digest.to_hex())),
            bytes,
        )?;
    }
    let mut parent = fixture.snapshot;
    let plan = parent.plan_continuation(producer)?;
    let registration = hash(b"successor registration");
    parent.seal_continuation(&plan, registration)?;
    let child = DecisionLifecycleLedger::finish_registered_continuation(
        fixture._temp.path().join("successor"),
        &parent,
        &plan,
        registration,
    )?;
    assert_eq!(child.owner().records().count(), 0);
    assert!(matches!(
        child.verify_reference_content(&fixture.artifacts, limits()?),
        Err(DecisionReferenceContentError::Ledger(
            DecisionLifecycleLedgerError::PredecessorRequired
        ))
    ));
    let report = child.verify_reference_content_with_predecessors(
        &fixture.artifacts,
        limits()?,
        &[&parent],
    )?;
    assert_eq!(
        report.schema_version,
        DECISION_REFERENCE_CHAIN_CONTENT_SCHEMA
    );
    assert_eq!(report.retained_commits, 10);
    assert_eq!(report.retained_journals, Some(2));
    assert_eq!(report.references.len(), 14);
    assert!(report.all_content_digests_match);
    let old_policy = report
        .references
        .iter()
        .find(|row| row.sha256 == hash(b"policy-old"))
        .ok_or("old policy")?;
    assert_eq!(old_policy.first_journal_generation, Some(0));
    assert_eq!(old_policy.last_journal_generation, Some(0));
    let successor = report
        .references
        .iter()
        .find(|row| row.sha256 == producer.software_sha256)
        .ok_or("software")?;
    assert_eq!(successor.first_journal_generation, Some(1));
    assert_eq!(successor.first_commit_sequence, 1);
    let missing = fixture
        .artifacts
        .join(format!("{}.bin", hash(b"policy-old").to_hex()));
    fs::remove_file(&missing)?;
    let report = child.verify_reference_content_with_predecessors(
        &fixture.artifacts,
        limits()?,
        &[&parent],
    )?;
    assert!(!report.all_content_digests_match);
    assert_eq!(
        report
            .references
            .iter()
            .find(|row| row.sha256 == hash(b"policy-old"))
            .ok_or("missing")?
            .status,
        DecisionReferenceContentStatus::Missing
    );
    fs::write(
        fixture.root.join(super::super::name(1)),
        b"corrupt predecessor",
    )?;
    assert!(
        child
            .verify_reference_content_with_predecessors(&fixture.artifacts, limits()?, &[&parent])
            .is_err()
    );
    Ok(())
}
