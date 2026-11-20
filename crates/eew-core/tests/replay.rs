use std::{collections::BTreeMap, error::Error, sync::Arc};

use eew_capture::{
    CaptureRunExecutionContext, CaptureRunLedgerBounds, CaptureRunLedgerError,
    CaptureRunLedgerRegistrationV2, CaptureRunLedgerWriterV2, CaptureWriter,
    FilesystemCaptureStorage, verify_capture_directory,
};
use eew_core::{
    ReplayAction, ReplayError, ReplayFault, ReplayFaultPlan, ReplayLimits, ReplayMode,
    ReplayOptions, ReplaySession, plan_capture_replay, read_canonical_input_ledger,
    read_replay_fault_plan, read_replay_fault_plan_file, verify_canonical_input_ledger_file,
    verify_canonical_input_ledger_file_against_capture, write_canonical_input_ledger_file,
};
use eew_domain::{
    EndpointId, EvidenceClass, MonotonicTimestamp, ProviderId, RawRecordMetadata,
    RawTransportRecord, RecordIdentity, RecordSequence, ServerReceiptTimestamp, SourceIdentity,
    TransportSessionId, UtcTimestamp,
};
use tempfile::TempDir;

fn record(
    provider: &str,
    session: &str,
    sequence: u64,
    utc_nanos: i64,
    monotonic_nanos: u64,
    payload: &[u8],
    evidence_class: EvidenceClass,
) -> Result<RawTransportRecord, Box<dyn Error>> {
    let source = format!("FDSN:XX_STA_{sequence:02}_BHZ");
    let identity = RecordIdentity::new(
        ProviderId::new(provider)?,
        EndpointId::new("fixture://replay")?,
        TransportSessionId::new(session)?,
        SourceIdentity::new(&source, &source)?,
        RecordSequence::new(sequence)?,
    );
    let metadata = RawRecordMetadata::new(
        identity,
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(utc_nanos)?),
        MonotonicTimestamp::from_nanos(monotonic_nanos),
        evidence_class,
    );
    Ok(RawTransportRecord::new(metadata, payload.to_vec())?)
}

fn write_records(
    directory: &TempDir,
    records: &[RawTransportRecord],
) -> Result<FilesystemCaptureStorage, Box<dyn Error>> {
    let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
    let writer = CaptureWriter::new(storage);
    for record in records {
        let _receipt = writer.capture(record)?;
    }
    Ok(FilesystemCaptureStorage::new(directory.path())?)
}

fn complete_step_replay(
    storage: &FilesystemCaptureStorage,
    limits: ReplayLimits,
) -> Result<eew_core::ReplayResult, Box<dyn Error>> {
    complete_replay(storage, ReplayOptions::new(ReplayMode::Step, limits)?)
}

fn complete_replay(
    storage: &FilesystemCaptureStorage,
    options: ReplayOptions,
) -> Result<eew_core::ReplayResult, Box<dyn Error>> {
    let mode = options.mode().clone();
    let schedule = plan_capture_replay(storage, options)?;
    let mut session = ReplaySession::new(schedule);
    match mode {
        ReplayMode::Step => while session.step()?.is_some() {},
        ReplayMode::OriginalTime | ReplayMode::Accelerated { .. } => {
            while !session.is_complete() {
                let offset = session
                    .next_scheduled_offset_nanos()
                    .ok_or("timed replay has no next virtual-clock offset")?;
                let _emissions = session.advance_to(offset)?;
            }
        }
    }
    Ok(session.finish()?)
}

fn record_ids_by_sequence(
    storage: &FilesystemCaptureStorage,
) -> Result<BTreeMap<u64, String>, Box<dyn Error>> {
    let mut record_ids = BTreeMap::new();
    for capture in verify_capture_directory(storage)? {
        record_ids.insert(
            capture.record().metadata().identity().sequence().get(),
            capture.receipt().record_id.clone(),
        );
    }
    Ok(record_ids)
}

#[test]
fn canonical_order_and_ledger_bytes_ignore_write_and_filesystem_order() -> Result<(), Box<dyn Error>>
{
    let records = vec![
        record(
            "z-provider",
            "session-z",
            3,
            1_000,
            30,
            b"RAW_SECRET_PAYLOAD_Z",
            EvidenceClass::SyntheticFaultInjection,
        )?,
        record(
            "a-provider",
            "session-a",
            2,
            1_000,
            20,
            b"RAW_SECRET_PAYLOAD_A",
            EvidenceClass::SyntheticFaultInjection,
        )?,
        record(
            "m-provider",
            "session-m",
            1,
            900,
            10,
            b"RAW_SECRET_PAYLOAD_M",
            EvidenceClass::SyntheticFaultInjection,
        )?,
    ];
    let first_directory = TempDir::new()?;
    let second_directory = TempDir::new()?;
    let first_storage = write_records(&first_directory, &records)?;
    let reversed = records.iter().rev().cloned().collect::<Vec<_>>();
    let second_storage = write_records(&second_directory, &reversed)?;
    let limits = ReplayLimits::new(10, 1_000)?;

    let first = complete_step_replay(&first_storage, limits.clone())?;
    let second = complete_step_replay(&second_storage, limits)?;

    assert_eq!(first.ledger_sha256, second.ledger_sha256);
    assert_eq!(
        first.canonical_ledger_bytes(),
        second.canonical_ledger_bytes()
    );
    assert_eq!(
        first
            .ledger
            .decisions
            .iter()
            .map(|entry| entry.input_identity.sequence)
            .collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
    assert_eq!(
        read_canonical_input_ledger(first.canonical_ledger_bytes())?,
        first.ledger
    );
    let ledger_text = std::str::from_utf8(first.canonical_ledger_bytes())?;
    assert!(!ledger_text.contains("RAW_SECRET_PAYLOAD"));
    Ok(())
}

#[test]
fn every_pacing_mode_repeats_with_exact_ledger_bytes() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let storage = write_records(
        &directory,
        &[
            record(
                "provider",
                "session",
                1,
                5_000,
                11,
                b"first",
                EvidenceClass::SyntheticFaultInjection,
            )?,
            record(
                "provider",
                "session",
                2,
                5_137,
                29,
                b"second",
                EvidenceClass::SyntheticFaultInjection,
            )?,
        ],
    )?;
    let modes = [
        ReplayMode::OriginalTime,
        ReplayMode::accelerated(7)?,
        ReplayMode::Step,
    ];
    for mode in modes {
        let limits = ReplayLimits::new(10, 1_000)?;
        let first = complete_replay(&storage, ReplayOptions::new(mode.clone(), limits.clone())?)?;
        let second = complete_replay(&storage, ReplayOptions::new(mode, limits)?)?;
        assert_eq!(
            first.canonical_ledger_bytes(),
            second.canonical_ledger_bytes()
        );
        assert_eq!(first.ledger_sha256, second.ledger_sha256);
    }
    Ok(())
}

#[test]
fn original_time_releases_only_due_records_and_rejects_reverse_virtual_time()
-> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let storage = write_records(
        &directory,
        &[
            record(
                "provider",
                "session",
                1,
                10_000,
                100,
                b"one",
                EvidenceClass::SyntheticFaultInjection,
            )?,
            record(
                "provider",
                "session",
                2,
                10_100,
                200,
                b"two",
                EvidenceClass::SyntheticFaultInjection,
            )?,
            record(
                "provider",
                "session",
                3,
                10_200,
                300,
                b"three",
                EvidenceClass::SyntheticFaultInjection,
            )?,
        ],
    )?;
    let schedule = plan_capture_replay(
        &storage,
        ReplayOptions::new(ReplayMode::OriginalTime, ReplayLimits::new(10, 1_000)?)?,
    )?;
    let mut session = ReplaySession::new(schedule);

    assert_eq!(session.next_scheduled_offset_nanos(), Some(0));
    assert_eq!(session.advance_to(0)?.len(), 1);
    assert!(session.advance_to(99)?.is_empty());
    assert_eq!(session.advance_to(100)?.len(), 1);
    assert!(matches!(
        session.advance_to(50),
        Err(ReplayError::VirtualClockMovedBackwards { .. })
    ));
    assert_eq!(session.advance_to(200)?.len(), 1);
    assert!(session.is_complete());
    let result = session.finish()?;
    assert_eq!(
        result
            .ledger
            .decisions
            .iter()
            .map(|entry| entry.scheduled_offset_nanos)
            .collect::<Vec<_>>(),
        vec![Some(0), Some(100), Some(200)]
    );
    Ok(())
}

#[test]
fn accelerated_mode_uses_checked_integer_schedule_without_float_drift() -> Result<(), Box<dyn Error>>
{
    let directory = TempDir::new()?;
    let storage = write_records(
        &directory,
        &[
            record(
                "provider",
                "session",
                1,
                20_000,
                1,
                b"one",
                EvidenceClass::SyntheticFaultInjection,
            )?,
            record(
                "provider",
                "session",
                2,
                20_109,
                2,
                b"two",
                EvidenceClass::SyntheticFaultInjection,
            )?,
            record(
                "provider",
                "session",
                3,
                20_219,
                3,
                b"three",
                EvidenceClass::SyntheticFaultInjection,
            )?,
        ],
    )?;
    let schedule = plan_capture_replay(
        &storage,
        ReplayOptions::new(ReplayMode::accelerated(10)?, ReplayLimits::new(10, 1_000)?)?,
    )?;
    let mut session = ReplaySession::new(schedule);
    assert_eq!(session.advance_to(0)?.len(), 1);
    assert!(session.advance_to(9)?.is_empty());
    assert_eq!(session.advance_to(10)?.len(), 1);
    assert_eq!(session.advance_to(21)?.len(), 1);
    let result = session.finish()?;
    assert_eq!(
        result
            .ledger
            .decisions
            .iter()
            .map(|entry| entry.scheduled_offset_nanos)
            .collect::<Vec<_>>(),
        vec![Some(0), Some(10), Some(21)]
    );
    Ok(())
}

#[test]
fn step_mode_requires_one_explicit_permit_per_record() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let storage = write_records(
        &directory,
        &[
            record(
                "provider",
                "session",
                1,
                30_000,
                1,
                b"one",
                EvidenceClass::SyntheticFaultInjection,
            )?,
            record(
                "provider",
                "session",
                2,
                30_001,
                2,
                b"two",
                EvidenceClass::SyntheticFaultInjection,
            )?,
        ],
    )?;
    let schedule = plan_capture_replay(
        &storage,
        ReplayOptions::new(ReplayMode::Step, ReplayLimits::new(10, 1_000)?)?,
    )?;
    let mut session = ReplaySession::new(schedule);
    assert_eq!(session.remaining(), 2);
    assert_eq!(session.next_scheduled_offset_nanos(), None);
    assert!(matches!(
        session.advance_to(0),
        Err(ReplayError::WrongExecutionMethod { .. })
    ));
    let first = session.step()?.ok_or("first step returned no record")?;
    assert_eq!(
        first
            .record()
            .ok_or("first step was unexpectedly dropped")?
            .payload(),
        b"one"
    );
    assert_eq!(session.remaining(), 1);
    let second = session.step()?.ok_or("second step returned no record")?;
    assert_eq!(
        second
            .record()
            .ok_or("second step was unexpectedly dropped")?
            .payload(),
        b"two"
    );
    assert!(session.step()?.is_none());
    assert!(session.is_complete());
    let result = session.finish()?;
    assert!(
        result
            .ledger
            .decisions
            .iter()
            .all(|entry| entry.scheduled_offset_nanos.is_none())
    );
    Ok(())
}

#[test]
fn incomplete_session_cannot_be_misreported_as_a_complete_ledger() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let storage = write_records(
        &directory,
        &[record(
            "provider",
            "session",
            1,
            40_000,
            1,
            b"one",
            EvidenceClass::SyntheticFaultInjection,
        )?],
    )?;
    let schedule = plan_capture_replay(
        &storage,
        ReplayOptions::new(ReplayMode::Step, ReplayLimits::new(10, 1_000)?)?,
    )?;
    assert!(matches!(
        ReplaySession::new(schedule).finish(),
        Err(ReplayError::IncompleteReplay { remaining: 1 })
    ));
    Ok(())
}

#[test]
fn record_count_and_capture_span_are_fail_closed() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let storage = write_records(
        &directory,
        &[
            record(
                "provider",
                "session",
                1,
                50_000,
                1,
                b"one",
                EvidenceClass::SyntheticFaultInjection,
            )?,
            record(
                "provider",
                "session",
                2,
                50_100,
                2,
                b"two",
                EvidenceClass::SyntheticFaultInjection,
            )?,
        ],
    )?;
    assert!(matches!(
        plan_capture_replay(
            &storage,
            ReplayOptions::new(ReplayMode::Step, ReplayLimits::new(1, 1_000)?)?
        ),
        Err(ReplayError::RecordLimitExceeded { .. })
    ));
    assert!(matches!(
        plan_capture_replay(
            &storage,
            ReplayOptions::new(ReplayMode::Step, ReplayLimits::new(10, 50)?)?
        ),
        Err(ReplayError::CaptureSpanExceeded { .. })
    ));
    assert!(ReplayLimits::new(0, 1).is_err());
    assert!(ReplayMode::accelerated(0).is_err());
    Ok(())
}

#[test]
fn corrupt_capture_fails_before_any_replay_delivery() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let storage = Arc::new(FilesystemCaptureStorage::new(directory.path())?);
    let receipt = CaptureWriter::new(storage).capture(&record(
        "provider",
        "session",
        1,
        60_000,
        1,
        b"exact",
        EvidenceClass::SyntheticFaultInjection,
    )?)?;
    std::fs::write(directory.path().join(receipt.chunk_file), b"corrupt")?;
    let independent = FilesystemCaptureStorage::new(directory.path())?;
    assert!(matches!(
        plan_capture_replay(
            &independent,
            ReplayOptions::new(ReplayMode::Step, ReplayLimits::new(10, 1_000)?)?
        ),
        Err(ReplayError::Capture(_))
    ));
    Ok(())
}

#[test]
fn ledger_reader_rejects_pretty_or_hash_tampered_json() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let storage = write_records(
        &directory,
        &[record(
            "provider",
            "session",
            1,
            70_000,
            1,
            b"exact",
            EvidenceClass::SyntheticFaultInjection,
        )?],
    )?;
    let result = complete_step_replay(&storage, ReplayLimits::new(10, 1_000)?)?;
    let pretty = serde_json::to_vec_pretty(&result.ledger)?;
    assert!(matches!(
        read_canonical_input_ledger(&pretty),
        Err(ReplayError::NonCanonicalLedger)
    ));

    let mut tampered = result.ledger.clone();
    tampered.decisions[0].decision_id = "00".repeat(32);
    let tampered_bytes = serde_json::to_vec(&tampered)?;
    assert!(matches!(
        read_canonical_input_ledger(&tampered_bytes),
        Err(ReplayError::HashMismatch {
            field: "decision_id",
            ..
        })
    ));
    Ok(())
}

#[test]
fn replay_evidence_never_upgrades_component_input() -> Result<(), Box<dyn Error>> {
    let component_directory = TempDir::new()?;
    let component_storage = write_records(
        &component_directory,
        &[record(
            "provider",
            "session",
            1,
            80_000,
            1,
            b"component",
            EvidenceClass::ComponentOnly,
        )?],
    )?;
    let component = complete_step_replay(&component_storage, ReplayLimits::new(10, 1_000)?)?;
    assert_eq!(
        component.ledger.replay_evidence_class,
        EvidenceClass::ComponentOnly
    );

    let prospective_directory = TempDir::new()?;
    let prospective_storage = write_records(
        &prospective_directory,
        &[record(
            "provider",
            "session",
            2,
            80_001,
            2,
            b"prospective-input",
            EvidenceClass::Prospective,
        )?],
    )?;
    let prospective = complete_step_replay(&prospective_storage, ReplayLimits::new(10, 1_000)?)?;
    assert_eq!(
        prospective.ledger.replay_evidence_class,
        EvidenceClass::CapturedLatencyReplay
    );
    Ok(())
}

#[test]
fn emitted_records_carry_replay_evidence_and_fail_registered_live_admission()
-> Result<(), Box<dyn Error>> {
    let primary = record(
        "provider",
        "session",
        1,
        80_000,
        1,
        b"primary",
        EvidenceClass::Prospective,
    )?;
    let history = record(
        "archive",
        "session",
        2,
        80_001,
        2,
        b"history",
        EvidenceClass::HistoricalScientificReplay,
    )?;
    let capture_dir = TempDir::new()?;
    let storage = write_records(&capture_dir, &[primary.clone(), history.clone()])?;
    let primary_dir = TempDir::new()?;
    let primary_storage = write_records(&primary_dir, std::slice::from_ref(&primary))?;
    let ids = record_ids_by_sequence(&storage)?;
    let fault = ReplayFaultPlan::new(
        17,
        vec![ReplayFault::Loss {
            fault_id: "drop-history".to_owned(),
            record_id: ids[&2].clone(),
        }],
    )?;
    let ledger_dir = TempDir::new()?;
    let ledger_storage = Arc::new(FilesystemCaptureStorage::new(ledger_dir.path())?);
    let registration = CaptureRunLedgerRegistrationV2::new(
        "registered-live-structural-control",
        CaptureRunExecutionContext::registered_live(
            EvidenceClass::Prospective,
            "activation-structural-control",
            "ab".repeat(32),
        )?,
        CaptureRunLedgerBounds::new(8, 2, 2, 4, 1_000, 2_000)?,
    )?;
    let mut live = CaptureRunLedgerWriterV2::start(ledger_storage, registration)?;
    let limits = ReplayLimits::new(10, 1_000)?;
    for (capture, options, expected) in [
        (
            &primary_storage,
            ReplayOptions::new(ReplayMode::OriginalTime, limits.clone())?,
            EvidenceClass::CapturedLatencyReplay,
        ),
        (
            &storage,
            ReplayOptions::new(ReplayMode::Step, limits.clone())?,
            EvidenceClass::HistoricalScientificReplay,
        ),
        (
            &storage,
            ReplayOptions::with_fault_plan(ReplayMode::accelerated(10)?, limits, fault)?,
            EvidenceClass::SyntheticFaultInjection,
        ),
    ] {
        let step = matches!(options.mode(), ReplayMode::Step);
        let mut session = ReplaySession::new(plan_capture_replay(capture, options)?);
        let emissions = if step {
            let mut emissions = Vec::new();
            while let Some(emission) = session.step()? {
                emissions.push(emission);
            }
            emissions
        } else {
            session.advance_to(1_000)?
        };
        let result = session.finish()?;
        assert_eq!(result.ledger.replay_evidence_class, expected);
        assert_eq!(
            result.ledger.captures[0].input_evidence_class,
            EvidenceClass::Prospective
        );
        for emission in emissions {
            let Some(record) = emission.record() else {
                assert_eq!(emission.decision().action, ReplayAction::Drop);
                continue;
            };
            let original = if record.metadata().identity().sequence().get() == 1 {
                &primary
            } else {
                &history
            };
            assert_eq!(emission.decision().output_evidence_class, expected);
            assert_eq!(record.metadata().evidence_class(), expected);
            assert_eq!(record.metadata().identity(), original.metadata().identity());
            assert_eq!(
                record.metadata().arrival_utc(),
                original.metadata().arrival_utc()
            );
            assert_eq!(
                record.metadata().arrival_monotonic(),
                original.metadata().arrival_monotonic()
            );
            assert_eq!(record.payload(), original.payload());
            assert!(matches!(
                live.admit(record),
                Err(CaptureRunLedgerError::InvalidField {
                    field: "evidence_class",
                    ..
                })
            ));
        }
    }
    // This is an authored class/metadata control of the capture ledger interface.
    // It creates no field evidence for a prospective candidate.
    live.admit(&primary)?;
    Ok(())
}

#[test]
fn canonical_ledger_file_is_no_clobber_and_independently_verified() -> Result<(), Box<dyn Error>> {
    let capture_directory = TempDir::new()?;
    let storage = write_records(
        &capture_directory,
        &[record(
            "provider",
            "session",
            1,
            90_000,
            1,
            b"exact",
            EvidenceClass::SyntheticFaultInjection,
        )?],
    )?;
    let result = complete_step_replay(&storage, ReplayLimits::new(10, 1_000)?)?;
    let ledger_directory = TempDir::new()?;
    let ledger_path = ledger_directory.path().join("canonical-ledger.json");

    write_canonical_input_ledger_file(&ledger_path, &result)?;
    let verified = verify_canonical_input_ledger_file(&ledger_path)?;
    assert_eq!(verified.ledger_sha256, result.ledger_sha256);
    assert_eq!(
        verified.canonical_ledger_bytes(),
        result.canonical_ledger_bytes()
    );
    let capture_verified =
        verify_canonical_input_ledger_file_against_capture(&ledger_path, &storage)?;
    assert_eq!(
        capture_verified.canonical_ledger_bytes(),
        result.canonical_ledger_bytes()
    );
    assert!(matches!(
        write_canonical_input_ledger_file(&ledger_path, &result),
        Err(ReplayError::ImmutableLedgerExists { .. })
    ));
    assert_eq!(
        std::fs::read(&ledger_path)?,
        result.canonical_ledger_bytes()
    );
    Ok(())
}

#[test]
fn registered_fault_replay_is_deterministic_and_preserves_immutable_captures()
-> Result<(), Box<dyn Error>> {
    let capture_directory = TempDir::new()?;
    let mut records = Vec::new();
    for sequence in 1_u64..=8 {
        let utc_offset = i64::try_from(sequence - 1)? * 100;
        let monotonic_offset = (sequence - 1) * 100;
        let payload = format!("RAW_FAULT_PAYLOAD_{sequence}_SECRET");
        records.push(record(
            "provider",
            "fault-session",
            sequence,
            100_000 + utc_offset,
            1_000 + monotonic_offset,
            payload.as_bytes(),
            EvidenceClass::CapturedLatencyReplay,
        )?);
    }
    let storage = write_records(&capture_directory, &records)?;
    let record_ids = record_ids_by_sequence(&storage)?;
    let id_1 = record_ids.get(&1).ok_or("missing record 1")?.clone();
    let id_2 = record_ids.get(&2).ok_or("missing record 2")?.clone();
    let id_3 = record_ids.get(&3).ok_or("missing record 3")?.clone();
    let id_4 = record_ids.get(&4).ok_or("missing record 4")?.clone();
    let id_5 = record_ids.get(&5).ok_or("missing record 5")?.clone();
    let id_6 = record_ids.get(&6).ok_or("missing record 6")?.clone();
    let id_7 = record_ids.get(&7).ok_or("missing record 7")?.clone();

    let plan = ReplayFaultPlan::new(
        0x5eed_2026,
        vec![
            ReplayFault::Delay {
                fault_id: "delay-record-1".to_owned(),
                record_id: id_1.clone(),
                delay_nanos: 500,
            },
            ReplayFault::ClipBytes {
                fault_id: "clip-record-1".to_owned(),
                record_id: id_1.clone(),
                start: 4,
                length: 3,
                value: 0xaa,
            },
            ReplayFault::Reorder {
                fault_id: "reorder-records-2-3".to_owned(),
                first_record_id: id_2.clone(),
                second_record_id: id_3,
            },
            ReplayFault::CorruptByte {
                fault_id: "corrupt-template-before-concurrent".to_owned(),
                record_id: id_2.clone(),
                offset: 1,
                xor_mask: 0x40,
            },
            ReplayFault::Duplicate {
                fault_id: "duplicate-record-4".to_owned(),
                record_id: id_4.clone(),
                copies: 2,
            },
            ReplayFault::Loss {
                fault_id: "lose-record-5".to_owned(),
                record_id: id_5,
            },
            ReplayFault::CorruptByte {
                fault_id: "corrupt-record-6".to_owned(),
                record_id: id_6.clone(),
                offset: 0,
                xor_mask: 0xff,
            },
            ReplayFault::ClockOffset {
                fault_id: "clock-record-7".to_owned(),
                record_id: id_7.clone(),
                utc_offset_nanos: 10,
                monotonic_offset_nanos: 20,
            },
            ReplayFault::StreamOutage {
                fault_id: "outage-record-8".to_owned(),
                source_canonical: "FDSN:XX_STA_08_BHZ".to_owned(),
                start_offset_nanos: 700,
                end_offset_nanos: 701,
            },
            ReplayFault::ConcurrentSynthetic {
                fault_id: "concurrent-from-record-2".to_owned(),
                template_record_id: id_2,
                provider_id: "synthetic-provider".to_owned(),
                endpoint_id: "fixture://concurrent".to_owned(),
                session_id: "synthetic-session".to_owned(),
                source_original: "FDSN:YY_SYN_00_HHZ".to_owned(),
                source_canonical: "FDSN:YY_SYN_00_HHZ".to_owned(),
                sequence: 99,
                utc_offset_nanos: 0,
                monotonic_offset_nanos: 0,
            },
        ],
    )?;
    let limits = ReplayLimits::new(100, 5_000)?;
    let mode = ReplayMode::accelerated(10)?;

    let first_schedule = plan_capture_replay(
        &storage,
        ReplayOptions::with_fault_plan(mode.clone(), limits.clone(), plan.clone())?,
    )?;
    assert_eq!(first_schedule.input_record_count(), 8);
    assert_eq!(first_schedule.decision_count(), 11);
    let mut first_session = ReplaySession::new(first_schedule);
    let first_emissions = first_session.advance_to(5_000)?;
    assert!(first_session.is_complete());
    let first = first_session.finish()?;

    let second_schedule = plan_capture_replay(
        &storage,
        ReplayOptions::with_fault_plan(mode, limits, plan.clone())?,
    )?;
    let mut second_session = ReplaySession::new(second_schedule);
    let second_emissions = second_session.advance_to(5_000)?;
    let second = second_session.finish()?;

    assert_eq!(first_emissions.len(), 11);
    assert_eq!(second_emissions.len(), 11);
    assert_eq!(
        first_emissions
            .iter()
            .filter(|emission| emission.record().is_some())
            .count(),
        9
    );
    assert_eq!(
        first_emissions
            .iter()
            .filter(|emission| emission.record().is_none())
            .count(),
        2
    );
    assert!(first_emissions.iter().all(|emission| {
        (emission.decision().action == ReplayAction::Deliver) == emission.record().is_some()
    }));
    assert_eq!(
        first.canonical_ledger_bytes(),
        second.canonical_ledger_bytes()
    );
    assert_eq!(first.ledger_sha256, second.ledger_sha256);
    assert_eq!(
        read_canonical_input_ledger(first.canonical_ledger_bytes())?,
        first.ledger
    );
    assert_eq!(first.ledger.fault_plan.as_ref(), Some(&plan));
    assert!(first.ledger.fault_plan_sha256.is_some());
    assert!(
        first
            .ledger
            .decisions
            .windows(2)
            .all(|window| window[0].scheduled_offset_nanos <= window[1].scheduled_offset_nanos)
    );
    assert!(plan.faults().iter().all(|registered| {
        first
            .ledger
            .decisions
            .iter()
            .flat_map(|decision| decision.applied_faults.iter())
            .any(|applied| applied.fault_id == registered.fault_id())
    }));

    let duplicated = first
        .ledger
        .decisions
        .iter()
        .filter(|decision| decision.input_record_id == id_4)
        .count();
    assert_eq!(duplicated, 3);
    assert!(first.ledger.decisions.iter().any(|decision| {
        decision.output_identity.sequence == 99
            && decision.output_identity.provider_id == "synthetic-provider"
    }));
    let concurrent = first_emissions
        .iter()
        .find(|emission| emission.decision().output_identity.sequence == 99)
        .ok_or("missing concurrent synthetic emission")?;
    assert_eq!(
        concurrent
            .record()
            .ok_or("concurrent synthetic record was dropped")?
            .payload(),
        records[1].payload()
    );
    assert_eq!(
        concurrent.decision().effective_virtual_offset_nanos,
        concurrent.decision().original_virtual_offset_nanos
    );
    assert_eq!(concurrent.decision().scheduled_offset_nanos, Some(10));
    assert_eq!(concurrent.decision().applied_faults.len(), 1);
    assert_eq!(
        concurrent.decision().applied_faults[0].fault_id,
        "concurrent-from-record-2"
    );

    let clipped = first_emissions
        .iter()
        .find(|emission| emission.decision().input_record_id == id_1)
        .ok_or("missing clipped emission")?;
    let mut expected_clipped = records[0].payload().to_vec();
    expected_clipped[4..7].fill(0xaa);
    assert_eq!(
        clipped
            .record()
            .ok_or("clipped record was dropped")?
            .payload(),
        expected_clipped
    );
    let corrupted = first_emissions
        .iter()
        .find(|emission| emission.decision().input_record_id == id_6)
        .ok_or("missing corrupted emission")?;
    assert_ne!(
        corrupted.decision().input_payload_sha256,
        corrupted.decision().output_payload_sha256
    );
    assert_eq!(
        corrupted
            .record()
            .ok_or("corrupted record was dropped")?
            .payload()[0],
        records[5].payload()[0] ^ 0xff
    );
    let clock_shifted = first
        .ledger
        .decisions
        .iter()
        .find(|decision| decision.input_record_id == id_7)
        .ok_or("missing clock-shifted decision")?;
    assert_eq!(
        clock_shifted.output_arrival_utc_unix_nanos,
        clock_shifted.arrival_utc_unix_nanos + 10
    );
    assert_eq!(
        clock_shifted.output_arrival_monotonic_nanos,
        clock_shifted.arrival_monotonic_nanos + 20
    );
    let ledger_text = std::str::from_utf8(first.canonical_ledger_bytes())?;
    assert!(!ledger_text.contains("RAW_FAULT_PAYLOAD"));
    let fault_ledger_directory = TempDir::new()?;
    let fault_ledger_path = fault_ledger_directory.path().join("fault-ledger.json");
    write_canonical_input_ledger_file(&fault_ledger_path, &first)?;
    let capture_verified =
        verify_canonical_input_ledger_file_against_capture(&fault_ledger_path, &storage)?;
    assert_eq!(
        capture_verified.canonical_ledger_bytes(),
        first.canonical_ledger_bytes()
    );

    let captures_after = verify_capture_directory(&storage)?;
    assert_eq!(captures_after.len(), records.len());
    for capture in captures_after {
        let sequence = capture.record().metadata().identity().sequence().get();
        let original = records
            .iter()
            .find(|candidate| candidate.metadata().identity().sequence().get() == sequence)
            .ok_or("verified capture no longer matches an original sequence")?;
        assert_eq!(capture.record(), original);
    }
    Ok(())
}

#[test]
fn fault_plan_parser_is_strict_and_planning_fails_closed() -> Result<(), Box<dyn Error>> {
    let capture_directory = TempDir::new()?;
    let storage = write_records(
        &capture_directory,
        &[record(
            "provider",
            "session",
            1,
            120_000,
            1,
            b"four",
            EvidenceClass::SyntheticFaultInjection,
        )?],
    )?;
    let record_id = record_ids_by_sequence(&storage)?
        .get(&1)
        .ok_or("missing record 1")?
        .clone();
    let valid = ReplayFaultPlan::new(
        7,
        vec![ReplayFault::Loss {
            fault_id: "registered-loss".to_owned(),
            record_id: record_id.clone(),
        }],
    )?;
    let pretty = serde_json::to_vec_pretty(&valid)?;
    assert_eq!(read_replay_fault_plan(&pretty)?, valid);
    let plan_directory = TempDir::new()?;
    let plan_path = plan_directory.path().join("fault-plan.json");
    std::fs::write(&plan_path, &pretty)?;
    assert_eq!(read_replay_fault_plan_file(&plan_path)?, valid);

    let mut unknown_field = serde_json::to_value(&valid)?;
    unknown_field
        .as_object_mut()
        .ok_or("fault plan did not serialize as an object")?
        .insert("unexpected".to_owned(), serde_json::json!(true));
    assert!(matches!(
        read_replay_fault_plan(&serde_json::to_vec(&unknown_field)?),
        Err(ReplayError::Json { .. })
    ));
    assert!(matches!(
        read_replay_fault_plan(&vec![0; eew_core::MAX_REPLAY_FAULT_PLAN_BYTES + 1]),
        Err(ReplayError::FaultPlanTooLarge { .. })
    ));
    let oversized_path = plan_directory.path().join("oversized-plan.json");
    std::fs::write(
        &oversized_path,
        vec![0; eew_core::MAX_REPLAY_FAULT_PLAN_BYTES + 1],
    )?;
    assert!(matches!(
        read_replay_fault_plan_file(&oversized_path),
        Err(ReplayError::FaultPlanTooLarge { .. })
    ));
    assert!(matches!(
        ReplayFaultPlan::new(8, Vec::new()),
        Err(ReplayError::InvalidFaultCount { .. })
    ));

    let out_of_range = ReplayFaultPlan::new(
        9,
        vec![ReplayFault::CorruptByte {
            fault_id: "out-of-range".to_owned(),
            record_id,
            offset: 99,
            xor_mask: 1,
        }],
    )?;
    assert!(matches!(
        plan_capture_replay(
            &storage,
            ReplayOptions::with_fault_plan(
                ReplayMode::Step,
                ReplayLimits::new(10, 1_000)?,
                out_of_range,
            )?,
        ),
        Err(ReplayError::FaultRange { .. })
    ));

    let missing_target = ReplayFaultPlan::new(
        10,
        vec![ReplayFault::Loss {
            fault_id: "missing-target".to_owned(),
            record_id: "00".repeat(32),
        }],
    )?;
    assert!(matches!(
        plan_capture_replay(
            &storage,
            ReplayOptions::with_fault_plan(
                ReplayMode::Step,
                ReplayLimits::new(10, 1_000)?,
                missing_target,
            )?,
        ),
        Err(ReplayError::FaultTargetNotFound { .. })
    ));

    let duplicate_drop_conflict = ReplayFaultPlan::new(
        11,
        vec![
            ReplayFault::Duplicate {
                fault_id: "duplicate-before-loss".to_owned(),
                record_id: record_ids_by_sequence(&storage)?
                    .get(&1)
                    .ok_or("missing record 1")?
                    .clone(),
                copies: 1,
            },
            ReplayFault::Loss {
                fault_id: "loss-after-duplicate".to_owned(),
                record_id: record_ids_by_sequence(&storage)?
                    .get(&1)
                    .ok_or("missing record 1")?
                    .clone(),
            },
        ],
    )?;
    assert!(matches!(
        plan_capture_replay(
            &storage,
            ReplayOptions::with_fault_plan(
                ReplayMode::Step,
                ReplayLimits::new(10, 1_000)?,
                duplicate_drop_conflict,
            )?,
        ),
        Err(ReplayError::FaultConflict { .. })
    ));
    Ok(())
}
