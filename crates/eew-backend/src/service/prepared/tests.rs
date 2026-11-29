use super::*;
use crate::identity;
use crate::service::tests::{command, service};
use eew_core::{Clock, ClockError, ClockReading, ManualClock};
use eew_domain::{MonotonicTimestamp, ServerReceiptTimestamp};
use eew_protocol::{ClockRunState, CommandType, Revision, Snapshot};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

fn snapshot(backend: &mut BackendService) -> Snapshot {
    let mut snapshot = backend.snapshot();
    snapshot.message_id = identity("comparison.snapshot").unwrap();
    snapshot
}

fn prepared(backend: &BackendService, directory: &Path) -> PreparedReplay {
    let written = crate::demo_session::write(directory).unwrap();
    PreparedReplay::prepare(&backend.producer, &written.descriptor, false).unwrap()
}

#[test]
#[ignore = "opt-in production preparation memory probe: EEW_REPLAY_RELEASE_SESSION required"]
fn retained_schedule_preparation_memory_probe() -> Result<(), Box<dyn std::error::Error>> {
    use sha2::{Digest, Sha256};
    use std::io::Write;
    fn emit(value: serde_json::Value) {
        writeln!(std::io::stdout(), "EEW_VIEWPORT_MEMORY {value}").unwrap();
        std::io::stdout().flush().unwrap();
    }
    let path = std::env::var("EEW_REPLAY_RELEASE_SESSION")?;
    // Match the already recorded stage probe's producer exactly, so the whole
    // native-envelope hash comparison includes the same original identities.
    let mut producer = crate::test_support::producer();
    producer.component = "viewport-memory-test".to_owned();
    producer.build.build_id = identity("build.viewport-memory")?;
    producer.build.version = "component-test".to_owned();
    producer.build.target = "local-test".to_owned();
    emit(
        serde_json::json!({"event":"start","pid":std::process::id(),"scope":"production historical preparation before activation"}),
    );
    emit(serde_json::json!({"event":"phase_start","phase":"production_preparation"}));
    let mut prepared = None;
    let started = std::time::Instant::now();
    let counts = allocation_counter::measure(|| {
        prepared = Some(PreparedReplay::prepare(&producer, Path::new(&path), false));
    });
    let prepared = prepared.ok_or("preparation did not return")??;
    emit(
        serde_json::json!({"event":"phase_finish","phase":"production_preparation",
        "elapsed_seconds":started.elapsed().as_secs_f64(),"bytes_total":counts.bytes_total,
        "bytes_retained":counts.bytes_current,"bytes_peak":counts.bytes_max,
        "allocation_scope":"synchronous actual production preparation including retained verified archive; excludes receipt decoding; not process RSS"}),
    );
    let mut digest = Sha256::new();
    let mut encoded_body_bytes = 0_usize;
    for product in prepared.scheduled.iter() {
        digest.update(product.at_ns.to_le_bytes());
        let (operation, envelope) = product.decode()?;
        digest.update(serde_json::to_vec(&operation)?);
        let bytes = serde_json::to_vec(&envelope)?;
        encoded_body_bytes += bytes.len();
        digest.update(bytes);
    }
    emit(
        serde_json::json!({"event":"finish","pid":std::process::id(),
        "scheduled_products":prepared.scheduled.len(),"schedule_sha256":format!("{:x}",digest.finalize()),
        "original_envelope_json_bytes":encoded_body_bytes,
        "retained_schedule_bytes":2 * size_of::<usize>() + prepared.scheduled.iter().map(crate::replay_schedule::RetainedProduct::retained_bytes).sum::<usize>(),
        "detection_summary":prepared.summary,"evidence_class":"retained private development engineering probe; no scientific performance or warning qualification"}),
    );
    std::thread::sleep(std::time::Duration::from_millis(300));
    Ok(())
}

#[test]
#[ignore = "requires a permitted combined session and a new private result path; measures preparation only, with no provider contact or adoption"]
fn combined_retained_schedule_byte_census() -> Result<(), Box<dyn std::error::Error>> {
    use crate::replay_schedule::{RETAINED_GZIP_LEVEL, RetainedProduct, ScheduleView};
    use flate2::{Compression, write::GzEncoder};
    use sha2::{Digest, Sha256};
    use std::{collections::BTreeMap, io::Write, time::Instant};

    #[derive(Default)]
    struct Counter(usize);
    impl Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self
                .0
                .checked_add(bytes.len())
                .ok_or_else(|| std::io::Error::other("encoded count overflow"))?;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let path = std::path::PathBuf::from(std::env::var("EEW_REPLAY_RELEASE_SESSION")?);
    let mut output = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(std::env::var("EEW_REPLAY_RELEASE_RESULT")?)?;
    // Match historical_source's actual refusing consumer, including every
    // producer byte that contributes to per-envelope compression.
    let producer = ProducerIdentity {
        component: "eew-backend".to_owned(),
        build: eew_protocol::BuildIdentity {
            build_id: eew_protocol::OpaqueId::new("test", "build.source")?,
            commit_sha: "0".repeat(40),
            version: "test".to_owned(),
            target: "test".to_owned(),
            dirty: false,
        },
        configuration_sha256: eew_protocol::Sha256Hex::parse(&"0".repeat(64))?,
    };
    let started = Instant::now();
    let mut verified = crate::historical::verify_file_path(&path)?;
    let archive = crate::archive::read_session(&mut verified)?;
    let descriptor = verified.descriptor();
    let origin = ProtocolTimestamp::from_utc(verified.span()?.0);
    let mut timings = BTreeMap::new();
    timings.insert("verify_archive", started.elapsed().as_secs_f64());
    let started = Instant::now();
    let mut detection =
        crate::detection::run_prepared(&producer, origin, descriptor, &archive, &|| false)?;
    timings.insert(
        "detection_motion_mmi_direct",
        started.elapsed().as_secs_f64(),
    );
    let started = Instant::now();
    let source = crate::source::run_with_detection_cancellable(
        &producer,
        descriptor,
        &archive,
        &detection,
        &|| false,
    )?;
    timings.insert("external_source", started.elapsed().as_secs_f64());
    let started = Instant::now();
    let system_source = crate::source::run_system_cancellable(
        &producer,
        descriptor,
        &archive,
        &detection,
        &|| false,
    )?;
    timings.insert("system_source", started.elapsed().as_secs_f64());
    detection.release_source_inputs();
    let started = Instant::now();
    let post_event = crate::post_event::run_products(
        &producer,
        descriptor,
        detection.summary(),
        detection.schedule_view(),
        &|| false,
    )?;
    timings.insert("post_event", started.elapsed().as_secs_f64());
    let mut retained = detection.into_schedule();
    let ScheduleView::Retained(products) = retained.view() else {
        return Err("production preparation did not retain original bodies".into());
    };
    // This mirrors the current guard's charged size, not Vec capacity, DOM
    // allocation or process working set. The actual guard is exercised below.
    let capacity = 256 * 1024 * 1024;
    let base_bytes = 2 * size_of::<usize>();
    let mut total = base_bytes;
    let mut rows = BTreeMap::<(String, String), [usize; 4]>::new();
    let mut original_digest = Sha256::new();
    let mut alternative_charged = [base_bytes; 2];
    let mut alternative_seconds = [0.0; 2];
    let mut compare_levels = |raw: &[u8]| -> std::io::Result<()> {
        for (index, level) in [3, 6].into_iter().enumerate() {
            let started = Instant::now();
            let mut encoder = GzEncoder::new(Counter::default(), Compression::new(level));
            encoder.write_all(raw)?;
            alternative_charged[index] += encoder.finish()?.0 + size_of::<RetainedProduct>();
            alternative_seconds[index] += started.elapsed().as_secs_f64();
        }
        Ok(())
    };
    for product in products {
        let (operation, envelope) = product.decode()?;
        let raw = serde_json::to_vec(&envelope)?;
        let raw_bytes = raw.len();
        original_digest.update(product.at_ns.to_le_bytes());
        original_digest.update(serde_json::to_vec(&operation)?);
        original_digest.update(&raw);
        compare_levels(&raw)?;
        let charged = product.retained_bytes();
        let encoded = charged - size_of::<RetainedProduct>();
        let row = rows
            .entry((
                "detection_motion_mmi_direct".to_owned(),
                envelope.payload_schema_version,
            ))
            .or_default();
        row[0] += 1;
        row[1] += raw_bytes;
        row[2] += encoded;
        row[3] += charged;
        total += charged;
    }
    assert!(total <= capacity);
    let stages = [
        ("external_source", source.scheduled),
        ("system_source", system_source.scheduled),
        ("post_event", post_event.scheduled),
    ];
    let mut first_exceed = None;
    for (stage, products) in &stages {
        for (index, product) in products.iter().enumerate() {
            let raw = serde_json::to_vec(&product.envelope)?;
            assert!(raw.len() <= crate::DEFAULT_MAX_FRAME_BYTES as usize);
            original_digest.update(product.at_ns.to_le_bytes());
            original_digest.update(serde_json::to_vec(&product.operation)?);
            original_digest.update(&raw);
            compare_levels(&raw)?;
            // Identical encoder/level/write boundary to push_product, but a
            // counter holds no additional compressed history.
            let mut encoder =
                GzEncoder::new(Counter::default(), Compression::new(RETAINED_GZIP_LEVEL));
            encoder.write_all(&raw)?;
            let encoded = encoder.finish()?.0;
            let charged = encoded + size_of::<RetainedProduct>();
            let previous = total;
            total += charged;
            let row = rows
                .entry((
                    (*stage).to_owned(),
                    product.envelope.payload_schema_version.clone(),
                ))
                .or_default();
            row[0] += 1;
            row[1] += raw.len();
            row[2] += encoded;
            row[3] += charged;
            if total > capacity && first_exceed.is_none() {
                first_exceed = Some(serde_json::json!({
                    "stage":stage,"stage_index":index,
                    "schema":product.envelope.payload_schema_version,
                    "product_id":product.envelope.product_id,
                    "revision":product.envelope.revision,
                    "previous_charged_bytes":previous,"candidate_charged_bytes":charged,
                    "candidate_raw_bytes":raw.len(),"candidate_encoded_bytes":encoded,
                    "would_be_prefix_bytes":total,"source_proxy_bytes":0
                }));
            }
        }
    }
    // Exercise the unchanged production admission in its original append order.
    // The census can count an unadmitted tail without storing it. A fitting
    // schedule must retain and decode every original append before final sorting.
    let mut actual_refusal = None;
    for (stage, products) in stages {
        if let Err(error) = retained.extend_products(products, &|| false) {
            actual_refusal = Some((stage, error.to_string()));
            break;
        }
    }
    let original_digest = format!("{:x}", original_digest.finalize());
    let mut decoded_digest = None;
    if let Some(first_exceed) = &first_exceed {
        let (stage, reason) = actual_refusal
            .as_ref()
            .ok_or("production unexpectedly admitted the over-budget census")?;
        assert_eq!(first_exceed["stage"], *stage);
        let prefix = first_exceed["would_be_prefix_bytes"]
            .as_u64()
            .ok_or("prefix bytes")?;
        assert_eq!(
            reason,
            &format!(
                "prepared publication refused: retained replay schedule: complete schedule exceeds {capacity} byte capacity (retained {prefix}, source proxy 0, combined {prefix})"
            )
        );
    } else {
        assert!(actual_refusal.is_none(), "{actual_refusal:?}");
        assert!(total <= capacity);
        let ScheduleView::Retained(products) = retained.view() else {
            return Err("admitted schedule did not retain original bodies".into());
        };
        assert_eq!(
            products.len(),
            rows.values().map(|row| row[0]).sum::<usize>()
        );
        assert_eq!(
            total,
            base_bytes
                + products
                    .iter()
                    .map(RetainedProduct::retained_bytes)
                    .sum::<usize>()
        );
        let mut digest = Sha256::new();
        for product in products {
            let (operation, envelope) = product.decode()?;
            digest.update(product.at_ns.to_le_bytes());
            digest.update(serde_json::to_vec(&operation)?);
            digest.update(serde_json::to_vec(&envelope)?);
        }
        let digest = format!("{:x}", digest.finalize());
        assert_eq!(digest, original_digest);
        decoded_digest = Some(digest);
    }
    if let Some(index) = [3, 6]
        .iter()
        .position(|level| *level == RETAINED_GZIP_LEVEL)
    {
        assert_eq!(alternative_charged[index], total);
    }
    let mut stage_totals = BTreeMap::<&str, [usize; 4]>::new();
    for ((stage, _), row) in &rows {
        let subtotal = stage_totals.entry(stage).or_default();
        for (sum, value) in subtotal.iter_mut().zip(row) {
            *sum += value;
        }
    }
    let stage_totals: Vec<_> = stage_totals.into_iter().map(|(stage,[count,raw,encoded,charged])|
        serde_json::json!({"stage":stage,"products":count,"raw_json_bytes":raw,"encoded_bytes":encoded,"charged_bytes":charged})
    ).collect();
    let rows: Vec<_> = rows.into_iter().map(|((stage,schema), [count,raw,encoded,charged])|
        serde_json::json!({"stage":stage,"schema":schema,"products":count,"raw_json_bytes":raw,"encoded_bytes":encoded,"charged_bytes":charged})
    ).collect();
    let alternatives: Vec<_> = [3, 6].into_iter().enumerate().map(|(index, level)|
        serde_json::json!({"gzip_level":level,"complete_would_be_charged_bytes":alternative_charged[index],"sum_encoding_wall_seconds":alternative_seconds[index],"fits_unchanged_capacity":alternative_charged[index]<=capacity})
    ).collect();
    serde_json::to_writer_pretty(
        &mut output,
        &serde_json::json!({
            "scope":"test-only complete schedule accounting; no backend activation, RSS or scientific qualification",
            "descriptor_sha256":format!("{:x}",Sha256::digest(std::fs::read(&path)?)),
            "producer":producer,"capacity_bytes":capacity,"base_bytes":base_bytes,
            "retained_product_metadata_bytes":size_of::<RetainedProduct>(),
            "rows":rows,"stage_totals":stage_totals,"complete_would_be_charged_bytes":total,
            "selected_gzip_level":RETAINED_GZIP_LEVEL,
            "first_exceed":first_exceed,"actual_production_refusal":actual_refusal.map(|(_, reason)|reason),
            "production_retention_admitted":first_exceed.is_none(),
            "original_append_order_digest":original_digest,"decoded_append_order_digest":decoded_digest,
            "preparation_stage_seconds":timings,
            "alternative_per_body_gzip":alternatives,
            "limits":"The first exceed follows production append order. Alternative counts use complete original bodies and unchanged per-product metadata, without retaining candidates; summed encoding wall times are not an isolated performance benchmark or deadline qualification. Serialized source proxy was released. Encoded bytes plus metadata are an accounting proxy, not heap or process memory. No grouped encoding, backend activation or whole-process qualification."
        }),
    )?;
    output.flush()?;
    Ok(())
}

#[test]
fn feed_revision_failure_restores_cursor_epoch_store_and_session() {
    let mut backend = service();
    backend.advance_to(7_000_000_000).unwrap();
    backend.feed_revision = Revision::new(u64::MAX).unwrap();
    backend.feed.revision = backend.feed_revision;
    backend
        .store
        .apply(Operation::Upsert, backend.feed.clone())
        .unwrap();
    let before = snapshot(&mut backend);
    before.validate_publication_draft(backend.limits).unwrap();
    let generation = backend.stream_generation;
    let dir = tempfile::tempdir().unwrap();
    let pending = prepared(&backend, dir.path());
    assert!(matches!(
        backend.activate_prepared_replay(pending),
        Err(BackendError::StreamEpochExhausted)
    ));
    assert_eq!(snapshot(&mut backend), before);
    assert_eq!(backend.stream_generation, generation);
    assert!(backend.session.is_none());
    assert_eq!(backend.feed_revision.get(), u64::MAX);
}

#[test]
fn late_snapshot_capacity_failure_restores_previous_replay_and_retry_receipt() {
    let mut backend = service();
    let prior_command = command("prior.pause", CommandType::Pause, Default::default());
    let prior_result = backend.handle(&prior_command).unwrap();
    backend.limits.maximum_snapshot_products =
        u32::try_from(backend.store.products().len()).unwrap();
    let before = snapshot(&mut backend);
    before.validate_publication_draft(backend.limits).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut pending = prepared(&backend, dir.path());
    pending.baseline.extend(
        backend
            .scenario
            .due_through(10_000_000_000)
            .into_iter()
            .map(|p| p.envelope.clone()),
    );
    assert!(backend.activate_prepared_replay(pending).is_err());
    assert_eq!(snapshot(&mut backend), before);
    assert_eq!(backend.handle(&prior_command).unwrap(), prior_result);
    assert!(backend.session.is_none());
}

struct FaultClock {
    clock: ManualClock,
    failed: Arc<AtomicBool>,
}
impl Clock for FaultClock {
    fn now(&self) -> Result<ClockReading, ClockError> {
        if self.failed.load(Ordering::SeqCst) {
            Err(ClockError::Poisoned)
        } else {
            self.clock.now()
        }
    }
}

#[test]
fn activation_clock_fault_after_rebuild_restores_running_replay() {
    let mut backend = service();
    let failed = Arc::new(AtomicBool::new(false));
    backend
        .enable_backend_replay(Arc::new(FaultClock {
            clock: ManualClock::new(
                ServerReceiptTimestamp::new(backend.origin.utc()),
                MonotonicTimestamp::from_nanos(0),
            ),
            failed: failed.clone(),
        }))
        .unwrap();
    backend
        .handle(&command("play", CommandType::Play, Default::default()))
        .unwrap();
    let before = snapshot(&mut backend);
    let dir = tempfile::tempdir().unwrap();
    let pending = prepared(&backend, dir.path());
    failed.store(true, Ordering::SeqCst);
    assert!(matches!(
        backend.activate_prepared_replay(pending),
        Err(BackendError::ReplayClock(ClockError::Poisoned))
    ));
    assert_eq!(snapshot(&mut backend), before);
    assert_eq!(backend.run_state, ClockRunState::Running);
    assert!(backend.session.is_none());
    assert!(backend.replay_motor.is_some());
}

#[test]
fn replay_reconstruction_retains_the_original_descriptor_digest_field_presence() {
    let backend = service();
    let directory = tempfile::tempdir().unwrap();
    let written = crate::demo_session::write(directory.path()).unwrap();
    for include_digest in [false, true] {
        let original =
            PreparedReplay::prepare(&backend.producer, &written.descriptor, include_digest)
                .unwrap();
        let reconstructed = PreparedReplay::prepare_for_reconstruction(
            &backend.producer,
            &written.descriptor,
            &original.baseline,
        )
        .unwrap();
        assert_eq!(reconstructed.baseline, original.baseline);
    }
}

#[test]
fn cancelled_preparation_returns_no_session_and_disabled_cancellation_preserves_native_output() {
    let backend = service();
    let dir = tempfile::tempdir().unwrap();
    let written = crate::demo_session::write(dir.path()).unwrap();
    let called = std::cell::Cell::new(0);
    let stopped =
        PreparedReplay::prepare_cancellable(&backend.producer, &written.descriptor, false, &|| {
            let next = called.get() + 1;
            called.set(next);
            next >= 5
        });
    assert!(stopped.is_err());
    assert_eq!(called.get(), 5);
    let normal = PreparedReplay::prepare(&backend.producer, &written.descriptor, false).unwrap();
    let cooperative =
        PreparedReplay::prepare_cancellable(&backend.producer, &written.descriptor, false, &|| {
            false
        })
        .unwrap();
    assert_eq!(normal.baseline, cooperative.baseline);
    assert_eq!(
        normal
            .scheduled
            .iter()
            .map(|p| (p.at_ns, p.decode().unwrap()))
            .collect::<Vec<_>>(),
        cooperative
            .scheduled
            .iter()
            .map(|p| (p.at_ns, p.decode().unwrap()))
            .collect::<Vec<_>>()
    );
    assert_eq!(normal.summary, cooperative.summary);
}
