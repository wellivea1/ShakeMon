//! `cargo xtask perf`: measures what campaign section 11 asks to be measured.
//!
//! Section 11 says "measure rather than claim", against the budgets planning
//! document 14 section 11 already owns. This measures the backend-side items in
//! process, against the real service, the real store, and the real framing --
//! not a benchmark harness standing in for them.
//!
//! What it does **not** measure is anything that needs a renderer: UI frame
//! time, input-to-photon, paused repaint, and cold start belong to a display and
//! are reported separately rather than estimated here. A number produced without
//! the thing it describes is a claim, which is what this command exists to avoid.
//!
//! Timings are reported as p50/p95/max over repeated runs rather than as means.
//! A mean hides the tail, and the tail is what a user notices.

use std::{
    io::{self, Write},
    path::Path,
    time::{Duration, Instant},
};

use eew_backend::{BackendService, ClientSession, DEFAULT_MAX_FRAME_BYTES, client_hello};
use eew_protocol::{
    BuildIdentity, COMMAND_SCHEMA, Command, CommandArguments, CommandType, Limits, LogicalMessage,
    OpaqueId, PROTOCOL_VERSION, ProducerIdentity, ProtocolTimestamp, Sha256Hex,
    WaveformRepresentation, WaveformViewportRequest,
};

use crate::TaskError;

/// Repetitions per measurement.
///
/// Enough for a stable p95 without making the command something nobody runs.
const RUNS: usize = 200;

/// The limits the measured service is built with.
const LIMITS: Limits = Limits {
    maximum_message_bytes: 16_777_216,
    maximum_snapshot_products: 10_000,
    maximum_delta_changes: 1_024,
    maximum_waveform_viewport_samples: 262_144,
    journal_capacity: 100_000,
    maximum_monitored_sites: 32,
};

fn fail(reason: impl std::fmt::Display) -> TaskError {
    TaskError::Perf(reason.to_string())
}

/// A distribution, reported rather than averaged.
struct Distribution {
    samples: Vec<Duration>,
}

impl Distribution {
    fn new(mut samples: Vec<Duration>) -> Self {
        samples.sort_unstable();
        Self { samples }
    }

    /// The nearest-rank quantile.
    ///
    /// Nearest-rank, so every reported value is a value that actually occurred
    /// rather than an interpolation between two that did not.
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the rank is derived from a bounded sample count and clamped into it"
    )]
    fn quantile(&self, fraction: f64) -> Duration {
        if self.samples.is_empty() {
            return Duration::ZERO;
        }
        let rank = (fraction * self.samples.len() as f64).ceil().max(1.0);
        let index = (rank as usize).min(self.samples.len()) - 1;
        self.samples[index]
    }

    fn json(&self, name: &str) -> serde_json::Value {
        serde_json::json!({
            "measurement": name,
            "runs": self.samples.len(),
            "p50_us": self.quantile(0.50).as_micros(),
            "p95_us": self.quantile(0.95).as_micros(),
            "max_us": self.samples.last().copied().unwrap_or_default().as_micros(),
        })
    }
}

fn identity(value: &str) -> Result<OpaqueId, TaskError> {
    OpaqueId::new("perf", value).map_err(fail)
}

fn producer() -> Result<ProducerIdentity, TaskError> {
    Ok(ProducerIdentity {
        component: "eew-backend".to_owned(),
        build: BuildIdentity {
            build_id: identity("build.perf")?,
            commit_sha: "0".repeat(40),
            version: "0.1.0-dev".to_owned(),
            target: "perf".to_owned(),
            dirty: true,
        },
        configuration_sha256: Sha256Hex::parse(&"0".repeat(64)).map_err(fail)?,
    })
}

fn service() -> Result<BackendService, TaskError> {
    BackendService::new(
        "service.perf",
        "epoch.perf",
        producer()?,
        ProtocolTimestamp::parse("2026-08-20T00:00:00Z").map_err(fail)?,
        LIMITS,
    )
    .map_err(fail)
}

fn command(
    id_text: &str,
    epoch: &str,
    command_type: CommandType,
    arguments: CommandArguments,
) -> Result<Command, TaskError> {
    Ok(Command {
        schema_version: COMMAND_SCHEMA.to_owned(),
        protocol_version: PROTOCOL_VERSION.to_owned(),
        message_id: identity(&format!("message.{id_text}"))?,
        command_id: identity(id_text)?,
        generated_utc: ProtocolTimestamp::parse("2026-08-20T00:00:00Z").map_err(fail)?,
        client_instance_id: identity("client.perf")?,
        expected_service_instance_id: identity("service.perf")?,
        expected_stream_epoch: identity(epoch)?,
        command_type,
        arguments,
    })
}

/// Runs the measurements and writes the report.
///
/// # Errors
///
/// Returns [`TaskError`] when the service cannot be built or a measurement
/// cannot be taken.
pub fn run(
    root: &Path,
    mut arguments: impl Iterator<Item = std::ffi::OsString>,
) -> Result<(), TaskError> {
    if arguments.next().is_some() {
        return Err(TaskError::Usage);
    }

    let mut measurements = Vec::new();
    measurements.push(command_round_trip()?);
    measurements.push(framed_round_trip()?);
    let (snapshot, snapshot_bytes, snapshot_products) = snapshot_construction()?;
    measurements.push(snapshot);
    measurements.push(viewport_latency()?);
    let (throughput, delta_count, delta_bytes) = delta_throughput()?;
    measurements.push(throughput);
    measurements.push(catch_up()?);

    measurements.push(reconnect()?);
    let cancellation = superseded_requests()?;
    let bounded = boundedness()?;
    let paused = paused_cost()?;
    let retained = session_retained_bytes()?;

    let report = serde_json::json!({
        "schema_version": "eew.perf-report/1",
        "measured_on": "in-process against the real service, store, and framing",
        "not_measured_here": [
            "UI frame-time distribution",
            "input to photon",
            "paused repaint behaviour",
            "cold start to first frame",
            "process resident set size",
        ],
        "runs_per_measurement": RUNS,
        "timings": measurements,
        "snapshot": {
            "products": snapshot_products,
            "serialized_bytes": snapshot_bytes,
        },
        "delta_throughput": {
            "deltas": delta_count,
            "serialized_bytes": delta_bytes,
        },
        "paused": paused,
        "superseded_requests": cancellation,
        "historical_session": retained,
        "boundedness": bounded,
    });

    let directory = root.join("target").join("perf");
    std::fs::create_dir_all(&directory)
        .map_err(|error| TaskError::Io("creating the performance report directory", error))?;
    let path = directory.join("perf-report.json");
    let body = serde_json::to_vec_pretty(&report).map_err(fail)?;
    std::fs::write(&path, &body)
        .map_err(|error| TaskError::Io("writing the performance report", error))?;

    let stdout = io::stdout();
    let mut output = stdout.lock();
    writeln!(
        output,
        "{}",
        serde_json::to_string_pretty(&report).map_err(fail)?
    )
    .map_err(|error| TaskError::Io("writing the performance report", error))?;
    writeln!(output, "wrote {}", path.display())
        .map_err(|error| TaskError::Io("writing the performance report", error))?;
    Ok(())
}

/// How long the service takes to answer one command, without framing.
fn command_round_trip() -> Result<serde_json::Value, TaskError> {
    let mut samples = Vec::with_capacity(RUNS);
    let mut service = service()?;
    for run in 0..RUNS {
        let step = command(
            &format!("c.step.{run}"),
            "epoch.perf",
            CommandType::Step,
            CommandArguments {
                step_duration_ns: Some(10_000_000),
                ..CommandArguments::default()
            },
        )?;
        let started = Instant::now();
        let _outcome = service.handle(&step).map_err(fail)?;
        samples.push(started.elapsed());
    }
    Ok(Distribution::new(samples).json("command_round_trip_in_process"))
}

/// The same command through the real framing, over a duplex stream.
///
/// This is what a console actually waits for: serialize, length-prefix, write,
/// read, decode. Measuring only `handle` would report a backend that is fast at
/// the part nobody waits on.
fn framed_round_trip() -> Result<serde_json::Value, TaskError> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| TaskError::Io("building the measurement runtime", error))?;
    runtime.block_on(async {
        let mut service = service()?;
        let (server, mut client) = tokio::io::duplex(1 << 20);
        let hello = client_hello(
            "client.perf",
            producer()?.build,
            ProtocolTimestamp::parse("2026-08-20T00:00:00Z").map_err(fail)?,
            u64::from(DEFAULT_MAX_FRAME_BYTES),
        )
        .map_err(fail)?;
        eew_backend::write_frame(
            &mut client,
            &LogicalMessage::ClientHello(Box::new(hello)),
            DEFAULT_MAX_FRAME_BYTES,
        )
        .await
        .map_err(fail)?;
        let mut session = ClientSession::handshake(server, &mut service)
            .await
            .map_err(fail)?;
        // Drain the hello and the opening snapshot.
        let _hello: LogicalMessage = eew_backend::read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES)
            .await
            .map_err(fail)?;
        let _snapshot: LogicalMessage =
            eew_backend::read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES)
                .await
                .map_err(fail)?;

        let mut samples = Vec::with_capacity(RUNS);
        for run in 0..RUNS {
            let step = command(
                &format!("c.framed.{run}"),
                "epoch.perf",
                CommandType::Step,
                CommandArguments {
                    step_duration_ns: Some(10_000_000),
                    ..CommandArguments::default()
                },
            )?;
            let started = Instant::now();
            eew_backend::write_frame(
                &mut client,
                &LogicalMessage::Command(Box::new(step)),
                DEFAULT_MAX_FRAME_BYTES,
            )
            .await
            .map_err(fail)?;
            session.serve_next(&mut service).await.map_err(fail)?;
            // Every reply the command produced, so the measurement ends when
            // the client could actually draw.
            loop {
                let message: LogicalMessage =
                    eew_backend::read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES)
                        .await
                        .map_err(fail)?;
                if matches!(message, LogicalMessage::CommandResult(_)) {
                    break;
                }
            }
            samples.push(started.elapsed());
        }
        Ok(Distribution::new(samples).json("command_round_trip_framed"))
    })
}

/// Snapshot construction time, and the size a client must receive.
fn snapshot_construction() -> Result<(serde_json::Value, usize, usize), TaskError> {
    let mut service = service()?;
    service.advance_to(eew_backend::DURATION_NS).map_err(fail)?;
    let mut samples = Vec::with_capacity(RUNS);
    for _ in 0..RUNS {
        let started = Instant::now();
        let snapshot = service.snapshot();
        samples.push(started.elapsed());
        drop(snapshot);
    }
    let snapshot = service.snapshot();
    let bytes = serde_json::to_vec(&snapshot).map_err(fail)?.len();
    let products = snapshot.products.len();
    Ok((
        Distribution::new(samples).json("snapshot_construction"),
        bytes,
        products,
    ))
}

/// How fast the bundled scenario's deltas are produced and serialized.
fn delta_throughput() -> Result<(serde_json::Value, usize, usize), TaskError> {
    let mut samples = Vec::new();
    let mut count = 0_usize;
    let mut bytes = 0_usize;
    let mut service = service()?;
    let mut at = 0_u64;
    while at < eew_backend::DURATION_NS {
        at += 100_000_000;
        let started = Instant::now();
        let delta = service.advance_to(at).map_err(fail)?;
        let elapsed = started.elapsed();
        if let Some(delta) = delta {
            samples.push(elapsed);
            count += 1;
            bytes += serde_json::to_vec(&delta).map_err(fail)?.len();
        }
    }
    Ok((
        Distribution::new(samples).json("delta_construction"),
        count,
        bytes,
    ))
}

/// How long a viewport request takes against an open archive.
fn viewport_latency() -> Result<serde_json::Value, TaskError> {
    let scratch = std::env::temp_dir().join("eew-perf-session");
    drop(std::fs::remove_dir_all(&scratch));
    let written = eew_backend::demo_session::write(&scratch).map_err(fail)?;

    let mut service = service()?;
    let opened = service
        .handle(&command(
            "c.open",
            "epoch.perf",
            CommandType::OpenVerifiedReplay,
            CommandArguments {
                descriptor_path: Some(written.descriptor.display().to_string()),
                ..CommandArguments::default()
            },
        )?)
        .map_err(fail)?;
    let epoch = opened
        .snapshot
        .as_ref()
        .ok_or_else(|| fail("opening a session must hand back a snapshot"))?
        .stream_epoch
        .as_str()
        .to_owned();

    let mut samples = Vec::with_capacity(RUNS);
    for run in 0..RUNS {
        let request = WaveformViewportRequest {
            request_id: identity(&format!("viewport.{run}"))?,
            canonical_source: "FDSN:XF_DEMO_00_H_H_Z".to_owned(),
            representation: WaveformRepresentation::RawCounts,
            start_utc: ProtocolTimestamp::parse("2017-01-10T00:00:00Z").map_err(fail)?,
            end_utc: ProtocolTimestamp::parse("2017-01-10T00:00:20Z").map_err(fail)?,
            // A realistic width: one column per pixel across a wide window.
            maximum_points: 2_048,
            display_filter: None,
        };
        let asked = command(
            &format!("c.viewport.{run}"),
            &epoch,
            CommandType::RequestWaveformViewport,
            CommandArguments {
                viewport: Some(request),
                ..CommandArguments::default()
            },
        )?;
        let started = Instant::now();
        let _outcome = service.handle(&asked).map_err(fail)?;
        samples.push(started.elapsed());
    }
    drop(std::fs::remove_dir_all(&scratch));
    Ok(Distribution::new(samples).json("viewport_request"))
}

/// How long the backend takes to serve a catch-up from the journal.
fn catch_up() -> Result<serde_json::Value, TaskError> {
    let mut samples = Vec::with_capacity(RUNS);
    for run in 0..RUNS {
        let mut service = service()?;
        let opening = service.sequence();
        service.advance_to(eew_backend::DURATION_NS).map_err(fail)?;
        let asked = command(
            &format!("c.catchup.{run}"),
            "epoch.perf",
            CommandType::RequestCatchUp,
            CommandArguments {
                after_sequence: Some(opening),
                ..CommandArguments::default()
            },
        )?;
        let started = Instant::now();
        let _outcome = service.handle(&asked).map_err(fail)?;
        samples.push(started.elapsed());
    }
    Ok(Distribution::new(samples).json("catch_up"))
}

/// Handshake to first coherent snapshot, over the real framing.
///
/// What a console waits through after losing a backend: hello out, hello back,
/// snapshot decoded. Measuring only the bind would report a reconnect that is
/// fast at the part nobody waits on.
fn reconnect() -> Result<serde_json::Value, TaskError> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| TaskError::Io("building the measurement runtime", error))?;
    runtime.block_on(async {
        let mut service = service()?;
        service.advance_to(eew_backend::DURATION_NS).map_err(fail)?;
        let mut samples = Vec::with_capacity(RUNS);
        for _ in 0..RUNS {
            let (server, mut client) = tokio::io::duplex(1 << 22);
            let hello = client_hello(
                "client.perf",
                producer()?.build,
                ProtocolTimestamp::parse("2026-08-20T00:00:00Z").map_err(fail)?,
                u64::from(DEFAULT_MAX_FRAME_BYTES),
            )
            .map_err(fail)?;
            let started = Instant::now();
            eew_backend::write_frame(
                &mut client,
                &LogicalMessage::ClientHello(Box::new(hello)),
                DEFAULT_MAX_FRAME_BYTES,
            )
            .await
            .map_err(fail)?;
            let session = ClientSession::handshake(server, &mut service)
                .await
                .map_err(fail)?;
            let _hello: LogicalMessage =
                eew_backend::read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES)
                    .await
                    .map_err(fail)?;
            let _snapshot: LogicalMessage =
                eew_backend::read_frame(&mut client, DEFAULT_MAX_FRAME_BYTES)
                    .await
                    .map_err(fail)?;
            samples.push(started.elapsed());
            drop(session);
        }
        Ok(Distribution::new(samples).json("reconnect_to_first_snapshot"))
    })
}

/// What a burst of superseded viewport requests leaves behind.
///
/// A user dragging a window edge or scrubbing produces one request per frame.
/// The question section 11 asks is whether those accumulate. They must revise
/// one product rather than pile up, or a resize becomes a leak that a client
/// then has to draw.
fn superseded_requests() -> Result<serde_json::Value, TaskError> {
    let scratch = std::env::temp_dir().join("eew-perf-supersede");
    drop(std::fs::remove_dir_all(&scratch));
    let written = eew_backend::demo_session::write(&scratch).map_err(fail)?;

    let mut service = service()?;
    let opened = service
        .handle(&command(
            "c.open",
            "epoch.perf",
            CommandType::OpenVerifiedReplay,
            CommandArguments {
                descriptor_path: Some(written.descriptor.display().to_string()),
                ..CommandArguments::default()
            },
        )?)
        .map_err(fail)?;
    let epoch = opened
        .snapshot
        .as_ref()
        .ok_or_else(|| fail("opening a session must hand back a snapshot"))?
        .stream_epoch
        .as_str()
        .to_owned();

    let bursts = 300_usize;
    for run in 0..bursts {
        // A different width each time, as a drag would produce.
        let points = 512 + u32::try_from(run % 512).unwrap_or(0);
        let request = WaveformViewportRequest {
            request_id: identity(&format!("viewport.drag.{run}"))?,
            canonical_source: "FDSN:XF_DEMO_00_H_H_Z".to_owned(),
            representation: WaveformRepresentation::RawCounts,
            start_utc: ProtocolTimestamp::parse("2017-01-10T00:00:00Z").map_err(fail)?,
            end_utc: ProtocolTimestamp::parse("2017-01-10T00:00:20Z").map_err(fail)?,
            maximum_points: points,
            display_filter: None,
        };
        let _outcome = service
            .handle(&command(
                &format!("c.drag.{run}"),
                &epoch,
                CommandType::RequestWaveformViewport,
                CommandArguments {
                    viewport: Some(request),
                    ..CommandArguments::default()
                },
            )?)
            .map_err(fail)?;
    }
    let viewports = service
        .store()
        .products()
        .into_iter()
        .filter(|product| product.product_kind == eew_protocol::ProductKind::WaveformViewport)
        .count();
    drop(std::fs::remove_dir_all(&scratch));
    Ok(serde_json::json!({
        "requests_issued": bursts,
        "viewport_products_retained": viewports,
        "revises_rather_than_accumulates": viewports == 1,
    }))
}

/// That a paused backend does no work.
///
/// Planning document 14 budgets "paused repaint: on input only, no idle burn".
/// The backend half of that is checkable exactly rather than by sampling CPU:
/// a paused service that is asked to advance to where it already is produces
/// nothing at all.
fn paused_cost() -> Result<serde_json::Value, TaskError> {
    let mut service = service()?;
    service.advance_to(1_000_000_000).map_err(fail)?;
    let sequence_before = service.sequence();
    let mut deltas = 0_usize;
    for _ in 0..RUNS {
        if service.advance_to(1_000_000_000).map_err(fail)?.is_some() {
            deltas += 1;
        }
    }
    Ok(serde_json::json!({
        "advance_calls_at_current_position": RUNS,
        "deltas_produced": deltas,
        "sequence_unchanged": service.sequence() == sequence_before,
    }))
}

/// Exactly what an open historical session retains.
///
/// Counted rather than sampled: the resident set of a process includes the
/// allocator's own slack and whatever else the process is doing, and this
/// question is about what a session costs.
fn session_retained_bytes() -> Result<serde_json::Value, TaskError> {
    let scratch = std::env::temp_dir().join("eew-perf-retained");
    drop(std::fs::remove_dir_all(&scratch));
    let written = eew_backend::demo_session::write(&scratch).map_err(fail)?;
    let mut verified =
        eew_backend::historical::verify_file_path(&written.descriptor).map_err(fail)?;
    let channels = verified.descriptor().channels.clone();
    let archive = eew_backend::read_session(&mut verified).map_err(fail)?;

    let mut samples = 0_usize;
    for source in &channels {
        for run in archive.runs_for(source) {
            samples += run.values.len();
        }
    }
    drop(std::fs::remove_dir_all(&scratch));
    Ok(serde_json::json!({
        "channels": channels.len(),
        "records_admitted": archive.records_read(),
        "samples_retained": samples,
        // Four bytes per admitted sample, which is what the run vectors hold.
        // The verified file bytes are consumed on read and are not retained.
        "sample_bytes_retained": samples * 4,
    }))
}

/// The bounds section 11 requires, read from the code that enforces them.
///
/// Reported rather than asserted here: the assertions live in the suites that
/// own each bound. What this does is put them in one place, so "no unbounded
/// queue, journal, waveform response, cache, map layer, or notification
/// backlog" is a list a reader can check rather than a sentence to trust.
fn boundedness() -> Result<serde_json::Value, TaskError> {
    Ok(serde_json::json!({
        "journal_entries": LIMITS.journal_capacity,
        "snapshot_products": LIMITS.maximum_snapshot_products,
        "delta_changes": LIMITS.maximum_delta_changes,
        "waveform_viewport_samples": LIMITS.maximum_waveform_viewport_samples,
        "monitored_sites": LIMITS.maximum_monitored_sites,
        "waveform_viewport_points": eew_backend::MAX_VIEWPORT_POINTS,
        "message_bytes": LIMITS.maximum_message_bytes,
        "archive_records_per_object": eew_backend::MAX_RECORDS_PER_OBJECT,
        "session_referenced_files": eew_backend::historical::MAX_REFERENCED_FILES,
        "session_referenced_bytes": eew_backend::historical::MAX_TOTAL_REFERENCED_BYTES,
        "session_channels": eew_backend::historical::MAX_SESSION_CHANNELS,
        "identifier_bytes": eew_protocol::MAX_IDENTIFIER_BYTES,
        // The console's own bounds, named here so the list is complete even
        // though they are enforced in that crate.
        "console_request_queue": 64,
        "console_incoming_frames": 8,
        "notification_acknowledgements": "bounded by the presented set",
    }))
}
