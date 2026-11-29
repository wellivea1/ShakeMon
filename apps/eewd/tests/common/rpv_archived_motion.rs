//! Original archive motion through the production daemon pipe.

use super::{
    COMMAND_SCHEMA, Command, CommandArguments, CommandStatus, CommandType, DEFAULT_MAX_FRAME_BYTES,
    Daemon, Error, LogicalMessage, OpaqueId, PROTOCOL_VERSION, ProtocolTimestamp, Snapshot, Stdio,
    Stream, SystemTime, UNIX_EPOCH, connect, read_frame, snapshot, write_frame,
};
use eew_products::ground_motion_v2::{MotionPeaks, StationMotionObservation};
use eew_protocol::{ProductKind, Revision};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{path::Path, time::Duration};

const REFERENCE: &str = "ede0790d583b367ce60875b8dc2e6bf09e936897eaa2db8e57c2423329b6bb43";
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
) -> Result<(), Box<dyn Error>> {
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
    write_frame(
        stream,
        &LogicalMessage::Command(Box::new(command)),
        DEFAULT_MAX_FRAME_BYTES,
    )
    .await?;
    loop {
        match read_frame(stream, DEFAULT_MAX_FRAME_BYTES).await? {
            LogicalMessage::CommandResult(result)
                if result.command_id == id && result.status != CommandStatus::Accepted =>
            {
                assert_eq!(result.status, CommandStatus::Completed, "{result:?}");
                return Ok(());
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
    send(&mut stream, &initial, client, id, command_type, arguments).await?;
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

#[allow(
    clippy::print_stdout,
    reason = "the ignored archive control emits the matched replay position"
)]
async fn verify_motion(
    endpoint: &str,
    reference: &Value,
    fingerprint: &str,
) -> Result<(), Box<dyn Error>> {
    for seconds in [180_u64, 215, 235] {
        let cut = command_and_snapshot(
            endpoint,
            &format!("seek-{seconds}"),
            CommandType::Seek,
            CommandArguments {
                seek_position_ns: Some(seconds * 1_000_000_000),
                ..Default::default()
            },
        )
        .await?;
        assert_eq!(cut.clock.replay_position_ns, Some(seconds * 1_000_000_000));
        let Some(envelope) = cut.products.iter().find(|product| {
            product.product_kind == ProductKind::StationGroundMotion
                && product.lifecycle.is_current()
                && product.payload["pgv"]["peaks"].is_object()
                && product.payload["pga"]["peaks"].is_object()
        }) else {
            continue;
        };
        let value: StationMotionObservation = serde_json::from_value(envelope.payload.clone())?;
        value.validate()?;
        assert_eq!(value.station_id, "CI.RPV.");
        assert_eq!(value.input_unit.as_deref(), Some("M/S"));
        assert_eq!(value.pipeline_configuration_sha256, fingerprint);
        assert_eq!(value.evidence_class, "historical_scientific_replay");
        assert_eq!(value.source_clock_accuracy, "unknown");
        assert!(value.experimental && !value.warning_capability);
        assert_eq!(value.inputs.len(), 3);
        for input in &value.inputs {
            let binding = format!("{}:{}", input.canonical_source, input.metadata_epoch_sha256);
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
                lineage.id.as_str() == binding
                    && lineage
                        .sha256
                        .as_ref()
                        .is_some_and(|hash| hash.as_str() == input.metadata_snapshot_sha256)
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
        let start = value
            .pgv
            .valid_grid_start_utc
            .ok_or("original motion sample grid")?;
        if value.pgv.valid_sample_count != 50
            || value.pga.valid_sample_count != 50
            || value.pga.valid_grid_start_utc != Some(start)
        {
            continue;
        }
        let start = start.unix_nanos();
        let expected = &reference["motion_windows"][start.to_string()];
        assert!(expected.is_object(), "missing fixed reference at {start}");
        compare_peaks(
            &expected["pgv"],
            value.pgv.peaks.as_ref().ok_or("PGV peaks")?,
        )?;
        compare_peaks(
            &expected["pga"],
            value.pga.peaks.as_ref().ok_or("PGA peaks")?,
        )?;
        println!("RPV pipe: seek {seconds}s, 50 samples at original UTC {start}, warning=false");
        return Ok(());
    }
    Err("no active full-window RPV motion at the retained seek points".into())
}

#[tokio::test]
#[ignore = "requires the pinned private RPV historical descriptors and independent numerical reference"]
async fn archived_rpv_phase_slope_uses_verified_descriptor_and_original_motion()
-> Result<(), Box<dyn Error>> {
    let evidence = std::env::var_os("EEW_RPV_ARCHIVE_EVIDENCE").ok_or("RPV evidence directory")?;
    let evidence = Path::new(&evidence);
    let reference = pinned_json(&evidence.join("motion-reference.json"), REFERENCE)?;
    let temp = tempfile::tempdir()?;
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    #[cfg(windows)]
    let endpoint = format!(r"\\.\pipe\eew-rpv-{}-{nonce}", std::process::id());
    #[cfg(not(windows))]
    let endpoint = temp
        .path()
        .join(format!("rpv-{nonce}.sock"))
        .to_string_lossy()
        .into_owned();
    let mut process = std::process::Command::new(env!("CARGO_BIN_EXE_eewd"));
    process
        .args(["--serve", "--endpoint", &endpoint])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(temp.path().join("daemon.stderr"))?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        process.creation_flags(0x0800_0000);
    }
    let _daemon = Daemon(process.spawn()?);
    tokio::time::timeout(Duration::from_secs(180), async {
        let selected = open_modes(&endpoint, evidence, &reference).await?;
        verify_motion(&endpoint, &reference, &selected).await
    })
    .await?
}
