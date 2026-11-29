//! One opt-in engineering check over permitted retained development inputs.
use super::*;
use crate::site::policy::{PolicyConfig, PolicyLevel, PolicyPreview, PolicyProfile, PolicyRule};
use eew_products::direct_motion::MotionMeasure;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    time::Instant,
};

fn preview(backend: &BackendService) -> Result<PolicyPreview, Box<dyn std::error::Error>> {
    let product = backend
        .store
        .products()
        .into_iter()
        .find(|p| p.payload_schema_version == crate::site::policy::PREVIEW_SCHEMA)
        .ok_or("policy preview missing")?;
    Ok(serde_json::from_value(product.payload.clone())?)
}

fn scores(preview: &PolicyPreview) -> serde_json::Value {
    serde_json::json!(
        preview
            .rows
            .iter()
            .map(|r| serde_json::json!({
                "site":r.evaluation.site_id, "policy":r.evaluation.policy_id,
                "parent":r.evaluation.parent_product_id, "revision":r.evaluation.parent_revision,
                "value":r.evaluation.score.value, "unavailable":r.evaluation.score.unavailable,
                "level":r.desired_level,
            }))
            .collect::<Vec<_>>()
    )
}

async fn owner_forward_probe(
    backend: BackendService,
    target: u64,
) -> Result<(BackendService, serde_json::Value), Box<dyn std::error::Error>> {
    use eew_protocol::{CommandArguments, CommandType, LogicalMessage};
    let epoch = backend.stream_epoch().clone();
    let hello = crate::client_hello(
        "console.1",
        backend.producer.build.clone(),
        backend.origin,
        backend.limits.maximum_message_bytes,
    )?;
    let (owner, task) = crate::execution::ExecutionHandle::spawn(backend);
    let mut connection = owner.connect(hello.clone()).await?;
    drop(
        connection
            .output
            .recv()
            .await
            .ok_or("initial owner output closed")?,
    );
    let mut seek = tests::command(
        "natural.worker.seek",
        CommandType::Seek,
        CommandArguments {
            seek_position_ns: Some(target),
            ..Default::default()
        },
    );
    seek.expected_stream_epoch = epoch.clone();
    let started = Instant::now();
    owner.command(connection.generation, seek.clone()).await?;
    let mut pause = tests::command(
        "natural.worker.pause",
        CommandType::Pause,
        Default::default(),
    );
    pause.expected_stream_epoch = epoch;
    let control = Instant::now();
    owner.command(connection.generation, pause.clone()).await?;
    let paused = tokio::time::timeout(std::time::Duration::from_secs(10), connection.output.recv())
        .await?
        .ok_or("pause output closed")?;
    let pause_seconds = control.elapsed().as_secs_f64();
    assert!(paused.messages.iter().any(|m| matches!(m, LogicalMessage::CommandResult(r) if r.command_id==pause.command_id && r.status==CommandStatus::Completed)));
    assert!(
        paused
            .messages
            .iter()
            .any(|m| matches!(m, LogicalMessage::Delta(d) if d.clock.replay_position_ns==Some(0)))
    );
    drop(paused);
    let reconnect = Instant::now();
    let mut current =
        tokio::time::timeout(std::time::Duration::from_secs(10), owner.connect(hello)).await??;
    let greeting = current
        .output
        .recv()
        .await
        .ok_or("reconnect output closed")?;
    let reconnect_seconds = reconnect.elapsed().as_secs_f64();
    assert!(greeting.messages.iter().any(|m| matches!(m, LogicalMessage::Snapshot(s) if s.clock.replay_position_ns==Some(0) && s.clock.state==ClockRunState::Paused)));
    drop(greeting);
    owner.command(current.generation, seek.clone()).await?;
    let completed =
        tokio::time::timeout(std::time::Duration::from_secs(180), current.output.recv())
            .await?
            .ok_or("worker completion output closed")?;
    let job_seconds = started.elapsed().as_secs_f64();
    assert!(
        matches!(completed.messages.first(), Some(LogicalMessage::Snapshot(s)) if s.clock.replay_position_ns==Some(target))
    );
    assert!(completed.messages.iter().any(|m| matches!(m, LogicalMessage::CommandResult(r) if r.command_id==seek.command_id && r.status==CommandStatus::Completed)));
    drop(completed);
    drop(current);
    drop(connection);
    drop(owner);
    let backend = task.await?;
    Ok((
        backend,
        serde_json::json!({
            "paused_forward_job_seconds":job_seconds,"pause_response_seconds":pause_seconds,
            "reconnect_snapshot_seconds":reconnect_seconds,"control_observed_committed_position":0,
            "scope":"owner draft-output admission; no pipe, writer acknowledgement, rendering or input-latency qualification",
        }),
    ))
}

#[test]
#[ignore = "run with --release; requires EEW_REPLAY_RELEASE_SESSION and a new EEW_REPLAY_RELEASE_RESULT path; retained development inputs only, no acquisition or qualification"]
fn natural_grouped_policy_replay_checks_intervals_and_measures_one_forward_seek()
-> Result<(), Box<dyn std::error::Error>> {
    if cfg!(debug_assertions) {
        return Err("run this opt-in natural check with --release; debug preparation can exceed the existing deadlines".into());
    }
    let input = std::path::PathBuf::from(std::env::var("EEW_REPLAY_RELEASE_SESSION")?);
    let mut output = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(std::env::var("EEW_REPLAY_RELEASE_RESULT")?)?;
    let original = std::fs::read(&input)?;
    let mut descriptor: crate::HistoricalSession = serde_json::from_slice(&original)?;
    for file in &mut descriptor.files {
        if file.path.is_relative() {
            file.path = input
                .parent()
                .ok_or("descriptor directory missing")?
                .join(&file.path);
        }
    }
    descriptor
        .station_motion_development
        .as_mut()
        .ok_or("independent motion missing")?
        .site_policy_development = Some(PolicyConfig {
        profiles: [
            (MotionMeasure::Pga, eew_core::DecisionPolicyClass::Human),
            (
                MotionMeasure::Pgv,
                eew_core::DecisionPolicyClass::FixedAsset,
            ),
        ]
        .into_iter()
        .map(|(measure, policy_class)| PolicyProfile {
            policy_id: format!("authored.natural.{measure:?}"),
            policy_class,
            measure,
            rule: PolicyRule::ObservedFiniteWindow,
            levels: vec![PolicyLevel {
                ordinal: 1,
                issue_score: 1e-12,
                retain_score: 5e-13,
            }],
            maximum_lease_nanos: 1_000_000_000,
        })
        .collect(),
    });
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("authored-policy-session.json");
    std::fs::write(&path, serde_json::to_vec(&descriptor)?)?;
    let mut backend = tests::service();
    let mut target = crate::site::motion::tests::site().as_draft();
    target.label = "Authored supported development point".to_owned();
    target.latitude_degrees = 33.875;
    target.longitude_degrees = -118.4375;
    backend.sites.create(target, backend.origin)?;
    let preparation = Instant::now();
    let prepared = PreparedReplay::prepare(&backend.producer, &path, false)?;
    let preparation_seconds = preparation.elapsed().as_secs_f64();
    backend.activate_prepared_replay(prepared)?;
    let end = backend.replay_duration_ns();
    let mut canonical = BTreeSet::new();
    let mut originals = BTreeMap::new();
    let mut native_changes = 0_u64;
    for scheduled in backend
        .archive_detections
        .iter()
        .filter(|s| s.at_ns > 0 && s.at_ns <= end)
    {
        let (_, product) = scheduled.decode()?;
        if matches!(
            product.payload_schema_version.as_str(),
            eew_products::direct_motion::SCHEMA | eew_products::source_prediction::FIELD_SCHEMA
        ) {
            canonical.insert(scheduled.at_ns);
        }
        originals.insert(product.product_id.clone(), product);
        native_changes += 1;
    }
    assert!(canonical.len() > 1);
    let before = backend.sequence().get();
    // Declared development responsiveness target, not a qualification threshold.
    // Record a miss without weakening correctness checks or hiding the result.
    let owner_seek_budget_seconds = 2.0;
    let started = Instant::now();
    backend.advance_to(end)?;
    let seek_seconds = started.elapsed().as_secs_f64();
    let total_changes = backend.sequence().get() - before;
    for (id, original) in &originals {
        assert_eq!(
            backend.store.get(id),
            Some(original),
            "original native body changed: {id}"
        );
    }
    let terminal = preview(&backend)?;
    terminal
        .recorded_owner()?
        .ok_or("terminal policy refused")?;
    assert!(!terminal.warning_capability && !terminal.protective_action_capability);
    let journal = backend.store.journal();
    let earliest = journal.earliest_retained_sequence().get();
    let entries = journal.entries_after(Sequence::new(earliest.saturating_sub(1)))?;
    let mut retained_reference_changes = 0;
    let mut retained_reference_envelope_bytes = 0;
    for entry in entries {
        if entry.sequence.get() > before
            && entry.product.payload_schema_version == eew_products::site_motion::SCHEMA
        {
            retained_reference_changes += 1;
            retained_reference_envelope_bytes += serde_json::to_vec(&entry.product)?.len();
        }
    }
    let final_scores = scores(&terminal);
    backend.seek_to(0)?;
    let mut intervals = Vec::new();
    for seconds in [100_u64, 300, 545, 570, 700, 899] {
        let Some(&at) = canonical.range(seconds * 1_000_000_000..).next() else {
            continue;
        };
        let next = canonical.range(at + 1..).next().copied().unwrap_or(end);
        backend.advance_to(at)?;
        let first = preview(&backend)?;
        let owner = first.recorded_owner()?.ok_or("sampled policy refused")?;
        let deadline = owner
            .records()
            .filter(|r| !r.state.is_terminal())
            .map(|r| r.expires_at_monotonic.nanos())
            .min()
            .unwrap_or(next);
        let bound = next.min(deadline).min(end);
        if bound <= at + 1 {
            continue;
        }
        backend.advance_to(bound - 1)?;
        let last = preview(&backend)?;
        assert_eq!(
            scores(&last),
            scores(&first),
            "unserviced time boundary after {at}"
        );
        intervals.push(serde_json::json!({"start":at,"before_boundary":bound - 1,
            "next_parent":next,"earliest_live_deadline":deadline,"scores":scores(&first)}));
    }
    assert!(intervals.len() >= 3);
    backend.advance_to(end)?;
    assert_eq!(scores(&preview(&backend)?), final_scores);
    backend.seek_to(0)?;
    let (backend, worker) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(owner_forward_probe(backend, end))?;
    for (id, original) in &originals {
        assert_eq!(
            backend.store.get(id),
            Some(original),
            "worker changed original native body: {id}"
        );
    }
    assert_eq!(scores(&preview(&backend)?), final_scores);
    serde_json::to_writer_pretty(
        &mut output,
        &serde_json::json!({
            "scope":"historical development engineering check; authored point and thresholds; modeled UTC/replay position; no scientific, latency or operational qualification",
            "build_profile":if cfg!(debug_assertions) {"debug"} else {"release"},
            "original_descriptor_sha256":format!("{:x}",Sha256::digest(&original)),
            "authored_descriptor_sha256":format!("{:x}",Sha256::digest(std::fs::read(&path)?)),
            "original_files":descriptor.files.len(),"canonical_parent_instants":canonical.len(),
            "original_latest_products_checked":originals.len(),"native_schedule_changes":native_changes,
            "preparation_seconds":preparation_seconds,"forward_seek_seconds":seek_seconds,
            "owner_seek_budget_seconds":owner_seek_budget_seconds,
            "owner_seek_within_budget":seek_seconds <= owner_seek_budget_seconds,
            "total_committed_changes":total_changes,"additional_committed_changes":total_changes.checked_sub(native_changes),
            "journal_earliest_retained_sequence":earliest,
            "retained_reference_changes":retained_reference_changes,
            "retained_reference_envelope_bytes":retained_reference_envelope_bytes,
            "journal_byte_scope":"retained tail only; not all emitted bytes or process RSS",
            "final_rows":terminal.rows.len(),"retained_history":terminal.history.len(),
            "omitted_history":terminal.dropped_history_records,"intervals":intervals,
            "forward_worker":worker,
        }),
    )?;
    output.write_all(b"\n")?;
    for metric in ["pause_response_seconds", "reconnect_snapshot_seconds"] {
        assert!(
            worker[metric].as_f64().ok_or("missing worker timing")? <= owner_seek_budget_seconds,
            "owner missed responsiveness budget: {metric}"
        );
    }
    Ok(())
}
