//! Original archive motion through the production daemon pipe.

use super::{
    COMMAND_SCHEMA, Command, CommandArguments, CommandStatus, CommandType, DEFAULT_MAX_FRAME_BYTES,
    Daemon, Error, LogicalMessage, OpaqueId, PROTOCOL_VERSION, ProtocolTimestamp, Snapshot, Stdio,
    Stream, SystemTime, UNIX_EPOCH, connect, read_frame, snapshot, write_frame,
};
use eew_products::ground_motion_v2::{MotionPeaks, StationMotionObservation};
use eew_protocol::{Delta, LineageKind, ProductEnvelope, ProductKind, Revision, Sha256Hex};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{fs, path::Path, time::Duration};

const REFERENCE: &str = "ede0790d583b367ce60875b8dc2e6bf09e936897eaa2db8e57c2423329b6bb43";
const ORIGINAL_SEEK_NS: u64 = 180_000_000_000;
const ORIGINAL_START_UTC_NS: i64 = 1_795_887_074_000_400_000;
const EVENT_START_UTC_NS: i64 = 1_795_887_036_000_400_000;
// The latest complete source record needed for the event window ends here.
// Several adjacent sample windows share that modeled archive availability.
const EVENT_RELEASE_NS: u64 = 130_730_400_000;

const MODES: [(&str, &str, &str); 3] = [
    (
        "compensated",
        "compensated_anchor_v5_development",
        "64469d7497eaa5bbfdb4a54b06f7736f0a5350b49eef7b987214ed84734c29ae",
    ),
    (
        "nyquist",
        "nyquist_regularized_v6_development",
        "7860ab4ed778b95376a0478c6e6655055b04b5487b13dcfbb24a9a7f9ca27fd7",
    ),
    (
        "selected",
        "rpv_phase_slope_development",
        "e69df5aa39cc56b1d8a6131bd1696e475c331c51f4849a6e2a2028995d19a83e",
    ),
];

fn pinned_json(path: &Path, expected: &str) -> Result<Value, Box<dyn Error>> {
    let bytes = std::fs::read(path)?;
    assert_eq!(format!("{:x}", Sha256::digest(&bytes)), expected);
    Ok(serde_json::from_slice(&bytes)?)
}

async fn send(
    stream: &mut Stream,
    state: &Snapshot,
    client: OpaqueId,
    id: &str,
    command_type: CommandType,
    arguments: CommandArguments,
) -> Result<Option<Box<Delta>>, Box<dyn Error>> {
    let command = Command {
        schema_version: COMMAND_SCHEMA.to_owned(),
        protocol_version: PROTOCOL_VERSION.to_owned(),
        message_id: OpaqueId::new("message", id)?,
        command_id: OpaqueId::new("command", id)?,
        generated_utc: ProtocolTimestamp::parse("2026-11-28T18:00:00Z")?,
        client_instance_id: client,
        expected_service_instance_id: state.service_instance_id.clone(),
        expected_stream_epoch: state.stream_epoch.clone(),
        command_type,
        arguments,
    };
    let id = command.command_id.clone();
    let after_sequence = command.arguments.after_sequence;
    write_frame(
        stream,
        &LogicalMessage::Command(Box::new(command)),
        DEFAULT_MAX_FRAME_BYTES,
    )
    .await?;
    let mut caught_up = None;
    loop {
        match read_frame(stream, DEFAULT_MAX_FRAME_BYTES).await? {
            LogicalMessage::CommandResult(result)
                if result.command_id == id && result.status != CommandStatus::Accepted =>
            {
                assert_eq!(result.status, CommandStatus::Completed, "{result:?}");
                return Ok(caught_up);
            }
            LogicalMessage::Delta(delta)
                if command_type == CommandType::RequestCatchUp
                    && Some(delta.previous_sequence) == after_sequence =>
            {
                assert!(
                    caught_up.replace(delta).is_none(),
                    "duplicate catch-up delta"
                );
            }
            LogicalMessage::ProtocolError(error) => return Err(format!("{error:?}").into()),
            _ => {}
        }
    }
}

async fn command_and_snapshot(
    endpoint: &str,
    id: &str,
    command_type: CommandType,
    arguments: CommandArguments,
) -> Result<Snapshot, Box<dyn Error>> {
    let mut stream = connect(endpoint).await?;
    let (initial, client) = snapshot(&mut stream).await?;
    let _ = send(&mut stream, &initial, client, id, command_type, arguments).await?;
    drop(stream);
    let mut stream = connect(endpoint).await?;
    let (adopted, _) = snapshot(&mut stream).await?;
    if command_type == CommandType::OpenVerifiedReplay {
        assert_ne!(adopted.stream_epoch, initial.stream_epoch);
    }
    Ok(adopted)
}

fn compare_peaks(expected: &Value, actual: &MotionPeaks) -> Result<(), Box<dyn Error>> {
    for (field, received) in [
        ("z_up", actual.z_up),
        ("north", actual.north),
        ("east", actual.east),
        ("horizontal_vector", actual.horizontal_vector),
        ("three_component_vector", actual.three_component_vector),
    ] {
        let reference = expected[field]
            .as_f64()
            .ok_or("independent reference peak")?;
        let tolerance = 1e-9 + 2e-7 * reference.abs().max(received.abs());
        assert!(
            (received - reference).abs() <= tolerance,
            "{field}: received {received}, reference {reference}, tolerance {tolerance}"
        );
    }
    Ok(())
}

async fn open_modes(
    endpoint: &str,
    evidence: &Path,
    reference: &Value,
) -> Result<String, Box<dyn Error>> {
    let mut fingerprints = std::collections::BTreeSet::new();
    let mut selected = None;
    for (mode, selector, digest) in MODES {
        let path = evidence.join(format!("{mode}-session.json"));
        let descriptor = pinned_json(&path, digest)?;
        for file in descriptor["files"].as_array().ok_or("descriptor inputs")? {
            let source = file["canonical_source"]
                .as_str()
                .unwrap_or("station_metadata");
            assert_eq!(file["sha256"], reference["waveform_and_stationxml"][source]);
        }
        let opened = command_and_snapshot(
            endpoint,
            mode,
            CommandType::OpenVerifiedReplay,
            CommandArguments {
                descriptor_path: Some(path.display().to_string()),
                ..Default::default()
            },
        )
        .await?;
        let session = opened
            .products
            .iter()
            .find(|product| product.product_kind == ProductKind::HistoricalSession)
            .ok_or("verified archived session")?;
        assert_eq!(session.payload["session_id"], descriptor["session_id"]);
        assert_eq!(session.payload["channels"], descriptor["channels"]);
        assert_eq!(session.payload["records_read"], 43);
        assert_eq!(session.payload["records_refused"], 0);
        assert_eq!(session.payload["file_count"], 4);
        let run = &session.payload["scientific_run"];
        assert_eq!(run["station_processing"], selector);
        assert_eq!(run["scientific_path_available"], true);
        assert_eq!(run["records_normalized"], 43);
        assert_eq!(run["frames_consumed"], 240);
        assert_eq!(run["warning_capability"], false);
        let fingerprint = run["configuration_sha256"]
            .as_str()
            .ok_or("pipeline fingerprint")?;
        assert!(fingerprints.insert(fingerprint.to_owned()));
        let motion = &run["station_motion"];
        if mode == "selected" {
            assert!(run["frames_available"].as_u64().unwrap_or(0) > 0);
            assert!(motion["native_measurements"].as_u64().unwrap_or(0) > 0);
            assert!(motion["converted_measurements"].as_u64().unwrap_or(0) > 0);
            selected = Some(fingerprint.to_owned());
        } else {
            assert_eq!(run["frames_available"], 0, "{mode}");
            assert_eq!(motion["native_measurements"], 0, "{mode}");
            assert_eq!(motion["converted_measurements"], 0, "{mode}");
        }
    }
    selected.ok_or_else(|| "selected pipeline fingerprint".into())
}

fn compare_motion_window(
    envelope: &ProductEnvelope,
    cut: &Snapshot,
    reference: &Value,
    fingerprint: &str,
    start: i64,
) -> Result<(), Box<dyn Error>> {
    let value: StationMotionObservation = serde_json::from_value(envelope.payload.clone())?;
    value.validate()?;
    if !envelope.lifecycle.is_current() || value.pgv.peaks.is_none() || value.pga.peaks.is_none() {
        return Err(format!(
            "RPV motion at {start} withheld: {:?}, PGV {:?}, PGA {:?}",
            envelope.lifecycle, value.pgv.unavailable_reason, value.pga.unavailable_reason
        )
        .into());
    }
    assert_eq!(value.station_id, "CI.RPV.");
    assert_eq!(value.input_unit.as_deref(), Some("M/S"));
    assert_eq!(value.pipeline_configuration_sha256, fingerprint);
    assert_eq!(value.evidence_class, "historical_scientific_replay");
    assert_eq!(value.source_clock_accuracy, "unknown");
    assert!(value.experimental && !value.warning_capability);
    assert_eq!(value.inputs.len(), 3);
    for input in &value.inputs {
        let binding = format!("{}:{}", input.canonical_source, input.metadata_epoch_sha256);
        let snapshot_digest = Sha256Hex::parse(&input.metadata_snapshot_sha256)?;
        assert_eq!(
            reference["metadata_snapshot_sha256"],
            input.metadata_snapshot_sha256
        );
        assert_eq!(
            reference["metadata_epochs"][&input.canonical_source],
            input.metadata_epoch_sha256
        );
        assert_eq!(reference["response_sha256"], input.response_sha256);
        assert!(envelope.lineage.iter().any(|lineage| {
            lineage.id.as_str() == binding && lineage.sha256 == Some(snapshot_digest)
        }));
    }
    assert_eq!(value.available_at_utc, envelope.created_utc.utc());
    let expiry = envelope.expiry_utc.ok_or("station motion lease")?;
    let cursor = cut.clock.data_time_utc.ok_or("historical sample clock")?;
    assert!(envelope.created_utc <= cursor && cursor < expiry);
    assert_eq!(
        expiry.unix_nanos() - envelope.created_utc.unix_nanos(),
        30_000_000_000
    );
    assert!(envelope.revision > Revision::FIRST);
    assert_eq!(value.instrument_residual_delay_nanos, Some(19_770_000));
    assert_eq!(value.pgv.conversion_delay_nanos, 0);
    assert_eq!(value.pga.conversion_history_samples, 33);
    assert_eq!(value.pga.conversion_delay_nanos, 320_000_000);
    assert_eq!(value.sample_rate_hz, 50);
    assert_eq!(
        value.causality,
        eew_products::ground_motion::Causality::Causal
    );
    let end = start + 1_000_000_000;
    for metric in [&value.pgv, &value.pga] {
        assert_eq!(metric.valid_sample_count, 50);
        assert_eq!(
            metric.valid_grid_start_utc.map(|utc| utc.unix_nanos()),
            Some(start)
        );
        assert_eq!(
            metric
                .valid_grid_end_exclusive_utc
                .map(|utc| utc.unix_nanos()),
            Some(end),
        );
    }
    let expected = &reference["motion_windows"][start.to_string()];
    assert!(expected.is_object(), "missing fixed reference at {start}");
    compare_peaks(
        &expected["pgv"],
        value.pgv.peaks.as_ref().ok_or("PGV peaks")?,
    )?;
    compare_peaks(
        &expected["pga"],
        value.pga.peaks.as_ref().ok_or("PGA peaks")?,
    )
}

fn original_window_start(envelope: &ProductEnvelope) -> Option<i64> {
    envelope.payload["waveform_health"]["component_window"]["record_start_utc"].as_i64()
}

fn is_event_motion(envelope: &ProductEnvelope) -> bool {
    envelope.product_kind == ProductKind::StationGroundMotion
        && (envelope.payload["pgv"]["valid_grid_start_utc"].as_i64() == Some(EVENT_START_UTC_NS)
            || original_window_start(envelope) == Some(EVENT_START_UTC_NS))
}

#[allow(
    clippy::print_stdout,
    reason = "the ignored archive control emits the matched replay position"
)]
async fn verify_motion(
    endpoint: &str,
    reference: &Value,
    fingerprint: &str,
) -> Result<(), Box<dyn Error>> {
    let cut = command_and_snapshot(
        endpoint,
        "seek-180",
        CommandType::Seek,
        CommandArguments {
            seek_position_ns: Some(ORIGINAL_SEEK_NS),
            ..Default::default()
        },
    )
    .await?;
    assert_eq!(cut.clock.replay_position_ns, Some(ORIGINAL_SEEK_NS));
    let envelope = cut
        .products
        .iter()
        .find(|product| {
            product.product_kind == ProductKind::StationGroundMotion
                && product.lifecycle.is_current()
                && product.payload["pgv"]["peaks"].is_object()
                && product.payload["pga"]["peaks"].is_object()
        })
        .ok_or("no current numeric RPV motion at the original 180 s seek")?;
    compare_motion_window(
        envelope,
        &cut,
        reference,
        fingerprint,
        ORIGINAL_START_UTC_NS,
    )?;
    println!(
        "RPV pipe: seek 180s, 50 samples at original UTC {ORIGINAL_START_UTC_NS}, warning=false"
    );
    Ok(())
}

#[allow(
    clippy::print_stdout,
    reason = "the ignored archive control reports the retained event revision and release"
)]
async fn verify_event_motion(
    endpoint: &str,
    reference: &Value,
    fingerprint: &str,
) -> Result<(), Box<dyn Error>> {
    // A snapshot keeps only the latest station revision. Recover the committed
    // window from bounded same-epoch catch-up, even when a sibling supersedes it.
    let before = command_and_snapshot(
        endpoint,
        "seek-before-event-motion-release",
        CommandType::Seek,
        CommandArguments {
            seek_position_ns: Some(EVENT_RELEASE_NS - 1),
            ..Default::default()
        },
    )
    .await?;
    assert_eq!(before.clock.replay_position_ns, Some(EVENT_RELEASE_NS - 1));
    assert!(
        !before.products.iter().any(is_event_motion),
        "event station motion was present before complete-record availability"
    );

    let after = command_and_snapshot(
        endpoint,
        "seek-event-motion-release",
        CommandType::Seek,
        CommandArguments {
            seek_position_ns: Some(EVENT_RELEASE_NS),
            ..Default::default()
        },
    )
    .await?;
    assert_eq!(after.clock.replay_position_ns, Some(EVENT_RELEASE_NS));
    assert_eq!(before.stream_epoch, after.stream_epoch);
    let mut stream = connect(endpoint).await?;
    let (current, client) = snapshot(&mut stream).await?;
    assert_eq!(current.stream_epoch, after.stream_epoch);
    assert_eq!(current.sequence, after.sequence);
    let delta = send(
        &mut stream,
        &current,
        client,
        "catch-up-event-motion-release",
        CommandType::RequestCatchUp,
        CommandArguments {
            after_sequence: Some(before.sequence),
            ..Default::default()
        },
    )
    .await?
    .ok_or("no retained motion changes at the modeled event availability")?;
    assert_eq!(delta.service_instance_id, after.service_instance_id);
    assert_eq!(delta.stream_epoch, after.stream_epoch);
    assert_eq!(delta.previous_sequence, before.sequence);
    assert_eq!(delta.sequence, after.sequence);
    assert_eq!(delta.clock.replay_position_ns, Some(EVENT_RELEASE_NS));
    assert!(!delta.coalesced);

    let station_changes = delta
        .changes
        .iter()
        .map(|change| &change.product)
        .filter(|product| product.product_kind == ProductKind::StationGroundMotion);
    let mut event_changes = station_changes
        .clone()
        .filter(|product| is_event_motion(product));
    let envelope = event_changes.next().ok_or_else(|| {
        let observed: Vec<_> = station_changes.map(original_window_start).collect();
        format!(
            "event window {EVENT_START_UTC_NS} absent from retained station windows {observed:?}"
        )
    })?;
    assert!(
        event_changes.next().is_none(),
        "duplicate event-window revision"
    );
    assert_eq!(Some(envelope.created_utc), after.clock.data_time_utc);
    compare_motion_window(envelope, &after, reference, fingerprint, EVENT_START_UTC_NS)?;
    println!(
        concat!(
            "RPV pipe: event window {} at replay release {} ns, ",
            "revision {:?}, 50 samples, warning=false"
        ),
        EVENT_START_UTC_NS, EVENT_RELEASE_NS, envelope.revision
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires the pinned private RPV historical descriptors and independent numerical reference"]
async fn archived_rpv_phase_slope_uses_verified_descriptor_and_original_motion()
-> Result<(), Box<dyn Error>> {
    let evidence = std::env::var_os("EEW_RPV_ARCHIVE_EVIDENCE").ok_or("RPV evidence directory")?;
    let evidence = Path::new(&evidence);
    let reference = pinned_json(&evidence.join("motion-reference.json"), REFERENCE)?;
    let temp = tempfile::tempdir()?;
    let (_daemon, endpoint) = archive_daemon(temp.path(), "rpv")?;
    tokio::time::timeout(Duration::from_secs(180), async {
        let selected = open_modes(&endpoint, evidence, &reference).await?;
        verify_motion(&endpoint, &reference, &selected).await?;
        verify_event_motion(&endpoint, &reference, &selected).await
    })
    .await?
}

fn archive_daemon(temp: &Path, label: &str) -> Result<(Daemon, String), Box<dyn Error>> {
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    #[cfg(windows)]
    let endpoint = format!(r"\\.\pipe\eew-{label}-{}-{nonce}", std::process::id());
    #[cfg(not(windows))]
    let endpoint = temp
        .join(format!("{label}-{nonce}.sock"))
        .to_string_lossy()
        .into_owned();
    let mut process = std::process::Command::new(env!("CARGO_BIN_EXE_eewd"));
    process
        .args(["--serve", "--endpoint", &endpoint])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(fs::File::create(temp.join("daemon.stderr"))?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        process.creation_flags(0x0800_0000);
    }
    Ok((Daemon(process.spawn()?), endpoint))
}

fn private_fixture_json(path_var: &str, sha_var: &str) -> Result<Value, Box<dyn Error>> {
    let path = std::env::var_os(path_var).ok_or_else(|| format!("{path_var} is required"))?;
    let sha256 = Sha256Hex::parse(&std::env::var(sha_var)?)?;
    pinned_json(Path::new(&path), &sha256.to_hex())
}

#[tokio::test]
#[ignore = "requires the pinned private PDR records, registered coefficients and independent point reference"]
#[allow(
    clippy::print_stdout,
    reason = "the ignored archive control records the matched release and peaks"
)]
async fn archived_pdr_fixed_response_matches_original_triplet_motion() -> Result<(), Box<dyn Error>>
{
    let descriptor = private_fixture_json(
        "EEW_PDR_ARCHIVE_DESCRIPTOR",
        "EEW_PDR_ARCHIVE_DESCRIPTOR_SHA256",
    )?;
    let oracle = private_fixture_json("EEW_PDR_ARCHIVE_ORACLE", "EEW_PDR_ARCHIVE_ORACLE_SHA256")?;
    let reference = private_fixture_json(
        "EEW_PDR_ARCHIVE_REFERENCE",
        "EEW_PDR_ARCHIVE_REFERENCE_SHA256",
    )?;
    let window_start = reference["window"]["motion_start_utc_ns"]
        .as_i64()
        .ok_or("reference motion window start")?;
    let window_end = reference["window"]["motion_end_exclusive_utc_ns"]
        .as_i64()
        .ok_or("reference motion window end")?;
    let release_ns: u64 = std::env::var("EEW_PDR_ARCHIVE_RELEASE_NS")?.parse()?;
    let before_release = release_ns
        .checked_sub(1)
        .ok_or("positive modeled release")?;
    let temp = tempfile::tempdir()?;
    let (_daemon, endpoint) = archive_daemon(temp.path(), "pdr")?;
    tokio::time::timeout(Duration::from_secs(180), async {
        let mut schedule = None;
        let mut fixed_config = None;
        for mode in [
            "compensated_anchor_v5_development",
            "nyquist_regularized_v6_development",
            "pdr_fixed_development",
        ] {
            let mut input = descriptor.clone();
            input["station_processing"] = mode.into();
            input["station_motion_development"] = serde_json::json!({});
            let fixed = mode == "pdr_fixed_development";
            let files = input["files"].as_array_mut().ok_or("descriptor files")?;
            if fixed {
                for (role, kind) in [("sos", "pdr_response_sos"), ("taps", "pdr_response_fir")] {
                    files.push(serde_json::json!({
                        "kind": kind,
                        "path": oracle[role]["path"],
                        "sha256": oracle[role]["sha256"],
                    }));
                }
            }
            let path = temp.path().join(format!("{mode}.json"));
            fs::write(&path, serde_json::to_vec(&input)?)?;
            let opened = command_and_snapshot(
                &endpoint,
                mode,
                CommandType::OpenVerifiedReplay,
                CommandArguments {
                    descriptor_path: Some(path.display().to_string()),
                    ..Default::default()
                },
            )
            .await?;
            let session = opened
                .products
                .iter()
                .find(|entry| entry.product_kind == ProductKind::HistoricalSession)
                .ok_or("verified archived PDR session")?;
            assert_eq!(session.payload["session_id"], descriptor["session_id"]);
            let run = &session.payload["scientific_run"];
            assert_eq!(run["station_processing"], mode);
            assert_eq!(run["records_normalized"], 46);
            assert_eq!(run["frames_consumed"], 240);
            assert_eq!(run["warning_capability"], false);
            let schedule_id = run["schedule_sha256"]
                .as_str()
                .ok_or("archive release schedule")?;
            assert_eq!(
                schedule
                    .get_or_insert_with(|| schedule_id.to_owned())
                    .as_str(),
                schedule_id
            );
            let motion = &run["station_motion"];
            if fixed {
                assert_eq!(run["candidates"], 0);
                assert_eq!(run["picks"], 0);
                assert!(
                    motion["native_measurements"].as_u64().unwrap_or_default() > 0,
                    "{motion}"
                );
                assert!(
                    motion["converted_measurements"]
                        .as_u64()
                        .unwrap_or_default()
                        > 0
                );
                fixed_config = run["configuration_sha256"].as_str().map(str::to_owned);
            } else {
                assert_eq!(run["frames_available"], 0, "{mode}");
                assert_eq!(motion["native_measurements"], 0, "{mode}");
                assert_eq!(motion["converted_measurements"], 0, "{mode}");
            }
        }

        let seek = |id, position| {
            command_and_snapshot(
                &endpoint,
                id,
                CommandType::Seek,
                CommandArguments {
                    seek_position_ns: Some(position),
                    ..Default::default()
                },
            )
        };
        let before = seek("pdr-before-record", before_release).await?;
        let event = |envelope: &ProductEnvelope| {
            envelope.product_kind == ProductKind::StationGroundMotion
                && original_window_start(envelope) == Some(window_start)
        };
        assert!(!before.products.iter().any(event));
        let after = seek("pdr-at-record", release_ns).await?;
        assert_eq!(before.clock.replay_position_ns, Some(before_release));
        assert_eq!(after.clock.replay_position_ns, Some(release_ns));
        assert_eq!(before.stream_epoch, after.stream_epoch);
        let mut stream = connect(&endpoint).await?;
        let (current, client) = snapshot(&mut stream).await?;
        let delta = send(
            &mut stream,
            &current,
            client,
            "pdr-release-catch-up",
            CommandType::RequestCatchUp,
            CommandArguments {
                after_sequence: Some(before.sequence),
                ..Default::default()
            },
        )
        .await?
        .ok_or("PDR release delta")?;
        assert_eq!(delta.service_instance_id, after.service_instance_id);
        assert_eq!(delta.stream_epoch, after.stream_epoch);
        assert_eq!(delta.previous_sequence, before.sequence);
        assert_eq!(delta.sequence, after.sequence);
        assert_eq!(delta.clock.replay_position_ns, Some(release_ns));
        let envelope = delta
            .changes
            .iter()
            .map(|entry| &entry.product)
            .find(|entry| event(entry))
            .ok_or("missing original PDR event window at complete-record release")?;
        assert_eq!(Some(envelope.created_utc), after.clock.data_time_utc);
        let value: StationMotionObservation = serde_json::from_value(envelope.payload.clone())?;
        value.validate()?;
        assert_eq!(value.station_id, "CI.PDR.");
        assert_eq!(
            value.pipeline_configuration_sha256,
            fixed_config.ok_or("fixed processing identity")?
        );
        assert_eq!(value.evidence_class, "historical_scientific_replay");
        assert_eq!(value.source_clock_accuracy, "unknown");
        assert_eq!(value.input_unit.as_deref(), Some("M/S"));
        assert!(value.experimental && !value.warning_capability);
        assert_eq!(value.available_at_utc, envelope.created_utc.utc());
        assert_eq!(
            envelope.expiry_utc.ok_or("PDR motion lease")?.unix_nanos() - envelope.created_utc.unix_nanos(),
            30_000_000_000
        );
        assert_eq!(value.instrument_residual_delay_nanos, Some(23_130_000));
        assert_eq!(value.core_signal_group_delay_nanos, Some(320_000_000));
        assert_eq!(
            Some(value.pgv.conversion_delay_nanos),
            reference["separate_delays_ns"]["pgv_conversion"].as_u64()
        );
        assert_eq!(
            Some(value.pga.conversion_delay_nanos),
            reference["separate_delays_ns"]["pga_conversion"].as_u64()
        );
        for (role, leaf) in [("sos", "sos"), ("taps", "fir")] {
            let digest = Sha256Hex::parse(oracle[role]["sha256"].as_str().ok_or("coefficient digest")?)?;
            let artifact = format!("eew-core/pdr-fixed-development/1.{leaf}");
            assert!(envelope.lineage.iter().any(|reference| {
                reference.kind == LineageKind::Model
                    && reference.id.as_str() == artifact
                    && reference.sha256 == Some(digest)
            }));
        }
        assert_eq!(value.inputs.len(), 3);
        for input in &value.inputs {
            let lineage = &reference["channel_lineage"][&input.canonical_source];
            assert_eq!(
                reference["stationxml_sha256"],
                input.metadata_snapshot_sha256
            );
            assert_eq!(lineage["epoch_sha256"], input.metadata_epoch_sha256);
            assert_eq!(lineage["response_sha256"], input.response_sha256);
            let id = format!("{}:{}", input.canonical_source, input.metadata_epoch_sha256);
            let snapshot = Sha256Hex::parse(&input.metadata_snapshot_sha256)?;
            assert!(envelope.lineage.iter().any(|parent| {
                parent.kind == LineageKind::ProviderObject
                    && parent.id.as_str() == id
                    && parent.sha256 == Some(snapshot)
            }));
        }
        for (measure, key) in [(&value.pgv, "pgv_m_s"), (&value.pga, "pga_m_s2")] {
            assert_eq!(measure.valid_sample_count, 50);
            assert_eq!(
                measure.valid_grid_start_utc.map(|utc| utc.unix_nanos()),
                Some(window_start)
            );
            assert_eq!(
                measure
                    .valid_grid_end_exclusive_utc
                    .map(|utc| utc.unix_nanos()),
                Some(window_end)
            );
            compare_peaks(
                &reference["motion"]["continuous"][key],
                measure
                    .peaks
                    .as_ref()
                    .ok_or("eligible PDR station motion")?,
            )?;
        }
        println!(
            "PDR pipe: 46 matched records, window {window_start}, release {release_ns}, 50 samples, ten matched peaks, warning=false"
        );
        Ok(())
    })
    .await?
}

async fn joint_motion_at_release(
    endpoint: &str,
    label: &str,
    station: &str,
    window_start: i64,
    release_ns: u64,
) -> Result<(ProductEnvelope, Snapshot), Box<dyn Error>> {
    let seek = |id, position| {
        command_and_snapshot(
            endpoint,
            id,
            CommandType::Seek,
            CommandArguments {
                seek_position_ns: Some(position),
                ..Default::default()
            },
        )
    };
    let before_id = format!("{label}-before-release");
    let release_id = format!("{label}-at-release");
    let before_release = release_ns
        .checked_sub(1)
        .ok_or("positive modeled release")?;
    let before = seek(&before_id, before_release).await?;
    let event = |envelope: &ProductEnvelope| {
        envelope.product_kind == ProductKind::StationGroundMotion
            && envelope.payload["station_id"] == station
            && original_window_start(envelope) == Some(window_start)
    };
    assert_eq!(before.clock.replay_position_ns, Some(before_release));
    assert!(
        !before.products.iter().any(event),
        "{station} appeared early"
    );
    let after = seek(&release_id, release_ns).await?;
    assert_eq!(after.clock.replay_position_ns, Some(release_ns));
    assert_eq!(before.stream_epoch, after.stream_epoch);
    let mut stream = connect(endpoint).await?;
    let (current, client) = snapshot(&mut stream).await?;
    assert_eq!(current.stream_epoch, after.stream_epoch);
    assert_eq!(current.sequence, after.sequence);
    let delta = send(
        &mut stream,
        &current,
        client,
        &format!("{label}-release-catch-up"),
        CommandType::RequestCatchUp,
        CommandArguments {
            after_sequence: Some(before.sequence),
            ..Default::default()
        },
    )
    .await?
    .ok_or("joint release catch-up")?;
    assert_eq!(delta.service_instance_id, after.service_instance_id);
    assert_eq!(delta.stream_epoch, after.stream_epoch);
    assert_eq!(delta.previous_sequence, before.sequence);
    assert_eq!(delta.sequence, after.sequence);
    assert_eq!(delta.clock.replay_position_ns, Some(release_ns));
    assert!(!delta.coalesced);
    let mut windows = delta
        .changes
        .into_iter()
        .map(|entry| entry.product)
        .filter(event);
    let window = windows
        .next()
        .ok_or("original joint station window at release")?;
    assert!(windows.next().is_none(), "duplicate {station} event window");
    assert_eq!(Some(window.created_utc), after.clock.data_time_utc);
    assert_eq!(
        window
            .expiry_utc
            .ok_or("joint station motion lease")?
            .unix_nanos()
            - window.created_utc.unix_nanos(),
        30_000_000_000
    );
    Ok((window, after))
}

#[tokio::test]
#[ignore = "requires the pinned private LAF/PDR archives and separate original motion references"]
async fn archived_laf_pdr_joint_preserves_station_release_and_custody() -> Result<(), Box<dyn Error>>
{
    let laf_descriptor = private_fixture_json(
        "EEW_LAF_ARCHIVE_DESCRIPTOR",
        "EEW_LAF_ARCHIVE_DESCRIPTOR_SHA256",
    )?;
    let laf_cuts = private_fixture_json("EEW_LAF_ARCHIVE_CUTS", "EEW_LAF_ARCHIVE_CUTS_SHA256")?;
    let pdr_descriptor = private_fixture_json(
        "EEW_PDR_ARCHIVE_DESCRIPTOR",
        "EEW_PDR_ARCHIVE_DESCRIPTOR_SHA256",
    )?;
    let pdr_oracle =
        private_fixture_json("EEW_PDR_ARCHIVE_ORACLE", "EEW_PDR_ARCHIVE_ORACLE_SHA256")?;
    let pdr_reference = private_fixture_json(
        "EEW_PDR_ARCHIVE_REFERENCE",
        "EEW_PDR_ARCHIVE_REFERENCE_SHA256",
    )?;
    let pdr_release: u64 = std::env::var("EEW_PDR_ARCHIVE_RELEASE_NS")?.parse()?;
    let laf_retained_cut = laf_cuts["cuts"]
        .as_array()
        .and_then(|cuts| {
            cuts.iter()
                .find(|cut| cut["replay_position_ns"] == 130_000_000_000_u64)
        })
        .ok_or("retained LAF original event readback")?;
    let laf_retained_products: Vec<ProductEnvelope> =
        serde_json::from_value(laf_retained_cut["products"].clone())?;
    let laf_expected_envelope = laf_retained_products
        .iter()
        .find(|envelope| envelope.product_kind == ProductKind::StationGroundMotion)
        .ok_or("retained LAF original station motion")?;
    let laf_expected: StationMotionObservation =
        serde_json::from_value(laf_expected_envelope.payload.clone())?;
    let laf_window_start =
        original_window_start(laf_expected_envelope).ok_or("retained LAF window start")?;
    let laf_release = u64::try_from(
        laf_expected_envelope.created_utc.unix_nanos()
            - laf_expected.session_start_utc.unix_nanos(),
    )?;
    assert!(pdr_release < laf_release);
    let pdr_window_start = pdr_reference["window"]["motion_start_utc_ns"]
        .as_i64()
        .ok_or("independent PDR window start")?;

    let mut descriptor = laf_descriptor;
    assert_eq!(
        descriptor["start_unix_nanos"],
        pdr_descriptor["start_unix_nanos"]
    );
    assert_eq!(
        descriptor["end_exclusive_unix_nanos"],
        pdr_descriptor["end_exclusive_unix_nanos"]
    );
    descriptor["station_processing"] = "laf_pdr_joint_development".into();
    descriptor["station_motion_development"] = serde_json::json!({});
    for section in ["channels", "files"] {
        let incoming = pdr_descriptor[section]
            .as_array()
            .ok_or("PDR descriptor inputs")?;
        let target = descriptor[section]
            .as_array_mut()
            .ok_or("LAF descriptor inputs")?;
        for entry in incoming {
            if entry["kind"] == "station_metadata" {
                assert!(target.iter().any(|file| {
                    file["kind"] == "station_metadata" && file["sha256"] == entry["sha256"]
                }));
            } else {
                target.push(entry.clone());
            }
        }
    }
    let streams = pdr_descriptor["expected_stream_registry"]["streams"]
        .as_array()
        .ok_or("PDR stream registry")?;
    descriptor["expected_stream_registry"]["streams"]
        .as_array_mut()
        .ok_or("LAF stream registry")?
        .extend(streams.iter().cloned());
    let files = descriptor["files"]
        .as_array_mut()
        .ok_or("joint descriptor files")?;
    for (role, kind) in [("sos", "pdr_response_sos"), ("taps", "pdr_response_fir")] {
        files.push(serde_json::json!({
            "kind": kind,
            "path": pdr_oracle[role]["path"],
            "sha256": pdr_oracle[role]["sha256"],
        }));
    }

    let temp = tempfile::tempdir()?;
    let path = temp.path().join("joint.json");
    fs::write(&path, serde_json::to_vec(&descriptor)?)?;
    let (_daemon, endpoint) = archive_daemon(temp.path(), "laf-pdr")?;
    tokio::time::timeout(Duration::from_secs(180), async {
        let opened = command_and_snapshot(
            &endpoint,
            "open-laf-pdr",
            CommandType::OpenVerifiedReplay,
            CommandArguments {
                descriptor_path: Some(path.display().to_string()),
                ..Default::default()
            },
        )
        .await?;
        let session = opened
            .products
            .iter()
            .find(|entry| entry.product_kind == ProductKind::HistoricalSession)
            .ok_or("verified joint session")?;
        let run = &session.payload["scientific_run"];
        assert_eq!(run["station_processing"], "laf_pdr_joint_development");
        assert_eq!(run["scientific_path_available"], true);
        assert_eq!(run["records_normalized"], 92);
        assert_eq!(run["records_refused"], 0);
        assert_eq!(run["required_streams"], 6);
        assert_eq!(run["unregistered_records"], 0);
        assert_eq!(run["candidates"], 1);
        assert_eq!(run["picks"], 1);
        assert_eq!(run["warning_capability"], false);

        let (pdr, pdr_cut) =
            joint_motion_at_release(&endpoint, "pdr", "CI.PDR.", pdr_window_start, pdr_release)
                .await?;
        let (laf, laf_cut) =
            joint_motion_at_release(&endpoint, "laf", "CI.LAF.", laf_window_start, laf_release)
                .await?;
        assert_eq!(opened.stream_epoch, pdr_cut.stream_epoch);
        assert_eq!(opened.stream_epoch, laf_cut.stream_epoch);
        assert_ne!(pdr.product_id, laf.product_id);
        assert_eq!(
            laf_cut
                .products
                .iter()
                .find(|product| product.product_id == pdr.product_id),
            Some(&pdr),
            "the original PDR event window remains present at the common LAF release cut"
        );
        let pdr_value: StationMotionObservation = serde_json::from_value(pdr.payload.clone())?;
        let laf_value: StationMotionObservation = serde_json::from_value(laf.payload.clone())?;
        for value in [&pdr_value, &laf_value] {
            value.validate()?;
            assert_eq!(value.sample_rate_hz, 50);
            assert_eq!(value.source_clock_accuracy, "unknown");
            assert!(value.experimental && !value.warning_capability);
            assert_eq!(value.pgv.valid_sample_count, 50);
            assert_eq!(value.pga.valid_sample_count, 50);
        }
        assert_eq!(pdr_value.available_at_utc, pdr.created_utc.utc());
        assert_eq!(laf_value.available_at_utc, laf_expected.available_at_utc);
        assert_eq!(laf_value.inputs, laf_expected.inputs);
        assert_eq!(
            laf_value.pipeline_configuration_sha256,
            laf_expected.pipeline_configuration_sha256
        );
        assert_eq!(
            laf.producer.configuration_sha256,
            laf_expected_envelope.producer.configuration_sha256
        );
        assert_ne!(
            laf_value.pipeline_configuration_sha256,
            pdr_value.pipeline_configuration_sha256
        );
        assert_eq!(laf_value.pgv, laf_expected.pgv);
        assert_eq!(laf_value.pga, laf_expected.pga);

        assert_eq!(pdr_value.inputs.len(), 3);
        for input in &pdr_value.inputs {
            let reference = &pdr_reference["channel_lineage"][&input.canonical_source];
            assert_eq!(
                pdr_reference["stationxml_sha256"],
                input.metadata_snapshot_sha256
            );
            assert_eq!(reference["epoch_sha256"], input.metadata_epoch_sha256);
            assert_eq!(reference["response_sha256"], input.response_sha256);
        }
        for (role, leaf) in [("sos", "sos"), ("taps", "fir")] {
            let digest = Sha256Hex::parse(
                pdr_oracle[role]["sha256"]
                    .as_str()
                    .ok_or("PDR coefficients")?,
            )?;
            let model = format!("eew-core/pdr-fixed-development/1.{leaf}");
            assert!(pdr.lineage.iter().any(|parent| {
                parent.kind == LineageKind::Model
                    && parent.id.as_str() == model
                    && parent.sha256 == Some(digest)
            }));
            assert!(!laf.lineage.iter().any(|parent| parent.id.as_str() == model));
        }
        for (measure, key) in [(&pdr_value.pgv, "pgv_m_s"), (&pdr_value.pga, "pga_m_s2")] {
            assert_eq!(
                measure.valid_grid_start_utc.map(|utc| utc.unix_nanos()),
                Some(pdr_window_start)
            );
            assert_eq!(
                measure
                    .valid_grid_end_exclusive_utc
                    .map(|utc| utc.unix_nanos()),
                pdr_reference["window"]["motion_end_exclusive_utc_ns"].as_i64()
            );
            compare_peaks(
                &pdr_reference["motion"]["continuous"][key],
                measure.peaks.as_ref().ok_or("joint PDR peaks")?,
            )?;
        }
        let candidates: Vec<_> = laf_cut
            .products
            .iter()
            .filter(|entry| entry.product_kind == ProductKind::DetectionObservation)
            .collect();
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].payload["stream"]["station"], "LAF");
        let pick = laf_cut
            .products
            .iter()
            .find(|entry| entry.product_kind == ProductKind::PhasePick)
            .ok_or("joint LAF phase pick")?;
        let laf_pick_expected = laf_retained_products
            .iter()
            .find(|entry| entry.product_kind == ProductKind::PhasePick)
            .ok_or("retained LAF phase pick")?;
        assert_eq!(
            pick.payload["candidate_id"],
            candidates[0].payload["candidate_id"]
        );
        assert_eq!(
            pick.payload["onset_utc"],
            laf_pick_expected.payload["onset_utc"]
        );
        assert!(!laf_cut.products.iter().any(|entry| matches!(
            entry.product_kind,
            ProductKind::EventHypothesis
                | ProductKind::SourceRevision
                | ProductKind::GroundMotionGrid
                | ProductKind::ExperimentalDecision
        )));
        Ok(())
    })
    .await?
}
