use super::tests::{command, service};
use super::*;
use eew_protocol::CommandArguments;

#[test]
fn retained_retry_recovers_current_cut_without_repeating_the_effect() {
    for request_snapshot in [false, true] {
        let mut backend = service();
        if request_snapshot {
            backend.advance_to(2_000_000_000).unwrap();
        }
        let request = command(
            "retention.stale",
            if request_snapshot {
                CommandType::Seek
            } else {
                CommandType::Step
            },
            if request_snapshot {
                CommandArguments {
                    seek_position_ns: Some(0),
                    ..Default::default()
                }
            } else {
                CommandArguments {
                    step_duration_ns: Some(1_000_000_000),
                    ..Default::default()
                }
            },
        );
        let original = backend.handle(&request).unwrap();
        assert_eq!(
            original.result.status,
            CommandStatus::Completed,
            "{:?}",
            original.result
        );
        assert!(original.delta.is_some() || original.snapshot.is_some());
        assert_eq!(backend.handle(&request).unwrap(), original);
        backend.advance_to(7_000_000_000).unwrap();
        let current = backend.snapshot();
        let mut retry = request.clone();
        retry.message_id = identity("retention.stale.new-attempt").unwrap();
        let recovered = backend.handle(&retry).unwrap();
        assert_eq!(recovered.result, original.result);
        assert!(recovered.delta.is_none());
        let snapshot = recovered.snapshot.unwrap();
        assert_eq!(snapshot.sequence, current.sequence);
        assert_eq!(snapshot.stream_epoch, current.stream_epoch);
        assert_eq!(snapshot.products, current.products);
        assert_eq!(snapshot.clock, current.clock);
        assert_eq!(backend.position_ns(), 7_000_000_000);
    }
}

#[test]
fn retained_retry_refreshes_a_clock_only_change_at_the_same_sequence() {
    let mut backend = service();
    let request = command(
        "retention.stale.clock",
        CommandType::Pause,
        Default::default(),
    );
    let original = backend.handle(&request).unwrap();
    assert_eq!(
        original.result.status,
        CommandStatus::Completed,
        "{:?}",
        original.result
    );
    let sequence = backend.sequence();
    backend.run_state = ClockRunState::Running;
    assert_eq!(backend.sequence(), sequence);
    let retry = backend.handle(&request).unwrap();
    assert_eq!(retry.result, original.result);
    assert_eq!(retry.snapshot.unwrap().clock, backend.clock());
}

#[test]
fn ordinary_journal_has_a_byte_budget_without_lifecycle_owners() {
    let mut backend = service();
    let mut feed = backend.feed.clone();
    feed.payload["retention_probe"] = serde_json::Value::String("x".repeat(1024 * 1024));
    for revision in 2..=75 {
        feed.revision = Revision::new(revision).unwrap();
        backend
            .store
            .apply(Operation::Upsert, feed.clone())
            .unwrap();
    }
    assert!(backend.store.journal().retained_bytes() <= 64 * 1024 * 1024);
    assert!(
        backend
            .store
            .journal()
            .entries_after(Sequence::ORIGIN)
            .is_err()
    );
    backend.reset_stream(0).unwrap();
    let mut feed = backend.feed.clone();
    feed.payload["retention_probe"] = serde_json::Value::String("x".repeat(1024 * 1024));
    for revision in 2..=75 {
        feed.revision = Revision::new(revision).unwrap();
        backend
            .store
            .apply(Operation::Upsert, feed.clone())
            .unwrap();
    }
    assert!(backend.store.journal().retained_bytes() <= 64 * 1024 * 1024);
}

#[test]
fn expired_large_reply_recovers_current_state_without_repeating_command() {
    let mut backend = service();
    let first = command(
        "retention.reply.0",
        CommandType::RequestResnapshot,
        Default::default(),
    );
    let mut original = None;
    for index in 0..40 {
        let request = command(
            &format!("retention.reply.{index}"),
            CommandType::RequestResnapshot,
            Default::default(),
        );
        let mut snapshot = backend.snapshot();
        snapshot.products[0].payload["retention_probe"] =
            serde_json::Value::String("x".repeat(2 * 1024 * 1024));
        let outcome = CommandOutcome {
            result: backend.completed_result(&request, None),
            delta: None,
            snapshot: Some(snapshot),
        };
        if index == 0 {
            original = Some(outcome.result.clone());
        }
        backend.remember(&request, &outcome);
    }
    let before = backend.sequence();
    let retry = backend.handle(&first).unwrap();
    assert_eq!(retry.result, original.unwrap());
    assert_eq!(backend.sequence(), before);
    assert!(serde_json::to_vec(&retry.snapshot.unwrap()).unwrap().len() < 100_000);
}

#[test]
fn receipt_window_retirement_refuses_old_scope_without_repeating_effects() {
    let mut backend = service();
    let epoch = backend.stream_epoch.clone();
    let mut retired = None;
    for index in 0..MAX_COMPLETED_COMMANDS {
        let outcome = backend
            .handle(&command(
                &format!("retention.pause.{index}"),
                CommandType::Pause,
                Default::default(),
            ))
            .unwrap();
        if outcome.result.status == CommandStatus::Rejected {
            retired = Some(outcome);
            break;
        }
    }
    if let Some(outcome) = retired {
        assert!(outcome.snapshot.is_some());
        assert_ne!(backend.stream_epoch, epoch);
    }

    let before: Vec<_> = backend.store.products().into_iter().cloned().collect();
    let request = command(
        "retention.create.after-window",
        CommandType::CreateMonitoredSite,
        CommandArguments {
            create_monitored_site: Some(super::tests::site_draft()),
            ..Default::default()
        },
    );
    let outcome = backend.handle(&request).unwrap();
    assert_eq!(outcome.result.status, CommandStatus::Rejected);
    assert_ne!(backend.stream_epoch, epoch);
    assert!(backend.sites.is_empty());
    assert_eq!(
        backend
            .store
            .products()
            .into_iter()
            .cloned()
            .collect::<Vec<_>>(),
        before
    );
    assert_eq!(backend.handle(&request).unwrap(), outcome);
    let old = command("retention.pause.0", CommandType::Pause, Default::default());
    assert_eq!(
        backend.handle(&old).unwrap().result.error.unwrap().category,
        ErrorCategory::StreamEpochMismatch
    );
}

#[test]
fn receipt_metadata_byte_limit_preserves_running_replay_and_original_products() {
    let mut backend = service();
    backend.advance_to(7_000_000_000).unwrap();
    backend.run_state = ClockRunState::Running;
    backend.rate = Rate {
        numerator: 2,
        denominator: 1,
    };
    let before = backend.snapshot();
    let policy_epoch = backend.site_policy_epoch.clone();
    let mut count = 0;
    while !backend.completed.full() {
        let request = command(
            &format!("retention.large-error.{count}"),
            CommandType::Pause,
            Default::default(),
        );
        let outcome = backend.rejection(
            &request,
            ErrorCategory::InternalFailure,
            &"💥".repeat(5000),
            Recoverability::RetrySameConnection,
        );
        assert!(
            outcome
                .result
                .error
                .as_ref()
                .unwrap()
                .message
                .chars()
                .count()
                < 2100
        );
        backend.remember(&request, &outcome);
        count += 1;
    }
    assert!(
        count < MAX_COMPLETED_COMMANDS / 2,
        "bytes, rather than count, filled the metadata window"
    );
    let pinned = command(
        "retention.pinned-open",
        CommandType::OpenVerifiedReplay,
        CommandArguments {
            descriptor_path: Some("authored-retention-fixture.json".to_owned()),
            expected_descriptor_sha256: Some(Sha256Hex::from_content_hash(
                eew_domain::ContentHash::from_bytes([0; 32]),
            )),
            ..Default::default()
        },
    );
    let refused = backend.handle(&pinned).unwrap();
    assert_eq!(refused.result.status, CommandStatus::Rejected);
    assert_eq!(
        refused.result.error.unwrap().category,
        ErrorCategory::ResourceExhausted
    );
    assert!(refused.snapshot.is_none() && refused.delta.is_none());
    assert_eq!(backend.stream_epoch, before.stream_epoch);
    assert_eq!(backend.snapshot().products, before.products);

    let request = command(
        "retention.retire-running",
        CommandType::Pause,
        Default::default(),
    );
    let outcome = backend.handle(&request).unwrap();
    assert_eq!(outcome.result.status, CommandStatus::Rejected);
    let snapshot = outcome.snapshot.unwrap();
    assert_ne!(snapshot.stream_epoch, before.stream_epoch);
    assert_eq!(snapshot.products, before.products);
    assert_eq!(snapshot.clock, before.clock);
    assert_eq!(backend.site_policy_epoch, policy_epoch);
    snapshot.validate_publication_draft(backend.limits).unwrap();
}

#[test]
fn receipt_fingerprint_preserves_attempt_and_signed_zero_equivalence_and_conflict_refusal() {
    let mut backend = service();
    let mut draft = super::tests::site_draft();
    draft.latitude_degrees = 0.0;
    let creation = command(
        "retention.semantic-retry",
        CommandType::CreateMonitoredSite,
        CommandArguments {
            create_monitored_site: Some(draft),
            ..Default::default()
        },
    );
    let outcome = backend.handle(&creation).unwrap();
    assert_eq!(outcome.result.status, CommandStatus::Completed);
    let mut retry = creation.clone();
    retry.message_id = identity("retention.new-attempt").unwrap();
    retry.generated_utc = ProtocolTimestamp::from_utc(
        eew_domain::UtcTimestamp::from_unix_nanos(backend.origin.unix_nanos() + 1_000_000_000)
            .unwrap(),
    );
    retry
        .arguments
        .create_monitored_site
        .as_mut()
        .unwrap()
        .latitude_degrees = -0.0;
    assert_eq!(backend.handle(&retry).unwrap(), outcome);
    retry
        .arguments
        .create_monitored_site
        .as_mut()
        .unwrap()
        .latitude_degrees = 1.0;
    assert_eq!(
        backend
            .handle(&retry)
            .unwrap()
            .result
            .error
            .unwrap()
            .recoverability,
        Recoverability::Fatal
    );
    assert_eq!(backend.sites.len(), 1);
}
