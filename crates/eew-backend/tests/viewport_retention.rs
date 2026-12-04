//! Scoped real-request memory checks on existing retained development inputs.
//! Allocation instrumentation is linked only into this test executable.
use eew_backend::BackendService;
use eew_protocol::{
    BuildIdentity, COMMAND_SCHEMA, Command, CommandArguments, CommandStatus, CommandType, Limits,
    OpaqueId, PROTOCOL_VERSION, ProducerIdentity, ProtocolTimestamp, Sha256Hex,
    WaveformRepresentation, WaveformViewportRequest,
};
use std::{
    error::Error,
    io::Write,
    sync::{Arc, Mutex},
    time::Instant,
};

// Observe just the actual capacity guard, without changing its work or bytes.
// This test's subscriber is scoped to the synchronous request thread.
#[derive(Clone)]
struct PreflightTimer(Arc<Mutex<(Option<Instant>, Vec<u64>)>>);

#[expect(clippy::unwrap_used, reason = "single-threaded opt-in measurement")]
impl tracing::Subscriber for PreflightTimer {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.name() == "viewport_complete_state_preflight"
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, _: &tracing::Event<'_>) {}
    fn enter(&self, _: &tracing::span::Id) {
        self.0.lock().unwrap().0 = Some(Instant::now());
    }
    fn exit(&self, _: &tracing::span::Id) {
        let mut state = self.0.lock().unwrap();
        let elapsed = state.0.take().unwrap().elapsed();
        state.1.push(u64::try_from(elapsed.as_nanos()).unwrap());
    }
}

#[expect(clippy::unwrap_used, reason = "bounded test identities")]
fn id(value: &str) -> OpaqueId {
    OpaqueId::new("test", value).unwrap()
}
#[expect(
    clippy::unwrap_used,
    reason = "verified session span and bounded test offsets"
)]
fn timestamp(nanos: i64) -> ProtocolTimestamp {
    ProtocolTimestamp::from_utc(eew_domain::UtcTimestamp::from_unix_nanos(nanos).unwrap())
}
fn service() -> Result<BackendService, Box<dyn Error>> {
    Ok(BackendService::new(
        "service.viewport-memory",
        "epoch.viewport-memory",
        ProducerIdentity {
            component: "viewport-memory-test".to_owned(),
            build: BuildIdentity {
                build_id: id("build.viewport-memory"),
                commit_sha: "0".repeat(40),
                version: "component-test".to_owned(),
                target: "local-test".to_owned(),
                dirty: false,
            },
            configuration_sha256: Sha256Hex::parse(&"0".repeat(64))?,
        },
        ProtocolTimestamp::parse("2026-10-12T00:00:00Z")?,
        Limits {
            maximum_message_bytes: 16_777_216,
            maximum_snapshot_products: 10_000,
            maximum_delta_changes: 4096,
            maximum_waveform_viewport_samples: 262_144,
            journal_capacity: 100_000,
            maximum_monitored_sites: 32,
        },
    )?)
}
fn emit(value: serde_json::Value) -> Result<(), Box<dyn Error>> {
    let mut output = std::io::stdout().lock();
    writeln!(output, "EEW_VIEWPORT_MEMORY {value}")?;
    output.flush()?;
    Ok(())
}

#[test]
#[ignore = "opt-in scoped memory probe: EEW_REPLAY_RELEASE_SESSION retained descriptor required"]
fn retained_development_viewport_memory_probe() -> Result<(), Box<dyn Error>> {
    let path = std::env::var("EEW_REPLAY_RELEASE_SESSION")?;
    let mut backend = service()?;
    let opening = backend.handle(&Command {
        schema_version: COMMAND_SCHEMA.to_owned(),
        protocol_version: PROTOCOL_VERSION.to_owned(),
        message_id: id("viewport.open-attempt"),
        command_id: id("viewport.open-command"),
        generated_utc: ProtocolTimestamp::parse("2026-10-12T00:00:00Z")?,
        client_instance_id: id("viewport.console"),
        expected_service_instance_id: backend.service_instance_id().clone(),
        expected_stream_epoch: backend.stream_epoch().clone(),
        command_type: CommandType::OpenVerifiedReplay,
        arguments: CommandArguments {
            descriptor_path: Some(path),
            ..Default::default()
        },
    })?;
    assert_eq!(opening.result.status, CommandStatus::Completed);
    drop(opening);
    let descriptor = backend.session().unwrap().verified.descriptor();
    let channels = descriptor.channels.clone();
    let start = descriptor.start_unix_nanos;
    let span = descriptor.end_exclusive_unix_nanos - start;
    let window = span.min(600_000_000_000);
    let initial = backend.retention_stats();
    emit(
        serde_json::json!({"event":"start","pid":std::process::id(),"channels":channels.len(),"requests":120,"maximum_points":8192,"retention":initial}),
    )?;
    let mut observations = Vec::new();
    let preflight = PreflightTimer(Arc::new(Mutex::new((None, Vec::with_capacity(120)))));
    let mut request_nanos = Vec::with_capacity(120);
    let measured = tracing::subscriber::with_default(preflight.clone(), || {
        allocation_counter::measure(|| {
            for index in 0..120 {
                let source = &channels[index % channels.len()];
                let offset = i64::try_from(index).unwrap() * 10_000_000;
                let left = start + offset.min(span - window);
                let request = Command {
                    schema_version: COMMAND_SCHEMA.to_owned(),
                    protocol_version: PROTOCOL_VERSION.to_owned(),
                    message_id: id(&format!("viewport.attempt.{index}")),
                    command_id: id(&format!("viewport.command.{index}")),
                    generated_utc: timestamp(start),
                    client_instance_id: id("viewport.console"),
                    expected_service_instance_id: backend.service_instance_id().clone(),
                    expected_stream_epoch: backend.stream_epoch().clone(),
                    command_type: CommandType::RequestWaveformViewport,
                    arguments: CommandArguments {
                        viewport: Some(WaveformViewportRequest {
                            request_id: id(&format!("viewport.request.{index}")),
                            canonical_source: source.clone(),
                            representation: WaveformRepresentation::RawCounts,
                            start_utc: timestamp(left),
                            end_utc: timestamp(left + window),
                            maximum_points: 8192,
                            display_filter: None,
                        }),
                        ..Default::default()
                    },
                };
                let before = Instant::now();
                let outcome = backend.handle(&request).unwrap();
                request_nanos.push(u64::try_from(before.elapsed().as_nanos()).unwrap());
                assert_eq!(outcome.result.status, CommandStatus::Completed);
                let delta = outcome.delta.as_ref().unwrap();
                let product = delta
                    .changes
                    .iter()
                    .find(|p| p.product.product_kind == eew_protocol::ProductKind::WaveformViewport)
                    .unwrap();
                let viewport: eew_backend::waveform::WaveformViewport =
                    serde_json::from_value(product.product.payload.clone()).unwrap();
                assert_eq!(viewport.canonical_source, *source);
                assert_eq!(viewport.units.as_deref(), Some("counts"));
                assert!(viewport.output_point_count <= 8192);
                drop(outcome);
                if (index + 1) % 30 == 0 {
                    allocation_counter::opt_out(|| observations.push(backend.retention_stats()));
                }
            }
        })
    });
    let preflight_nanos = &preflight.0.lock().unwrap().1;
    assert_eq!(preflight_nanos.len(), 120);
    emit(
        serde_json::json!({"event":"finish","pid":std::process::id(),"allocation_scope":"synchronous request thread after session preparation; temporary response decoding included","timing_scope":"process-monotonic elapsed time; actual handle and nested complete-state capacity guard; allocation instrumentation and scoped span subscriber enabled; excludes preparation and response decoding","request_handle_nanos":request_nanos,"capacity_preflight_nanos":preflight_nanos,"allocations_total":measured.count_total,"allocations_retained":measured.count_current,"allocations_peak":measured.count_max,"bytes_total":measured.bytes_total,"bytes_retained":measured.bytes_current,"bytes_peak":measured.bytes_max,"retention_observations":observations,"retention":backend.retention_stats()}),
    )?;
    // Allow the external Windows sampler to read the terminal process counters.
    std::thread::sleep(std::time::Duration::from_millis(300));
    Ok(())
}

fn preparation_phase<T>(name: &str, run: impl FnOnce() -> T) -> Result<T, Box<dyn Error>> {
    emit(serde_json::json!({"event":"phase_start","phase":name}))?;
    let start = Instant::now();
    let mut value = None;
    let counts = allocation_counter::measure(|| value = Some(run()));
    emit(serde_json::json!({
        "event":"phase_finish", "phase":name,
        "elapsed_seconds":start.elapsed().as_secs_f64(),
        "bytes_total":counts.bytes_total, "bytes_retained":counts.bytes_current,
        "bytes_peak":counts.bytes_max, "allocations_total":counts.count_total,
        "allocation_scope":"synchronous test thread in this stage; includes original production work and drops of prior-stage inputs; not process RSS"
    }))?;
    value.ok_or_else(|| "preparation stage did not return".into())
}

#[test]
#[ignore = "opt-in preparation stage memory probe: EEW_REPLAY_RELEASE_SESSION retained descriptor required"]
fn retained_development_preparation_memory_probe() -> Result<(), Box<dyn Error>> {
    use eew_backend::{archive, detection, historical, post_event, source};
    use sha2::{Digest, Sha256};

    let path = std::env::var("EEW_REPLAY_RELEASE_SESSION")?;
    emit(
        serde_json::json!({"event":"start","pid":std::process::id(),"scope":"historical preparation stages before service activation"}),
    )?;
    let producer = service()?.producer().clone();
    let mut verified = preparation_phase("verify", || {
        historical::verify_file_path(std::path::Path::new(&path))
    })??;
    let archive = preparation_phase("archive_read", || archive::read_session(&mut verified))??;
    let descriptor = verified.descriptor();
    let origin = ProtocolTimestamp::from_utc(verified.span()?.0);
    let mut frames = 0_u64;
    let detection = preparation_phase("detection", || {
        detection::run_with_frame_observer(&producer, origin, descriptor, &archive, |_| frames += 1)
    })??;
    let source = preparation_phase("external_source", || {
        source::run_with_detection(&producer, descriptor, &archive, &detection)
    })??;
    let system = preparation_phase("system_source", || {
        source::run_system(&producer, descriptor, &archive, &detection)
    })??;
    let post_event = preparation_phase("post_event", || {
        post_event::run(&producer, descriptor, &detection)
    })??;
    let detection_summary = detection.summary().clone();
    let scheduled = preparation_phase("schedule_assembly", || {
        let mut scheduled = detection.into_scheduled();
        scheduled.extend(source.scheduled);
        scheduled.extend(system.scheduled);
        scheduled.extend(post_event.scheduled);
        scheduled.sort_by_key(|product| product.at_ns);
        scheduled
    })?;
    // Hash one original body at a time so the measurement receipt does not
    // introduce another complete serialized schedule allocation.
    let mut digest = Sha256::new();
    let mut encoded_by_kind = std::collections::BTreeMap::<String, (usize, usize, usize)>::new();
    let mut motion_payload_fields = std::collections::BTreeMap::<String, usize>::new();
    for product in &scheduled {
        digest.update(product.at_ns.to_le_bytes());
        digest.update(serde_json::to_vec(&product.operation)?);
        let bytes = serde_json::to_vec(&product.envelope)?;
        let kind = encoded_by_kind
            .entry(format!("{:?}", product.envelope.product_kind))
            .or_default();
        kind.0 += 1;
        kind.1 += bytes.len();
        kind.2 = kind.2.max(bytes.len());
        digest.update(bytes);
        if product.envelope.product_kind == eew_protocol::ProductKind::StationGroundMotion
            && let Some(fields) = product.envelope.payload.as_object()
        {
            for (name, value) in fields {
                *motion_payload_fields.entry(name.clone()).or_default() +=
                    serde_json::to_vec(value)?.len();
            }
        }
    }
    emit(serde_json::json!({
        "event":"finish", "pid":std::process::id(),
        "channels":descriptor.channels.len(), "frames_observed":frames,
        "records_read":archive.records_read(), "records_refused":archive.refused_count(),
        "scheduled_products":scheduled.len(), "schedule_sha256":format!("{:x}",digest.finalize()),
        "detection_summary":detection_summary,
        "encoded_by_kind_count_total_max_bytes":encoded_by_kind,
        "station_motion_payload_field_bytes":motion_payload_fields,
        "evidence_class":"retained private development engineering probe; no scientific performance or warning qualification"
    }))?;
    std::thread::sleep(std::time::Duration::from_millis(300));
    Ok(())
}
