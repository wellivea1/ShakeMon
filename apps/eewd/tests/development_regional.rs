//! Production daemon/connector coverage against authored loopback peers only.
//! Neither the old sample UTC nor the host receipt clock is latency evidence.

use std::{
    error::Error,
    fs,
    io::{self, Write as _},
    path::{Path, PathBuf},
    sync::Arc,
};

use eew_capture::{CaptureStorage, FilesystemCaptureStorage, verify_capture_directory};
use eew_core::{ConfigValidationContext, SystemClock, ValidatedConfig};
use eew_domain::{
    EndpointId, ProviderId, ServerReceiptTimestamp, TransportSessionId, UtcTimestamp,
};
use eew_ingest::StationXmlSnapshotProvenance;
use eew_protocol::{
    BuildIdentity, OpaqueId, ProducerIdentity, Sha256Hex,
    signed::{
        DevelopmentSigner,
        capture_grant::{Authorization, ProfilePin},
    },
};
use eewd::development_regional::DEVELOPMENT_REGIONAL_SCHEMA;
use miniseed_rs::{EncodingFormat, MseedRecord, NanoTime, Samples, encode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::watch,
};

#[path = "common/host_policy.rs"]
mod host_policy;

#[path = "common/receiver_decisions.rs"]
mod receiver_decisions;
#[path = "common/regional.rs"]
mod regional_fixture;
#[path = "common/regional_response_refusal.rs"]
mod response_refusal;
#[path = "common/regional_station_view.rs"]
mod station_view;
use regional_fixture::{CHANNELS, STATIONS, frame, metadata};

type PeerError = Box<dyn Error + Send + Sync>;

async fn line(stream: &mut TcpStream) -> Result<String, PeerError> {
    let mut bytes = Vec::new();
    loop {
        let byte = stream.read_u8().await?;
        if byte == b'\n' {
            break;
        }
        bytes.push(byte);
        if bytes.len() > 512 {
            return Err("command byte bound".into());
        }
    }
    Ok(String::from_utf8(bytes)?.trim_end_matches('\r').to_owned())
}

async fn negotiate(stream: &mut TcpStream) -> Result<Vec<String>, PeerError> {
    if line(stream).await? != "HELLO" {
        return Err("HELLO required".into());
    }
    stream
        .write_all(
            b"SeedLink v4.0 (Authored/1.0) :: SLPROTO:4.0\r\nAuthored daemon regional peer\r\n",
        )
        .await?;
    let mut commands = Vec::new();
    loop {
        let command = line(stream).await?;
        let end = command == "END";
        commands.push(command);
        if end {
            break;
        }
        stream.write_all(b"OK\r\n").await?;
    }
    Ok(commands)
}

fn profile(root: &Path, id: &str, station: &str, port: u16) -> Result<Value, Box<dyn Error>> {
    let directory = root
        .join("runs")
        .join(id)
        .to_string_lossy()
        .replace('\\', "/");
    let text = include_str!("../../../config/development_capture.example.toml")
        .replacen("enabled = false", "enabled = true", 1)
        .replace(
            "protocol = \"v3\"",
            "protocol = \"v4\"\nuser_agent = \"authored-regional-daemon/1\"",
        )
        .replace("host = \"provider.invalid\"", "host = \"127.0.0.1\"")
        .replace("port = 18000", &format!("port = {port}"))
        .replace("network = \"FR\"", "network = \"XF\"")
        .replace("station = \"ABJF\"", &format!("station = \"{station}\""))
        .replace(
            "id = \"development-example\"",
            &format!("id = \"authored-{id}\""),
        )
        .replace(
            "selectors = [\"00HHZ.D\"]",
            "selectors = [\"00_HHZ.D\", \"00_HHN.D\", \"00_HHE.D\"]",
        )
        .replace("max_records = 8", "max_records = 18")
        .replace("max_file_count = 16", "max_file_count = 64")
        .replace("max_duration_millis = 60000", "max_duration_millis = 5000")
        .replace("reconnect_initial_ms = 1000", "reconnect_initial_ms = 10")
        .replace("reconnect_maximum_ms = 2000", "reconnect_maximum_ms = 20")
        .replace(
            "kind = \"platform_data\"\nrelative = \"experimental-eew/development-run\"",
            &format!("kind = \"absolute\"\npath = \"{directory}\""),
        );
    let path = root.join(format!("{id}-{station}.toml"));
    fs::write(&path, &text)?;
    Ok(json!({"path":path,"sha256":format!("{:x}",Sha256::digest(text.as_bytes()))}))
}

fn producer() -> Result<ProducerIdentity, Box<dyn Error>> {
    Ok(ProducerIdentity {
        component: "regional-daemon-test".to_owned(),
        build: BuildIdentity {
            build_id: OpaqueId::new("build_id", "authored-daemon")?,
            commit_sha: "0".repeat(40),
            version: "test".to_owned(),
            target: "authored".to_owned(),
            dirty: true,
        },
        configuration_sha256: Sha256Hex::parse(&"0".repeat(64))?,
    })
}

fn descriptor(root: &Path, a_port: u16, b_port: u16) -> Result<std::path::PathBuf, Box<dyn Error>> {
    pooled_descriptor(
        root,
        a_port,
        b_port,
        &STATIONS,
        &metadata("2000", "Authored daemon regional test"),
    )
}

fn pooled_descriptor(
    root: &Path,
    a_port: u16,
    b_port: u16,
    stations: &[&str],
    xml: &str,
) -> Result<std::path::PathBuf, Box<dyn Error>> {
    fs::create_dir(root.join("runs"))?;
    let xml_path = root.join("metadata.xml");
    fs::write(&xml_path, xml)?;
    let retrieved_at =
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000)?);
    let provenance = StationXmlSnapshotProvenance::new(
        ProviderId::new("authored-metadata")?,
        EndpointId::new("authored-metadata-endpoint")?,
        TransportSessionId::new("authored-metadata-session")?,
        retrieved_at,
        "https://metadata.invalid/authored.xml",
    )?;
    let middle = stations.len() / 2;
    let connections = [("a",a_port,&stations[..middle]),("b",b_port,&stations[middle..])].into_iter().map(|(id,port,stations)| {
        Ok(json!({"id":id,"profiles":stations.iter().map(|s|profile(root,id,s,port)).collect::<Result<Vec<_>,Box<dyn Error>>>()?}))
    }).collect::<Result<Vec<_>,Box<dyn Error>>>()?;
    let config = json!({"schema_version":DEVELOPMENT_REGIONAL_SCHEMA,"format":"mini_seed3","connections":connections,"stations":stations.iter().enumerate().map(|(i,s)|json!({"network":"XF","station":s,"selected_connection":if i<middle {"a"}else{"b"}})).collect::<Vec<_>>(),"metadata":[{"path":xml_path,"sha256":format!("{:x}",Sha256::digest(xml.as_bytes())),"provider_id":"authored-metadata","endpoint_id":"authored-metadata-endpoint","session_id":"authored-metadata-session","retrieved_at":retrieved_at,"source_url":"https://metadata.invalid/authored.xml","parser_identity":provenance.parser_identity()}],"metadata_rights_reference":"authored test metadata; no external retrieval","station_queue_capacity":8});
    let path = root.join("regional.json");
    fs::write(&path, serde_json::to_vec_pretty(&config)?)?;
    Ok(path)
}

fn select_source_receiver_transition(
    root: &Path,
    descriptor: &Path,
    xml: &str,
    boundary: &str,
    authority: &str,
) -> Result<(), Box<dyn Error>> {
    let mut config: Value = serde_json::from_slice(&fs::read(descriptor)?)?;
    let epochs = [
        (
            "original",
            format!(r#"startDate="2016-01-01T00:00:00Z" endDate="{boundary}""#),
        ),
        ("successor", format!(r#"startDate="{boundary}""#)),
    ];
    let mut metadata_refs = Vec::new();
    for (name, epoch) in epochs {
        let xml = xml.replace(
            r#"locationCode="00" startDate="2016-01-01T00:00:00Z""#,
            &format!(r#"locationCode="00" {epoch}"#),
        );
        let original = root.join(format!("{name}.xml"));
        fs::write(&original, &xml)?;
        let mut entry = config["metadata"][0].clone();
        entry["path"] = json!(original);
        entry["sha256"] = json!(format!("{:x}", Sha256::digest(xml.as_bytes())));
        metadata_refs.push(entry);
    }
    config["metadata"] = json!(metadata_refs);
    let source_config = root.join("source.json");
    let bytes = serde_json::to_vec(&regional_fixture::source_config())?;
    fs::write(&source_config, &bytes)?;
    config["verified_source"] = json!({
        "path":source_config,"sha256":format!("{:x}",Sha256::digest(bytes)),
        "authority":authority,
    });
    fs::write(descriptor, serde_json::to_vec(&config)?)?;
    Ok(())
}

fn frames(stations: &[&str], seconds: u8) -> Result<Vec<Vec<u8>>, Box<dyn Error>> {
    let mut frames = Vec::new();
    for second in 0..seconds {
        for station in stations {
            for (channel_index, channel) in CHANNELS.iter().enumerate() {
                let sequence = u64::from(second) * 3 + channel_index as u64 + 1;
                frames.push(frame(station, channel, second, sequence, 0)?);
            }
        }
    }
    Ok(frames)
}

fn continued_descriptor(
    root: &Path,
    previous: &Path,
    previous_prefix: Option<&str>,
    prefix: &str,
) -> Result<std::path::PathBuf, Box<dyn Error>> {
    let mut config: Value = serde_json::from_slice(&fs::read(previous)?)?;
    for connection in config["connections"].as_array_mut().ok_or("connections")? {
        let id = connection["id"].as_str().ok_or("connection id")?.to_owned();
        let previous_run =
            previous_prefix.map_or_else(|| id.clone(), |prefix| format!("{prefix}-{id}"));
        let old_directory = root
            .join("runs")
            .join(previous_run)
            .to_string_lossy()
            .replace('\\', "/");
        let next_directory = root
            .join("runs")
            .join(format!("{prefix}-{id}"))
            .to_string_lossy()
            .replace('\\', "/");
        for (index, profile) in connection["profiles"]
            .as_array_mut()
            .ok_or("profiles")?
            .iter_mut()
            .enumerate()
        {
            let original = fs::read_to_string(profile["path"].as_str().ok_or("profile path")?)?;
            let continued = original.replace(&old_directory, &next_directory);
            assert_ne!(original, continued, "new run directory required");
            let path = root.join(format!("{prefix}-{id}-{index}.toml"));
            fs::write(&path, &continued)?;
            *profile =
                json!({"path":path,"sha256":format!("{:x}",Sha256::digest(continued.as_bytes()))});
        }
    }
    let path = root.join(format!("{prefix}.json"));
    fs::write(&path, serde_json::to_vec_pretty(&config)?)?;
    Ok(path)
}

async fn daemon_process_profile(
    descriptor: &Path,
    predecessor: Option<(&Path, &str)>,
    log: &Path,
    checkpoint: bool,
    segment_bytes: Option<usize>,
    station_motion: bool,
) -> Result<(), Box<dyn Error>> {
    let descriptor = descriptor.to_path_buf();
    let predecessor = predecessor.map(|(path, hash)| (path.to_path_buf(), hash.to_owned()));
    let stdout_path = log.with_extension("stdout.json");
    let stderr_path = log.with_extension("stderr.txt");
    let stdout = fs::File::create_new(&stdout_path)?;
    let stderr = fs::File::create_new(&stderr_path)?;
    let status = tokio::task::spawn_blocking(move || -> Result<_, std::io::Error> {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_eewd"));
        command
            .arg("--development-regional")
            .arg(descriptor)
            .arg("--regional-working-state")
            .stdout(stdout)
            .stderr(stderr);
        if station_motion {
            command.arg("--regional-station-motion");
        }
        if let Some((result, hash)) = predecessor {
            command
                .arg("--regional-predecessor")
                .arg(result)
                .arg("--regional-predecessor-sha256")
                .arg(hash);
        }
        if checkpoint {
            command.arg("--regional-checkpoint");
        }
        if let Some(segment_bytes) = segment_bytes {
            command
                .arg("--regional-journal-segment-bytes")
                .arg(segment_bytes.to_string());
        }
        let mut child = command.spawn()?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(status);
            }
            if std::time::Instant::now() >= deadline {
                child.kill()?;
                child.wait()?;
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "authored regional daemon process deadline",
                ));
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    })
    .await??;
    assert!(
        status.success(),
        "daemon {status}: {} {}",
        fs::read_to_string(stderr_path)?,
        fs::read_to_string(stdout_path)?
    );
    Ok(())
}

struct InterruptedDaemon(std::process::Child);

impl Drop for InterruptedDaemon {
    fn drop(&mut self) {
        let _termination = self.0.kill();
        let _completion = self.0.wait();
    }
}

fn checkpoint_daemon(
    descriptor: &Path,
    log: &Path,
    segment_bytes: Option<usize>,
) -> Result<InterruptedDaemon, Box<dyn Error>> {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_eewd"));
    command
        .args([
            "--regional-working-state",
            "--regional-checkpoint",
            "--development-regional",
        ])
        .arg(descriptor)
        .stdout(fs::File::create_new(log.with_extension("stdout.json"))?)
        .stderr(fs::File::create_new(log.with_extension("stderr.txt"))?);
    if let Some(segment_bytes) = segment_bytes {
        command
            .arg("--regional-journal-segment-bytes")
            .arg(segment_bytes.to_string());
    }
    Ok(InterruptedDaemon(command.spawn()?))
}

fn replace_profile_limits(path: &Path, from: &str, to: &str) -> Result<(), Box<dyn Error>> {
    let mut config: Value = serde_json::from_slice(&fs::read(path)?)?;
    for connection in config["connections"].as_array_mut().ok_or("connections")? {
        for profile in connection["profiles"].as_array_mut().ok_or("profiles")? {
            let path = profile["path"].as_str().ok_or("profile")?;
            let text = fs::read_to_string(path)?.replace(from, to);
            fs::write(path, &text)?;
            profile["sha256"] = json!(format!("{:x}", Sha256::digest(text.as_bytes())));
        }
    }
    fs::write(path, serde_json::to_vec_pretty(&config)?)?;
    Ok(())
}

async fn wait_checkpoint(path: &Path, frames: u64) -> Result<Vec<u8>, Box<dyn Error>> {
    wait_checkpoint_for(path, |snapshot| {
        snapshot["stations"].as_array().is_some_and(|stations| {
            stations.len() == 6
                && stations.iter().all(|station| {
                    station["runtime"]["processing"]["frames_consumed"]
                        .as_u64()
                        .is_some_and(|count| count >= frames)
                })
        })
    })
    .await
}

async fn wait_checkpoint_for(
    path: &Path,
    matches: impl Fn(&Value) -> bool,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(8);
    loop {
        if let Ok(bytes) = fs::read(path)
            && let Ok(snapshot) = serde_json::from_slice::<Value>(&bytes)
            && matches(&snapshot)
        {
            return Ok(bytes);
        }
        if tokio::time::Instant::now() >= deadline {
            return Err("confirmed checkpoint deadline".into());
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn killed_daemon_renews_the_confirmed_standby_before_warming() -> Result<(), Box<dyn Error>> {
    use std::time::Duration;

    let root = TempDir::new()?;
    let a = Arc::new(TcpListener::bind("127.0.0.1:0").await?);
    let b = Arc::new(TcpListener::bind("127.0.0.1:0").await?);
    let station = STATIONS[0];
    let healthy = STATIONS[3];
    let path = pooled_descriptor(
        root.path(),
        a.local_addr()?.port(),
        b.local_addr()?.port(),
        &[station, healthy],
        &metadata("2000", "Authored standby restart"),
    )?;
    let mut config: Value = serde_json::from_slice(&fs::read(&path)?)?;
    config["connections"][1]["profiles"]
        .as_array_mut()
        .ok_or("standby profiles")?
        .push(profile(root.path(), "b", station, b.local_addr()?.port())?);
    config["verified_standbys"] = json!([{"network":"XF","station":station,"connection":"b"}]);
    fs::write(&path, serde_json::to_vec(&config)?)?;
    replace_profile_limits(
        &path,
        "max_duration_millis = 5000",
        "max_duration_millis = 20000",
    )?;
    replace_profile_limits(
        &path,
        "reconnect_initial_ms = 10",
        "reconnect_initial_ms = 3000",
    )?;
    replace_profile_limits(
        &path,
        "reconnect_maximum_ms = 20",
        "reconnect_maximum_ms = 3000",
    )?;

    let run = root.path().join("runs/a");
    let journal = run.join("regional.jsonl");
    let mut daemon = checkpoint_daemon(&path, &root.path().join("standby-crash"), None)?;
    let ((mut a_peer, _), (mut b_peer, _)) = tokio::time::timeout(Duration::from_secs(7), async {
        tokio::try_join!(a.accept(), b.accept())
    })
    .await??;
    tokio::try_join!(negotiate(&mut a_peer), negotiate(&mut b_peer))
        .map_err(|error| error.to_string())?;
    for input in frames(&[station], 2)? {
        a_peer.write_all(&input).await?;
    }
    let mut progress = StationDeliveryProgress::default();
    progress
        .wait(&journal, 6)
        .await
        .map_err(|error| error.to_string())?;
    let primary_cut = wait_checkpoint_for(&run.join("checkpoint.json"), |snapshot| {
        snapshot["stations"].as_array().is_some_and(|rows| {
            rows.iter().any(|r| {
                r["station"] == station
                    && r["selected_connection"] == "a"
                    && r["runtime"]["processing"]["frames_consumed"]
                        .as_u64()
                        .is_some_and(|n| n > 0)
            })
        })
    })
    .await?;
    for (index, channel) in CHANNELS.iter().enumerate() {
        b_peer
            .write_all(&frame(station, channel, 1, u64::try_from(index)? + 1, 0)?)
            .await?;
    }
    progress
        .wait(&journal, 9)
        .await
        .map_err(|error| error.to_string())?;
    a_peer.shutdown().await?;
    let selected_cut = wait_checkpoint_for(&run.join("checkpoint.json"), |snapshot| {
        snapshot["stations"].as_array().is_some_and(|rows| {
            rows.iter().any(|r| {
                r["station"] == station
                    && r["selected_connection"] == "b"
                    && r["checkpoint_standby_selection"]["channels"]
                        .as_array()
                        .is_some_and(|pins| pins.len() == 3)
            })
        })
    })
    .await?;
    b_peer.write_all(&frame(station, "HHZ", 2, 4, 0)?).await?;
    progress
        .wait(&journal, 10)
        .await
        .map_err(|error| error.to_string())?;
    daemon.0.kill()?;
    daemon.0.wait()?;
    drop(a_peer);
    drop(b_peer);
    assert!(!run.join("result.json").exists());
    let earlier: Value = serde_json::from_slice(&primary_cut)?;
    assert!(
        earlier["stations"]
            .as_array()
            .ok_or("station snapshots")?
            .iter()
            .all(|row| row.get("checkpoint_standby_selection").is_none())
    );
    let context = ConfigValidationContext::new(None, root.path().join("unused-platform"));
    let earlier_path = run.join("unconfirmed-standby-checkpoint.json");
    fs::write(&earlier_path, &primary_cut)?;
    let earlier_descriptor = continued_descriptor(root.path(), &path, None, "earlier-standby")?;
    let earlier_journal = root.path().join("runs/earlier-standby-a/regional.jsonl");
    let observed = earlier_journal.clone();
    let (stop, shutdown) = watch::channel(false);
    let (first, second) = (a.clone(), b.clone());
    let peer = tokio::spawn(async move {
        let ((mut a_peer, _), (mut b_peer, _)) = tokio::try_join!(first.accept(), second.accept())?;
        tokio::try_join!(negotiate(&mut a_peer), negotiate(&mut b_peer))?;
        a_peer
            .write_all(&frame(station, "HHZ", 2, 1, 0).map_err(|e| e.to_string())?)
            .await?;
        a_peer
            .write_all(&frame(station, "HHZ", 4, 2, 0).map_err(|e| e.to_string())?)
            .await?;
        b_peer
            .write_all(&frame(healthy, "HHZ", 4, 1, 0).map_err(|e| e.to_string())?)
            .await?;
        StationDeliveryProgress::default()
            .wait(&observed, 2)
            .await?;
        stop.send_replace(true);
        Ok::<_, PeerError>(())
    });
    let earlier_result = eewd::development_regional::run_with_options(
        &earlier_descriptor,
        &context,
        producer()?,
        Arc::new(SystemClock::new()),
        shutdown,
        eewd::development_regional::RegionalRunOptions {
            working_retirement: true,
            checkpoint: true,
            predecessor: Some(eewd::development_regional::PredecessorInput {
                result: earlier_path,
                sha256: format!("{:x}", Sha256::digest(&primary_cut)),
            }),
            ..Default::default()
        },
    )
    .await?;
    peer.await?.map_err(|e| e.to_string())?;
    let earlier_rows = journal_rows(&earlier_journal, &earlier_result, None)?;
    assert!(earlier_rows.iter().any(|row| {
        row["record_type"] == "unknown_tail_withheld"
            && row["connection"] == "a"
            && row["unknown_tail"]["group"]["waveform_provider"] == "authored-b"
    }));
    let earlier_station = earlier_result["stations"]
        .as_array()
        .ok_or("earlier stations")?
        .iter()
        .find(|row| row["station"] == station)
        .ok_or("earlier station")?;
    assert_eq!(earlier_station["selected_connection"], "a");
    assert_eq!(earlier_station["counters"]["processed_records"], 1);

    let pinned = run.join("selected-standby-checkpoint.json");
    fs::write(&pinned, &selected_cut)?;
    let next = continued_descriptor(root.path(), &path, None, "continued-standby")?;
    let next_journal = root.path().join("runs/continued-standby-a/regional.jsonl");
    let observed = next_journal.clone();
    let (stop, shutdown) = watch::channel(false);
    let (first, second) = (a.clone(), b.clone());
    let peer = tokio::spawn(async move {
        let ((mut a_peer, _), (mut b_peer, _)) = tokio::try_join!(first.accept(), second.accept())?;
        tokio::try_join!(negotiate(&mut a_peer), negotiate(&mut b_peer))?;
        let mut progress = StationDeliveryProgress::default();
        b_peer
            .write_all(&frame(healthy, "HHZ", 3, 1, 0).map_err(|e| e.to_string())?)
            .await?;
        progress.wait(&observed, 1).await?;
        for (index, channel) in CHANNELS.iter().take(2).enumerate() {
            let sequence = u64::try_from(index)? + 2;
            b_peer
                .write_all(&frame(station, channel, 1, sequence, 0).map_err(|e| e.to_string())?)
                .await?;
        }
        b_peer
            .write_all(&frame(station, "HHZ", 3, 4, 0).map_err(|e| e.to_string())?)
            .await?;
        wait_for_standby_row(&observed, "standby_session_overlap", Some("withheld")).await?;
        b_peer
            .write_all(&frame(station, CHANNELS[2], 1, 5, 0).map_err(|e| e.to_string())?)
            .await?;
        wait_for_standby_row(&observed, "standby_session_overlap", Some("renewed")).await?;
        b_peer
            .write_all(&frame(station, "HHZ", 2, 6, 0).map_err(|e| e.to_string())?)
            .await?;
        b_peer
            .write_all(&frame(station, "HHZ", 4, 7, 0).map_err(|e| e.to_string())?)
            .await?;
        progress.wait(&observed, 2).await?;
        stop.send_replace(true);
        Ok::<_, PeerError>(())
    });
    let result = eewd::development_regional::run_with_options(
        &next,
        &context,
        producer()?,
        Arc::new(SystemClock::new()),
        shutdown,
        eewd::development_regional::RegionalRunOptions {
            working_retirement: true,
            checkpoint: true,
            predecessor: Some(eewd::development_regional::PredecessorInput {
                result: pinned,
                sha256: format!("{:x}", Sha256::digest(&selected_cut)),
            }),
            ..Default::default()
        },
    )
    .await?;
    peer.await?.map_err(|e| e.to_string())?;
    assert_eq!(result["status"], "stopped", "{result}");
    assert_eq!(result["predecessor"]["mode"], "cold_confirmed_checkpoint");
    assert!(
        result["predecessor"]["raw_records_outside_confirmed_prefix"]
            .as_u64()
            .is_some_and(|n| n >= 1)
    );
    let rows = journal_rows(&next_journal, &result, None)?;
    assert!(
        rows.iter()
            .any(|r| r["record_type"] == "standby_session_overlap"
                && r["normalization"]["transport_sequence"] == 4
                && r["proof"]["confirmed_channels"] == 2
                && r["proof"]["status"] == "withheld")
    );
    assert!(
        rows.iter()
            .any(|r| r["record_type"] == "unknown_tail_withheld"
                && r["capture"]["record_id"].as_str().is_some())
    );
    let restored = result["stations"]
        .as_array()
        .ok_or("station results")?
        .iter()
        .find(|row| row["station"] == station)
        .ok_or("restored station")?;
    assert_eq!(restored["selected_connection"], "b");
    assert_eq!(restored["counters"]["processed_records"], 1);
    assert_eq!(restored["counters"]["unknown_tail_withheld"], 1);
    assert_eq!(
        restored["runtime"]["working_state"]["restart_supported"],
        true
    );

    let mut missing_witness = result.clone();
    let affected = missing_witness["stations"]
        .as_array_mut()
        .ok_or("fault fixture station results")?
        .iter_mut()
        .find(|row| row["station"] == station)
        .ok_or("fault fixture selected station")?;
    assert!(
        affected["checkpoint_standby_selection"]["channels"]
            .as_array_mut()
            .ok_or("fault fixture channel pins")?
            .pop()
            .is_some()
    );
    let faulted_path = root
        .path()
        .join("runs/continued-standby-a/authored-incomplete-selection.json");
    let faulted_bytes = serde_json::to_vec(&missing_witness)?;
    fs::write(&faulted_path, &faulted_bytes)?;
    let successor = continued_descriptor(
        root.path(),
        &next,
        Some("continued-standby"),
        "incomplete-standby",
    )?;
    let journal = root.path().join("runs/incomplete-standby-a/regional.jsonl");
    let observed = journal.clone();
    let (stop, shutdown) = watch::channel(false);
    let peer = tokio::spawn(async move {
        let ((mut a_peer, _), (mut b_peer, _)) = tokio::try_join!(a.accept(), b.accept())?;
        tokio::try_join!(negotiate(&mut a_peer), negotiate(&mut b_peer))?;
        b_peer
            .write_all(&frame(station, "HHZ", 6, 1, 0).map_err(|e| e.to_string())?)
            .await?;
        b_peer
            .write_all(&frame(healthy, "HHZ", 6, 2, 0).map_err(|e| e.to_string())?)
            .await?;
        wait_for_standby_row(&observed, "standby_input_withheld", None).await?;
        StationDeliveryProgress::default()
            .wait(&observed, 1)
            .await?;
        stop.send_replace(true);
        Ok::<_, PeerError>(())
    });
    let isolated = eewd::development_regional::run_with_options(
        &successor,
        &context,
        producer()?,
        Arc::new(SystemClock::new()),
        shutdown,
        eewd::development_regional::RegionalRunOptions {
            working_retirement: true,
            checkpoint: true,
            predecessor: Some(eewd::development_regional::PredecessorInput {
                result: faulted_path,
                sha256: format!("{:x}", Sha256::digest(&faulted_bytes)),
            }),
            ..Default::default()
        },
    )
    .await?;
    peer.await?.map_err(|e| e.to_string())?;
    assert_eq!(isolated["status"], "stopped");
    let stations = isolated["stations"]
        .as_array()
        .ok_or("isolated station results")?;
    let affected = stations
        .iter()
        .find(|row| row["station"] == station)
        .ok_or("withheld station")?;
    let healthy = stations
        .iter()
        .find(|row| row["station"] == healthy)
        .ok_or("independent station")?;
    assert_eq!(
        affected["standby_recovery"],
        "confirmed_standby_witnesses_incomplete"
    );
    assert_eq!(affected["counters"]["processed_records"], 0);
    assert_eq!(healthy["counters"]["processed_records"], 1);
    let rows = journal_rows(&journal, &isolated, None)?;
    assert!(
        rows.iter()
            .any(|row| row["record_type"] == "standby_input_withheld"
                && row["withheld"]["reason"] == "confirmed_standby_witnesses_incomplete")
    );
    Ok(())
}

#[tokio::test]
async fn killed_daemon_recovers_confirmed_prefix_and_withholds_unknown_raw_tail()
-> Result<(), Box<dyn Error>> {
    interrupted_checkpoint_case(2, false, false, RecoveryJournal::Plain, false).await
}

#[tokio::test]
async fn killed_raw_epoch_daemon_restores_checkpoint_and_withholds_unknown_tail()
-> Result<(), Box<dyn Error>> {
    interrupted_checkpoint_case(2, false, true, RecoveryJournal::Plain, true).await
}

#[tokio::test]
async fn an_initial_checkpoint_never_declares_unprocessed_input_finalized()
-> Result<(), Box<dyn Error>> {
    interrupted_checkpoint_case(0, false, false, RecoveryJournal::Plain, false).await
}

#[tokio::test]
async fn prefix_capture_without_native_confirmation_stays_unknown_across_a_finalized_successor()
-> Result<(), Box<dyn Error>> {
    interrupted_checkpoint_case(2, true, true, RecoveryJournal::Plain, false).await
}

#[tokio::test]
async fn killed_segmented_daemon_recovers_only_pinned_progress_across_a_finalized_successor()
-> Result<(), Box<dyn Error>> {
    interrupted_checkpoint_case(2, false, true, RecoveryJournal::Segmented, false).await
}

#[tokio::test]
async fn killed_gzip_daemon_verifies_sealed_members_and_recovers_unknown_tails()
-> Result<(), Box<dyn Error>> {
    interrupted_checkpoint_case(2, false, true, RecoveryJournal::Gzip, false).await
}

#[tokio::test]
async fn killed_compact_gzip_daemon_recovers_verified_checkpoint() -> Result<(), Box<dyn Error>> {
    interrupted_checkpoint_case(2, false, true, RecoveryJournal::GzipCompact, false).await
}

#[tokio::test]
async fn killed_scoped_gzip_daemon_recovers_verified_checkpoint() -> Result<(), Box<dyn Error>> {
    interrupted_checkpoint_case(2, false, true, RecoveryJournal::GzipCompactEpoch, false).await
}

#[tokio::test]
async fn killed_rotating_daemon_recovers_only_the_selected_checkpoint_grants()
-> Result<(), Box<dyn Error>> {
    use std::time::Duration;

    let root = TempDir::new()?;
    let a = Arc::new(TcpListener::bind("127.0.0.1:0").await?);
    let b = Arc::new(TcpListener::bind("127.0.0.1:0").await?);
    let path = pooled_descriptor(
        root.path(),
        a.local_addr()?.port(),
        b.local_addr()?.port(),
        &STATIONS[..2],
        &metadata("2000", "Authored rotated checkpoint capture"),
    )?;
    replace_profile_limits(&path, "max_records = 18", "max_records = 6")?;
    replace_profile_limits(
        &path,
        "max_duration_millis = 5000",
        "max_duration_millis = 20000",
    )?;
    replace_profile_limits(&path, "frame_timeout_ms = 5000", "frame_timeout_ms = 12000")?;
    attach_capture_successor(&path, 0, None)?;
    let mut config: Value = serde_json::from_slice(&fs::read(&path)?)?;
    config["verified_journal_encoding"] = json!("gzip");
    config["verified_journal_maximum_epochs"] = json!(2);
    // Pin the grant cuts on complete authored station windows. Capture and
    // sync scheduling on the debug daemon can separate adjacent channels.
    let triplets = STATIONS[..2]
        .iter()
        .map(|station| {
            CHANNELS.map(|channel| format!("FDSN:XF_{station}_00_H_H_{}", &channel[2..]))
        })
        .collect::<Vec<_>>();
    config["verified_station_assembly"] = json!({
        "maximum_wait_nanos": 2_000_000_000_u64,
        "release": "complete_triplet_or_deadline",
        "triplets": triplets
    });
    {
        let pin = &mut config["connections"][0]["verified_capture_successors"][0]["profiles"][0];
        let profile = pin["path"].as_str().ok_or("successor profile")?;
        let bytes = fs::read_to_string(profile)?.replace("max_records = 4", "max_records = 12");
        fs::write(profile, &bytes)?;
        pin["sha256"] = json!(format!("{:x}", Sha256::digest(bytes.as_bytes())));
    }
    let other = &mut config["connections"][1]["profiles"][0];
    let other_profile = other["path"].as_str().ok_or("healthy route profile")?;
    let bytes = fs::read_to_string(other_profile)?.replace("max_records = 6", "max_records = 12");
    fs::write(other_profile, &bytes)?;
    other["sha256"] = json!(format!("{:x}", Sha256::digest(bytes.as_bytes())));
    let signer = grant_signer()?;
    let authorization_path = root.path().join("rotated-grant.json");
    let successors = config["connections"][0]["verified_capture_successors"]
        .as_array_mut()
        .ok_or("capture successors")?;
    let next_profile: ProfilePin = serde_json::from_value(successors[0]["profiles"][0].clone())?;
    successors[0] = json!({"deferred":{
        "run_directory":root.path().join("runs/a-successor"),"wait_millis":10000,
        "max_records":12,"stop_free_bytes":8388608,"authorization":{
            "path":authorization_path,"public_key_hex":signer.public_key_hex(),"profile_count":1
        }
    }});
    successors.push(json!({"deferred":{
        "run_directory":root.path().join("runs/a-unopened"),"wait_millis":10000,
        "max_records":12,"stop_free_bytes":8388608,"authorization":{
            "path":root.path().join("unopened-grant.json"),
            "public_key_hex":signer.public_key_hex(),"profile_count":1
        }
    }}));
    let descriptor = serde_json::to_vec(&config)?;
    fs::write(&path, &descriptor)?;
    let segment_bytes = Some(64 * 1024);
    let mut daemon = checkpoint_daemon(
        &path,
        &root.path().join("interrupted-rotation"),
        segment_bytes,
    )?;
    let ((mut first, _), (mut independent, _)) =
        tokio::time::timeout(Duration::from_secs(8), async {
            tokio::try_join!(a.accept(), b.accept())
        })
        .await??;
    tokio::try_join!(negotiate(&mut first), negotiate(&mut independent))
        .map_err(|error| error.to_string())?;
    let checkpoint = root.path().join("runs/a/checkpoint.json");
    for (stream, station) in [(&mut first, STATIONS[0]), (&mut independent, STATIONS[1])] {
        for input in frames(&[station], 1)? {
            stream.write_all(&input).await?;
        }
    }
    let before = wait_checkpoint_for(&checkpoint, |snapshot| {
        snapshot["stations"].as_array().is_some_and(|stations| {
            stations.len() == 2
                && stations
                    .iter()
                    .all(|station| station["runtime"]["processing"]["frames_consumed"] == 1)
        })
    })
    .await
    .map_err(|error| {
        format!(
            "before the grant cut: {error}, {}",
            fs::read_to_string(&checkpoint).unwrap_or_default()
        )
    })?;
    for (index, channel) in CHANNELS.iter().enumerate() {
        first
            .write_all(&frame(STATIONS[0], channel, 1, index as u64 + 4, 0)?)
            .await?;
    }
    assert_eq!(first.read(&mut [0]).await?, 0);
    assert!(!authorization_path.exists());
    let mut authorization = Authorization {
        descriptor_sha256: Sha256Hex::from_content_hash(eew_domain::ContentHash::from_bytes(
            Sha256::digest(&descriptor).into(),
        )),
        connection: "a".to_owned(),
        ordinal: 1,
        profiles: vec![next_profile.clone()],
    };
    publish_authorization(&authorization_path, &authorization, &signer)?;
    let (mut successor, _) = tokio::time::timeout(Duration::from_secs(8), a.accept()).await??;
    negotiate(&mut successor)
        .await
        .map_err(|error| error.to_string())?;
    for (index, channel) in CHANNELS.iter().enumerate() {
        independent
            .write_all(&frame(STATIONS[1], channel, 1, index as u64 + 4, 0)?)
            .await?;
        // Exercise the grant cut when the final successor component arrives late under the default budget.
        if index + 1 == CHANNELS.len() {
            tokio::time::sleep(Duration::from_millis(700)).await;
        }
        successor
            .write_all(&frame(STATIONS[0], channel, 2, index as u64 + 7, 0)?)
            .await?;
    }
    let after = wait_checkpoint_for(&checkpoint, |snapshot| {
        snapshot["stations"].as_array().is_some_and(|stations| {
            stations.len() == 2
                && stations.iter().all(|station| {
                    if station["station"] == STATIONS[0] {
                        station["counters"]["generation_resets"] == 1
                            && station["counters"]["processed_records"] == 9
                    } else {
                        station["counters"]["generation_resets"] == 0
                            && station["counters"]["processed_records"] == 6
                    }
                })
        })
    })
    .await
    .map_err(|error| {
        format!(
            "after the grant cut: {error}, {}",
            fs::read_to_string(&checkpoint).unwrap_or_default()
        )
    })?;
    assert_ne!(before, after);
    successor
        .write_all(&frame(STATIONS[0], CHANNELS[0], 3, 10, 0)?)
        .await?;
    independent
        .write_all(&frame(STATIONS[1], CHANNELS[0], 3, 7, 0)?)
        .await?;
    tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            if [("a-successor", 4), ("b", 7)].iter().all(|(route, count)| {
                FilesystemCaptureStorage::open_existing(
                    root.path().join("runs").join(route).join("raw"),
                )
                .and_then(|store| verify_capture_directory(&store))
                .is_ok_and(|records| records.len() == *count)
            }) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    daemon.0.kill()?;
    daemon.0.wait()?;
    drop(successor);
    drop(independent);
    assert!(!root.path().join("runs/a/result.json").exists());
    assert!(!root.path().join("runs/a-unopened").exists());
    fs::rename(
        &authorization_path,
        authorization_path.with_extension("withdrawn"),
    )?;
    fs::rename(
        &next_profile.path,
        next_profile.path.with_extension("withdrawn"),
    )?;

    for (label, pinned, outside, old_a, old_b) in [
        ("before-cut", before, 11, 0, 0),
        ("after-cut", after, 2, 2, 1),
    ] {
        let pin = root.path().join("runs/a").join(format!("{label}.json"));
        fs::write(&pin, &pinned)?;
        let digest = format!("{:x}", Sha256::digest(&pinned));
        let next = continued_descriptor(root.path(), &path, None, label)?;
        replace_profile_limits(&next, "max_records = 12", "max_records = 9")?;
        replace_profile_limits(&next, "max_records = 6", "max_records = 9")?;
        let mut new_config: Value = serde_json::from_slice(&fs::read(&next)?)?;
        new_config["connections"][0]
            .as_object_mut()
            .ok_or("connection")?
            .remove("verified_capture_successors");
        fs::write(&next, serde_json::to_vec(&new_config)?)?;
        let validate_predecessor = async || -> Result<_, Box<dyn Error>> {
            let (_stop, shutdown) = watch::channel(false);
            let context = ConfigValidationContext::new(None, root.path().join("unused-platform"));
            Ok(tokio::time::timeout(
                Duration::from_secs(4),
                eewd::development_regional::run_with_options(
                    &next,
                    &context,
                    producer()?,
                    Arc::new(SystemClock::new()),
                    shutdown,
                    eewd::development_regional::RegionalRunOptions {
                        working_retirement: true,
                        checkpoint: true,
                        journal_segment_bytes: segment_bytes,
                        predecessor: Some(eewd::development_regional::PredecessorInput {
                            result: pin.clone(),
                            sha256: digest.clone(),
                        }),
                        ..Default::default()
                    },
                ),
            )
            .await?)
        };
        let successor = root.path().join("runs/a-successor");
        let retained_authorization = successor.join("capture-grant-authorization.json");
        if label == "before-cut" {
            let raw = successor.join("raw");
            let unavailable = successor.join("temporarily-unavailable");
            fs::rename(&raw, &unavailable)?;
            let refused = validate_predecessor().await;
            fs::rename(&unavailable, &raw)?;
            let error =
                refused?.expect_err("a started grant with missing raw storage must be refused");
            assert!(format!("{error:#}").contains("started but its raw root is missing"));

            let original = fs::read(&retained_authorization)?;
            fs::write(&retained_authorization, b"{}")?;
            let refused = validate_predecessor().await;
            fs::write(&retained_authorization, original)?;
            let error = refused?.expect_err("an invalid signed authorization must be refused");
            assert!(
                format!("{error:#}")
                    .contains("signed capture grant authorization verification failed")
            );
        } else {
            let original = fs::read(&retained_authorization)?;
            let start_path = successor.join("start.json");
            let original_start = fs::read(&start_path)?;
            let mut altered_start: Value = serde_json::from_slice(&original_start)?;
            authorization.profiles[0].path = next_profile.path.with_extension("alternate");
            let alternate = authorization.sign(&signer)?;
            altered_start["capture_grant_authorization_sha256"] =
                json!(format!("{:x}", Sha256::digest(&alternate)));
            fs::write(&retained_authorization, alternate)?;
            fs::write(&start_path, serde_json::to_vec(&altered_start)?)?;
            let refused = validate_predecessor().await;
            fs::write(&retained_authorization, original)?;
            fs::write(&start_path, original_start)?;
            let error = refused?
                .expect_err("a valid alternate authorization must not replace the confirmed one");
            assert!(format!("{error:#}").contains(
                "retained capture grant authorization differs from the confirmed checkpoint"
            ));
        }
        assert!(!root.path().join("runs").join(format!("{label}-a")).exists());
        assert!(!root.path().join("runs").join(format!("{label}-b")).exists());
        let mut peers = Vec::new();
        for (listener, station, old_time) in [(&a, STATIONS[0], old_a), (&b, STATIONS[1], old_b)] {
            let listener = listener.clone();
            let mut input = Vec::new();
            for (position, second) in [old_time, 3, 4].into_iter().enumerate() {
                for (index, channel) in CHANNELS.iter().enumerate() {
                    input.push(frame(
                        station,
                        channel,
                        second,
                        (position * 3 + index + 1) as u64,
                        0,
                    )?);
                }
            }
            peers.push(tokio::spawn(async move {
                let (mut stream, _) =
                    tokio::time::timeout(Duration::from_secs(8), listener.accept()).await??;
                negotiate(&mut stream).await?;
                for packet in input {
                    stream.write_all(&packet).await?;
                }
                assert_eq!(stream.read(&mut [0]).await?, 0);
                Ok::<_, PeerError>(())
            }));
        }
        daemon_process_profile(
            &next,
            Some((&pin, &digest)),
            &root.path().join(label),
            true,
            segment_bytes,
            false,
        )
        .await?;
        for peer in peers {
            peer.await?.map_err(|error| error.to_string())?;
        }
        let result: Value = serde_json::from_slice(&fs::read(
            root.path()
                .join("runs")
                .join(format!("{label}-a"))
                .join("result.json"),
        )?)?;
        assert_eq!(result["status"], "stopped");
        assert_eq!(result["predecessor"]["verified_raw_records"], 17);
        assert_eq!(result["predecessor"]["restored_frontiers"], 2);
        assert_eq!(
            result["predecessor"]["raw_records_outside_confirmed_prefix"],
            outside
        );
        assert_eq!(result["predecessor"]["unknown_tail_instruments"], 2);
        for station in result["stations"].as_array().ok_or("recovered stations")? {
            assert_eq!(station["counters"]["unknown_tail_withheld"], 3);
            assert_eq!(
                station["runtime"]["working_state"]["late_or_duplicate_inputs_withheld"],
                3
            );
            assert_eq!(station["runtime"]["processing"]["frames_consumed"], 1);
        }
        assert_eq!(fs::read(pin)?, pinned);
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
enum RecoveryJournal {
    Plain,
    Segmented,
    Gzip,
    GzipCompact,
    GzipCompactEpoch,
}

const INCOMPLETE_SEGMENT_TAIL: &[u8] = b"{authored incomplete unconfirmed tail";

fn write_incomplete_segment_tail(
    directory: &Path,
    first_unconfirmed: usize,
    suffix: &str,
) -> io::Result<PathBuf> {
    let mut ordinal = first_unconfirmed;
    loop {
        let path = directory.join(format!("segment-{ordinal:08}.{suffix}"));
        match fs::File::create_new(&path) {
            Ok(mut file) => {
                file.write_all(INCOMPLETE_SEGMENT_TAIL)?;
                return Ok(path);
            }
            // The daemon may already have written a segment beyond the pinned cut.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => ordinal += 1,
            Err(error) => return Err(error),
        }
    }
}

#[test]
fn incomplete_segment_fixture_preserves_existing_suffix() -> Result<(), Box<dyn Error>> {
    let root = TempDir::new()?;
    let first = root.path().join("segment-00000002.jsonl.gz");
    let second = root.path().join("segment-00000003.jsonl.gz");
    fs::write(&first, b"first unconfirmed segment bytes")?;
    fs::write(&second, b"second unconfirmed segment bytes")?;

    let authored = write_incomplete_segment_tail(root.path(), 2, "jsonl.gz")?;

    assert_eq!(authored, root.path().join("segment-00000004.jsonl.gz"));
    assert_eq!(fs::read(&authored)?, INCOMPLETE_SEGMENT_TAIL);
    assert_eq!(fs::read(&first)?, b"first unconfirmed segment bytes");
    assert_eq!(fs::read(&second)?, b"second unconfirmed segment bytes");
    Ok(())
}

async fn interrupted_checkpoint_case(
    confirmed_frames: u64,
    pending_prefix: bool,
    quiet_successor: bool,
    journal: RecoveryJournal,
    raw_epochs: bool,
) -> Result<(), Box<dyn Error>> {
    let scoped = journal == RecoveryJournal::GzipCompactEpoch;
    let compact = scoped || journal == RecoveryJournal::GzipCompact;
    let gzip = compact || journal == RecoveryJournal::Gzip;
    let segment_bytes = (journal != RecoveryJournal::Plain).then_some(64 * 1024);
    let root = TempDir::new()?;
    let a = Arc::new(TcpListener::bind("127.0.0.1:0").await?);
    let b = Arc::new(TcpListener::bind("127.0.0.1:0").await?);
    let original = descriptor(root.path(), a.local_addr()?.port(), b.local_addr()?.port())?;
    if gzip || raw_epochs {
        let mut cfg: Value = serde_json::from_slice(&fs::read(&original)?)?;
        if compact {
            cfg["verified_journal_encoding"] = if scoped {
                json!("gzip_compact_epoch")
            } else {
                json!("gzip_compact")
            };
            cfg["verified_journal_maximum_epochs"] = json!(4);
        } else if gzip {
            cfg["verified_journal_encoding"] = json!("gzip");
        }
        if raw_epochs {
            cfg["verified_raw_capture_epochs"] = json!({"records_per_epoch":8,"maximum_epochs":8});
        }
        fs::write(&original, serde_json::to_vec(&cfg)?)?;
    }
    replace_profile_limits(&original, "max_records = 18", "max_records = 64")?;
    replace_profile_limits(&original, "max_file_count = 64", "max_file_count = 256")?;
    let capture_duration_millis = 10_000;
    replace_profile_limits(
        &original,
        "max_duration_millis = 5000",
        &format!("max_duration_millis = {capture_duration_millis}"),
    )?;
    let mut daemon = checkpoint_daemon(&original, &root.path().join("interrupted"), segment_bytes)?;
    let (mut a_stream, _) = a.accept().await?;
    negotiate(&mut a_stream)
        .await
        .map_err(|error| error.to_string())?;
    let (mut b_stream, _) = b.accept().await?;
    negotiate(&mut b_stream)
        .await
        .map_err(|error| error.to_string())?;
    let original_run = root.path().join("runs/a");
    let initial = if confirmed_frames == 0 {
        Some(wait_checkpoint(&original_run.join("checkpoint.json"), 0).await?)
    } else {
        None
    };
    for (stream, stations) in [
        (&mut a_stream, &STATIONS[..3]),
        (&mut b_stream, &STATIONS[3..]),
    ] {
        for frame in frames(stations, 2)? {
            stream.write_all(&frame).await?;
        }
    }
    let mut bytes = if let Some(initial) = initial {
        initial
    } else {
        wait_checkpoint(&original_run.join("checkpoint.json"), confirmed_frames).await?
    };
    let mut selected = original_run.join("selected-checkpoint.json");
    fs::write(&selected, &bytes)?;
    let mut selected_hash = format!("{:x}", Sha256::digest(&bytes));
    let next = continued_descriptor(root.path(), &original, None, "recovered")?;
    replace_profile_limits(
        &next,
        "max_records = 64",
        if quiet_successor {
            "max_records = 18"
        } else {
            "max_records = 27"
        },
    )?;
    let context = ConfigValidationContext::new(None, root.path().join("unused-platform"));
    let (_stop, shutdown) = watch::channel(false);
    let refused = eewd::development_regional::run_with_options(
        &next,
        &context,
        producer()?,
        Arc::new(SystemClock::new()),
        shutdown,
        eewd::development_regional::RegionalRunOptions {
            working_retirement: true,
            checkpoint: true,
            shadow_dsp: false,
            station_motion: false,
            journal_segment_bytes: segment_bytes,
            predecessor: Some(eewd::development_regional::PredecessorInput {
                result: selected.clone(),
                sha256: selected_hash.clone(),
            }),
            ..Default::default()
        },
    )
    .await
    .err()
    .ok_or("a still-active producer must retain its checkpoint lease")?;
    assert!(
        format!("{refused:#}").contains("still active"),
        "{refused:#}"
    );
    assert!(!root.path().join("runs/recovered-a").exists());
    for (stream, stations) in [
        (&mut a_stream, &STATIONS[..3]),
        (&mut b_stream, &STATIONS[3..]),
    ] {
        for station in stations {
            stream
                .write_all(&frame(station, CHANNELS[0], 2, 7, 0)?)
                .await?;
        }
    }
    let mut tails = Vec::new();
    for connection in ["a", "b"] {
        let raw = root.path().join(format!("runs/{connection}/raw"));
        if raw_epochs {
            for (index, count) in [8, 8, 5].into_iter().enumerate() {
                tails.push((raw.join(format!("epoch-{index:04}")), count));
            }
        } else {
            tails.push((raw, 21));
        }
    }
    let deadline =
        tokio::time::Instant::now() + std::time::Duration::from_millis(capture_duration_millis);
    loop {
        // Watching final manifest names avoids repeatedly reading and hashing
        // the growing archive while the child is still committing the tail.
        let ready = tails.iter().all(|(path, expected)| {
            FilesystemCaptureStorage::open_existing(path)
                .and_then(|storage| storage.list_file_names())
                .is_ok_and(|names| {
                    names
                        .iter()
                        .filter(|name| name.ends_with(".manifest.json"))
                        .count()
                        == *expected
                        && !names.iter().any(|name| name.ends_with(".tmp"))
                })
        });
        if ready {
            break;
        }
        if let Some(status) = daemon.0.try_wait()? {
            return Err(
                format!("checkpoint daemon exited before closing the raw tail: {status}").into(),
            );
        }
        if tokio::time::Instant::now() >= deadline {
            return Err("tail raw capture deadline".into());
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    // The manifest count is only readiness. Each raw tail still has to pass
    // independent byte verification before the fixture interrupts the owner.
    for (path, expected) in tails {
        let storage = FilesystemCaptureStorage::open_existing(&path)?;
        assert_eq!(
            verify_capture_directory(&storage)?.len(),
            expected,
            "{path:?}"
        );
    }
    daemon.0.kill()?;
    daemon.0.wait()?;
    drop(a_stream);
    drop(b_stream);
    assert!(!original_run.join("result.json").exists());
    if pending_prefix {
        // Authored boundary over the actual captured journal, including its first
        // later raw receipt without claiming any new native progress. This is a
        // compatibility/fault fixture, not an emitted producer checkpoint.
        let journal = fs::read(original_run.join("regional.jsonl"))?;
        let mut snapshot: Value = serde_json::from_slice(&bytes)?;
        let original_end = usize::try_from(
            snapshot["confirmed_journal_prefix"]["bytes_written"]
                .as_u64()
                .ok_or("prefix bytes")?,
        )?;
        let mut end = original_end;
        let mut lines = snapshot["confirmed_journal_prefix"]["lines_written"]
            .as_u64()
            .ok_or("prefix lines")?;
        for line in journal[original_end..].split_inclusive(|byte| *byte == b'\n') {
            let event: Value = serde_json::from_slice(line)?;
            end += line.len();
            lines += 1;
            assert!(
                event.get("checkpoint_station").is_none(),
                "native progress overtook the authored pending-prefix cut"
            );
            if event["record_type"] == "capture_event"
                && event["capture_event"]["event"] == "captured"
            {
                break;
            }
        }
        assert!(end > original_end);
        snapshot["confirmed_journal_prefix"] = json!({"bytes_written":end,"lines_written":lines,"sha256":format!("{:x}",Sha256::digest(&journal[..end]))});
        bytes = serde_json::to_vec(&snapshot)?;
        selected = original_run.join("authored-pending-prefix.json");
        fs::write(&selected, &bytes)?;
        selected_hash = format!("{:x}", Sha256::digest(&bytes));
    }
    let segmented = segment_bytes.is_some();
    let mut faults = vec!["prefix_hash", "prefix_state", "prefix_length"];
    let mut segment_path = None;
    if segmented {
        let snapshot: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(
            snapshot["schema_version"],
            if scoped {
                "eew.development-regional.checkpoint/6"
            } else if compact {
                "eew.development-regional.checkpoint/5"
            } else if gzip {
                "eew.development-regional.checkpoint/3"
            } else {
                "eew.development-regional.checkpoint/2"
            }
        );
        assert!(snapshot.get("confirmed_journal_prefix").is_none());
        let receipts = snapshot["confirmed_journal_segments"]["segments"]
            .as_array()
            .ok_or("segment prefix index")?;
        assert!(receipts.len() >= 2);
        let directory = original_run.join("regional.journal");
        assert!(!directory.join("finalization.jsonl").exists());
        assert!(!original_run.join("regional.jsonl").exists());
        let directory = if compact {
            directory.join("epoch-0000")
        } else {
            directory
        };
        let suffix = if gzip { "jsonl.gz" } else { "jsonl" };
        write_incomplete_segment_tail(&directory, receipts.len(), suffix)?;
        segment_path = Some(directory.join(receipts[0]["file"].as_str().ok_or("segment name")?));
        faults.extend(["segment_file", "segment_order", "segment_path"]);
        if gzip {
            faults.extend(["decoded_digest", "decoded_bytes", "wrong_encoding"]);
        }
        if compact {
            faults.extend(["restored_digest", "restored_bytes"]);
        }
    } else {
        // Only the selected synced prefix can certify progress.
        fs::OpenOptions::new()
            .append(true)
            .open(original_run.join("regional.jsonl"))?
            .write_all(INCOMPLETE_SEGMENT_TAIL)?;
    }
    for fault in faults {
        let mut altered: Value = serde_json::from_slice(&bytes)?;
        let mut original_segment = None;
        match fault {
            "decoded_digest" => {
                altered["confirmed_journal_segments"]["segments"][0]["decoded_events"]["sha256"] =
                    json!("0".repeat(64))
            }
            "decoded_bytes" => {
                altered["confirmed_journal_segments"]["segments"][0]["decoded_events"]["bytes"] =
                    json!(1)
            }
            "restored_digest" => {
                altered["confirmed_journal_segments"]["segments"][0]["restored_events"]["sha256"] =
                    json!("0".repeat(64))
            }
            "restored_bytes" => {
                altered["confirmed_journal_segments"]["segments"][0]["restored_events"]["bytes"] =
                    json!(1)
            }
            "wrong_encoding" => {
                altered["schema_version"] = if compact {
                    json!("eew.development-regional.checkpoint/4")
                } else {
                    json!("eew.development-regional.checkpoint/2")
                }
            }
            "prefix_hash" if segmented => {
                altered["confirmed_journal_segments"]["segments"][0]["file_sha256"] =
                    json!("0".repeat(64));
            }
            "prefix_hash" => altered["confirmed_journal_prefix"]["sha256"] = json!("0".repeat(64)),
            "prefix_state" => {
                altered["stations"][0]["runtime"]["processing"]["frames_consumed"] = json!(999)
            }
            "prefix_length" if segmented => {
                altered["confirmed_journal_segments"]["segments"][0]["file_bytes"] = json!(1);
            }
            "segment_order" => {
                altered["confirmed_journal_segments"]["segments"]
                    .as_array_mut()
                    .ok_or("segment prefix index")?
                    .swap(0, 1);
            }
            "segment_path" => {
                altered["confirmed_journal_segments"]["segments"][0]["file"] =
                    json!("../checkpoint.json");
            }
            "segment_file" => {
                let path = segment_path.as_ref().ok_or("sealed segment path")?;
                let before = fs::read(path)?;
                let mut corrupted = before.clone();
                *corrupted.last_mut().ok_or("sealed segment contents")? = b' ';
                fs::write(path, corrupted)?;
                original_segment = Some((path, before));
            }
            _ => altered["confirmed_journal_prefix"]["bytes_written"] = json!(1),
        }
        let path = original_run.join(format!("altered-{fault}.json"));
        let altered = serde_json::to_vec(&altered)?;
        fs::write(&path, &altered)?;
        let (_stop, shutdown) = watch::channel(false);
        let error = eewd::development_regional::run_with_options(
            &next,
            &context,
            producer()?,
            Arc::new(SystemClock::new()),
            shutdown,
            eewd::development_regional::RegionalRunOptions {
                working_retirement: true,
                checkpoint: true,
                shadow_dsp: false,
                station_motion: false,
                journal_segment_bytes: segment_bytes,
                predecessor: Some(eewd::development_regional::PredecessorInput {
                    result: path,
                    sha256: format!("{:x}", Sha256::digest(&altered)),
                }),
                ..Default::default()
            },
        )
        .await
        .err()
        .ok_or("unverified checkpoint must fail before provider contact")?;
        if let Some((path, before)) = original_segment {
            fs::write(path, before)?;
        }
        assert!(
            format!("{error:#}").contains("checkpoint"),
            "{fault}: {error:#}"
        );
        assert!(!root.path().join("runs/recovered-a").exists());
        for listener in [&a, &b] {
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(20), listener.accept())
                    .await
                    .is_err()
            );
        }
    }
    let mut peers = Vec::new();
    for (listener, stations) in [(a.clone(), &STATIONS[..3]), (b.clone(), &STATIONS[3..])] {
        let mut input = Vec::new();
        let seconds: &[u8] = if quiet_successor { &[0, 2] } else { &[0, 2, 3] };
        for (ordinal, &second) in seconds.iter().enumerate() {
            for station in stations {
                for (index, channel) in CHANNELS.iter().enumerate() {
                    input.push(frame(
                        station,
                        channel,
                        second,
                        u64::try_from(ordinal * 3 + index + 1)?,
                        0,
                    )?);
                }
            }
        }
        peers.push(tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await?;
            negotiate(&mut stream).await?;
            for frame in input {
                stream.write_all(&frame).await?;
            }
            Ok::<_, PeerError>(())
        }));
    }
    daemon_process_profile(
        &next,
        Some((&selected, &selected_hash)),
        &root.path().join("recovered-process"),
        true,
        segment_bytes,
        false,
    )
    .await?;
    let result_path = root.path().join("runs/recovered-a/result.json");
    let result_bytes = fs::read(&result_path)?;
    let result: Value = serde_json::from_slice(&result_bytes)?;
    for peer in peers {
        peer.await?.map_err(|error| error.to_string())?;
    }
    assert_eq!(
        result["schema_version"],
        "eew.development-regional.result/5"
    );
    assert_eq!(result["status"], "stopped", "{result:#}");
    assert_eq!(result["predecessor"]["mode"], "cold_confirmed_checkpoint");
    if let Some(segment_bytes) = segment_bytes {
        assert_eq!(
            result["segmented_journal"]["data_segment_bytes"],
            segment_bytes
        );
        assert_eq!(
            result["journal"]["segments"]["suffix_outcome_unknown"],
            false
        );
        assert!(
            root.path()
                .join("runs/recovered-a/regional.journal/finalization.jsonl")
                .is_file()
        );
    }
    assert_eq!(
        result["predecessor"]["restored_frontiers"],
        if confirmed_frames == 0 { 0 } else { 6 }
    );
    assert_eq!(
        result["predecessor"]["raw_records_outside_confirmed_prefix"],
        if confirmed_frames == 0 {
            42
        } else if pending_prefix {
            5
        } else {
            6
        }
    );
    assert_eq!(result["predecessor"]["unknown_tail_instruments"], 6);
    for station in result["stations"].as_array().ok_or("stations")? {
        assert_eq!(
            station["counters"]["unknown_tail_withheld"],
            if confirmed_frames == 0 { 6 } else { 3 }
        );
        assert_eq!(
            station["runtime"]["processing"]["frames_consumed"],
            if quiet_successor { 0 } else { 1 }
        );
    }
    assert_checkpoint_delivery_dispositions(
        &result_path,
        &result_bytes,
        &result,
        confirmed_frames != 0,
        !quiet_successor,
    )?;
    if quiet_successor {
        assert_eq!(
            result["unknown_tail_witnesses"]
                .as_array()
                .ok_or("unknown witnesses")?
                .len(),
            6
        );
        let resumed = continued_descriptor(root.path(), &next, Some("recovered"), "resumed")?;
        replace_profile_limits(&resumed, "max_records = 18", "max_records = 27")?;
        let mut peers = Vec::new();
        for (listener, stations) in [(a, &STATIONS[..3]), (b, &STATIONS[3..])] {
            let mut input = Vec::new();
            for (ordinal, second) in [0, 2, 3].into_iter().enumerate() {
                for station in stations {
                    for (index, channel) in CHANNELS.iter().enumerate() {
                        input.push(frame(
                            station,
                            channel,
                            second,
                            u64::try_from(ordinal * 3 + index + 1)?,
                            0,
                        )?);
                    }
                }
            }
            peers.push(tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await?;
                negotiate(&mut stream).await?;
                for frame in input {
                    stream.write_all(&frame).await?;
                }
                Ok::<_, PeerError>(())
            }));
        }
        let previous = root.path().join("runs/recovered-a/result.json");
        let previous_bytes = fs::read(&previous)?;
        let previous_hash = format!("{:x}", Sha256::digest(&previous_bytes));
        daemon_process_profile(
            &resumed,
            Some((&previous, &previous_hash)),
            &root.path().join("resumed-process"),
            true,
            segment_bytes,
            false,
        )
        .await?;
        for peer in peers {
            peer.await?.map_err(|error| error.to_string())?;
        }
        let resumed_path = root.path().join("runs/resumed-a/result.json");
        let resumed_bytes = fs::read(&resumed_path)?;
        let resumed: Value = serde_json::from_slice(&resumed_bytes)?;
        assert_eq!(resumed["status"], "stopped", "{resumed:#}");
        assert_eq!(resumed["predecessor"]["mode"], "cold_finalized_predecessor");
        assert_eq!(resumed["predecessor"]["unknown_tail_instruments"], 6);
        for station in resumed["stations"].as_array().ok_or("resumed stations")? {
            assert_eq!(station["counters"]["unknown_tail_withheld"], 3);
            assert_eq!(station["runtime"]["processing"]["frames_consumed"], 1);
        }
        assert_checkpoint_delivery_dispositions(
            &resumed_path,
            &resumed_bytes,
            &resumed,
            true,
            true,
        )?;
        assert_eq!(resumed["unknown_tail_witnesses"], json!([]));
        assert_eq!(fs::read(previous)?, previous_bytes);
    } else {
        assert_eq!(result["unknown_tail_witnesses"], json!([]));
    }
    assert_eq!(
        format!("{:x}", Sha256::digest(fs::read(selected)?)),
        selected_hash
    );
    Ok(())
}

fn assert_checkpoint_delivery_dispositions(
    result_path: &Path,
    result_bytes: &[u8],
    result: &Value,
    restored_old_window: bool,
    delivers_fresh_window: bool,
) -> Result<(), Box<dyn Error>> {
    use std::collections::BTreeMap;

    const FIXTURE_START_UTC: i64 = 1_484_006_400_000_000_000;
    const SECOND: i64 = 1_000_000_000;
    let mut captures = BTreeMap::new();
    let mut deliveries = BTreeMap::new();
    eewd::development_regional::inspect_closed_checkpoint_journal(
        result_path,
        eew_domain::ContentHash::from_bytes(Sha256::digest(result_bytes).into()),
        |row| {
            let record_type = row["record_type"].as_str();
            let event = &row["capture_event"];
            if record_type == Some("capture_event") && event["event"] == "captured" {
                let wire_station: String =
                    serde_json::from_value(event["wire_station_id"].clone())?;
                let sequence: u64 = serde_json::from_value(event["wire_sequence"].clone())?;
                anyhow::ensure!(
                    captures
                        .insert((wire_station, sequence), event["capture"].clone())
                        .is_none(),
                    "duplicate checkpoint fixture capture"
                );
            } else if matches!(
                record_type,
                Some("station_delivery" | "unknown_tail_withheld")
            ) {
                let record_id: String =
                    serde_json::from_value(row["capture"]["record_id"].clone())?;
                anyhow::ensure!(
                    deliveries.insert(record_id, row).is_none(),
                    "duplicate checkpoint fixture disposition"
                );
            }
            Ok(())
        },
    )?;

    let seconds: &[u8] = if delivers_fresh_window {
        &[0, 2, 3]
    } else {
        &[0, 2]
    };
    for station in result["stations"].as_array().ok_or("result stations")? {
        let name = station["station"].as_str().ok_or("station name")?;
        let wire_station = format!("XF_{name}");
        let mut old_late = 0;
        let mut fresh_late = 0;
        let mut fresh_accepted = 0;
        let mut fresh_deadline = None;
        for (index, &second) in seconds.iter().enumerate() {
            let sample_start = FIXTURE_START_UTC + i64::from(second) * SECOND;
            for (ordinal, channel) in CHANNELS.iter().enumerate() {
                let sequence = u64::try_from(index * CHANNELS.len() + ordinal + 1)?;
                let capture = captures
                    .remove(&(wire_station.clone(), sequence))
                    .ok_or("expected captured fixture frame")?;
                assert_eq!(
                    capture["payload_sha256"],
                    format!(
                        "{:x}",
                        Sha256::digest(frame(name, channel, second, sequence, 0)?)
                    )
                );
                let record_id = capture["record_id"].as_str().ok_or("capture record id")?;
                let row = deliveries
                    .remove(record_id)
                    .ok_or("expected fixture frame disposition")?;
                assert_eq!(row["capture"], capture);
                assert_eq!(row["station"], name);
                let unknown_old = second == 0 && !restored_old_window;
                if second == 2 || unknown_old {
                    assert_eq!(row["record_type"], "unknown_tail_withheld");
                    continue;
                }
                assert_eq!(row["record_type"], "station_delivery");
                let input = &row["input_observation"];
                assert_eq!(input["capture_record_id"], record_id);
                assert_eq!(input["record_start_utc"], sample_start);
                assert_eq!(row["normalization"]["transport_sequence"], sequence);
                let disposition = &input["disposition"];
                if second == 0 {
                    assert_eq!(disposition["disposition"], "late");
                    assert_eq!(
                        disposition["finalized_through_start_utc"],
                        FIXTURE_START_UTC + SECOND
                    );
                    old_late += 1;
                    continue;
                }
                let assembly = row["assembly_started_at"]["monotonic"]
                    .as_u64()
                    .ok_or("original assembly time")?;
                let deadline = *fresh_deadline.get_or_insert(
                    assembly
                        .checked_add(eew_core::DEFAULT_COMPONENT_REORDER_WINDOW_NANOS)
                        .ok_or("fixture deadline overflow")?,
                );
                if assembly >= deadline {
                    assert_eq!(disposition["disposition"], "late");
                    assert_eq!(disposition["finalized_through_start_utc"], sample_start);
                    fresh_late += 1;
                } else {
                    assert_eq!(disposition["disposition"], "accepted_pending");
                    fresh_accepted += 1;
                }
            }
        }
        assert_eq!(old_late, if restored_old_window { 3 } else { 0 });
        assert_eq!(
            station["runtime"]["working_state"]["late_or_duplicate_inputs_withheld"],
            old_late + fresh_late,
            "{name} restored frontier={old_late} fresh processing deadline={fresh_late}"
        );
        let counters = &station["counters"];
        assert!(counters["maximum_receipt_to_verified_dispatch_nanos"].is_u64());
        if old_late + fresh_late + fresh_accepted == 0 {
            assert!(
                counters
                    .get("journal_admitted_assembly_dispositions")
                    .is_none()
            );
        } else {
            assert_eq!(
                counters["journal_admitted_assembly_dispositions"],
                json!({
                    "accepted_pending": fresh_accepted,
                    "late": old_late + fresh_late,
                    "duplicate": 0,
                    "outside_declared_triplet": 0,
                }),
            );
        }
    }
    assert!(captures.is_empty(), "unexpected captured fixture frames");
    assert!(
        deliveries.is_empty(),
        "unaccounted fixture frame dispositions"
    );
    Ok(())
}

#[tokio::test]
async fn separate_daemon_processes_restore_verified_closed_time_without_old_clocks()
-> Result<(), Box<dyn Error>> {
    let root = TempDir::new()?;
    let a = Arc::new(TcpListener::bind("127.0.0.1:0").await?);
    let b = Arc::new(TcpListener::bind("127.0.0.1:0").await?);
    let original = descriptor(root.path(), a.local_addr()?.port(), b.local_addr()?.port())?;
    let mut previous_descriptor = original;
    let mut previous_prefix = None;
    let mut predecessor: Option<(std::path::PathBuf, String)> = None;
    for (stage, prefix) in [None, Some("continued"), Some("third"), Some("fourth")]
        .into_iter()
        .enumerate()
    {
        let path = if let Some(prefix) = prefix {
            continued_descriptor(root.path(), &previous_descriptor, previous_prefix, prefix)?
        } else {
            previous_descriptor.clone()
        };
        if stage > 0 && stage < 3 {
            let (previous, original_hash) = predecessor.as_ref().ok_or("predecessor")?;
            let genuine: Value = serde_json::from_slice(&fs::read(previous)?)?;
            let faults: &[&str] = if stage == 1 {
                &[
                    "pin",
                    "status",
                    "configuration",
                    "future_window",
                    "duplicate",
                    "metadata_provider",
                    "missing_progress",
                    "runtime_station",
                    "current_disabled",
                    "current_pin",
                    "metadata_change",
                ]
            } else {
                &[
                    "witness_missing",
                    "witness_count",
                    "witness_duplicate",
                    "witness_progress",
                    "witness_receipt",
                    "witness_relative",
                    "witness_unavailable",
                    "witness_wrong_record",
                    "witness_future",
                ]
            };
            for &fault in faults {
                let mut altered = genuine.clone();
                match fault {
                    "witness_missing" => {
                        altered
                            .as_object_mut()
                            .ok_or("result object")?
                            .remove("closed_progress_witnesses");
                    }
                    "witness_count" => altered["closed_progress_witnesses"] = json!([]),
                    "witness_duplicate" => {
                        altered["closed_progress_witnesses"][1] =
                            altered["closed_progress_witnesses"][0].clone()
                    }
                    "witness_progress" => {
                        altered["closed_progress_witnesses"][0]["frontier"]["finalized_through"] =
                            json!(0)
                    }
                    "witness_receipt" => {
                        altered["closed_progress_witnesses"][0]["capture"]["payload_sha256"] =
                            json!("0".repeat(64))
                    }
                    "witness_relative" => {
                        altered["closed_progress_witnesses"][0]["raw_directory"] =
                            json!("relative/raw")
                    }
                    "witness_unavailable" => {
                        altered["closed_progress_witnesses"][0]["raw_directory"] =
                            json!(root.path().join("missing-raw"))
                    }
                    "witness_wrong_record" => {
                        altered["closed_progress_witnesses"][0]["capture"] =
                            altered["closed_progress_witnesses"][1]["capture"].clone()
                    }
                    "witness_future" => {
                        let frontier = &mut altered["closed_progress_witnesses"][0]["frontier"];
                        frontier["finalized_through"] =
                            json!(frontier["finalized_through"].as_i64().ok_or("window")? + 60);
                        let time: UtcTimestamp = serde_json::from_value(
                            frontier["finalized_through_start_utc"].clone(),
                        )?;
                        frontier["finalized_through_start_utc"] = json!(
                            UtcTimestamp::from_unix_nanos(time.unix_nanos() + 60_000_000_000)?
                        );
                        let changed = frontier.clone();
                        for station in altered["stations"].as_array_mut().ok_or("stations")? {
                            for frontier in station["runtime"]["working_state"]["closed_progress"]
                                .as_array_mut()
                                .ok_or("progress")?
                            {
                                if frontier["group"] == changed["group"] {
                                    *frontier = changed.clone();
                                }
                            }
                        }
                    }
                    "missing_progress" => {
                        altered["stations"][0]["runtime"]["working_state"]["closed_progress"] =
                            json!([])
                    }
                    "runtime_station" => {
                        altered["stations"][0]["runtime"]["station"] = json!("WRONG")
                    }
                    "status" => altered["status"] = json!("failed"),
                    "configuration" => {
                        altered["stations"][0]["runtime"]["processing"]["configuration_sha256"] =
                            json!("0".repeat(64))
                    }
                    "future_window" => {
                        let frontier = &mut altered["stations"][0]["runtime"]["working_state"]["closed_progress"]
                            [0];
                        frontier["finalized_through"] =
                            json!(frontier["finalized_through"].as_i64().ok_or("window")? + 60);
                        let time: UtcTimestamp = serde_json::from_value(
                            frontier["finalized_through_start_utc"].clone(),
                        )?;
                        frontier["finalized_through_start_utc"] = json!(
                            UtcTimestamp::from_unix_nanos(time.unix_nanos() + 60_000_000_000)?
                        );
                    }
                    "duplicate" => {
                        let frontiers =
                            altered["stations"][0]["runtime"]["working_state"]["closed_progress"]
                                .as_array_mut()
                                .ok_or("frontiers")?;
                        frontiers.push(frontiers[0].clone());
                    }
                    "metadata_provider" => {
                        altered["stations"][0]["runtime"]["working_state"]["closed_progress"][0]["group"]
                            ["metadata_provider"] = json!("unproved-provider")
                    }
                    _ => {}
                }
                let altered_path = previous.with_file_name(format!("authored-{fault}-result.json"));
                let bytes = serde_json::to_vec_pretty(&altered)?;
                fs::write(&altered_path, &bytes)?;
                let hash = if fault == "pin" {
                    "0".repeat(64)
                } else {
                    format!("{:x}", Sha256::digest(&bytes))
                };
                let mut attempted = path.clone();
                if matches!(
                    fault,
                    "current_disabled" | "current_pin" | "metadata_change"
                ) {
                    let mut current: Value = serde_json::from_slice(&fs::read(&path)?)?;
                    if fault == "current_disabled" {
                        let profile = &mut current["connections"][0]["profiles"][0];
                        let text = fs::read_to_string(
                            profile["path"].as_str().ok_or("current profile path")?,
                        )?
                        .replacen("enabled = true", "enabled = false", 1);
                        let disabled_path = root.path().join("disabled-current.toml");
                        fs::write(&disabled_path, &text)?;
                        *profile = json!({"path":disabled_path,"sha256":format!("{:x}",Sha256::digest(text.as_bytes()))});
                    } else if fault == "current_pin" {
                        current["connections"][0]["profiles"][0]["sha256"] = json!("0".repeat(64));
                    } else {
                        current["metadata"][0]["sha256"] = json!("0".repeat(64));
                    }
                    attempted = root.path().join(format!("rejected-{fault}.json"));
                    fs::write(&attempted, serde_json::to_vec_pretty(&current)?)?;
                }
                let context =
                    ConfigValidationContext::new(None, root.path().join("unused-platform"));
                let (_stop, shutdown) = watch::channel(false);
                let error = eewd::development_regional::run_with_predecessor(
                    &attempted,
                    &context,
                    producer()?,
                    Arc::new(SystemClock::new()),
                    shutdown,
                    true,
                    Some(eewd::development_regional::PredecessorInput {
                        result: altered_path,
                        sha256: hash,
                    }),
                )
                .await
                .expect_err("unverified progress must not initialize a provider run");
                let expected = match fault {
                    "witness_missing" => "closed progress witnesses are missing",
                    "witness_count" => "frontier witness count differs",
                    "witness_duplicate" => "duplicate predecessor frontier witness",
                    "witness_progress" => "frontier witness progress differs",
                    "witness_receipt" => "frontier witness capture receipt differs",
                    "witness_relative" => "witness raw directory must be absolute",
                    "witness_unavailable" | "witness_wrong_record" | "witness_future" => {
                        "frontier witness"
                    }
                    "pin" => "result SHA-256 mismatch",
                    "status" => "did not stop",
                    "configuration" => "native configuration",
                    "duplicate" => "duplicate predecessor group",
                    "missing_progress" => "frame progress is missing",
                    "runtime_station" => "runtime station differs",
                    "current_disabled" => "current provider disabled",
                    "current_pin" => "profile SHA-256 mismatch",
                    "metadata_change" => "metadata pins or provenance differ",
                    _ => "no verified raw-coverage witness",
                };
                assert!(error.to_string().contains(expected), "{fault}: {error:#}");
                for connection in ["a", "b"] {
                    assert!(
                        !root
                            .path()
                            .join(format!(
                                "runs/{}-{connection}",
                                prefix.ok_or("successor prefix")?
                            ))
                            .exists()
                    );
                }
                assert!(
                    tokio::time::timeout(std::time::Duration::from_millis(20), a.accept())
                        .await
                        .is_err()
                );
                assert!(
                    tokio::time::timeout(std::time::Duration::from_millis(20), b.accept())
                        .await
                        .is_err()
                );
                assert_eq!(
                    format!("{:x}", Sha256::digest(fs::read(previous)?)),
                    *original_hash
                );
            }
        }
        if stage == 2 {
            // Cold results retain every provider root, so immutable profile copies
            // remain readable when the old external input paths disappear.
            let old: Value = serde_json::from_slice(&fs::read(&previous_descriptor)?)?;
            for (connection_index, connection) in old["connections"]
                .as_array()
                .ok_or("connections")?
                .iter()
                .enumerate()
            {
                for (index, profile) in connection["profiles"]
                    .as_array()
                    .ok_or("profiles")?
                    .iter()
                    .enumerate()
                {
                    fs::rename(
                        profile["path"].as_str().ok_or("profile path")?,
                        root.path()
                            .join(format!("moved-{connection_index}-{index}.toml")),
                    )?;
                }
            }
        }
        let mut peers = Vec::new();
        for (provider_index, (listener, stations)) in
            [(a.clone(), &STATIONS[..3]), (b.clone(), &STATIONS[3..])]
                .into_iter()
                .enumerate()
        {
            let quiet = stage == 1 && provider_index == 0;
            let input = if quiet {
                Vec::new()
            } else if stage == 0 {
                frames(stations, 2)?
            } else {
                let mut input = Vec::new();
                for (ordinal, second) in [0, u8::try_from(stage + 1)?].into_iter().enumerate() {
                    for station in stations {
                        for (index, channel) in CHANNELS.iter().enumerate() {
                            input.push(frame(
                                station,
                                channel,
                                second,
                                u64::try_from(ordinal * 3 + index + 1)?,
                                0,
                            )?);
                        }
                    }
                }
                input
            };
            peers.push(tokio::spawn(async move {
                let mut commands = Vec::new();
                for _ in 0..if quiet { 3 } else { 1 } {
                    let (mut stream, _) = listener.accept().await?;
                    commands = negotiate(&mut stream).await?;
                    for frame in &input {
                        stream.write_all(frame).await?;
                    }
                }
                Ok::<_, PeerError>(commands)
            }));
        }
        daemon_process_profile(
            &path,
            predecessor
                .as_ref()
                .map(|(path, hash)| (path.as_path(), hash.as_str())),
            &root.path().join(format!("process-{stage}")),
            false,
            None,
            stage == 3,
        )
        .await?;
        for peer in peers {
            peer.await?.map_err(|error| error.to_string())?;
        }
        let run_name = prefix.map_or_else(|| "a".to_owned(), |prefix| format!("{prefix}-a"));
        let result_path = root.path().join("runs").join(run_name).join("result.json");
        let bytes = fs::read(&result_path)?;
        let result: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(
            result["schema_version"],
            if stage == 0 {
                "eew.development-regional.result/2"
            } else {
                "eew.development-regional.result/4"
            }
        );
        if stage == 3 {
            assert_eq!(
                result["verified_station_motion"]["journal_terminal_state"],
                "closed"
            );
            assert_eq!(
                result["verified_station_motion"]["motion_state_restored"],
                false
            );
            for station in result["stations"].as_array().ok_or("motion stations")? {
                assert_eq!(station["runtime"]["motion"]["windows"], 1);
                assert_eq!(station["runtime"]["motion"]["expiry_products"], 1);
            }
        }
        assert_eq!(result["status"], "stopped");
        assert_eq!(result["warning_capability"], false);
        let rows = if stage > 0 {
            verified_cold_journal(result_path.parent().ok_or("run root")?, &result)?
        } else {
            Vec::new()
        };
        let mut restored_late = 0;
        let mut deadline_late = 0;
        for station in result["stations"].as_array().ok_or("stations")? {
            let quiet = stage == 1 && station["selected_connection"] == "a";
            assert_eq!(
                station["runtime"]["processing"]["frames_consumed"],
                if quiet {
                    0
                } else if stage == 0 {
                    2
                } else {
                    1
                }
            );
            assert!(station["runtime"]["processing"]["failure"].is_null());
            let working = &station["runtime"]["working_state"];
            assert_eq!(
                working["closed_progress"]
                    .as_array()
                    .ok_or("progress")?
                    .len(),
                1
            );
            if stage > 0 {
                assert_eq!(working["restored_frontiers"], 1);
                assert_eq!(working["signal_history_restored"], false);
                let (old, new) = verify_resumed_closed_time(station, &rows, stage, quiet)?;
                restored_late += old;
                deadline_late += new;
            }
        }
        if let Some((previous, hash)) = &predecessor {
            assert_eq!(format!("{:x}", Sha256::digest(fs::read(previous)?)), *hash);
            assert_eq!(result["predecessor"]["restored_frontiers"], 6);
            assert_eq!(
                result["predecessor"]["verified_raw_records"],
                if stage == 2 { 18 } else { 36 }
            );
            assert_eq!(result["predecessor"]["old_monotonic_clock_restored"], false);
            assert_eq!(result["predecessor"]["provider_resume_restored"], false);
            assert_eq!(result["predecessor"]["crash_tail_recovered"], false);
            let witnesses = result["closed_progress_witnesses"]
                .as_array()
                .ok_or("witnesses")?;
            assert_eq!(witnesses.len(), 6);
            for witness in witnesses {
                let station = witness["frontier"]["group"]["station"]
                    .as_str()
                    .ok_or("witness station")?;
                let selected = if STATIONS[..3].contains(&station) {
                    "a"
                } else {
                    "b"
                };
                let witness_run = if stage == 1 && selected == "a" {
                    "a".to_owned()
                } else {
                    format!("{}-{selected}", prefix.ok_or("prefix")?)
                };
                assert_eq!(
                    witness["raw_directory"],
                    json!(root.path().join("runs").join(witness_run).join("raw"))
                );
            }
            assert_eq!(restored_late, if stage == 1 { 9 } else { 18 });
            assert_eq!(
                rows.iter()
                    .filter(
                        |line| line["input_observation"]["disposition"]["disposition"] == "late"
                    )
                    .count(),
                restored_late + deadline_late
            );
        }
        predecessor = if stage == 2 {
            // Authored v3 compatibility snapshot: this generation has a current
            // raw witness for every frontier, as the released reader requires.
            let mut legacy = result.clone();
            legacy["schema_version"] = json!("eew.development-regional.result/3");
            legacy
                .as_object_mut()
                .ok_or("legacy object")?
                .remove("closed_progress_witnesses");
            let legacy_path = result_path.with_file_name("authored-legacy-v3-result.json");
            let legacy_bytes = serde_json::to_vec(&legacy)?;
            fs::write(&legacy_path, &legacy_bytes)?;
            Some((legacy_path, format!("{:x}", Sha256::digest(&legacy_bytes))))
        } else {
            Some((result_path, format!("{:x}", Sha256::digest(&bytes))))
        };
        previous_descriptor = path;
        previous_prefix = prefix;
    }
    Ok(())
}

fn verify_resumed_closed_time(
    station: &Value,
    rows: &[Value],
    stage: usize,
    quiet: bool,
) -> Result<(usize, usize), Box<dyn Error>> {
    let name = station["station"]
        .as_str()
        .ok_or("restored station identity")?;
    assert!(STATIONS.contains(&name));
    let selected_a = STATIONS[..3].contains(&name);
    let connection = if selected_a { "a" } else { "b" };
    assert_eq!(station["selected_connection"], connection);
    let belongs = |row: &Value| row["network"] == "XF" && row["station"] == name;
    let restored = rows
        .iter()
        .find(|row| row["record_type"] == "closed_progress_restored" && belongs(row))
        .ok_or("restored station frontier")?;
    let [old] = restored["closed_progress"]
        .as_array()
        .ok_or("restored progress")?
        .as_slice()
    else {
        return Err("expected one restored station frontier".into());
    };
    // Connection a carried stage 0's frontier unchanged through the quiet
    // stage 1. Every other active station finalized the preceding stage.
    let previous_second = u8::try_from(if stage == 2 && selected_a { 1 } else { stage })?;
    let previous_frontier = cold_fixture_sample_start(previous_second)?;
    assert_eq!(old["finalized_through_start_utc"], previous_frontier);
    let working = &station["runtime"]["working_state"];
    let [closed] = working["closed_progress"]
        .as_array()
        .ok_or("current progress")?
        .as_slice()
    else {
        return Err("expected one current station frontier".into());
    };
    assert_eq!(closed["group"], old["group"]);
    let delivered = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row["record_type"] == "station_delivery" && belongs(row))
        .collect::<Vec<_>>();
    if quiet {
        assert_eq!(closed, old);
        assert!(delivered.is_empty());
        assert_eq!(working["late_or_duplicate_inputs_withheld"], 0);
        return Ok((0, 0));
    }
    assert_eq!(delivered.len(), CHANNELS.len() * 2);
    assert!(
        delivered
            .iter()
            .all(|(_, row)| row["connection"] == connection)
    );
    let (old_records, new_records) = delivered.split_at(CHANNELS.len());
    let old_late = verify_cold_window_records(name, 0, 1, old_records, Some(previous_frontier))?;
    assert_eq!(old_late, CHANNELS.len());
    let fresh_second = u8::try_from(stage + 1)?;
    let deadline_late =
        verify_cold_window_records(name, fresh_second, CHANNELS.len() + 1, new_records, None)?;
    assert_eq!(
        closed["finalized_through_start_utc"],
        cold_fixture_sample_start(fresh_second)?
    );
    assert_eq!(
        working["late_or_duplicate_inputs_withheld"],
        old_late + deadline_late
    );
    if deadline_late > 0 {
        assert_eq!(station["runtime"]["processing"]["frames_available"], 0);
    }
    Ok((old_late, deadline_late))
}

#[tokio::test]
async fn real_daemon_connections_keep_durable_identity_and_scope_provider_failure()
-> Result<(), Box<dyn Error>> {
    run_daemon_case(false, false, None, false, None).await
}

#[tokio::test]
async fn explicit_working_policy_uses_the_actual_provider_consumer_without_restart_authority()
-> Result<(), Box<dyn Error>> {
    run_daemon_case(true, false, None, false, None).await
}

#[tokio::test]
async fn real_acquisition_reports_shadow_dsp_and_real_capture_outcomes()
-> Result<(), Box<dyn Error>> {
    run_daemon_case(false, true, None, false, None).await
}

#[tokio::test]
async fn both_regional_journals_rotate_without_changing_capture_or_science_routes()
-> Result<(), Box<dyn Error>> {
    run_daemon_case(false, true, Some(64 * 1024), false, None).await
}

#[tokio::test]
async fn verified_motion_journal_withdraws_the_confirmed_generation_only()
-> Result<(), Box<dyn Error>> {
    run_daemon_case(true, false, None, true, None).await
}

#[tokio::test]
async fn verified_regional_direct_motion_retains_station_lineage_and_scopes_pressure()
-> Result<(), Box<dyn Error>> {
    for comparisons in [100_000, 18] {
        run_daemon_case(true, false, None, true, Some(comparisons)).await?;
    }
    Ok(())
}

#[derive(Default)]
struct StationDeliveryProgress {
    bytes: u64,
    deliveries: usize,
    line: String,
}

impl StationDeliveryProgress {
    fn observe(&mut self, path: &Path) -> Result<(), PeerError> {
        use std::io::{BufRead, BufReader, ErrorKind, Seek, SeekFrom};

        let file = match fs::File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        let mut reader = BufReader::new(file);
        reader.seek(SeekFrom::Start(self.bytes))?;
        loop {
            self.line.clear();
            let read = reader.read_line(&mut self.line)?;
            if !self.line.ends_with('\n') {
                break;
            }
            self.bytes += u64::try_from(read)?;
            self.deliveries +=
                usize::from(self.line.contains("\"record_type\":\"station_delivery\""));
        }
        Ok(())
    }

    async fn wait(&mut self, path: &Path, expected: usize) -> Result<(), PeerError> {
        use std::time::Duration;

        tokio::time::timeout(Duration::from_secs(6), async {
            loop {
                self.observe(path)?;
                if self.deliveries >= expected {
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .map_err(|_| {
            format!(
                "station journal reached {} of {expected} expected deliveries",
                self.deliveries
            )
        })?
    }
}

#[tokio::test]
#[ignore = "explicit authored loopback at the maximum physical station count"]
#[expect(
    clippy::print_stdout,
    reason = "the opt-in run reports counted engineering evidence"
)]
async fn finite_provider_workers_keep_all_supported_physical_stations() -> Result<(), Box<dyn Error>>
{
    use eewd::regional_station::MAX_REGIONAL_STATIONS;
    use std::time::Duration;

    const SECONDS: u8 = 4;
    let root = TempDir::new()?;
    let a = TcpListener::bind("127.0.0.1:0").await?;
    let b = TcpListener::bind("127.0.0.1:0").await?;
    let owners = (1..=MAX_REGIONAL_STATIONS)
        .map(|n| format!("REG{n:02}"))
        .collect::<Vec<_>>();
    let owners = owners.iter().map(String::as_str).collect::<Vec<_>>();
    let metadata = regional_fixture::metadata_for_stations(
        "2000",
        "Authored regional transport scale fixture",
        owners.iter().map(|station| (*station, (34.0, -118.0))),
    );
    let path = pooled_descriptor(
        root.path(),
        a.local_addr()?.port(),
        b.local_addr()?.port(),
        &owners,
        &metadata,
    )?;
    for (old, new) in [
        ("max_records = 18", "max_records = 390"),
        ("max_file_count = 64", "max_file_count = 1024"),
        (
            "max_original_payload_bytes = 32768",
            "max_original_payload_bytes = 1048576",
        ),
        (
            "max_finalized_bytes = 1048576",
            "max_finalized_bytes = 4194304",
        ),
        ("max_duration_millis = 5000", "max_duration_millis = 60000"),
    ] {
        replace_profile_limits(&path, old, new)?;
    }
    select_source_receiver_transition(
        root.path(),
        &path,
        &metadata,
        "2017-01-10T00:00:02Z",
        "authored.regional.full-receiver-retention",
    )?;
    let half = owners.len() / 2;
    let input_a = frames(&owners[..half], SECONDS)?;
    let input_b = frames(&owners[half..], SECONDS)?;
    let input_count = input_a.len() + input_b.len();
    let journal = root.path().join("runs/a/regional.jsonl");
    let peer_journal = journal.clone();
    let (stop, shutdown) = watch::channel(false);
    let peer = tokio::spawn(async move {
        let ((mut a, _), (mut b, _)) = tokio::try_join!(a.accept(), b.accept())?;
        let (a_commands, b_commands) = tokio::try_join!(negotiate(&mut a), negotiate(&mut b))?;
        for commands in [a_commands, b_commands] {
            if commands
                .iter()
                .filter(|command| command.starts_with("STATION XF_REG"))
                .count()
                != half
                || commands
                    .iter()
                    .filter(|command| command.starts_with("SELECT 00_H_H_"))
                    .count()
                    != half * 3
            {
                return Err("pooled loopback did not negotiate every station and selector".into());
            }
        }
        let mut sent = 0;
        let mut progress = StationDeliveryProgress::default();
        for (a_chunk, b_chunk) in input_a.chunks(9).zip(input_b.chunks(9)) {
            for (a_frame, b_frame) in a_chunk.iter().zip(b_chunk) {
                tokio::try_join!(a.write_all(a_frame), b.write_all(b_frame))?;
                sent += 2;
            }
            progress.wait(&peer_journal, sent).await?;
        }
        if sent != input_count {
            return Err("authored records not all sent".into());
        }
        stop.send_replace(true);
        let mut a_buffer = [0];
        let mut b_buffer = [0];
        let closed = tokio::time::timeout(Duration::from_secs(8), async {
            tokio::try_join!(a.read(&mut a_buffer), b.read(&mut b_buffer))
        })
        .await??;
        if closed != (0, 0) {
            return Err("pooled run emitted unexpected bytes during shutdown".into());
        }
        Ok::<_, PeerError>(())
    });
    let context = ConfigValidationContext::new(None, root.path().join("unused-platform"));
    let began = std::time::Instant::now();
    let result = eewd::development_regional::run_with_options(
        &path,
        &context,
        producer()?,
        Arc::new(SystemClock::new()),
        shutdown,
        eewd::development_regional::RegionalRunOptions {
            working_retirement: true,
            station_motion: true,
            ..Default::default()
        },
    )
    .await?;
    if let Err(error) = peer.await? {
        return Err(format!("{error}; acquisition {}", result["connections"]).into());
    }
    assert_eq!(result["status"], "stopped", "{result:#}");
    assert_eq!(
        result["verified_station_motion"]["journal_terminal_state"],
        "closed"
    );
    for connection in result["connections"].as_array().ok_or("connections")? {
        assert_eq!(connection["read_back_verified_records"], input_count / 2);
    }
    let stations = result["stations"].as_array().ok_or("stations")?;
    assert_eq!(stations.len(), owners.len());
    let source = &result["verified_source"];
    assert_eq!(source["journal_terminal_state"], "closed", "{source:#}");
    assert!(source["failure"].is_null(), "{source:#}");
    assert_eq!(source["processing"]["registered_epochs"], owners.len() * 3);
    assert_eq!(source["refused_batches"], 0);
    assert_eq!(source["unprocessed_accepted_batches"], 0);
    let retired = fs::read_to_string(journal)?
        .lines()
        .filter(|line| line.contains("\"record_type\":\"metadata_group_retired\""))
        .count();
    assert_eq!(retired, owners.len());
    let mut maximum_queue_age = 0;
    let mut motion_windows = 0;
    for station in stations {
        assert_eq!(
            station["counters"]["processed_records"],
            u64::from(SECONDS) * 3
        );
        assert_eq!(station["counters"]["queue_drops"], 0);
        assert_eq!(station["journal_admitted_motion_heads"], 0);
        assert!(station["runtime"]["runtime_failure"].is_null());
        let windows = station["runtime"]["motion"]["windows"]
            .as_u64()
            .ok_or("motion windows")?;
        assert!(windows > 0);
        motion_windows += windows;
        maximum_queue_age = maximum_queue_age.max(
            station["counters"]["maximum_queue_residence_nanos"]
                .as_u64()
                .ok_or("queue age")?,
        );
    }
    println!(
        "{}",
        json!({
            "authored_stations":stations.len(),"loopback_connections":2,
            "original_authored_records":input_count,"station_motion_windows":motion_windows,
        "retired_receiver_groups":retired,"current_source_receiver_epochs":source["processing"]["registered_epochs"],
            "peak_station_queue_residence_nanos":maximum_queue_age,"wall_ms":began.elapsed().as_millis(),
            "provider_contacted":false,"warning_capability":false,
        })
    );
    Ok(())
}

async fn wait_for_standby_row(
    journal: &Path,
    kind: &str,
    status: Option<&str>,
) -> Result<Value, PeerError> {
    let row = tokio::time::timeout(std::time::Duration::from_secs(7), async {
        loop {
            if let Some(row) = fs::read_to_string(journal).ok().and_then(|rows| {
                rows.lines()
                    .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                    .find(|row| {
                        row["record_type"] == kind
                            && status.is_none_or(|wanted| row["proof"]["status"] == wanted)
                    })
            }) {
                return row;
            }
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        }
    })
    .await
    .map_err(|_| format!("standby journal did not emit {kind} ({status:?})"))?;
    Ok(row)
}

#[tokio::test]
async fn verified_standby_recovers_only_after_actual_loss_and_matching_channel_overlap()
-> Result<(), Box<dyn Error>> {
    use std::time::Duration;

    #[derive(PartialEq, Eq)]
    enum AheadPacket {
        AfterOverlap,
        BeforeOverlap,
        BeforePrimaryAdvance,
    }
    use AheadPacket::{AfterOverlap, BeforeOverlap, BeforePrimaryAdvance};

    for (conflicting, renew_session, ahead_order) in [
        (false, false, AfterOverlap),
        (true, false, AfterOverlap),
        (false, true, AfterOverlap),
        (false, false, BeforeOverlap),
        (true, false, BeforeOverlap),
        (false, false, BeforePrimaryAdvance),
        (true, false, BeforePrimaryAdvance),
    ] {
        let ahead_first = ahead_order != AfterOverlap;
        let advance_primary_after_ahead = ahead_order == BeforePrimaryAdvance;
        let root = TempDir::new()?;
        let primary = TcpListener::bind("127.0.0.1:0").await?;
        let standby = TcpListener::bind("127.0.0.1:0").await?;
        let primary_station = STATIONS[0];
        let healthy_station = STATIONS[3];
        let b_port = standby.local_addr()?.port();
        let path = pooled_descriptor(
            root.path(),
            primary.local_addr()?.port(),
            b_port,
            &[primary_station, healthy_station],
            &metadata("2000", "Authored two-provider cold handover"),
        )?;
        let mut config: Value = serde_json::from_slice(&fs::read(&path)?)?;
        config["connections"][1]["profiles"]
            .as_array_mut()
            .ok_or("standby profiles")?
            .push(profile(root.path(), "b", primary_station, b_port)?);
        config["verified_standbys"] =
            json!([{"network":"XF","station":primary_station,"connection":"b"}]);
        // This fixture requires a complete primary overlap reference. Each
        // component waits for real disk verification before reaching assembly.
        let triplets = [primary_station, healthy_station].map(|station| {
            CHANNELS.map(|channel| format!("FDSN:XF_{station}_00_H_H_{}", &channel[2..]))
        });
        config["verified_station_assembly"] = json!({
            "maximum_wait_nanos": 2_000_000_000_u64,
            "release": "complete_triplet_or_deadline",
            "triplets": triplets,
        });
        fs::write(&path, serde_json::to_vec(&config)?)?;
        replace_profile_limits(
            &path,
            "max_duration_millis = 5000",
            "max_duration_millis = 20000",
        )?;
        replace_profile_limits(&path, "frame_timeout_ms = 5000", "frame_timeout_ms = 15000")?;
        if renew_session {
            replace_profile_limits(&path, "max_records = 18", "max_records = 32")?;
            replace_profile_limits(&path, "max_file_count = 64", "max_file_count = 128")?;
        }

        let primary_frames = frames(&[primary_station], 2)?;
        let healthy_frames = frames(&[healthy_station], 2)?;
        let (ahead_sequence, overlap_sequence) = if ahead_first { (1, 2) } else { (4, 1) };
        let overlap = CHANNELS
            .iter()
            .enumerate()
            .map(|(ordinal, channel)| {
                let change = if conflicting && ordinal == 0 { 17 } else { 0 };
                frame(
                    primary_station,
                    channel,
                    1,
                    u64::try_from(ordinal)? + overlap_sequence,
                    change,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        // Sample-time order can differ from the strictly increasing wire sequence.
        let ahead = frame(primary_station, CHANNELS[0], 2, ahead_sequence, 29)?;
        let stale = frame(primary_station, "HHZ", 0, 5, 0)?;
        let mut future = Vec::new();
        for second in 2..4 {
            for (ordinal, channel) in CHANNELS.iter().enumerate() {
                let sequence = u64::from(second - 2) * 3 + u64::try_from(ordinal)? + 6;
                future.push(frame(primary_station, channel, second, sequence, 0)?);
            }
        }
        let early_new_session = frame(primary_station, "HHZ", 4, 12, 0)?;
        let renewed_overlap = CHANNELS
            .iter()
            .enumerate()
            .map(|(ordinal, channel)| {
                frame(primary_station, channel, 3, u64::try_from(ordinal)? + 13, 0)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let renewed_late = frame(primary_station, "HHZ", 2, 16, 0)?;
        let renewed_fresh = CHANNELS
            .iter()
            .enumerate()
            .map(|(ordinal, channel)| {
                frame(primary_station, channel, 4, u64::try_from(ordinal)? + 17, 0)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let journal = root.path().join("runs/a/regional.jsonl");
        let observed = journal.clone();
        let (stop, shutdown) = watch::channel(false);
        let peer = tokio::spawn(async move {
            let ((mut a, _), (mut b, _)) = tokio::try_join!(primary.accept(), standby.accept())?;
            tokio::try_join!(negotiate(&mut a), negotiate(&mut b))?;
            for packet in &primary_frames[..3] {
                a.write_all(packet).await?;
            }
            wait_for_station_motion(&observed, &[primary_station]).await?;
            let mut progress = StationDeliveryProgress::default();
            if advance_primary_after_ahead {
                b.write_all(&ahead).await?;
                progress.wait(&observed, 4).await?;
            }
            for packet in &primary_frames[3..] {
                a.write_all(packet).await?;
            }
            progress
                .wait(&observed, 6 + usize::from(advance_primary_after_ahead))
                .await?;
            for packet in &healthy_frames[..3] {
                b.write_all(packet).await?;
            }
            if ahead_first && !advance_primary_after_ahead {
                b.write_all(&ahead).await?;
                progress.wait(&observed, 10).await?;
            }
            for packet in &overlap {
                b.write_all(packet).await?;
            }
            if !ahead_first {
                progress.wait(&observed, 12).await?;
                b.write_all(&ahead).await?;
            }
            progress.wait(&observed, 13).await?;
            a.shutdown().await?;
            let handover = wait_for_standby_row(&observed, "connection_replacement", None).await?;
            assert_eq!(handover["station"], primary_station);
            assert_eq!(handover["previous_connection"], "a");
            assert_eq!(handover["replacement_connection"], "b");
            if conflicting {
                assert_eq!(handover["status"], "withheld", "{handover:#}");
                assert_eq!(handover["reason"], "replacement_occurrence_conflicts");
            } else {
                assert_eq!(handover["status"], "selected", "{handover:#}");
            }
            b.write_all(&stale).await?;
            for packet in future.iter().chain(&healthy_frames[3..]) {
                b.write_all(packet).await?;
            }
            progress
                .wait(&observed, if conflicting { 23 } else { 22 })
                .await?;
            if renew_session {
                // Let the standby close its own native time before the second
                // transport loss, then open a distinct session on that endpoint.
                tokio::time::sleep(Duration::from_millis(350)).await;
                b.shutdown().await?;
                drop(b);
                wait_for_standby_row(&observed, "standby_session_unverified", None).await?;
                (b, _) = tokio::time::timeout(Duration::from_secs(7), standby.accept()).await??;
                negotiate(&mut b).await?;
                b.write_all(&early_new_session).await?;
                for packet in &renewed_overlap {
                    b.write_all(packet).await?;
                }
                wait_for_standby_row(&observed, "standby_session_overlap", Some("renewed")).await?;
                b.write_all(&renewed_late).await?;
                for packet in &renewed_fresh {
                    b.write_all(packet).await?;
                }
                progress.wait(&observed, 25).await?;
            }
            stop.send_replace(true);
            if matches!(
                tokio::time::timeout(Duration::from_secs(2), b.read_u8()).await,
                Ok(Ok(_))
            ) {
                return Err("unexpected standby protocol data after stop".into());
            }
            Ok::<_, PeerError>(())
        });
        let context = ConfigValidationContext::new(None, root.path().join("unused-platform"));
        let result = eewd::development_regional::run_with_options(
            &path,
            &context,
            producer()?,
            Arc::new(SystemClock::new()),
            shutdown,
            eewd::development_regional::RegionalRunOptions {
                working_retirement: true,
                station_motion: true,
                ..Default::default()
            },
        )
        .await?;
        peer.await?.map_err(|e| e.to_string())?;
        assert_eq!(result["status"], "stopped", "{result:#}");
        let connections = result["connections"].as_array().ok_or("connections")?;
        let verified = |name: &str| {
            connections
                .iter()
                .find(|report| report["connection"] == name)
                .and_then(|report| report["read_back_verified_records"].as_u64())
        };
        let b_expected = if renew_session { 25 } else { 17 };
        assert_eq!(verified("a"), Some(6));
        assert_eq!(verified("b"), Some(b_expected));
        let a_capture = verify_capture_directory(&FilesystemCaptureStorage::open_existing(
            root.path().join("runs/a/raw"),
        )?)?;
        let b_capture = verify_capture_directory(&FilesystemCaptureStorage::open_existing(
            root.path().join("runs/b/raw"),
        )?)?;
        assert_eq!(a_capture.len(), 6);
        assert_eq!(b_capture.len(), usize::try_from(b_expected)?);
        let rows = verified_cold_journal(journal.parent().ok_or("run root")?, &result)?;
        let delivered = rows
            .iter()
            .filter(|row| row["record_type"] == "station_delivery")
            .count();
        assert_eq!(
            delivered,
            if renew_session {
                25
            } else if conflicting {
                23
            } else {
                22
            }
        );
        let handover = rows
            .iter()
            .position(|row| row["record_type"] == "connection_replacement")
            .ok_or("standby decision")?;
        let event = &rows[handover];
        assert_eq!(event["station"], primary_station);
        assert_eq!(event["previous_connection"], "a");
        assert_eq!(event["replacement_connection"], "b");
        assert_eq!(event["sample_loss"], "unknown");
        assert_eq!(event["signal_history_restored"], false);
        assert_eq!(event["standby_transport_generation"], 0);
        let loss_index = rows[..handover]
            .iter()
            .position(|row| {
                row["record_type"] == "capture_event"
                    && row["connection"] == "a"
                    && row["capture_event"]["event"] == "transport_failure"
            })
            .ok_or("selected transport loss observation")?;
        let loss = &rows[loss_index];
        let standby_delivery = |sequence| {
            rows[..loss_index].iter().enumerate().find(|(_, row)| {
                row["record_type"] == "station_delivery"
                    && row["station"] == primary_station
                    && row["connection"] == "b"
                    && row["normalization"]["transport_sequence"] == sequence
            })
        };
        let (ahead_index, ahead) = standby_delivery(ahead_sequence)
            .ok_or("standby ahead input before selected transport loss")?;
        assert_eq!(ahead["disposition"], "unproved_redundant");
        assert_eq!(ahead["generation"], 0);
        let (overlap_index, overlap_standby) = standby_delivery(overlap_sequence)
            .ok_or("standby comparison before selected transport loss")?;
        assert_eq!(ahead_index < overlap_index, ahead_first);
        if advance_primary_after_ahead {
            let (selected_index, _) = rows[..loss_index]
                .iter()
                .enumerate()
                .find(|(_, row)| {
                    row["record_type"] == "station_delivery"
                        && row["station"] == primary_station
                        && row["connection"] == "a"
                        && row["normalization"]["canonical_source"]
                            == overlap_standby["normalization"]["canonical_source"]
                        && row["normalization"]["record_start_utc"]
                            == overlap_standby["normalization"]["record_start_utc"]
                })
                .ok_or("new selected primary receipt")?;
            assert!(ahead_index < selected_index && selected_index < overlap_index);
        }
        if ahead_first {
            assert_eq!(overlap_standby["sequence"]["kind"], "contiguous");
            assert_eq!(overlap_standby["sequence"]["previous"], ahead_sequence);
        }
        assert_eq!(
            overlap_standby["disposition"],
            if conflicting {
                "conflicting_redundant"
            } else {
                "equivalent_redundant"
            }
        );
        for key in [
            "canonical_source",
            "provider_id",
            "endpoint_id",
            "session_id",
            "metadata_snapshot_sha256",
            "metadata_epoch_sha256",
        ] {
            assert_eq!(
                overlap_standby["normalization"][key],
                ahead["normalization"][key]
            );
        }
        assert_eq!(
            overlap_standby["normalization"]["record_end_exclusive_utc"],
            ahead["normalization"]["record_start_utc"]
        );
        assert!(
            !rows[..loss_index].iter().any(|row| row["connection"] == "b"
                && row["capture_event"]["event"] == "transport_failure")
        );
        assert!(b_capture.iter().any(|entry| ahead["capture"]["record_id"]
            == entry.receipt().record_id
            && ahead["capture"]["manifest_sha256"] == entry.receipt().manifest_sha256));
        let observed = loss["loss_observed_at"]["monotonic"]
            .as_u64()
            .ok_or("loss clock")?;
        assert!(loss["loss_observed_at"]["utc"].is_i64());
        assert_eq!(loss["sample_loss"], "unknown");
        let prior = rows[..loss_index]
            .iter()
            .rev()
            .find(|row| row["record_type"] == "station_delivery" && row["connection"] == "a")
            .ok_or("last processed primary delivery")?;
        assert!(
            observed
                >= prior["processing_started_at"]["monotonic"]
                    .as_u64()
                    .ok_or("processing clock")?
        );
        let after = &rows[handover + 1..];
        assert!(
            !after
                .iter()
                .any(|row| row["record_type"] == "station_delivery"
                    && row["capture"]["record_id"] == ahead["capture"]["record_id"])
        );
        assert!(after.iter().any(|row| {
            row["record_type"] == "station_delivery"
                && row["station"] == healthy_station
                && row["disposition"] == "processed"
                && row["generation"] == 0
        }));
        let station = result["stations"]
            .as_array()
            .ok_or("stations")?
            .iter()
            .find(|station| station["station"] == primary_station)
            .ok_or("standby station")?;
        if conflicting {
            assert_eq!(event["status"], "withheld");
            assert_eq!(event["reason"], "replacement_occurrence_conflicts");
            assert_eq!(station["selected_connection"], "a");
            assert!(!after.iter().any(|row| row["station"] == primary_station
                && row["connection"] == "b"
                && row["disposition"] == "processed"));
        } else {
            assert_eq!(event["status"], "selected");
            assert_eq!(station["selected_connection"], "b");
            let proofs = event["channel_proofs"]
                .as_array()
                .ok_or("all channel proofs")?;
            assert_eq!(proofs.len(), 3);
            for proof in proofs {
                assert_eq!(
                    proof["selected"]["sample_bits_sha256"],
                    proof["replacement"]["sample_bits_sha256"]
                );
                assert_eq!(proof["selected"]["provider"], "authored-a");
                assert_eq!(proof["replacement"]["provider"], "authored-b");
                verify_standby_witness_receipt(&proof["selected"], &a_capture)?;
                verify_standby_witness_receipt(&proof["replacement"], &b_capture)?;
            }
            assert!(proofs.iter().any(|proof| {
                proof["replacement"]["record_id"] == overlap_standby["capture"]["record_id"]
                    && proof["replacement"]["manifest_sha256"]
                        == overlap_standby["capture"]["manifest_sha256"]
            }));
            assert!(after.iter().any(|row| {
                row["record_type"] == "standby_input_withheld"
                    && row["connection"] == "b"
                    && row["normalization"]["transport_sequence"] == 5
                    && row["withheld"]["reason"] == "overlaps_closed_physical_progress"
            }));
            assert_eq!(
                after
                    .iter()
                    .filter(|row| {
                        row["record_type"] == "station_delivery"
                            && row["station"] == primary_station
                            && row["connection"] == "b"
                            && row["disposition"] == "processed"
                    })
                    .count(),
                if renew_session { 9 } else { 6 }
            );
        }
        if renew_session {
            let index = after
                .iter()
                .position(|row| row["proof"]["status"] == "renewed")
                .ok_or("confirmed standby session renewal")?;
            let proof = after[index]["proof"]["channel_proofs"]
                .as_array()
                .ok_or("renewal channel proofs")?;
            assert_eq!(proof.len(), 3);
            for channel in proof {
                let old = &channel["selected"];
                let new = &channel["replacement"];
                assert_eq!(old["provider"], "authored-b");
                assert_eq!(old["endpoint"], new["endpoint"]);
                assert_ne!(old["transport_session"], new["transport_session"]);
                assert_eq!(old["sample_bits_sha256"], new["sample_bits_sha256"]);
                verify_standby_witness_receipt(old, &b_capture)?;
                verify_standby_witness_receipt(new, &b_capture)?;
            }
            assert!(
                after[..index]
                    .iter()
                    .any(|row| row["record_type"] == "standby_session_overlap"
                        && row["normalization"]["transport_sequence"] == 12
                        && row["proof"]["reason"] == "standby_session_overlap_unproved")
            );
            assert!(
                after[index + 1..]
                    .iter()
                    .any(|row| row["record_type"] == "standby_input_withheld"
                        && row["normalization"]["transport_sequence"] == 16
                        && row["withheld"]["reason"] == "overlaps_closed_physical_progress")
            );
            assert_eq!(
                after[index + 1..]
                    .iter()
                    .filter(|row| row["record_type"] == "station_delivery"
                        && row["station"] == primary_station
                        && row["disposition"] == "processed")
                    .count(),
                3
            );
        }
    }
    Ok(())
}

fn verify_standby_witness_receipt(
    witness: &Value,
    captures: &[eew_capture::VerifiedCapture],
) -> Result<(), Box<dyn Error>> {
    let parent = captures
        .iter()
        .find(|capture| witness["record_id"] == capture.receipt().record_id)
        .ok_or("standby proof parent is absent from verified capture")?;
    assert_eq!(witness["manifest_sha256"], parent.receipt().manifest_sha256);
    assert_eq!(witness["payload_sha256"], parent.receipt().payload_sha256);
    Ok(())
}

#[tokio::test]
async fn verified_physical_triplet_releases_complete_input_and_expires_during_socket_silence()
-> Result<(), Box<dyn Error>> {
    let root = TempDir::new()?;
    let listener = Arc::new(TcpListener::bind("127.0.0.1:0").await?);
    let port = listener.local_addr()?.port();
    let path = descriptor(root.path(), port, port)?;
    let mut config: Value = serde_json::from_slice(&fs::read(&path)?)?;
    config["connections"].as_array_mut().unwrap().truncate(1);
    config["connections"][0]["profiles"]
        .as_array_mut()
        .unwrap()
        .truncate(1);
    config["stations"].as_array_mut().unwrap().truncate(1);
    let triplet = CHANNELS.map(|channel| format!("FDSN:XF_REG01_00_H_H_{}", &channel[2..]));
    config["verified_station_assembly"] = json!({"maximum_wait_nanos":500_000_000u64, "release":"complete_triplet_or_deadline", "triplets":[triplet]});
    config["verified_station_assembly"]["refinement_window"] = json!("crossing_aligned");
    config["verified_station_assembly"]["phase_energy_window"] = json!("crossing_aligned");
    let sample_epoch = 1_484_006_400_000_000_000_i64;
    config["verified_station_response_preparation_utc_nanos"] = json!(sample_epoch);
    config["verified_station_diagnostics"] = json!(true);
    config["verified_station_displacement"] = json!("response_qualified");
    let context = ConfigValidationContext::new(None, root.path().join("unused-platform"));
    let (stop, shutdown) = watch::channel(false);
    let opts = || eewd::development_regional::RegionalRunOptions {
        working_retirement: true,
        station_motion: true,
        checkpoint: true,
        ..Default::default()
    };

    let mut unprepared = config.clone();
    unprepared
        .as_object_mut()
        .unwrap()
        .remove("verified_station_response_preparation_utc_nanos");
    fs::write(&path, serde_json::to_vec(&unprepared)?)?;
    let refusal = eewd::development_regional::run_with_options(
        &path,
        &context,
        producer()?,
        Arc::new(SystemClock::new()),
        shutdown.clone(),
        opts(),
    )
    .await
    .unwrap_err();
    assert!(refusal.to_string().contains("pinned response preparation"));
    assert!(!root.path().join("runs/a").exists());

    let mut wrong = config.clone();
    wrong["verified_station_assembly"]["triplets"][0][0] = json!("FDSN:XF_REG01_00_H_H_1");
    fs::write(&path, serde_json::to_vec(&wrong)?)?;
    let refusal = eewd::development_regional::run_with_options(
        &path,
        &context,
        producer()?,
        Arc::new(SystemClock::new()),
        shutdown.clone(),
        opts(),
    )
    .await
    .unwrap_err();
    assert!(
        refusal
            .to_string()
            .contains("absent from the selected subscription"),
        "{refusal}"
    );
    assert!(!root.path().join("runs/a").exists());

    fs::write(&path, serde_json::to_vec(&config)?)?;
    let journal = root.path().join("runs/a/regional.jsonl");
    let observed = journal.clone();
    let packets = frames(&STATIONS[..1], 2)?;
    let original_listener = listener.clone();
    let peer = tokio::spawn(async move {
        let (mut stream, _) = original_listener.accept().await?;
        negotiate(&mut stream).await?;
        for packet in &packets[..4] {
            stream.write_all(packet).await?;
        }
        wait_for_standby_row(&observed, "station_advanced", None).await?;
        for packet in &packets[4..] {
            stream.write_all(packet).await?;
        }
        StationDeliveryProgress::default()
            .wait(&observed, 6)
            .await?;
        stop.send_replace(true);
        Ok::<_, PeerError>(())
    });
    let result = eewd::development_regional::run_with_options(
        &path,
        &context,
        producer()?,
        Arc::new(SystemClock::new()),
        shutdown,
        opts(),
    )
    .await?;
    peer.await?.map_err(|e| e.to_string())?;
    assert_eq!(result["status"], "stopped");
    assert_eq!(
        result["verified_station_assembly"],
        config["verified_station_assembly"]
    );
    assert_eq!(result["connections"][0]["read_back_verified_records"], 6);
    let rows: Vec<Value> = fs::read_to_string(journal)?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    let displacement = &result["verified_station_displacement"];
    assert_eq!(displacement, &rows[0]["verified_station_displacement"]);
    assert_eq!(displacement["startup"], "response_qualified");
    assert_eq!(
        displacement["response_epoch_preparation"],
        "pinned_before_intake"
    );
    let preparation = &result["station_response_preparation"];
    assert_eq!(preparation, &rows[0]["station_response_preparation"]);
    assert_eq!(preparation["sample_utc_nanos"], sample_epoch);
    let channels = preparation["channels"].as_array().unwrap();
    assert_eq!(channels.len(), 3);
    let mut expected_sources = triplet.clone();
    expected_sources.sort();
    for (entry, source) in channels.iter().zip(&expected_sources) {
        assert_eq!(entry["source"], source.as_str());
        assert_eq!(entry["status"], "ready");
        assert_eq!(entry["displacement"]["status"], "unavailable", "{entry}");
        assert_eq!(entry["snapshot_sha256"], config["metadata"][0]["sha256"]);
        assert_eq!(entry["sample_rate_hz"], 100.0);
    }
    let windows: Vec<_> = rows
        .iter()
        .flat_map(|row| {
            row["frame_observations"]
                .as_array()
                .into_iter()
                .flatten()
                .map(move |obs| (row, &obs["components"]))
        })
        .collect();
    assert_eq!(windows.len(), 2);
    let ((delivery, full), (idle, missing)) = (windows[0], windows[1]);
    assert_eq!(delivery["record_type"], "station_delivery");
    let measured = &delivery["frame_observations"][0]["displacement"];
    assert_eq!(measured["state"], "measured");
    let measured_channels = measured["channels"].as_array().unwrap();
    assert_eq!(measured_channels.len(), 3);
    for (channel, prepared) in measured_channels.iter().zip(channels) {
        assert_eq!(channel["source"], prepared["source"]);
        assert_eq!(
            channel["availability"],
            json!({"state":"unavailable", "reason":prepared["displacement"]["detail"]}),
        );
        assert!(channel["peak_valid_absolute_metres"].is_null());
        assert!(channel["validity"].is_null());
    }
    assert_eq!(
        idle["frame_observations"][0]["displacement"],
        json!({"state":"unavailable","reason":"incomplete_component_coverage"})
    );

    assert!(
        preparation["completed_at"]["monotonic"].as_u64().unwrap()
            <= delivery["assembly_started_at"]["monotonic"]
                .as_u64()
                .unwrap()
    );
    assert_eq!(full["emission_reason"], "complete_triplet_coverage");
    assert_eq!(full["component_count"], 3);
    assert_eq!(
        delivery["assembly_started_at"]["monotonic"],
        delivery["frame_observations"][0]["detector_input"]["processing_started_at_monotonic"]
    );
    assert_eq!(idle["record_type"], "station_advanced");
    assert_eq!(missing["emission_reason"], "deadline");
    assert_eq!(missing["component_count"], 1);
    let refused = idle["products"]
        .as_array()
        .unwrap()
        .iter()
        .find(|product| {
            product["product_kind"] == "station_ground_motion" && product["lifecycle"] == "active"
        })
        .ok_or("missing ordinary unavailable station-motion revision")?;
    let payload = &refused["payload"];
    assert!(payload["pga"]["peaks"].is_null());
    assert!(payload["pgv"]["peaks"].is_null());
    assert_eq!(payload["inputs"], json!([]));
    let evidence = &payload["response_eligibility"];
    assert_eq!(evidence["incomplete_component_coverage"], true);
    assert_eq!(evidence["window_start_utc"], missing["record_start_utc"]);
    assert_eq!(
        evidence["window_end_exclusive_utc"],
        missing["record_end_exclusive_utc"]
    );
    assert_eq!(evidence["channels"].as_array().unwrap().len(), 1);
    let channel = &evidence["channels"][0];
    let normalization = &missing["components"][0]["normalization"];
    assert_eq!(
        channel["canonical_source"],
        normalization["canonical_source"]
    );
    assert_eq!(
        channel["capture_record_id"],
        normalization["capture_record_id"]
    );
    assert_eq!(
        channel["metadata_snapshot_sha256"],
        normalization["metadata_snapshot_sha256"]
    );
    assert_eq!(
        channel["metadata_epoch_sha256"],
        normalization["metadata_epoch_sha256"]
    );
    assert_eq!(channel["response_sha256"], normalization["response_sha256"]);
    assert_eq!(
        channel["correction"],
        idle["frame_observations"][0]["physical_stages"]["channels"][0]["correction"]
    );
    let motion: eew_products::ground_motion_v2::StationMotionObservation =
        serde_json::from_value(payload.clone())?;
    assert!(
        eew_backend::live_station::motion::ResponseEligibility::from_payload(payload, &motion)
            .is_some()
    );
    assert!(
        idle["frame_observations_completed_at"]["monotonic"]
            .as_u64()
            .unwrap()
            >= missing["deadline"].as_u64().unwrap()
    );
    assert_eq!(
        rows.iter()
            .filter(|r| r["input_observation"]["disposition"]["disposition"] == "late")
            .count(),
        2
    );
    assert_eq!(
        result["verified_station_motion"]["journal_terminal_state"],
        "closed"
    );
    let resumed = continued_descriptor(root.path(), &path, None, "continued-triplet")?;
    let original = root.path().join("runs/a/result.json");
    let pinned = format!("{:x}", Sha256::digest(fs::read(&original)?));
    let recovered = || eewd::development_regional::RegionalRunOptions {
        predecessor: Some(eewd::development_regional::PredecessorInput {
            result: original.clone(),
            sha256: pinned.clone(),
        }),
        ..opts()
    };
    let saved = fs::read(&resumed)?;
    let mut changed: Value = serde_json::from_slice(&saved)?;
    changed["verified_station_assembly"]["triplets"][0] =
        json!({"sources":triplet,"response_profile":"nyquist_regularized_v6"});
    fs::write(&resumed, serde_json::to_vec(&changed)?)?;
    let (stop, shutdown) = watch::channel(false);
    let refusal = eewd::development_regional::run_with_options(
        &resumed,
        &context,
        producer()?,
        Arc::new(SystemClock::new()),
        shutdown.clone(),
        recovered(),
    )
    .await
    .unwrap_err();
    assert!(
        refusal
            .to_string()
            .contains("predecessor physical triplet configuration differs"),
        "{refusal}"
    );
    assert!(!root.path().join("runs/continued-triplet-a").exists());

    fs::write(&resumed, saved)?;
    let observed = root.path().join("runs/continued-triplet-a/regional.jsonl");
    let mut next_packets = vec![frame(STATIONS[0], "HHZ", 1, 1, 0)?];
    for (i, channel) in CHANNELS.iter().enumerate() {
        next_packets.push(frame(STATIONS[0], channel, 2, u64::try_from(i)? + 2, 0)?);
    }
    let peer = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        negotiate(&mut stream).await?;
        for p in next_packets {
            stream.write_all(&p).await?;
        }
        StationDeliveryProgress::default()
            .wait(&observed, 4)
            .await?;
        stop.send_replace(true);
        Ok::<_, PeerError>(())
    });
    let result = eewd::development_regional::run_with_options(
        &resumed,
        &context,
        producer()?,
        Arc::new(SystemClock::new()),
        shutdown,
        recovered(),
    )
    .await?;
    peer.await?.map_err(|e| e.to_string())?;
    assert_eq!(result["status"], "stopped");
    let runtime = &result["stations"][0]["runtime"];
    assert_eq!(runtime["working_state"]["restored_frontiers"], 1);
    assert_eq!(
        runtime["working_state"]["late_or_duplicate_inputs_withheld"],
        1
    );
    assert_eq!(runtime["processing"]["frames_consumed"], 1);
    assert_eq!(
        result["verified_station_motion"]["journal_terminal_state"],
        "closed"
    );
    Ok(())
}

#[tokio::test]
async fn registered_vertical_count_history_crosses_only_proved_capture_handoffs()
-> Result<(), Box<dyn Error>> {
    use std::time::Duration;

    for verified_handoff in [false, true] {
        let root = TempDir::new()?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let path = descriptor(root.path(), listener.local_addr()?.port(), 1)?;
        let mut config: Value = serde_json::from_slice(&fs::read(&path)?)?;
        config["format"] = json!("mini_seed2");
        config["connections"]
            .as_array_mut()
            .ok_or("connections")?
            .truncate(1);
        config["connections"][0]["profiles"]
            .as_array_mut()
            .ok_or("profiles")?
            .truncate(1);
        config["stations"] = json!([{"network":"CI","station":"PASC","selected_connection":"a"}]);
        let profile = &mut config["connections"][0]["profiles"][0];
        let profile_path = profile["path"].as_str().ok_or("profile path")?;
        let profile_text = fs::read_to_string(profile_path)?
            .replace("network = \"XF\"", "network = \"CI\"")
            .replace("station = \"REG01\"", "station = \"PASC\"")
            .replace("max_records = 18", "max_records = 6")
            .replace("max_duration_millis = 5000", "max_duration_millis = 15000");
        fs::write(profile_path, &profile_text)?;
        profile["sha256"] = json!(format!("{:x}", Sha256::digest(profile_text.as_bytes())));
        let metadata = &mut config["metadata"][0];
        let xml_path = metadata["path"].as_str().ok_or("StationXML path")?;
        let xml = fs::read_to_string(xml_path)?
            .replace("Network code=\"XF\"", "Network code=\"CI\"")
            .replace("Station code=\"REG01\"", "Station code=\"PASC\"");
        fs::write(xml_path, &xml)?;
        metadata["sha256"] = json!(format!("{:x}", Sha256::digest(xml.as_bytes())));

        let source = "FDSN:CI_PASC_00_H_H_Z";
        if verified_handoff {
            config["verified_capture_handoff_wait_millis"] = json!(4300);
        }
        config["verified_vertical_counts"] = json!({
            "sources":[source],
            "assembly":{"release":"complete_channel_or_deadline","maximum_wait_nanos":5_000_000_000_u64},
        });
        config["verified_station_assembly"] = json!({
            "maximum_wait_nanos": 5_000_000_000_u64,
            "release":"complete_triplet_or_deadline",
            "triplets":[["FDSN:CI_PASC_00_H_H_E","FDSN:CI_PASC_00_H_H_N",source]],
        });
        fs::write(&path, serde_json::to_vec(&config)?)?;
        attach_capture_successor(&path, 0, None)?;

        let mut packets = Vec::new();
        for second in 0..3_u8 {
            for channel in CHANNELS {
                packets.push(regional_fixture::qualified_count_packet(
                    channel,
                    second,
                    u64::try_from(packets.len())? + 1,
                )?);
            }
        }
        packets.push(regional_fixture::qualified_count_packet("HHZ", 3, 10)?);
        let peer = tokio::spawn(async move {
            for cohort in [&packets[..6], &packets[6..]] {
                let (mut flow, _) = listener.accept().await?;
                negotiate(&mut flow).await?;
                for wire in cohort {
                    flow.write_all(wire).await?;
                }
                assert_eq!(flow.read(&mut [0]).await?, 0);
            }
            Ok::<_, PeerError>(())
        });
        let context = ConfigValidationContext::new(None, root.path().join("unused-platform"));
        let (_stop, shutdown) = watch::channel(false);
        let result = tokio::time::timeout(
            Duration::from_secs(25),
            eewd::development_regional::run_selected(
                &path,
                &context,
                producer()?,
                Arc::new(SystemClock::new()),
                shutdown,
                true,
            ),
        )
        .await??;
        peer.await?.map_err(|error| error.to_string())?;
        assert_eq!(result["status"], "stopped", "{result}");
        assert_eq!(result["capture_successors_complete"], true);

        let rows = fs::read_to_string(root.path().join("runs/a/regional.jsonl"))?
            .lines()
            .map(serde_json::from_str::<Value>)
            .collect::<Result<Vec<_>, _>>()?;
        let input_frames: Vec<_> = rows
            .iter()
            .filter(|row| row["record_type"] == "qualified_vertical_count_update")
            .flat_map(|row| row["update"]["frames"].as_array().into_iter().flatten())
            .collect();
        assert_eq!(input_frames.len(), 4);
        let before = &input_frames[1]["input"];
        let after = &input_frames[2]["input"];
        assert_ne!(
            before["basis"]["waveform_session_id"],
            after["basis"]["waveform_session_id"]
        );
        assert_eq!(
            before["output_end_exclusive_utc"],
            after["output_start_utc"]
        );
        assert!(result["stations"][0]["qualified_vertical_counts"]["failure"].is_null());
        if verified_handoff {
            let proof = &after["verified_capture_handoff"];
            assert!(proof.is_object(), "{after:#}");
            assert_eq!(
                proof["previous_capture_record_id"],
                before["source_ownership"]["capture_record_id"]
            );
            assert_eq!(
                proof["current_capture_record_id"],
                after["source_ownership"]["capture_record_id"]
            );
            assert_eq!(
                after["pipeline_identity"],
                eew_core::QUALIFIED_COUNT_HANDOFF_INPUT_IDENTITY
            );
            assert_eq!(after["continuity"]["state"], "continuous");
            assert_eq!(
                before["validity"]["samples_after_frame"],
                after["validity"]["samples_before_frame"]
            );
            assert_eq!(
                before["basis"]["first_sample_anchor"],
                after["basis"]["first_sample_anchor"]
            );
            assert!(
                !rows
                    .iter()
                    .any(|row| row["record_type"] == "qualified_vertical_count_handoff_reset")
            );
        } else {
            assert!(after.get("verified_capture_handoff").is_none());
            assert_eq!(
                after["pipeline_identity"],
                eew_core::QUALIFIED_COUNT_DEVELOPMENT_INPUT_IDENTITY
            );
            assert_eq!(after["validity"]["samples_before_frame"], 0);
            assert_ne!(
                before["basis"]["first_sample_anchor"],
                after["basis"]["first_sample_anchor"]
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn registered_vertical_count_window_survives_only_an_unrelated_missing_epoch()
-> Result<(), Box<dyn Error>> {
    let root = TempDir::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let path = descriptor(root.path(), listener.local_addr()?.port(), 1)?;
    let mut config: Value = serde_json::from_slice(&fs::read(&path)?)?;
    config["format"] = json!("mini_seed2");
    config["connections"].as_array_mut().unwrap().truncate(1);
    config["connections"][0]["profiles"]
        .as_array_mut()
        .unwrap()
        .truncate(1);
    config["stations"] = json!([{"network":"CI","station":"PASC","selected_connection":"a"}]);
    let profile = &mut config["connections"][0]["profiles"][0];
    let profile_path = profile["path"].as_str().ok_or("profile path")?;
    let profile_text = fs::read_to_string(profile_path)?
        .replace("network = \"XF\"", "network = \"CI\"")
        .replace("station = \"REG01\"", "station = \"PASC\"")
        .replace(", \"00_HHE.D\"", "")
        .replace("max_records = 18", "max_records = 4")
        .replace("max_duration_millis = 5000", "max_duration_millis = 15000");
    fs::write(profile_path, &profile_text)?;
    profile["sha256"] = json!(format!("{:x}", Sha256::digest(profile_text.as_bytes())));

    let xml = metadata("2000", "Authored same-station count isolation");
    let (prefix, channels) = xml
        .split_once("<Channel code=\"HHZ\"")
        .ok_or("vertical channel")?;
    let (vertical, _) = channels
        .split_once("</Channel>")
        .ok_or("vertical epoch end")?;
    let vertical = vertical.replace(
        "startDate=\"2016-01-01T00:00:00Z\"",
        "startDate=\"2016-01-01T00:00:00Z\" endDate=\"2017-01-10T00:00:02Z\"",
    );
    let xml = format!(
        "{prefix}<Channel code=\"HHZ\"{vertical}</Channel></Station></Network></FDSNStationXML>"
    )
    .replace("Network code=\"XF\"", "Network code=\"CI\"")
    .replace("Station code=\"REG01\"", "Station code=\"PASC\"");
    let metadata = &mut config["metadata"][0];
    fs::write(metadata["path"].as_str().ok_or("metadata path")?, &xml)?;
    metadata["sha256"] = json!(format!("{:x}", Sha256::digest(xml.as_bytes())));
    let source = "FDSN:CI_PASC_00_H_H_Z";
    config["verified_vertical_counts"] = json!({
        "sources":[source],
        "assembly":{"release":"precision_aligned_channel_or_deadline","maximum_wait_nanos":5_000_000_000_u64}
    });
    fs::write(&path, serde_json::to_vec(&config)?)?;

    let journal = root.path().join("runs/a/regional.jsonl");
    let wires = [
        regional_fixture::qualified_count_packet_on_grid("HHZ", 0, 0, 93, 50, 1)?,
        regional_fixture::qualified_count_packet("HHN", 0, 2)?,
        regional_fixture::qualified_count_packet_on_grid("HHZ", 0, 500_000_000, 91, 50, 3)?,
        regional_fixture::qualified_count_packet("HHZ", 3, 4)?,
    ];
    let observed = journal.clone();
    let packets = wires.clone();
    let peer = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        let commands = negotiate(&mut stream).await?;
        assert_eq!(
            commands
                .iter()
                .filter(|command| command.starts_with("SELECT "))
                .collect::<std::collections::BTreeSet<_>>(),
            [
                "SELECT 00_H_H_N.2D".to_owned(),
                "SELECT 00_H_H_Z.2D".to_owned()
            ]
            .iter()
            .collect(),
        );
        let mut progress = StationDeliveryProgress::default();
        stream.write_all(&packets[0]).await?;
        progress.wait(&observed, 1).await?;
        // Make the successor available without waiting for the refusal or reset.
        stream.write_all(&packets[1..3].concat()).await?;
        progress.wait(&observed, 2).await?;
        stream.write_all(&packets[3]).await?;
        assert_eq!(stream.read(&mut [0]).await?, 0);
        Ok::<_, PeerError>(())
    });
    let context = ConfigValidationContext::new(None, root.path().join("unused-platform"));
    let (_stop, shutdown) = watch::channel(false);
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        eewd::development_regional::run_with_options(
            &path,
            &context,
            producer()?,
            Arc::new(SystemClock::new()),
            shutdown,
            eewd::development_regional::RegionalRunOptions {
                working_retirement: true,
                ..Default::default()
            },
        ),
    )
    .await??;
    peer.await?.map_err(|error| error.to_string())?;
    assert_eq!(result["status"], "stopped", "{result:#}");

    let storage = FilesystemCaptureStorage::open_existing(root.path().join("runs/a/raw"))?;
    let mut captures = verify_capture_directory(&storage)?;
    captures.sort_by_key(|capture| capture.record().metadata().identity().sequence().get());
    assert_eq!(captures.len(), wires.len());
    for (capture, wire) in captures.iter().zip(&wires) {
        assert_eq!(capture.record().payload(), wire);
    }
    let rows: Vec<Value> = fs::read_to_string(journal)?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    let refused = rows
        .iter()
        .filter(|row| row["record_type"] == "normalization_refused")
        .collect::<Vec<_>>();
    assert_eq!(refused.len(), 2);
    for (row, (i, channel)) in refused.iter().zip([(1, "N"), (3, "Z")]) {
        assert_eq!(row["capture"], serde_json::to_value(captures[i].receipt())?);
        assert!(
            row["reason"]
                .as_str()
                .is_some_and(|reason| reason.starts_with(&format!(
                    "no StationXML epoch covers waveform FDSN:CI_PASC_00_H_H_{channel} interval"
                ))),
            "{row:#}"
        );
    }
    let station = &result["stations"][0];
    assert_eq!(station["counters"]["generation_resets"], 1, "{station:#}");
    assert_eq!(station["counters"]["stale_generation_withheld"], 0);
    let resets = rows
        .iter()
        .filter(|row| row["record_type"] == "station_reset")
        .collect::<Vec<_>>();
    assert_eq!(resets.len(), 2, "{resets:#?}");
    assert_eq!(resets[0]["scope"], "native_station");
    assert_eq!(resets[0]["generation"], 0);
    assert_eq!(
        resets[0]["closed_progress_snapshot"][0]["working_state"]["discarded_pending_records"],
        1
    );
    assert_eq!(resets[1]["generation"], 1);
    let counts = &station["qualified_vertical_counts"];
    assert_eq!(counts["counters"]["resets"], 1, "{counts:#}");
    let complete = rows
        .iter()
        .filter(|row| row["record_type"] == "qualified_vertical_count_update")
        .flat_map(|row| row["update"]["frames"].as_array().into_iter().flatten())
        .filter(|frame| frame["window_release"]["emission_reason"] == "complete_channel_coverage")
        .collect::<Vec<_>>();
    assert_eq!(complete.len(), 2, "{complete:#?}");
    for (frame, (i, window_first)) in complete.iter().zip([(0, 0), (2, 50)]) {
        let ownership = &frame["input"]["source_ownership"];
        assert_eq!(frame["input"]["availability"]["state"], "available");
        assert_eq!(ownership["window_first_index"], window_first);
        assert_eq!(ownership["source_first_index"], 0);
        assert_eq!(ownership["sample_count"], 50);
        assert_eq!(
            ownership["capture_record_id"],
            serde_json::to_value(&captures[i].receipt().record_id)?
        );
        let wire = captures[i].record().payload();
        assert_eq!(
            ownership["raw_record_sha256"],
            format!("{:x}", Sha256::digest(&wire[wire.len() - 512..]))
        );
    }
    Ok(())
}

#[tokio::test]
async fn registered_vertical_counts_emit_candidates_and_withhold_cold_overlap()
-> Result<(), Box<dyn Error>> {
    let root = TempDir::new()?;
    let listener = Arc::new(TcpListener::bind("127.0.0.1:0").await?);
    let path = descriptor(root.path(), listener.local_addr()?.port(), 1)?;
    let mut config: Value = serde_json::from_slice(&fs::read(&path)?)?;
    config["format"] = json!("mini_seed2");
    config["connections"].as_array_mut().unwrap().truncate(1);
    config["connections"][0]["profiles"]
        .as_array_mut()
        .unwrap()
        .truncate(1);
    config["stations"] = json!([{"network":"CI","station":"PASC","selected_connection":"a"}]);
    config["station_queue_capacity"] = json!(64);
    let profile = &mut config["connections"][0]["profiles"][0];
    let profile_path = profile["path"].as_str().ok_or("profile path")?;
    let profile_text = fs::read_to_string(profile_path)?
        .replace("network = \"XF\"", "network = \"CI\"")
        .replace("station = \"REG01\"", "station = \"PASC\"")
        .replace("max_records = 18", "max_records = 26")
        .replace("max_duration_millis = 5000", "max_duration_millis = 15000");
    fs::write(profile_path, &profile_text)?;
    profile["sha256"] = json!(format!("{:x}", Sha256::digest(profile_text.as_bytes())));
    let metadata = &mut config["metadata"][0];
    let xml_path = metadata["path"].as_str().ok_or("StationXML path")?;
    let xml = fs::read_to_string(xml_path)?
        .replace("Network code=\"XF\"", "Network code=\"CI\"")
        .replace("Station code=\"REG01\"", "Station code=\"PASC\"");
    fs::write(xml_path, &xml)?;
    metadata["sha256"] = json!(format!("{:x}", Sha256::digest(xml.as_bytes())));
    let source = "FDSN:CI_PASC_00_H_H_Z";
    config["verified_vertical_counts"] = json!({
        "sources":[{"source":source,
            "assembly":{"release":"precision_aligned_channel_or_deadline","maximum_wait_nanos":7_000_000_000_u64}}],
        "assembly":{"release":"complete_channel_or_deadline","maximum_wait_nanos":5_000_000_000_u64}});
    config["verified_station_assembly"] = json!({"maximum_wait_nanos":5_000_000_000_u64,
        "release":"complete_triplet_or_deadline",
        "triplets":[["FDSN:CI_PASC_00_H_H_E","FDSN:CI_PASC_00_H_H_N",source]]});
    let context = ConfigValidationContext::new(None, root.path().join("unused-platform"));
    for (release, maximum_wait_nanos, selected_source, refusal) in [
        (
            "complete_channel_or_deadline",
            7_000_000_001_u64,
            source,
            "vertical count wait exceeds",
        ),
        (
            "precision_aligned_channel_or_deadline",
            7_000_000_001_u64,
            source,
            "vertical count wait exceeds",
        ),
        (
            "deadline",
            7_000_000_000_u64,
            source,
            "vertical count wait exceeds",
        ),
        (
            "precision_aligned_channel_or_deadline",
            7_000_000_000_u64,
            "FDSN:CI_PASC_00_H_H_N",
            "unregistered regional vertical count source",
        ),
    ] {
        let mut invalid = config.clone();
        invalid["verified_vertical_counts"]["sources"][0] = json!({"source":selected_source,"assembly":{"release":release,"maximum_wait_nanos":maximum_wait_nanos}});
        fs::write(&path, serde_json::to_vec(&invalid)?)?;
        let (_stop, shutdown) = watch::channel(false);
        let error = eewd::development_regional::run_with_options(
            &path,
            &context,
            producer()?,
            Arc::new(SystemClock::new()),
            shutdown,
            eewd::development_regional::RegionalRunOptions {
                working_retirement: true,
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains(refusal), "{error}");
        assert!(!root.path().join("runs/a").exists());
    }
    fs::write(&path, serde_json::to_vec(&config)?)?;
    let continued = continued_descriptor(root.path(), &path, None, "continued-counts")?;
    let primary = root.path().join("runs/a/result.json");
    for (descriptor, directory, seconds) in [
        (&path, "a", (0..23).collect::<Vec<u8>>()),
        (&continued, "continued-counts-a", vec![16, 23, 24]),
    ] {
        let predecessor = (directory != "a")
            .then(|| {
                Ok::<_, std::io::Error>(eewd::development_regional::PredecessorInput {
                    sha256: format!("{:x}", Sha256::digest(fs::read(&primary)?)),
                    result: primary.clone(),
                })
            })
            .transpose()?;
        let opts = eewd::development_regional::RegionalRunOptions {
            working_retirement: true,
            checkpoint: true,
            predecessor,
            ..Default::default()
        };
        let mut wires = Vec::new();
        if directory == "a" {
            wires.push(regional_fixture::qualified_count_packet_on_grid(
                "HHZ", 0, 0, 93, 50, 1,
            )?);
            wires.push(regional_fixture::qualified_count_packet_on_grid(
                "HHZ",
                0,
                500_000_000,
                91,
                50,
                2,
            )?);
        }
        let split_digests = wires
            .iter()
            .map(|wire| format!("{:x}", Sha256::digest(&wire[wire.len() - 512..])))
            .collect::<Vec<_>>();
        for second in seconds.into_iter().filter(|&second| second != 0) {
            wires.push(regional_fixture::qualified_count_packet(
                "HHZ",
                second,
                u64::try_from(wires.len())? + 1,
            )?);
        }
        let journal = root
            .path()
            .join("runs")
            .join(directory)
            .join("regional.jsonl");
        let observed = journal.clone();
        let peer_listener = listener.clone();
        let (stop, shutdown) = watch::channel(false);
        let peer = tokio::spawn(async move {
            let (mut stream, _) = peer_listener.accept().await?;
            negotiate(&mut stream).await?;
            for packet in &wires {
                stream.write_all(packet).await?;
            }
            StationDeliveryProgress::default()
                .wait(&observed, wires.len())
                .await?;
            stop.send_replace(true);
            Ok::<_, PeerError>(())
        });
        let result = eewd::development_regional::run_with_options(
            descriptor,
            &context,
            producer()?,
            Arc::new(SystemClock::new()),
            shutdown,
            opts,
        )
        .await?;
        peer.await?.map_err(|error| error.to_string())?;
        assert_eq!(result["status"], "stopped", "{result}");
        assert_eq!(
            result["verified_vertical_counts"],
            config["verified_vertical_counts"]
        );
        let station = &result["stations"][0];
        assert_eq!(station["runtime"]["processing"]["candidates"], 0);
        let counts = &station["qualified_vertical_counts"];
        assert_eq!(counts["canonical_source"], source);
        assert!(counts["failure"].is_null(), "{counts}");
        let rows: Vec<Value> = fs::read_to_string(journal)?
            .lines()
            .map(serde_json::from_str)
            .collect::<Result<_, _>>()?;
        let updates: Vec<_> = rows
            .iter()
            .filter(|row| row["record_type"] == "qualified_vertical_count_update")
            .collect();
        if directory == "a" {
            assert!(counts["counters"]["valid_samples"].as_u64().unwrap() > 1_000);
            assert!(
                counts["counters"]["opening_threshold_tests"]
                    .as_u64()
                    .unwrap()
                    > 0
            );
            assert!(counts["counters"]["candidates"].as_u64().unwrap() > 0);
            assert!(
                updates[0]["update"]["frames"]
                    .as_array()
                    .ok_or("first split frames")?
                    .is_empty()
            );
            let split = updates[1];
            let frames = split["update"]["frames"]
                .as_array()
                .ok_or("joined split frames")?;
            assert_eq!(frames.len(), 2, "{split}");
            for (i, frame) in frames.iter().enumerate() {
                assert_eq!(
                    frame["window_release"]["emission_reason"],
                    "complete_channel_coverage"
                );
                let input = &frame["input"];
                assert_eq!(input["availability"]["state"], "available", "{input}");
                assert_eq!(input["basis"]["canonical_source"], source);
                let owner = &input["source_ownership"];
                assert_eq!(owner["raw_record_sha256"], split_digests[i]);
                assert_eq!(owner["capture_record_id"], updates[i]["capture_record_id"]);
                assert_eq!(owner["source_first_index"], 0);
                assert_eq!(owner["window_first_index"], 50 * i);
                assert_eq!(owner["sample_count"], 50);
            }
            let first_start = updates[0]["update"]["input_observation"]["record_start_utc"]
                .as_i64()
                .ok_or("first original UTC")?;
            let second_start = split["update"]["input_observation"]["record_start_utc"]
                .as_i64()
                .ok_or("second original UTC")?;
            assert_eq!(second_start - first_start, 499_998_000);
            let window = &frames[0]["window_release"];
            assert_eq!(
                window["deadline"].as_u64().ok_or("count deadline")?
                    - window["first_observed_at"]
                        .as_u64()
                        .ok_or("count observation")?,
                7_000_000_000
            );
            let position = rows
                .iter()
                .position(|row| row == split)
                .ok_or("first count update")?;
            assert_eq!(
                rows[..position]
                    .iter()
                    .filter(|row| row["record_type"] == "station_delivery")
                    .count(),
                1,
                "the split emitted at the second receipt before its delivery outcome"
            );
            let candidates: Vec<_> = updates
                .iter()
                .flat_map(|row| row["update"]["frames"].as_array().into_iter().flatten())
                .flat_map(|frame| frame["candidates"].as_array().into_iter().flatten())
                .collect();
            assert_eq!(json!(candidates.len()), counts["counters"]["candidates"]);
            for candidate in candidates {
                assert_eq!(
                    candidate["producer"]["component"],
                    "eew-backend/verified-regional-qualified-vertical"
                );
                assert_eq!(
                    candidate["producer"]["configuration_sha256"],
                    counts["configuration_sha256"]
                );
            }
        } else {
            assert_eq!(counts["counters"]["cold_overlap_withheld"], 1);
            assert_eq!(counts["counters"]["candidates"], 0);
            assert!(
                updates
                    .iter()
                    .any(|row| row["update"]["reason"] == "overlaps_cold_native_prefix")
            );
            assert_eq!(counts["counters"]["frames"], 2);
        }
    }
    Ok(())
}

#[tokio::test]
async fn regional_source_retires_receiver_groups_and_repins_after_reconnect()
-> Result<(), Box<dyn Error>> {
    let root = TempDir::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let path = descriptor(root.path(), port, port)?;
    let mut config: Value = serde_json::from_slice(&fs::read(&path)?)?;
    config["connections"]
        .as_array_mut()
        .ok_or("connections")?
        .truncate(1);
    config["connections"][0]["profiles"]
        .as_array_mut()
        .ok_or("profiles")?
        .truncate(1);
    config["stations"]
        .as_array_mut()
        .ok_or("stations")?
        .truncate(1);

    fs::write(&path, serde_json::to_vec(&config)?)?;
    select_source_receiver_transition(
        root.path(),
        &path,
        &metadata("2000", "Authored receiver epochs"),
        "2017-01-10T00:00:01Z",
        "authored.regional.receiver-transition",
    )?;

    let packets = frames(&STATIONS[..1], 2)?;
    let late = frame(STATIONS[0], "HHZ", 0, 7, 0)?;
    let after_reconnect = CHANNELS
        .iter()
        .enumerate()
        .map(|(index, channel)| frame(STATIONS[0], channel, 2, 8 + u64::try_from(index)?, 0))
        .collect::<Result<Vec<_>, _>>()?;
    let journal = root.path().join("runs/a/regional.jsonl");
    let observed = journal.clone();
    let (stop, shutdown) = watch::channel(false);
    let peer = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        negotiate(&mut stream).await?;
        for packet in &packets[..3] {
            stream.write_all(packet).await?;
        }
        wait_for_station_motion(&observed, &STATIONS[..1]).await?;
        for packet in &packets[3..] {
            stream.write_all(packet).await?;
        }
        let mut progress = StationDeliveryProgress::default();
        progress.wait(&observed, 6).await?;
        stream.shutdown().await?;
        let (mut resumed, _) =
            tokio::time::timeout(std::time::Duration::from_secs(4), listener.accept()).await??;
        negotiate(&mut resumed).await?;
        resumed.write_all(&late).await?;
        for packet in after_reconnect {
            resumed.write_all(&packet).await?;
        }
        progress.wait(&observed, 10).await?;
        stop.send_replace(true);
        let mut unexpected = [0];
        let closed = tokio::time::timeout(
            std::time::Duration::from_secs(4),
            resumed.read(&mut unexpected),
        )
        .await??;
        if closed != 0 {
            return Err("reconnected source fixture emitted unexpected bytes".into());
        }
        Ok::<_, PeerError>(())
    });
    let context = ConfigValidationContext::new(None, root.path().join("unused-platform"));
    let result = eewd::development_regional::run_with_options(
        &path,
        &context,
        producer()?,
        Arc::new(SystemClock::new()),
        shutdown,
        eewd::development_regional::RegionalRunOptions {
            working_retirement: true,
            station_motion: true,
            ..Default::default()
        },
    )
    .await?;
    peer.await?.map_err(|e| e.to_string())?;
    let source = &result["verified_source"];
    assert_eq!(result["status"], "stopped", "{result:#}");
    assert_eq!(result["connections"][0]["read_back_verified_records"], 10);
    assert_eq!(result["stations"][0]["counters"]["generation_resets"], 1);
    assert_eq!(source["processing"]["registered_epochs"], 3);
    assert_eq!(source["journal_terminal_state"], "closed");
    assert_eq!(source["refused_batches"], 0);
    assert!(source["failure"].is_null());
    let journal = fs::read_to_string(journal)?
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(
        journal
            .iter()
            .filter(|entry| entry["record_type"] == "metadata_group_retired")
            .count(),
        1
    );
    let late = journal
        .iter()
        .find(|entry| entry["normalization"]["transport_sequence"] == 7)
        .ok_or("late verified input")?;
    assert_eq!(
        late["input_observation"]["disposition"]["disposition"],
        "late"
    );
    Ok(())
}

#[tokio::test]
async fn regional_source_reclaims_receiver_epochs_within_one_document_over_socket()
-> Result<(), Box<dyn Error>> {
    use eew_core::ManualClock;
    use eew_domain::{DurationNanos, MonotonicTimestamp};

    const SECONDS: u8 = 87;
    const TRIPLET_ADVANCE: DurationNanos = DurationNanos::from_nanos(250_000_000);
    let root = TempDir::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let path = descriptor(root.path(), port, port)?;
    let mut config: Value = serde_json::from_slice(&fs::read(&path)?)?;
    for key in ["connections", "stations"] {
        config[key].as_array_mut().ok_or(key)?.truncate(1);
    }
    config["connections"][0]["profiles"]
        .as_array_mut()
        .ok_or("connection profiles")?
        .truncate(1);

    let xml = regional_fixture::metadata_with_triplet_epochs(STATIONS[0], SECONDS, false)?;
    fs::write(root.path().join("metadata.xml"), &xml)?;
    config["metadata"][0]["sha256"] = json!(format!("{:x}", Sha256::digest(xml.as_bytes())));
    let source_config = root.path().join("source.json");
    let source_bytes = serde_json::to_vec(&regional_fixture::source_config())?;
    fs::write(&source_config, &source_bytes)?;
    config["verified_source"] = json!({
        "path": source_config, "sha256": format!("{:x}", Sha256::digest(&source_bytes)),
        "authority": "authored.regional.receiver-one-document",
    });
    let triplet = ["Z", "N", "E"].map(|axis| format!("FDSN:XF_{}_00_H_H_{axis}", STATIONS[0]));
    config["verified_station_assembly"] = json!({
        "maximum_wait_nanos": 500_000_000_u64,
        "release": "precision_aligned_triplet_or_deadline",
        "triplets": [triplet],
    });
    fs::write(&path, serde_json::to_vec(&config)?)?;
    for (old, new) in [
        ("max_records = 18", "max_records = 270"),
        ("max_file_count = 64", "max_file_count = 1024"),
        (
            "max_original_payload_bytes = 32768",
            "max_original_payload_bytes = 1048576",
        ),
        (
            "max_finalized_bytes = 1048576",
            "max_finalized_bytes = 4194304",
        ),
        ("max_duration_millis = 5000", "max_duration_millis = 60000"),
    ] {
        replace_profile_limits(&path, old, new)?;
    }
    let packets = frames(&STATIONS[..1], SECONDS)?;
    let count = packets.len();
    let old = frame(STATIONS[0], CHANNELS[0], 0, u64::try_from(count)? + 1, 0)?;
    let journal = root.path().join("runs/a/regional.jsonl");
    let observed = journal.clone();
    // Keep the receipt UTC beyond the original metadata window. Advance the
    // publication clock together for each triplet, independent of disk and TCP
    // scheduling. The three components share one availability cut.
    let clock = Arc::new(ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000)?),
        MonotonicTimestamp::from_nanos(0),
    ));
    let peer_clock = clock.clone();
    let (stop, shutdown) = watch::channel(false);
    let peer = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        negotiate(&mut stream).await?;
        let mut progress = StationDeliveryProgress::default();
        for (second, triplet) in packets.chunks_exact(CHANNELS.len()).enumerate() {
            peer_clock.advance(TRIPLET_ADVANCE)?;
            for packet in triplet {
                stream.write_all(packet).await?;
            }
            progress
                .wait(&observed, (second + 1) * CHANNELS.len())
                .await?;
        }
        peer_clock.advance(TRIPLET_ADVANCE)?;
        stream.write_all(&old).await?;
        progress.wait(&observed, count + 1).await?;
        stop.send_replace(true);
        let mut buffer = [0];
        if tokio::time::timeout(std::time::Duration::from_secs(5), stream.read(&mut buffer))
            .await??
            != 0
        {
            return Err("unexpected bytes during receiver capacity shutdown".into());
        }
        Ok::<_, PeerError>(())
    });
    let context = ConfigValidationContext::new(None, root.path().join("unused-platform"));
    let result = eewd::development_regional::run_with_options(
        &path,
        &context,
        producer()?,
        clock,
        shutdown,
        eewd::development_regional::RegionalRunOptions {
            working_retirement: true,
            ..Default::default()
        },
    )
    .await?;
    if let Err(error) = peer.await? {
        return Err(format!(
            "{error}; connections {}; stations {}; source {}; authority {}",
            result["connections"],
            result["stations"],
            result["verified_source"],
            result["authority_failure"]
        )
        .into());
    }
    assert_eq!(result["status"], "stopped", "{result:#}");
    assert_eq!(
        result["connections"][0]["read_back_verified_records"],
        count + 1
    );
    let source = &result["verified_source"];
    assert_eq!(source["journal_terminal_state"], "closed", "{source:#}");
    assert!(source["failure"].is_null(), "{source:#}");
    assert_eq!(source["refused_batches"], 0);
    assert_eq!(source["unprocessed_accepted_batches"], 0);
    assert_eq!(
        source["processing"]["registered_epochs"],
        32 * CHANNELS.len(),
        "{source:#}"
    );
    let rows = fs::read_to_string(journal)?;
    let late = rows
        .lines()
        .filter_map(|row| serde_json::from_str::<Value>(row).ok())
        .find(|row| row["normalization"]["transport_sequence"] == count + 1)
        .ok_or("late waveform row")?;
    assert_eq!(
        late["input_observation"]["disposition"]["disposition"],
        "late"
    );
    Ok(())
}

#[tokio::test]
async fn regional_source_reoffers_unchanged_receiver_epochs_after_saturation()
-> Result<(), Box<dyn Error>> {
    use eew_core::{Clock, ManualClock};
    use eew_domain::{DurationNanos, MonotonicTimestamp};
    use std::time::Duration;

    const INITIAL_SECONDS: usize = 15;
    const PACKET_STEP: DurationNanos = DurationNanos::from_nanos(250_000_000);
    let root = TempDir::new()?;
    let a = TcpListener::bind("127.0.0.1:0").await?;
    let b = TcpListener::bind("127.0.0.1:0").await?;
    let path = descriptor(root.path(), a.local_addr()?.port(), b.local_addr()?.port())?;
    let mut config: Value = serde_json::from_slice(&fs::read(&path)?)?;
    let mut documents = Vec::new();
    for station in STATIONS {
        let xml = regional_fixture::metadata_with_triplet_epochs(station, 15, true)?;
        let xml_path = root.path().join(format!("{station}-epochs.xml"));
        fs::write(&xml_path, &xml)?;
        let mut entry = config["metadata"][0].clone();
        entry["path"] = json!(xml_path);
        entry["sha256"] = json!(format!("{:x}", Sha256::digest(xml.as_bytes())));
        documents.push(entry);
    }
    config["metadata"] = json!(documents);
    let source_config = root.path().join("source.json");
    let source_bytes = serde_json::to_vec(&regional_fixture::source_config())?;
    fs::write(&source_config, &source_bytes)?;
    config["verified_source"] = json!({
        "path": source_config, "sha256": format!("{:x}", Sha256::digest(&source_bytes)),
        "authority": "authored.regional.receiver-saturation",
    });
    fs::write(&path, serde_json::to_vec(&config)?)?;
    for (old, new) in [
        ("max_records = 18", "max_records = 180"),
        ("max_file_count = 64", "max_file_count = 512"),
        (
            "max_original_payload_bytes = 32768",
            "max_original_payload_bytes = 1048576",
        ),
        (
            "max_finalized_bytes = 1048576",
            "max_finalized_bytes = 4194304",
        ),
        ("max_duration_millis = 5000", "max_duration_millis = 60000"),
    ] {
        replace_profile_limits(&path, old, new)?;
    }

    let clock = Arc::new(ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_484_006_425_000_000_000)?),
        MonotonicTimestamp::from_nanos(0),
    ));
    let peer_clock = clock.clone();
    let station_journal = root.path().join("runs/a/regional.jsonl");
    let source_journal = root.path().join("runs/a/regional-source.journal");
    let input_a = frames(&STATIONS[..3], 19)?;
    let input_b = frames(&STATIONS[3..], 19)?;
    let per_batch = (STATIONS.len() / 2) * CHANNELS.len();
    let (stop, shutdown) = watch::channel(false);
    let peer = tokio::spawn(async move {
        let ((mut first, _), (mut second, _)) = tokio::try_join!(a.accept(), b.accept())?;
        tokio::try_join!(negotiate(&mut first), negotiate(&mut second))?;
        let mut progress = StationDeliveryProgress::default();
        let mut sent = 0;
        for (batch, (left, right)) in input_a
            .chunks_exact(per_batch)
            .zip(input_b.chunks_exact(per_batch))
            .enumerate()
        {
            if batch == INITIAL_SECONDS {
                let deferred = wait_for_source_work(&source_journal, "deferred").await?;
                assert_eq!(deferred["source_fit_work"]["limit"], "receiver_epochs");
                let cut = deferred["source_fit_work"]["retry_at_monotonic"]
                    .as_u64()
                    .ok_or("receiver retry time")?;
                assert_eq!(cut, 33_750_000_000);
                tokio::time::sleep(Duration::from_millis(300)).await;
                let before = peer_clock.now()?.monotonic.nanos();
                peer_clock.advance(DurationNanos::from_nanos(
                    cut.checked_sub(before + 1)
                        .ok_or("receiver cut already due")?,
                ))?;
                tokio::time::sleep(Duration::from_millis(80)).await;
                peer_clock.advance(DurationNanos::from_nanos(1))?;
                let resumed = wait_for_source_work(&source_journal, "resumed").await?;
                assert_eq!(resumed["processing_clock"]["monotonic"], cut);
            } else {
                peer_clock.advance(PACKET_STEP)?;
            }
            for (left, right) in left.iter().zip(right) {
                tokio::try_join!(first.write_all(left), second.write_all(right))?;
                sent += 2;
                if batch != INITIAL_SECONDS {
                    progress.wait(&station_journal, sent).await?;
                }
            }
            progress.wait(&station_journal, sent).await?;
        }
        assert_eq!(sent, 342);
        stop.send_replace(true);
        let mut a_buffer = [0];
        let mut b_buffer = [0];
        let closed = tokio::time::timeout(Duration::from_secs(7), async {
            tokio::try_join!(first.read(&mut a_buffer), second.read(&mut b_buffer))
        })
        .await??;
        assert_eq!(closed, (0, 0));
        Ok::<_, PeerError>(())
    });

    let context = ConfigValidationContext::new(None, root.path().join("unused-platform"));
    let result = eewd::development_regional::run_with_options(
        &path,
        &context,
        producer()?,
        clock,
        shutdown,
        eewd::development_regional::RegionalRunOptions {
            working_retirement: true,
            ..Default::default()
        },
    )
    .await?;
    if let Err(error) = peer.await? {
        return Err(format!(
            "{error}; connections {}; source {}",
            result["connections"], result["verified_source"]
        )
        .into());
    }
    assert_eq!(result["status"], "stopped", "{result:#}");
    assert_eq!(result["connections"][0]["read_back_verified_records"], 171);
    assert_eq!(result["connections"][1]["read_back_verified_records"], 171);
    for station in result["stations"].as_array().ok_or("stations")? {
        assert_eq!(station["counters"]["generation_resets"], 0);
        assert_eq!(station["counters"]["processed_records"], 57);
    }
    let source = &result["verified_source"];
    assert_eq!(source["journal_terminal_state"], "closed", "{source:#}");
    assert!(source["failure"].is_null());
    assert_eq!(source["refused_batches"], 0);
    assert_eq!(source["unprocessed_accepted_batches"], 0);
    assert_eq!(
        source["processing"]["source"]["receiver_capacity_refusals"],
        14
    );
    assert_eq!(source["processing"]["registered_epochs"], 18);
    assert_eq!(
        source["processing"]["onsets"]["scientific_path_available"],
        true
    );
    Ok(())
}

#[tokio::test]
#[ignore = "explicit sustained authored six-station source fit through the regional transport"]
async fn verified_regional_source_consumes_original_picks_and_closes_on_loss()
-> Result<(), Box<dyn Error>> {
    authored_regional_source_run(
        &STATIONS,
        &AUTHORED_SOURCE_RECEIVERS,
        AuthoredSourceCase::Loss,
    )
    .await
}

#[tokio::test]
#[ignore = "explicit authored regional budget saturation with quiet connected peers"]
async fn verified_regional_source_resumes_at_the_work_boundary_during_socket_silence()
-> Result<(), Box<dyn Error>> {
    authored_regional_source_run(
        &STATIONS,
        &AUTHORED_SOURCE_RECEIVERS,
        AuthoredSourceCase::WorkRecovery,
    )
    .await
}

const AUTHORED_SOURCE_RECEIVERS: [(f64, f64); 6] = [
    (34.02, -118.0),
    (34.01, -117.98),
    (33.99, -117.98),
    (33.98, -118.0),
    (33.99, -118.02),
    (34.01, -118.02),
];

#[tokio::test]
#[ignore = "explicit authored two-cluster source fit and provider loss over loopback"]
async fn verified_regional_source_keeps_simultaneous_disjoint_hypotheses_on_loss()
-> Result<(), Box<dyn Error>> {
    let stations = [
        "REG01", "REG02", "REG03", "REG04", "REG05", "REG06", "REG07", "REG08", "REG09", "REG10",
        "REG11", "REG12",
    ];
    let receivers: Vec<_> = AUTHORED_SOURCE_RECEIVERS
        .into_iter()
        .chain(
            AUTHORED_SOURCE_RECEIVERS
                .into_iter()
                .map(|(latitude, longitude)| (latitude + 4.0, longitude)),
        )
        .collect();
    authored_regional_source_run(&stations, &receivers, AuthoredSourceCase::DisjointLoss).await
}

#[tokio::test]
#[ignore = "explicit authored local magnitude and provider loss through verified regional ingress"]
async fn verified_regional_source_local_magnitude_uses_admitted_waveforms_and_withdraws_on_loss()
-> Result<(), Box<dyn Error>> {
    authored_regional_source_run(
        &STATIONS,
        &AUTHORED_SOURCE_RECEIVERS,
        AuthoredSourceCase::LocalMagnitude,
    )
    .await
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AuthoredSourceCase {
    Loss,
    DisjointLoss,
    WorkRecovery,
    LocalMagnitude,
}

#[expect(
    clippy::print_stdout,
    reason = "the opt-in run reports counted engineering evidence"
)]
async fn authored_regional_source_run(
    stations: &[&str],
    locations: &[(f64, f64)],
    case: AuthoredSourceCase,
) -> Result<(), Box<dyn Error>> {
    use eew_backend::site::policy::source_inspection;
    use eew_core::{Clock, ManualClock};
    use eew_domain::{DurationNanos, MonotonicTimestamp};
    use eew_protocol::{ProductEnvelope, ProductKind};
    use std::collections::BTreeMap;
    use std::time::Duration;

    const SECONDS: u8 = 25;
    const ORIGIN: i64 = 1_484_006_400_000_000_000;
    const PACKET_BATCH_STEP: DurationNanos = DurationNanos::from_nanos(250_000_000);
    let disjoint_clusters = case == AuthoredSourceCase::DisjointLoss;
    let work_recovery = case == AuthoredSourceCase::WorkRecovery;
    let local_magnitude = case == AuthoredSourceCase::LocalMagnitude;
    // The opt-in desktop witness verifies 450 transport records and waits for independent
    // source, prediction, and site owners on the authored monotonic schedule.
    let capture_wall_millis = if local_magnitude { 120_000 } else { 60_000 };
    let root = TempDir::new()?;
    let a = TcpListener::bind("127.0.0.1:0").await?;
    let b = TcpListener::bind("127.0.0.1:0").await?;
    let receivers = regional_fixture::metadata_for_stations(
        "2000",
        "Authored daemon regional test",
        stations.iter().copied().zip(locations.iter().copied()),
    );
    let path = pooled_descriptor(
        root.path(),
        a.local_addr()?.port(),
        b.local_addr()?.port(),
        stations,
        &receivers,
    )?;
    let split = stations.len() / 2;
    let (first, second) = stations.split_at(split);
    let records_per_second = split * CHANNELS.len();
    let records_per_connection = usize::from(SECONDS) * records_per_second;
    replace_profile_limits(
        &path,
        "max_records = 18",
        &format!("max_records = {}", records_per_connection + 5),
    )?;
    replace_profile_limits(
        &path,
        "max_file_count = 64",
        &format!(
            "max_file_count = {}",
            if disjoint_clusters { 1024 } else { 512 }
        ),
    )?;
    replace_profile_limits(
        &path,
        "max_original_payload_bytes = 32768",
        "max_original_payload_bytes = 1048576",
    )?;
    replace_profile_limits(
        &path,
        "max_duration_millis = 5000",
        &format!("max_duration_millis = {capture_wall_millis}"),
    )?;
    replace_profile_limits(&path, "frame_timeout_ms = 5000", "frame_timeout_ms = 15000")?;
    let mut descriptor: Value = serde_json::from_slice(&fs::read(&path)?)?;
    let mut source_config = regional_fixture::source_config();
    let scripted_loss_nanos = (u64::from(SECONDS) + 1) * PACKET_BATCH_STEP.nanos();
    assert!(
        scripted_loss_nanos
            < source_config["source"]["event_lease_nanos"]
                .as_u64()
                .ok_or("authored source event lease")?
    );
    if disjoint_clusters {
        let grid = &mut source_config["source"]["fitting"]["grid"];
        grid["max_latitude_deg"] = json!(38.1);
        grid["rows"] = json!(43);
    }
    if work_recovery {
        source_config["source"]["maximum_updates"] = json!(1);
    }
    let source_bytes = serde_json::to_vec(&source_config)?;
    let source_path = root.path().join("authored-source.json");
    fs::write(&source_path, &source_bytes)?;
    descriptor["verified_source"] = json!({
        "path":source_path,"sha256":format!("{:x}",Sha256::digest(source_bytes)),
        "authority":"authored.regional.source.loopback",
    });
    if local_magnitude {
        descriptor["verified_source"]["local_magnitude"] = json!(true);
        let triplets: Vec<_> = stations
            .iter()
            .map(|station| {
                ["Z", "N", "E"].map(|component| format!("FDSN:XF_{station}_00_H_H_{component}"))
            })
            .collect();
        descriptor["verified_station_assembly"] = json!({
            "maximum_wait_nanos": 500_000_000_u64,
            "release": "precision_aligned_triplet_or_deadline",
            "triplets": triplets,
        });
    }
    let forecast_request = if !work_recovery {
        let mut grid = source_config["source"]["fitting"]["grid"].clone();
        grid["rows"] = json!(5);
        grid["columns"] = json!(4);
        let request = serde_json::to_vec(&json!({
            "model_id": "boore-atkinson-2008-original-usgs-reference/1", "grid": grid,
            "region": "western_north_america_active_shallow_crust", "fault_style": "unspecified",
            "distance_basis": "point_surface_projection_scenario",
            "reference_site": {"vs30_mps":760.0,"label":"authored uniform rock"},
            "selected_sa_periods_s": [],
        }))?;
        let file = root.path().join("prediction-request.json");
        fs::write(&file, &request)?;
        descriptor["verified_source_prediction"] = json!({
            "path": file, "sha256": format!("{:x}", Sha256::digest(&request)),
        });
        Some(request)
    } else {
        None
    };
    let mut desktop_registry = None;
    let site_config = if !work_recovery {
        let site_time =
            eew_protocol::ProtocolTimestamp::from_utc(UtcTimestamp::from_unix_nanos(ORIGIN)?);
        let mut targets = vec![("authored.target", 34.01)];
        if disjoint_clusters {
            targets.push(("authored.healthy", 38.01));
        }
        targets.push(("authored.outside", 40.0));
        let sites = if local_magnitude {
            let mut pinned = eew_backend::site::SiteRegistry::load_local_file(
                root.path().join("pinned-sites.json"),
                32,
            )?;
            let mut desktop = eew_backend::site::SiteRegistry::load_local_file(
                root.path().join("desktop-sites.json"),
                32,
            )?;
            let mut sites = Vec::new();
            for (label, latitude) in targets {
                let draft = eew_protocol::MonitoredSiteDraft {
                    label: label.to_owned(),
                    latitude_degrees: latitude,
                    longitude_degrees: -118.0,
                    elevation_metres: None,
                    horizontal_uncertainty_metres: 100.0,
                    location_source: eew_protocol::LocationSource::Manual,
                    location_provider: None,
                    acquired_utc: site_time,
                    persistence: eew_protocol::SitePersistencePolicy::LocalFile,
                    privacy: eew_protocol::SitePrivacyPolicy::PrivateLocalExact,
                    active: true,
                    local_decision_profile_id: None,
                };
                let configured = pinned.create(draft.clone(), site_time)?;
                let registered = desktop.create(
                    eew_protocol::MonitoredSiteDraft {
                        latitude_degrees: if label == "authored.outside" {
                            40.01
                        } else {
                            latitude
                        },
                        ..draft
                    },
                    site_time,
                )?;
                assert_eq!(configured.site_id, registered.site_id);
                assert_eq!(configured.revision, registered.revision);
                assert_eq!(configured == registered, label == "authored.target");
                sites.push(serde_json::to_value(configured)?);
            }
            desktop_registry = Some(desktop);
            sites
        } else {
            targets.into_iter().map(|(id, latitude)| json!({
                    "schema_version": eew_protocol::MONITORED_SITE_STATE_SCHEMA,
                    "site_id": id, "revision": 1, "label": id,
                    "latitude_degrees": latitude, "longitude_degrees": -118.0,
                    "horizontal_uncertainty_metres": 100.0, "location_source": "manual",
                    "acquired_utc": site_time, "created_utc": site_time, "updated_utc": site_time,
                    "persistence": "local_file", "privacy": "private_local_exact", "active": true,
                })).collect()
        };
        let bytes = serde_json::to_vec(&sites)?;
        let file = root.path().join("source-sites.json");
        fs::write(&file, &bytes)?;
        descriptor["verified_source_sites"] = json!({
            "path": file, "sha256": format!("{:x}", Sha256::digest(&bytes)),
        });
        let policy = serde_json::to_vec(&json!({
            "site": sites[if disjoint_clusters { 1 } else { 0 }],
            "evidence_class": "component_only",
            "policy": {"profiles": [{
                "policy_id": "authored conditional policy",
                "policy_class": "human",
                "measure": "pga",
                "rule": {"kind": "conditional_source", "exceedance_threshold_si": 0.1,
                    "minimum_nominal_lead_s": 0.25,
                    "velocity_model": source_config["source"]["fitting"]["model"]},
                "levels": [{"ordinal": 1, "issue_score": 0.4, "retain_score": 0.2}],
                "maximum_lease_nanos": 4_000_000_000_u64,
            }]}
        }))?;
        let policy_path = root.path().join("conditional-source-policy.json");
        fs::write(&policy_path, &policy)?;
        descriptor["verified_conditional_source_policy"] = json!({
            "path": policy_path, "sha256": format!("{:x}", Sha256::digest(&policy)),
            "authority": "authored.regional.conditional.policy",
        });
        Some(bytes)
    } else {
        None
    };
    fs::write(&path, serde_json::to_vec(&descriptor)?)?;
    let clock = Arc::new(ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
            ORIGIN + i64::from(SECONDS) * 1_000_000_000,
        )?),
        MonotonicTimestamp::from_nanos(0),
    ));
    let peer_clock = Arc::clone(&clock);
    let station_journal = root.path().join("runs/a/regional.jsonl");
    let peer_journal = station_journal.clone();
    let source_journal = root.path().join("runs/a/regional-source.journal");
    let input_a = frames(first, SECONDS)?;
    let input_b = frames(second, SECONDS)?;
    let (stop, shutdown) = watch::channel(false);
    let (view_checked, wait_for_view) = tokio::sync::oneshot::channel();
    let peer = tokio::spawn(async move {
        let (accepted_a, accepted_b) = tokio::try_join!(a.accept(), b.accept())?;
        let (mut stream_a, _) = accepted_a;
        let (mut stream_b, _) = accepted_b;
        tokio::try_join!(negotiate(&mut stream_a), negotiate(&mut stream_b))?;
        let mut progress = StationDeliveryProgress::default();
        for (index, (packets_a, packets_b)) in input_a
            .chunks_exact(records_per_second)
            .zip(input_b.chunks_exact(records_per_second))
            .enumerate()
        {
            // Each acknowledged batch advances the authored receipt schedule.
            // The lease at the scripted provider loss is independent of host load.
            peer_clock
                .advance(PACKET_BATCH_STEP)
                .map_err(|error| error.to_string())?;
            for (a, b) in packets_a.iter().zip(packets_b) {
                tokio::try_join!(stream_a.write_all(a), stream_b.write_all(b))?;
            }
            progress
                .wait(&peer_journal, (index + 1) * records_per_second * 2)
                .await?;
        }
        if work_recovery {
            let deferred = wait_for_source_work(&source_journal, "deferred").await?;
            let retry_at = deferred["source_fit_work"]["retry_at_monotonic"]
                .as_u64()
                .ok_or("source monotonic retry clock")?;
            // Drain the last already-offered station batches at the original
            // clock before moving the quiet peers to the budget boundary.
            tokio::time::sleep(Duration::from_millis(300)).await;
            let before = peer_clock.now()?.monotonic.nanos();
            peer_clock.advance(DurationNanos::from_nanos(
                retry_at
                    .checked_sub(before + 1)
                    .ok_or("retry already due")?,
            ))?;
            tokio::time::sleep(Duration::from_millis(80)).await;
            peer_clock.advance(DurationNanos::from_nanos(1))?;
            wait_for_source_work(&source_journal, "resumed").await?;
            stop.send_replace(true);
            return Ok::<_, PeerError>(());
        }
        if local_magnitude {
            tokio::time::timeout(Duration::from_secs(12), wait_for_view).await??;
        }
        peer_clock
            .advance(PACKET_BATCH_STEP)
            .map_err(|error| error.to_string())?;
        stream_a.shutdown().await?;
        tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                let journal = fs::read_to_string(&peer_journal).unwrap_or_default();
                if journal
                    .lines()
                    .filter(|line| line.contains("\"record_type\":\"station_reset\""))
                    .count()
                    >= split
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .map_err(|_| "station journal did not record the three lost generations")?;
        stop.send_replace(true);
        Ok::<_, PeerError>(())
    });
    let context = ConfigValidationContext::new(None, root.path().join("unused-platform"));
    let (request, ready) = if local_magnitude {
        let (request, ready) = eewd::development_regional::StationViewRequest::new(
            eew_ingest::SeedLinkStationKey::new("XF", stations[0])?,
        );
        let (request, source_ready) = request.with_regional_source();
        (Some(request), Some((ready, source_ready)))
    } else {
        (None, None)
    };
    let is_prediction = |product: &ProductEnvelope| {
        product.product_kind == ProductKind::GroundMotionGrid
            && product.payload_schema_version == eew_products::source_prediction::FIELD_SCHEMA
    };
    let is_site_arrival = |product: &ProductEnvelope| {
        product.product_kind == ProductKind::SiteImpact
            && product.payload_schema_version == eew_products::site_arrival::SCHEMA
    };
    let is_inspection = |product: &ProductEnvelope| {
        product.product_kind == ProductKind::SiteImpact
            && product.payload_schema_version == source_inspection::SCHEMA
    };
    let is_source = |product: &ProductEnvelope| {
        matches!(
            product.product_kind,
            ProductKind::EventHypothesis | ProductKind::SourceRevision | ProductKind::ArrivalField
        ) || is_prediction(product)
    };
    let (run_finished, finished) = watch::channel(false);
    let observe = async {
        let Some((ready, source_ready)) = ready else {
            return Ok::<_, Box<dyn Error>>(None);
        };
        let receiver = ready.await?;
        let registry = desktop_registry
            .take()
            .ok_or("missing authored site registry")?;
        let mut service = station_view::backend(
            clock.clone(),
            receiver,
            eew_backend::waveform::LiveWaveformHistory::default(),
            Some(registry),
        )?;
        assert_eq!(service.site_registry().sites().len(), 2);
        let target = service
            .site_registry()
            .sites()
            .into_iter()
            .find(|site| site.label == "authored.target")
            .ok_or("matching desktop site")?
            .clone();
        source_ready
            .await?
            .ok_or("configured regional source view")?
            .attach(&mut service)?;
        let presented = tokio::time::timeout(Duration::from_millis(capture_wall_millis), async {
            loop {
                service.drive_lifecycle()?;
                let snapshot = service.snapshot();
                let products = snapshot
                    .products
                    .into_iter()
                    .filter(|product| {
                        is_source(product) || is_site_arrival(product) || is_inspection(product)
                    })
                    .filter(|product| product.lifecycle.is_current())
                    .collect::<Vec<_>>();
                let site_refs = products.iter().filter(|product| is_site_arrival(product));
                assert!(site_refs.clone().all(|product| {
                    product.payload["site_id"] == target.site_id.as_str()
                        && product.payload["site_revision"] == target.revision.get()
                }));
                let matched_site = site_refs.clone().any(|product| {
                    product.payload["sources"]
                        .as_array()
                        .is_some_and(|sources| {
                            sources.iter().any(|source| !source["values"].is_null())
                        })
                });
                let exact_inspection = products
                    .iter()
                    .find(|product| is_inspection(product))
                    .and_then(|product| {
                        serde_json::from_value::<source_inspection::Inspection>(
                            product.payload.clone(),
                        )
                        .ok()
                    })
                    .is_some_and(|view| {
                        view.stream_epoch == snapshot.stream_epoch
                            && view.service_instance_id == snapshot.service_instance_id
                            && view
                                .bind(&target, |id| {
                                    products.iter().find(|product| product.product_id == *id)
                                })
                                .is_some()
                    });
                if matched_site
                    && exact_inspection
                    && products.iter().any(|product| {
                        product.product_kind == ProductKind::SourceRevision
                            && product.payload["magnitude"]["value"].is_number()
                            && products.iter().any(|field| {
                                is_prediction(field)
                                    && field.payload["source"] == product.payload
                                    && field.payload["cells"].as_array().is_some_and(|cells| {
                                        !cells.is_empty()
                                            && cells.iter().all(|cell| cell["prediction"].is_null())
                                            && cells.iter().any(|cell| {
                                                cell["unavailable_reason"]
                                                    == "incompatible_magnitude"
                                            })
                                    })
                            })
                    })
                    && [ProductKind::EventHypothesis, ProductKind::ArrivalField]
                        .iter()
                        .all(|kind| products.iter().any(|product| product.product_kind == *kind))
                {
                    return Ok::<_, eew_backend::BackendError>(products);
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await??;
        view_checked
            .send(())
            .map_err(|()| "regional source test peer already ended")?;
        // The service owner continues polling while the peer loss and sealed
        // terminal cuts are in flight, even after the active display proof.
        while !*finished.borrow() {
            service.drive_lifecycle()?;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok(Some((service, presented)))
    };
    let run_producer = producer()?;
    let run = async {
        let result = eewd::development_regional::run_with_admission(
            &path,
            &context,
            run_producer,
            clock.clone(),
            shutdown,
            eewd::development_regional::RegionalRunOptions {
                working_retirement: true,
                station_motion: local_magnitude,
                ..Default::default()
            },
            eewd::development_regional::RegionalRunAdmission {
                station_view: request,
                ..Default::default()
            },
        )
        .await;
        run_finished.send_replace(true);
        result
    };
    let (result, presentation) = tokio::join!(run, observe);
    let presentation = presentation?;
    let result = result?;
    peer.await?.map_err(|error| error.to_string())?;
    assert_eq!(result["status"], "stopped", "{result:#}");
    let source = &result["verified_source"];
    assert!(source["failure"].is_null(), "{source:#}");
    assert_eq!(source["journal_terminal_state"], "closed");
    let current_connections = if work_recovery { 2 } else { 1 };
    assert_eq!(
        source["processing"]["registered_epochs"],
        records_per_second * current_connections
    );
    for connection in result["connections"].as_array().ok_or("connections")? {
        assert_eq!(
            connection["read_back_verified_records"],
            records_per_connection
        );
    }
    let rows = journal_rows(
        &root.path().join("runs/a/regional-source.jsonl"),
        &source["journal"],
        Some(8 * 1024 * 1024),
    )?;
    if work_recovery {
        let transitions: Vec<_> = rows
            .iter()
            .filter(|row| row.get("source_fit_work").is_some())
            .collect();
        assert_eq!(transitions.len(), 2, "{transitions:#?}");
        let deferred = transitions[0];
        let resumed = transitions[1];
        assert_eq!(deferred["source_fit_work"]["state"], "deferred");
        assert_eq!(deferred["source_fit_work"]["limit"], "updates");
        assert_eq!(deferred["products"], json!([]));
        assert_eq!(resumed["source_fit_work"]["state"], "resumed");
        assert!(resumed["station_admission_clock"].is_null());
        assert_eq!(
            resumed["processing_clock"]["monotonic"],
            deferred["source_fit_work"]["retry_at_monotonic"]
        );
        assert_eq!(
            source["processing"]["onsets"]["scientific_path_available"],
            true
        );
        assert_eq!(source["processing"]["source"]["updates"], 2);
        println!(
            "{}",
            json!({
                "verified_raw_records": records_per_connection * 2,
                "source_fit_work_deferred": deferred["source_fit_work"],
                "source_fit_work_resumed": resumed["processing_clock"],
                "clock_boundary": "authored monotonic time with quiet localhost peers",
                "warning_capability": false,
            })
        );
        return Ok(());
    }
    assert!(
        source["processing"]["source"]["births"]
            .as_u64()
            .is_some_and(|n| n > 0),
        "{source:#}"
    );
    let station = fs::read_to_string(station_journal)?;
    if let Some((mut service, presented)) = presentation {
        let forecast_rows = journal_rows(
            &root.path().join("runs/a/regional-source-prediction.jsonl"),
            &source["predictions"]["journal"],
            Some(8 * 1024 * 1024),
        )?;
        let site_rows = journal_rows(
            &root.path().join("runs/a/regional-site-arrivals.jsonl"),
            &source["site_references"]["journal"],
            Some(8 * 1024 * 1024),
        )?;
        let inspections: Vec<_> = presented
            .iter()
            .filter(|product| is_inspection(product))
            .collect();
        let [inspection] = inspections.as_slice() else {
            return Err("one selected-site inspection should have been published".into());
        };
        let inspection: source_inspection::Inspection =
            serde_json::from_value(inspection.payload.clone())?;
        let site = service
            .site_registry()
            .get(&inspection.site_id)
            .ok_or("registered inspection site")?;
        let parent = |id: &eew_protocol::OpaqueId| {
            presented.iter().find(|product| product.product_id == *id)
        };
        let bound = inspection
            .bind(site, parent)
            .ok_or("current inspection binding")?;
        let mut changed_site = site.clone();
        changed_site.label.push_str(" edited");
        assert!(inspection.bind(&changed_site, parent).is_none());
        let readback = inspection
            .readback
            .as_ref()
            .ok_or("durable conditional assessment")?;
        let mut changed_parent = parent(&readback.original.lineage[0].id)
            .ok_or("original forecast")?
            .clone();
        changed_parent.status_reason = Some("changed original bytes".into());
        assert!(
            inspection
                .bind(site, |id| {
                    if *id == changed_parent.product_id {
                        Some(&changed_parent)
                    } else {
                        parent(id)
                    }
                })
                .is_none()
        );
        let serialized_hash =
            |bytes: Vec<u8>| eew_domain::ContentHash::from_bytes(Sha256::digest(bytes).into());
        let repin_assessment = |readback: &mut source_inspection::Readback| {
            readback.cut.assessment_sha256 =
                serialized_hash(serde_json::to_vec(&readback.original)?);
            readback.cut.evaluation_sha256 =
                serialized_hash(serde_json::to_vec(&readback.original.payload)?);
            Ok::<_, serde_json::Error>(())
        };
        // The ordinary route accepts its configured profile with no explicit
        // site override. Change only the wrapper profile after binding an
        // authored explicit site and its matching assessment digest.
        assert!(site.local_decision_profile_id.is_none());
        let mut explicit_site = site.clone();
        let profile = OpaqueId::new("policy_profile", "authored.conditional.policy")?;
        explicit_site.local_decision_profile_id = Some(profile.clone());
        let mut explicit = inspection.clone();
        explicit.profile_id = profile.as_str().into();
        let explicit_readback = explicit
            .readback
            .as_mut()
            .ok_or("explicit profile readback")?;
        explicit_readback.original.payload["target"]["snapshot_sha256"] =
            serde_json::to_value(serialized_hash(serde_json::to_vec(&explicit_site)?))?;
        repin_assessment(explicit_readback)?;
        assert!(explicit.bind(&explicit_site, parent).is_some());
        explicit.profile_id = "substituted.policy".into();
        assert!(explicit.bind(&explicit_site, parent).is_none());

        // The other hypothesis has a valid original source of its own.
        // Re-pinning it and its original event identity cannot bind it to
        // the retained assessment's source from the first event.
        let [_, _, source_pin, hypothesis_pin] = readback.original.lineage.as_slice() else {
            return Err("four original assessment parents required".into());
        };
        let mut foreign_source = parent(&source_pin.id).ok_or("original source")?.clone();
        let mut foreign_hypothesis = parent(&hypothesis_pin.id)
            .ok_or("original hypothesis")?
            .clone();
        let mut foreign_event = readback.event;
        foreign_event.event_id.sequence = foreign_event
            .event_id
            .sequence
            .checked_add(1)
            .ok_or("second authored event sequence")?;
        let stem = format!(
            "event.{}.{}",
            foreign_event.event_id.authority_sha256.to_hex(),
            foreign_event.event_id.sequence
        );
        foreign_source.product_id = OpaqueId::new("product_id", format!("{stem}.source"))?;
        foreign_source.payload["product_id"] = json!(foreign_source.product_id);
        foreign_hypothesis.product_id = OpaqueId::new("product_id", format!("{stem}.hypothesis"))?;
        foreign_hypothesis.payload["hypothesis_id"] = json!(stem);
        foreign_hypothesis.payload["event_lifecycle"]["identity"] = json!(foreign_event);
        assert_eq!(
            eewd::source_event::match_revision(&foreign_source, &foreign_hypothesis)?,
            foreign_event
        );
        let mut mixed = inspection.clone();
        let mixed_readback = mixed.readback.as_mut().ok_or("mixed event readback")?;
        mixed_readback.original.lineage[3] = eewd::source_event::envelope_pin(&foreign_hypothesis)?;
        mixed_readback.event = foreign_event;
        repin_assessment(mixed_readback)?;
        assert!(
            mixed
                .bind(site, |id| {
                    if *id == foreign_hypothesis.product_id {
                        Some(&foreign_hypothesis)
                    } else {
                        parent(id)
                    }
                })
                .is_none()
        );

        let evaluated = bound.assessment.evaluated_at;
        assert!(bound.current_at(
            evaluated.monotonic,
            eew_protocol::ProtocolTimestamp::from_utc(evaluated.utc.utc()),
        ));
        assert!(!bound.current_at(evaluated.monotonic, bound.parent_cutoff_utc));
        assert!(!bound.current_at(
            bound.parent_cutoff_monotonic,
            eew_protocol::ProtocolTimestamp::from_utc(evaluated.utc.utc()),
        ));
        let publication = root
            .path()
            .join("runs/a/regional-conditional-source-decisions");
        let cut_bytes =
            fs::read(publication.join(format!("cut-{:08}.json", readback.cut.ordinal)))?;
        assert_eq!(
            format!("{:x}", Sha256::digest(&cut_bytes)),
            readback.cut.sha256.to_hex()
        );
        let cut: Value = serde_json::from_slice(&cut_bytes)?;
        assert_eq!(
            cut["decision_view"]["acknowledged_head"],
            serde_json::to_value(readback.cut.acknowledged_head)?
        );
        assert_eq!(cut["decision_revisions"], json!([]));
        assert_eq!(cut["acknowledgement_observed_clock"], Value::Null);
        assert_eq!(
            cut["reference_payload_sha256"],
            readback.cut.assessment_sha256.to_hex()
        );
        assert_eq!(
            fs::read(
                publication
                    .join("content")
                    .join(format!("{}.bin", readback.cut.assessment_sha256.to_hex()))
            )?,
            serde_json::to_vec(&readback.original)?,
        );
        for product in presented
            .into_iter()
            .filter(|product| !is_inspection(product))
        {
            let original = serde_json::to_value(&product)?;
            let owner = if is_prediction(&product) {
                &forecast_rows
            } else if is_site_arrival(&product) {
                &site_rows
            } else {
                &rows
            };
            assert!(
                owner
                    .iter()
                    .filter_map(|row| row["products"].as_array())
                    .any(|batch| batch.contains(&original)),
                "original regional product missing from admitted journal: {}",
                product.product_id.as_str()
            );
        }
        let mut epoch = service.snapshot().stream_epoch;
        let snapshot = loop {
            let delta = service.drive_lifecycle()?;
            let snapshot = service.snapshot();
            // A coherent epoch replacement also returns no delta. The
            // independent site owner may still have its sealed terminal queued.
            if delta.is_none() && snapshot.stream_epoch == epoch {
                break snapshot;
            }
            epoch = snapshot.stream_epoch;
        };
        assert!(
            snapshot
                .products
                .iter()
                .filter(|product| is_inspection(product))
                .all(|product| { product.payload["readback"].is_null() })
        );
        let terminal_site: Vec<_> = snapshot
            .products
            .iter()
            .filter(|product| is_site_arrival(product))
            .collect();
        let [terminal] = terminal_site.as_slice() else {
            return Err(
                "one pinned desktop site reference should remain as terminal evidence".into(),
            );
        };
        assert_eq!(terminal.lifecycle, eew_protocol::Lifecycle::Expired);
        assert_eq!(terminal.payload["sources"], json!([]));
        let terminal = serde_json::to_value(terminal)?;
        assert!(
            site_rows
                .iter()
                .filter_map(|row| row["products"].as_array())
                .any(|batch| batch.contains(&terminal))
        );
        assert!(
            snapshot
                .products
                .iter()
                .filter(|product| is_source(product))
                .all(|product| !product.lifecycle.is_current())
        );
        let is_observation = |product: &ProductEnvelope| {
            matches!(
                product.product_kind,
                ProductKind::DetectionObservation | ProductKind::PhasePick
            )
        };
        let selected_originals: BTreeMap<_, _> = station
            .lines()
            .map(serde_json::from_str::<Value>)
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .filter(|row| row["station"] == stations[0])
            .flat_map(|mut row| {
                row["products"]
                    .take()
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
            })
            .map(serde_json::from_value::<ProductEnvelope>)
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .filter(is_observation)
            .map(|product| (product.product_id.clone(), product))
            .collect();
        let displayed: BTreeMap<_, _> = snapshot
            .products
            .into_iter()
            .filter(is_observation)
            .map(|product| (product.product_id.clone(), product))
            .collect();
        assert!(
            selected_originals
                .values()
                .any(|p| p.product_kind == ProductKind::PhasePick)
        );
        assert!(
            selected_originals
                .values()
                .any(|p| p.product_kind == ProductKind::DetectionObservation)
        );
        assert_eq!(displayed, selected_originals);
    }
    let magnitude = if local_magnitude {
        verify_original_source_archive(&root.path().join("runs/a"), &rows)?;
        Some(verify_admitted_magnitude_waveforms(&station, &rows)?)
    } else {
        None
    };
    let station_picks: BTreeMap<_, _> = station
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .flat_map(|mut row| {
            row["products"]
                .take()
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .filter(|product| product["product_kind"] == "phase_pick")
        .map(|raw| {
            let product: ProductEnvelope = serde_json::from_value(raw)?;
            let digest = format!("{:x}", Sha256::digest(serde_json::to_vec(&product)?));
            Ok::<_, serde_json::Error>((product.product_id, digest))
        })
        .collect::<Result<_, _>>()?;
    let mut heads = BTreeMap::new();
    let mut source_revisions = 0;
    let mut arrival_revisions = 0;
    let mut loss_withdrawals = 0;
    let mut terminal_withdrawals = 0;
    let mut source_withdrawn_at_loss = false;
    let mut arrival_withdrawn_at_loss = false;
    let mut event_clusters = BTreeMap::new();
    let mut simultaneous_clusters = false;
    let mut other_cluster_survived_loss = false;
    let mut event_transitions = Vec::new();
    for row in rows.iter().filter(|row| {
        row["record_type"] == "native_source_update" || row["record_type"] == "finalization"
    }) {
        let finalizing = row["record_type"] == "finalization";
        for raw in row["products"].as_array().ok_or("source products")? {
            let product: ProductEnvelope = serde_json::from_value(raw.clone())?;
            product.validate()?;
            if product.product_kind == ProductKind::EventHypothesis {
                event_transitions.push(json!({
                    "processing_clock": row["processing_clock"],
                    "record_type": row["record_type"],
                    "withdrawal_trigger": row["withdrawal_trigger"],
                    "lifecycle": raw["lifecycle"],
                    "event": product.product_id,
                    "expiry_utc": raw["expiry_utc"],
                    "reason": raw["status_reason"],
                }));
            }
            if finalizing {
                assert!(!product.lifecycle.is_current());
                terminal_withdrawals += 1;
            }
            if product.lifecycle.is_current() {
                if disjoint_clusters && product.product_kind == ProductKind::EventHypothesis {
                    let inputs = product.payload["input_provenance"]
                        .as_array()
                        .ok_or("hypothesis input provenance")?;
                    let belongs_to = |owners: &[&str]| {
                        inputs.len() >= 4
                            && inputs.iter().all(|input| {
                                input["stream"]["network"] == "XF"
                                    && input["stream"]["station"]
                                        .as_str()
                                        .is_some_and(|station| owners.contains(&station))
                            })
                    };
                    let lost_cluster = belongs_to(first);
                    assert!(lost_cluster || belongs_to(second), "{product:?}");
                    event_clusters.insert(product.product_id.clone(), lost_cluster);
                }
                if product.product_kind == ProductKind::SourceRevision
                    && product.payload_schema_version
                        != eew_backend::source::live::SOURCE_MAGNITUDE_SCHEMA
                {
                    source_revisions += 1;
                    let mut picks = 0;
                    for pin in &product.lineage {
                        if let Some(original) = station_picks.get(&pin.id) {
                            assert_eq!(pin.sha256.as_ref().ok_or("pick hash")?.to_hex(), *original);
                            picks += 1;
                        }
                    }
                    assert!(picks >= 4, "source must bind the original picks");
                } else if product.product_kind == ProductKind::ArrivalField {
                    arrival_revisions += 1;
                }
                heads.insert(product.product_id.clone(), product.revision);
            } else {
                assert!(heads.remove(&product.product_id).is_some());
                let owning_cluster = event_clusters.remove(&product.product_id);
                if row["withdrawal_trigger"] == "selected_station_generation_changed" {
                    let station = row["withdrawal_station"]["station"]
                        .as_str()
                        .ok_or("source withdrawal lost-station code")?;
                    assert_eq!(row["withdrawal_station"]["network"], "XF");
                    assert!(first.contains(&station));
                    if product.product_kind == ProductKind::EventHypothesis {
                        assert!(product.payload["input_provenance"].as_array().is_some_and(
                            |inputs| inputs.iter().any(|input| {
                                input["stream"]["network"] == "XF"
                                    && input["stream"]["station"] == station
                            })
                        ));
                        if disjoint_clusters {
                            assert_eq!(owning_cluster, Some(true));
                            other_cluster_survived_loss |=
                                event_clusters.values().any(|lost| !lost);
                        }
                    }
                    loss_withdrawals += 1;
                    source_withdrawn_at_loss |= product.product_kind == ProductKind::SourceRevision;
                    arrival_withdrawn_at_loss |= product.product_kind == ProductKind::ArrivalField;
                }
            }
        }
        simultaneous_clusters |=
            event_clusters.values().any(|lost| *lost) && event_clusters.values().any(|lost| !lost);
    }
    assert!(
        source_revisions > 0
            && arrival_revisions > 0
            && source_withdrawn_at_loss
            && arrival_withdrawn_at_loss
            && heads.is_empty(),
        "{source_revisions} source revisions, {arrival_revisions} arrival revisions, {loss_withdrawals} loss withdrawals, {} remaining heads\nEvent transitions: {event_transitions:#?}",
        heads.len(),
    );
    assert!(
        !disjoint_clusters
            || (simultaneous_clusters && other_cluster_survived_loss && terminal_withdrawals > 0),
        "simultaneous clusters {simultaneous_clusters}, independent loss recovery {other_cluster_survived_loss}, terminal withdrawals {terminal_withdrawals}"
    );
    let site_evidence = site_config
        .as_ref()
        .map(|config| {
            verify_site_arrival_trajectory(root.path(), source, &rows, config, disjoint_clusters)
        })
        .transpose()?;
    let forecast_evidence = forecast_request
        .as_ref()
        .map(|request| {
            verify_source_prediction_trajectory(
                root.path(),
                source,
                &rows,
                request,
                disjoint_clusters,
            )
        })
        .transpose()?;
    let policy_evidence = verify_conditional_policy_trajectory(root.path(), source, &rows)?;
    println!(
        "{}",
        json!({
            "raw_records":records_per_connection*2,"original_picks":station_picks.len(),
            "source_revisions":source_revisions,"arrival_revisions":arrival_revisions,
            "loss_withdrawals":loss_withdrawals,"source_births":source["processing"]["source"]["births"],
            "terminal_withdrawals":terminal_withdrawals,
            "registered_epochs":source["processing"]["registered_epochs"],
            "simultaneous_disjoint_clusters":simultaneous_clusters,
            "other_cluster_survived_provider_loss":other_cluster_survived_loss,
            "site_arrival_evidence":site_evidence,
            "source_prediction_evidence":forecast_evidence,
            "conditional_policy_evidence":policy_evidence,
            "local_magnitude_evidence":magnitude,
            "clock_boundary":"authored receipt UTC and monotonic schedule; actual localhost transport",
            "scripted_loss_monotonic_nanos":scripted_loss_nanos,
            "provider_contacted":false,"warning_capability":false,
        })
    );
    Ok(())
}

fn verify_conditional_policy_trajectory(
    root: &Path,
    source: &Value,
    source_rows: &[Value],
) -> Result<Value, Box<dyn Error>> {
    use eew_backend::lifecycle::BackendLifecycle;
    use eew_core::{EventLifecycleLedgerHead, EventLifecycleRecord};
    use eew_domain::ContentHash;
    use eew_protocol::ProductEnvelope;
    use std::collections::BTreeMap;

    let run = root.join("runs/a");
    let anchor = &source["processing"]["registered_event_ledger"];
    let event_root = run.join(
        anchor["directory"]
            .as_str()
            .ok_or("event ledger directory")?,
    );
    let registration = ContentHash::from_hex(
        anchor["registration_sha256"]
            .as_str()
            .ok_or("event registration")?,
    )?;
    let head = EventLifecycleLedgerHead {
        sequence: anchor["acknowledged_sequence"]
            .as_u64()
            .ok_or("event head sequence")?,
        commit_sha256: ContentHash::from_hex(
            anchor["acknowledged_commit_sha256"]
                .as_str()
                .ok_or("event head hash")?,
        )?,
    };
    let snapshot = BackendLifecycle::read_snapshot(&event_root, registration, head)?;
    assert!(!snapshot.has_retained_unacknowledged_tail());
    assert_eq!(snapshot.ledger().head(), head);
    let mut ledger_events = BTreeMap::new();
    for sequence in 1..=head.sequence {
        let commit: Value = serde_json::from_slice(&fs::read(
            event_root
                .join("ledger")
                .join(format!("commit-{sequence:020}.json")),
        )?)?;
        for record in
            serde_json::from_value::<Vec<EventLifecycleRecord>>(commit["revisions"].clone())?
        {
            assert!(ledger_events.insert(record.identity, record).is_none());
        }
    }
    let status = &source["conditional_policy"];
    assert_eq!(status["journal_terminal_state"], "closed");
    assert!(status["failure"].is_null(), "{status:#}");
    assert_eq!(status["processing"]["scored_assessments"], 0);
    assert_eq!(status["signed_decisions"]["terminal"], "upstream_closed");
    assert_eq!(status["signed_decisions"]["decision_revisions"], 0);
    assert!(
        status["signed_decisions"]["failure"].is_null(),
        "{status:#}"
    );
    let policy = fs::read(root.join("conditional-source-policy.json"))?;
    assert_eq!(
        fs::read(run.join("regional-conditional-source-policy.json"))?,
        policy
    );
    let policy_rows = journal_rows(
        &run.join("regional-conditional-source-policy.jsonl"),
        &status["journal"],
        Some(8 * 1024 * 1024),
    )?;
    assert_eq!(
        policy_rows[0]["selection"]["original_configuration_sha256"],
        format!("{:x}", Sha256::digest(&policy))
    );
    let mut parents = BTreeMap::new();
    for (track, file) in [
        ("predictions", "regional-source-prediction.jsonl"),
        ("site_references", "regional-site-arrivals.jsonl"),
    ] {
        for row in journal_rows(
            &run.join(file),
            &source[track]["journal"],
            Some(8 * 1024 * 1024),
        )? {
            for raw in row["products"].as_array().into_iter().flatten() {
                let product: ProductEnvelope = serde_json::from_value(raw.clone())?;
                let id = format!("{:x}", Sha256::digest(serde_json::to_vec(&product)?));
                parents.insert(id, product);
            }
        }
    }
    let mut original_events = BTreeMap::new();
    for (index, row) in source_rows.iter().enumerate() {
        for raw in row["products"].as_array().into_iter().flatten() {
            let product: ProductEnvelope = serde_json::from_value(raw.clone())?;
            let pin = eewd::source_event::envelope_pin(&product)?;
            original_events.insert(pin.sha256.ok_or("event digest")?, (index, product));
        }
    }
    assert_eq!(
        source["predictions"]["processing"]["unmatched_event_revisions"],
        0
    );
    let mut paired = 0_u64;
    let mut magnitude_refusals = 0;
    for row in policy_rows {
        for raw in row["products"].as_array().into_iter().flatten() {
            let product: ProductEnvelope = serde_json::from_value(raw.clone())?;
            product.validate()?;
            assert!(!product.lifecycle.is_current());
            let content = &product.payload;
            let field = &parents[content["forecast_envelope_sha256"]
                .as_str()
                .ok_or("forecast hash")?];
            let arrival = &parents[content["arrival_envelope_sha256"]
                .as_str()
                .ok_or("arrival hash")?];
            let source_digest = content["source_envelope_sha256"]
                .as_str()
                .ok_or("source hash")?;
            let [_, _, source_pin, hypothesis_pin] = product.lineage.as_slice() else {
                return Err("conditional assessment is missing event emission pins".into());
            };
            let source_hash = source_pin.sha256.ok_or("missing original source pin")?;
            let hypothesis_hash = hypothesis_pin
                .sha256
                .ok_or("missing original hypothesis pin")?;
            let (source_index, source_original) = &original_events[&source_hash];
            let (hypothesis_index, hypothesis_original) = &original_events[&hypothesis_hash];
            assert_eq!(source_hash.to_hex(), source_digest);
            assert_eq!(source_index, hypothesis_index);
            assert_eq!(
                *source_pin,
                eewd::source_event::envelope_pin(source_original)?
            );
            assert_eq!(
                *hypothesis_pin,
                eewd::source_event::envelope_pin(hypothesis_original)?
            );
            let event = eewd::source_event::match_revision(source_original, hypothesis_original)?;
            let original: EventLifecycleRecord =
                serde_json::from_value(hypothesis_original.payload["event_lifecycle"].clone())?;
            assert_eq!(ledger_events.get(&event), Some(&original));
            assert_eq!(field.payload["measure"]["measure"], "pga");
            assert!(
                arrival.payload["sources"]
                    .as_array()
                    .ok_or("arrival sources")?
                    .iter()
                    .any(|row| row["source"]["envelope_sha256"] == source_digest
                        && row["source"]["product_id"] == field.payload["source"]["product_id"]
                        && row["source"]["revision"] == field.payload["source"]["revision"])
            );
            assert!(content["score"]["value"].is_null());
            assert_eq!(content["warning_capability"], false);
            assert!(content["valid_until_monotonic"].is_null());
            if content["score"]["unavailable"] == "source_prediction_unavailable" {
                assert!(content["score"]["nominal_s_lead_s"].as_f64().is_some());
                magnitude_refusals += 1;
            }
            paired += 1;
        }
    }
    assert!(magnitude_refusals > 0);
    assert_eq!(status["processing"]["paired_assessments"], paired);
    Ok(
        json!({"paired_assessments": paired, "magnitude_refusals_with_lead": magnitude_refusals,
        "scored_assessments": 0, "registered_event_revision_matches": paired,
        "acknowledged_event_commits":head.sequence}),
    )
}

fn verify_original_source_archive(run: &Path, rows: &[Value]) -> Result<(), Box<dyn Error>> {
    use eew_domain::{ContentHash, MonotonicTimestamp};
    use eewd::development_regional::inspect_regional_event_archive;

    let result = run.join("result.json");
    let terminal = run.join("regional-source.journal/finalization.jsonl");
    let result_bytes = fs::read(&result)?;
    let terminal_bytes = fs::read(&terminal)?;
    let result_pin = ContentHash::from_bytes(Sha256::digest(&result_bytes).into());
    let terminal_pin = ContentHash::from_bytes(Sha256::digest(&terminal_bytes).into());
    let mut positions = [None; 2];
    for (ordinal, row) in rows.iter().enumerate() {
        let Some(products) = row["products"].as_array() else {
            continue;
        };
        let has = |kind, lifecycle| {
            products
                .iter()
                .any(|p| p["product_kind"] == kind && p["lifecycle"] == lifecycle)
        };
        let arrivals = |lifecycle| {
            ["P", "S"].iter().all(|phase| {
                products.iter().any(|p| {
                    p["product_kind"] == "arrival_field"
                        && p["lifecycle"] == lifecycle
                        && p["payload"]["phase"] == *phase
                })
            })
        };
        if has("event_hypothesis", "active")
            && arrivals("active")
            && products.iter().any(|p| {
                p["payload_schema_version"] == eew_backend::source::live::SOURCE_MAGNITUDE_SCHEMA
                    && p["payload"]["estimate"]["value"].is_number()
            })
        {
            positions[0] = Some((ordinal, row));
        }
        if has("event_hypothesis", "cancelled")
            && has("source_revision", "cancelled")
            && arrivals("cancelled")
            && row["withdrawal_trigger"] == "selected_station_generation_changed"
        {
            positions[1] = Some((ordinal, row));
        }
    }
    for position in positions {
        let (ordinal, original) = position.ok_or("original source or loss row is missing")?;
        let processing = original["processing_clock"]["monotonic"]
            .as_u64()
            .ok_or("original source clock")?;
        let cut = inspect_regional_event_archive(
            &result,
            result_pin,
            terminal_pin,
            MonotonicTimestamp::from_nanos(processing),
            Some(u64::try_from(ordinal)?),
        )?;
        assert_eq!(cut["recorded_source_cut"], *original);
        assert_eq!(cut["warning_capability"], false);
    }
    let bad_pin = ContentHash::from_bytes([0; 32]);
    let Err(refusal) = inspect_regional_event_archive(
        &result,
        result_pin,
        bad_pin,
        MonotonicTimestamp::from_nanos(0),
        None,
    ) else {
        return Err("regional source finalization accepted a wrong pin".into());
    };
    assert!(refusal.to_string().contains("terminal SHA-256 mismatch"));
    assert_eq!(fs::read(result)?, result_bytes);
    assert_eq!(fs::read(terminal)?, terminal_bytes);
    Ok(())
}

fn verify_admitted_magnitude_waveforms(
    station_journal: &str,
    source_journal: &[Value],
) -> Result<Value, Box<dyn Error>> {
    use eew_backend::source::live::{SOURCE_MAGNITUDE_SCHEMA, regional_publication_expiry};
    use eew_protocol::ProductEnvelope;
    use std::collections::BTreeMap;

    let mut witnesses = BTreeMap::new();
    let mut usable_windows = 0;
    for line in station_journal.lines() {
        let row: Value = serde_json::from_str(line)?;
        assert!(row.get("local_magnitude_failure").is_none());
        for witness in row["local_magnitude_waveforms"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let parent = row["products"]
                .as_array()
                .ok_or("motion products")?
                .iter()
                .find(|parent| {
                    parent["product_id"] == witness["motion_product_id"]
                        && parent["revision"] == witness["motion_revision"]
                        && parent["product_kind"] == "station_ground_motion"
                        && parent["lifecycle"] == "active"
                })
                .ok_or("magnitude witness has no exact motion parent in its journal cut")?;
            let digest = format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(&parent["payload"])?)
            );
            assert_eq!(witness["motion_payload_sha256"], digest);
            let key = (
                parent["product_id"]
                    .as_str()
                    .ok_or("motion identity")?
                    .to_owned(),
                parent["revision"].as_u64().ok_or("motion revision")?,
            );
            usable_windows +=
                usize::from(witness["sample_count"].as_u64().ok_or("sample count")? > 0);
            assert!(witnesses.insert(key, witness.clone()).is_none());
        }
    }
    assert!(!witnesses.is_empty() && usable_windows > 0);
    let mut available = 0;
    let mut withdrawn = false;
    let mut original_inputs = 0;
    for row in source_journal {
        let products = row["products"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|value| serde_json::from_value::<ProductEnvelope>(value.clone()))
            .collect::<Result<Vec<_>, _>>()?;
        for magnitude in products
            .iter()
            .filter(|p| p.payload_schema_version == SOURCE_MAGNITUDE_SCHEMA)
        {
            if row["record_type"] == "finalization" {
                continue;
            }
            let parent = products
                .iter()
                .find(|p| {
                    magnitude.payload["source_product_id"] == p.product_id.as_str()
                        && magnitude.revision == p.revision
                })
                .ok_or("magnitude companion's source parent absent")?;
            let parent_digest =
                format!("{:x}", Sha256::digest(serde_json::to_vec(&parent.payload)?));
            assert_eq!(
                magnitude.lineage[0]
                    .sha256
                    .ok_or("source payload pin")?
                    .to_hex(),
                parent_digest
            );
            assert_eq!(magnitude.lifecycle, parent.lifecycle);
            assert_eq!(magnitude.expiry_utc, parent.expiry_utc);
            assert_eq!(magnitude.payload["estimate"], parent.payload["magnitude"]);
            assert_eq!(
                regional_publication_expiry(magnitude, &products)?.nanos(),
                parent.payload["live_timing"]["expiry_monotonic"]
                    .as_u64()
                    .ok_or("source lease")?
            );
            assert!(regional_publication_expiry(magnitude, &[]).is_err());
            if magnitude.lifecycle.is_current()
                && magnitude.payload["estimate"]["value"].is_number()
            {
                assert_eq!(
                    magnitude.payload["estimate"]["scale"],
                    "ML_hutton_boore1987_development"
                );
                available += 1;
            }
            withdrawn |= !magnitude.lifecycle.is_current()
                && row["withdrawal_trigger"] == "selected_station_generation_changed";
            for station in magnitude.payload["stations"]
                .as_array()
                .ok_or("magnitude stations")?
            {
                for input in station["inputs"]
                    .as_array()
                    .ok_or("station waveform references")?
                {
                    let key = (
                        input["motion_product_id"]
                            .as_str()
                            .ok_or("reference identity")?
                            .to_owned(),
                        input["motion_revision"]
                            .as_u64()
                            .ok_or("reference revision")?,
                    );
                    let witness = witnesses
                        .get(&key)
                        .ok_or("source used an unadmitted waveform")?;
                    assert_eq!(
                        input["waveform_values_sha256"],
                        witness["waveform_values_sha256"]
                    );
                    assert_eq!(
                        input["motion_payload_sha256"],
                        witness["motion_payload_sha256"]
                    );
                    assert_eq!(
                        input["coefficient_bits_sha256"],
                        witness["coefficient_bits_sha256"]
                    );
                    assert!(
                        witness["waveform_ready_monotonic"]
                            .as_u64()
                            .ok_or("waveform availability")?
                            <= row["processing_clock"]["monotonic"]
                                .as_u64()
                                .ok_or("source cut clock")?
                    );
                    original_inputs += 1;
                }
            }
        }
    }
    assert!(
        available > 0,
        "source never acquired two usable magnitude stations"
    );
    assert!(withdrawn, "lost source's magnitude must be withdrawn");
    assert!(original_inputs > 0);
    Ok(json!({
        "admitted_waveform_witnesses": witnesses.len(),
        "windows_with_waveform_values": usable_windows,
        "available_magnitude_revisions": available,
        "original_waveform_references_verified": original_inputs,
        "withdrawn_after_loss": withdrawn,
    }))
}

fn verify_source_prediction_trajectory(
    root: &Path,
    source: &Value,
    source_rows: &[Value],
    request: &[u8],
    disjoint_clusters: bool,
) -> Result<Value, Box<dyn Error>> {
    use eew_protocol::{ProductEnvelope, ProductKind};
    use std::collections::{BTreeMap, BTreeSet};

    let forecasts = &source["predictions"];
    assert_eq!(forecasts["journal_terminal_state"], "closed");
    assert!(forecasts["failure"].is_null(), "{forecasts:#}");
    assert_eq!(forecasts["processing"]["late_active_revisions"], 0);
    assert_eq!(forecasts["processing"]["late_active_fields"], 0);
    let run = root.join("runs/a");
    assert_eq!(
        fs::read(run.join("regional-source-prediction-config.json"))?,
        request
    );
    let rows = journal_rows(
        &run.join("regional-source-prediction.jsonl"),
        &forecasts["journal"],
        Some(8 * 1024 * 1024),
    )?;
    let request_sha = format!("{:x}", Sha256::digest(request));
    assert_eq!(rows[0]["selection"]["original_request_sha256"], request_sha);
    let mut originals = BTreeMap::new();
    let mut lost_sources = BTreeSet::new();
    for row in source_rows {
        for raw in row["products"].as_array().into_iter().flatten() {
            let product: ProductEnvelope = serde_json::from_value(raw.clone())?;
            if product.product_kind == ProductKind::SourceRevision {
                if row["withdrawal_trigger"] == "selected_station_generation_changed"
                    && !product.lifecycle.is_current()
                {
                    lost_sources.insert(product.product_id.clone());
                }
                originals.insert(
                    (
                        product.product_id.as_str().to_owned(),
                        product.revision.get(),
                    ),
                    product,
                );
            }
        }
    }
    let mut active = BTreeMap::new();
    let mut forecast_count = 0;
    let mut magnitude_refusals = 0;
    let mut terminal_count = 0;
    let mut healthy_fields_survived_loss = false;
    for row in &rows {
        if row["record_type"] == "native_source_prediction_update" {
            assert!(row.get("source_dispatch_clock").is_some());
        }
        for raw in row["products"].as_array().into_iter().flatten() {
            let forecast: ProductEnvelope = serde_json::from_value(raw.clone())?;
            forecast.validate()?;
            assert_eq!(forecast.product_kind, ProductKind::GroundMotionGrid);
            let body = &forecast.payload;
            let parent_body = &body["source"];
            let key = (
                parent_body["product_id"]
                    .as_str()
                    .ok_or("original source id")?
                    .to_owned(),
                parent_body["revision"]
                    .as_u64()
                    .ok_or("original source revision")?,
            );
            let parent = originals.get(&key).ok_or("original source envelope")?;
            assert_eq!(parent_body, &parent.payload);
            let parent_sha = format!("{:x}", Sha256::digest(serde_json::to_vec(parent)?));
            assert!(forecast.lineage.iter().any(|pin| {
                pin.id == parent.product_id
                    && pin.sha256.is_some_and(|sha| sha.to_hex() == parent_sha)
            }));
            assert!(forecast.lineage.iter().any(|pin| {
                pin.id.as_str() == "regional-source-prediction-config"
                    && pin.sha256.is_some_and(|sha| sha.to_hex() == request_sha)
            }));
            assert_eq!(body["warning_capability"], false);
            let cells = body["cells"].as_array().ok_or("forecast cells")?;
            assert!(cells.iter().all(|cell| cell["prediction"].is_null()));
            if forecast.lifecycle.is_current() {
                assert!(parent.lifecycle.is_current());
                assert_eq!(forecast.expiry_utc, parent.expiry_utc);
                forecast_count += 1;
                magnitude_refusals += cells
                    .iter()
                    .filter(|cell| cell["unavailable_reason"] == "incompatible_magnitude")
                    .count();
                active.insert(
                    forecast.product_id,
                    (forecast.revision, parent.product_id.clone()),
                );
            } else {
                let prior = active
                    .remove(&forecast.product_id)
                    .ok_or("prior forecast head")?;
                assert!(forecast.revision > prior.0);
                if lost_sources.contains(&parent.product_id) {
                    healthy_fields_survived_loss |= active
                        .values()
                        .any(|(_, source)| source != &parent.product_id);
                }
                terminal_count += 1;
            }
        }
    }
    assert!(forecast_count >= 2 && magnitude_refusals > 0 && terminal_count >= 2);
    assert!(!disjoint_clusters || healthy_fields_survived_loss);
    assert!(active.is_empty());
    Ok(
        json!({"active_reference_fields":forecast_count,"incompatible_magnitude_cells":magnitude_refusals,
        "terminal_fields":terminal_count,"predicted_values":0,
        "healthy_fields_survived_loss":healthy_fields_survived_loss}),
    )
}

fn verify_site_arrival_trajectory(
    root: &Path,
    source: &Value,
    source_rows: &[Value],
    config: &[u8],
    disjoint_clusters: bool,
) -> Result<Value, Box<dyn Error>> {
    use eew_protocol::{Lifecycle, ProductEnvelope, ProductKind};
    use std::collections::BTreeMap;

    let sites: Vec<eew_protocol::MonitoredSite> = serde_json::from_slice(config)?;
    let reference = &source["site_references"];
    assert_eq!(reference["journal_terminal_state"], "closed");
    assert!(reference["failure"].is_null(), "{reference:#}");
    let site_count = if disjoint_clusters { 3 } else { 2 };
    assert_eq!(reference["processing"]["site_count"], site_count);
    let run = root.join("runs/a");
    assert_eq!(fs::read(run.join("regional-source-sites.json"))?, config);
    let rows = journal_rows(
        &run.join("regional-site-arrivals.jsonl"),
        &reference["journal"],
        Some(8 * 1024 * 1024),
    )?;
    assert_eq!(
        rows[0]["selection"]["site_configuration_sha256"],
        format!("{:x}", Sha256::digest(config))
    );
    assert_eq!(
        rows[0]["selection"]["source_configuration_sha256"],
        source["processing"]["configuration_sha256"]
    );
    let loss_cut = source_rows
        .iter()
        .find(|row| {
            row["withdrawal_trigger"] == "selected_station_generation_changed"
                && row["products"].as_array().is_some_and(|products| {
                    products.iter().any(|p| {
                        p["product_kind"] == "source_revision" && p["lifecycle"] == "cancelled"
                    })
                })
        })
        .and_then(|row| row["processing_clock"]["monotonic"].as_u64())
        .ok_or("original source loss cut")?;
    let mut originals = BTreeMap::new();
    for row in source_rows {
        for original in row["products"].as_array().into_iter().flatten() {
            let product: ProductEnvelope = serde_json::from_value(original.clone())?;
            originals.insert(
                (
                    product.product_id.as_str().to_owned(),
                    product.revision.get(),
                ),
                product,
            );
        }
    }
    let mut projected = 0;
    let mut outside = 0;
    let mut first_target_available = false;
    let mut cleared_after_loss = false;
    let mut healthy_after_loss = false;
    let mut terminal = 0;
    let mut previous = BTreeMap::new();
    for row in &rows {
        if row["record_type"] == "native_site_arrival_update" {
            assert!(row.get("source_dispatch_clock").is_some());
            assert!(row.get("station_admission_clock").is_none());
        }
        for raw in row["products"].as_array().into_iter().flatten() {
            let product: ProductEnvelope = serde_json::from_value(raw.clone())?;
            product.validate()?;
            assert_eq!(product.product_kind, ProductKind::SiteImpact);
            let payload = &product.payload;
            assert_eq!(payload["warning_capability"], false);
            assert_eq!(payload["clock"]["mode"], "live");
            assert_eq!(payload["clock"]["data_age_qualified"], false);
            let prior = previous.insert(product.product_id.clone(), product.revision);
            assert_eq!(
                prior.map_or(
                    Some(eew_protocol::Revision::FIRST),
                    eew_protocol::Revision::next
                ),
                Some(product.revision)
            );
            if !product.lifecycle.is_current() {
                assert_eq!(product.lifecycle, Lifecycle::Expired);
                assert_eq!(payload["sources"], json!([]));
                terminal += 1;
                continue;
            }
            let site_id = payload["site_id"].as_str().ok_or("site identity")?;
            let pinned = sites
                .iter()
                .find(|site| site.site_id.as_str() == site_id)
                .ok_or("site references must name a pinned target")?;
            assert_eq!(payload["site_revision"], pinned.revision.get());
            let site = pinned.label.as_str();
            let tracks = payload["sources"]
                .as_array()
                .ok_or("regional arrival references")?;
            let has_values = tracks.iter().any(|track| !track["values"].is_null());
            let at_or_after_loss = row["processing_clock"]["monotonic"]
                .as_u64()
                .is_some_and(|clock| clock >= loss_cut);
            if site == "authored.target" {
                if has_values {
                    first_target_available = true;
                } else {
                    cleared_after_loss |= first_target_available && at_or_after_loss;
                }
            }
            healthy_after_loss |= site == "authored.healthy" && cleared_after_loss && has_values;
            for track in tracks {
                let original = &track["source"];
                for pin in std::iter::once(original).chain(
                    track["original_arrivals"]
                        .as_array()
                        .ok_or("arrivals")?
                        .iter()
                        .filter(|value| !value.is_null()),
                ) {
                    let key = (
                        pin["product_id"].as_str().ok_or("parent ID")?.to_owned(),
                        pin["revision"].as_u64().ok_or("parent revision")?,
                    );
                    let parent = originals
                        .get(&key)
                        .ok_or("parent missing from the original source journal")?;
                    assert!(parent.lifecycle.is_current());
                    assert_eq!(
                        pin["envelope_sha256"],
                        format!("{:x}", Sha256::digest(serde_json::to_vec(&parent)?))
                    );
                    assert_eq!(
                        pin["expiry_monotonic"],
                        parent.payload["live_timing"]["expiry_monotonic"]
                    );
                }
                let key = (
                    original["product_id"]
                        .as_str()
                        .ok_or("source ID")?
                        .to_owned(),
                    original["revision"].as_u64().ok_or("source revision")?,
                );
                let parent = &originals[&key];
                if parent.payload["geometry"]["representation"] == "unknown_tentative" {
                    assert!(track["values"].is_null());
                    assert_eq!(track["unavailable"], "tentative_source");
                    continue;
                }
                if site == "authored.outside" {
                    assert!(track["values"].is_null());
                    assert_eq!(track["unavailable"], "outside_declared_grid");
                    outside += 1;
                    continue;
                }
                if disjoint_clusters && track["values"].is_null() {
                    assert_eq!(track["unavailable"], "outside_declared_distance");
                    continue;
                }
                let origin = parent.payload["origin_time"]["nominal_s"]
                    .as_f64()
                    .ok_or("source origin")?;
                let distance = track["values"]["slant_distance_km"]
                    .as_f64()
                    .ok_or("nominal site distance")?;
                for (phase, velocity) in [("p_sensitivity_s", 6.0), ("s_sensitivity_s", 3.5)] {
                    let values = track["values"][phase].as_array().ok_or("arrival values")?;
                    assert_eq!(values.len(), 3);
                    let nominal = values[1].as_f64().ok_or("nominal arrival")?;
                    assert!((nominal - (origin + distance / velocity)).abs() < 1e-8);
                }
                assert!(
                    payload["clock"]["expiry_monotonic"]
                        .as_u64()
                        .ok_or("site lease")?
                        <= original["expiry_monotonic"]
                            .as_u64()
                            .ok_or("source lease")?
                );
                projected += 1;
            }
        }
    }
    assert!(projected > 0 && outside > 0 && cleared_after_loss);
    assert!(!disjoint_clusters || healthy_after_loss);
    assert_eq!(terminal, site_count);
    Ok(json!({
        "sites":site_count,
        "conditional_arrivals_verified":projected,
        "outside_grid_refusals":outside,
        "lost_target_values_cleared":cleared_after_loss,
        "healthy_target_retained_values":healthy_after_loss,
        "value_free_terminal_references":terminal,
    }))
}

async fn wait_for_source_work(journal: &Path, state: &str) -> Result<Value, PeerError> {
    wait_for_derived_row(journal, &format!("source work state {state}"), |row| {
        row["source_fit_work"]["state"] == state
    })
    .await
}

async fn wait_for_derived_row(
    journal: &Path,
    description: &str,
    matches: impl Fn(&Value) -> bool,
) -> Result<Value, PeerError> {
    Ok(
        tokio::time::timeout(std::time::Duration::from_secs(8), async {
            loop {
                if let Ok(files) = fs::read_dir(journal) {
                    for file in files.flatten() {
                        let name = file.file_name();
                        let name = name.to_string_lossy();
                        if !name.starts_with(".eew-object-") && !name.starts_with("segment-") {
                            continue;
                        }
                        let data = fs::read(file.path()).unwrap_or_default();
                        if let Some(row) = data
                            .split(|byte| *byte == b'\n')
                            .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
                            .find(&matches)
                        {
                            return row;
                        }
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .map_err(|_| format!("missing {description} in {}", journal.display()))?,
    )
}

async fn wait_for_station_motion(journal: &Path, stations: &[&str]) -> Result<(), PeerError> {
    tokio::time::timeout(std::time::Duration::from_secs(8), async {
        loop {
            let retained = fs::read(journal).unwrap_or_default();
            let heads: std::collections::BTreeSet<_> = retained
                .split(|b| *b == b'\n')
                .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
                .filter(|row| {
                    row["products"].as_array().is_some_and(|ps| {
                        ps.iter().any(|p| {
                            p["product_kind"] == "station_ground_motion"
                                && p["lifecycle"] == "active"
                        })
                    })
                })
                .filter_map(|row| {
                    row["station"]
                        .as_str()
                        .filter(|s| stations.contains(s))
                        .map(str::to_owned)
                })
                .collect();
            if heads.len() == stations.len() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await?;
    Ok(())
}

#[tokio::test]
async fn a_station_finishes_before_an_unrelated_provider_stops() -> Result<(), Box<dyn Error>> {
    check_independent_provider_retirement(false, false).await
}

#[tokio::test]
async fn verified_capture_read_ahead_preserves_regional_checkpoint_and_station_closure()
-> Result<(), Box<dyn Error>> {
    check_independent_provider_retirement(true, false).await
}

#[tokio::test]
async fn raw_epoch_rotation_preserves_one_capture_budget_and_closed_station_state()
-> Result<(), Box<dyn Error>> {
    check_independent_provider_retirement(true, true).await
}

fn attach_capture_successor(
    path: &Path,
    index: usize,
    port: Option<u16>,
) -> Result<(), Box<dyn Error>> {
    let mut config: Value = serde_json::from_slice(&fs::read(path)?)?;
    let group = &mut config["connections"][index];
    let route = group["id"].as_str().ok_or("route id")?;
    let first = group["profiles"][0]["path"]
        .as_str()
        .ok_or("profile path")?;
    let mut original = fs::read_to_string(first)?
        .replace(
            &format!("/runs/{route}\""),
            &format!("/runs/{route}-successor\""),
        )
        .replace("max_records = 6", "max_records = 4");
    if let Some(port) = port {
        let configured_port = original
            .lines()
            .find(|line| line.starts_with("port = "))
            .ok_or("port")?;
        original = original.replace(configured_port, &format!("port = {port}"));
    }
    let successor = path.with_file_name(format!("{route}-successor.toml"));
    fs::write(&successor, &original)?;
    group["verified_capture_successors"] = json!([{
        "profiles":[{"path":successor,"sha256":format!("{:x}",Sha256::digest(original.as_bytes()))}]
    }]);
    fs::write(path, serde_json::to_vec(&config)?)?;
    Ok(())
}

fn grant_signer() -> Result<DevelopmentSigner, Box<dyn Error>> {
    let key = ring::signature::Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new())
        .map_err(|_| "generate capture grant key")?;
    Ok(DevelopmentSigner::from_pkcs8(key.as_ref())?)
}

fn publish_authorization(
    path: &Path,
    authorization: &Authorization,
    signer: &DevelopmentSigner,
) -> Result<(), Box<dyn Error>> {
    let staged = path.with_extension("staged");
    fs::write(&staged, authorization.sign(signer)?)?;
    fs::rename(staged, path)?;
    Ok(())
}

async fn wait_for_grant_journal(
    journal: &Path,
    matches: impl Fn(&Value) -> bool,
) -> Result<(), Box<dyn Error>> {
    use std::time::Duration;
    tokio::time::timeout(Duration::from_secs(7), async {
        loop {
            if fs::read_to_string(journal).is_ok_and(|text| {
                text.lines()
                    .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                    .any(|row| matches(&row))
            }) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    Ok(())
}

#[tokio::test]
async fn deferred_capture_profiles_admit_only_the_pinned_successor_without_stopping_the_other_route()
-> Result<(), Box<dyn Error>> {
    use eewd::development_regional::{RegionalRunOptions, run_with_options};
    use std::time::Duration;

    for (mode, wait) in [
        ("valid", 10_000),
        ("changed", 10_000),
        ("storage", 10_000),
        ("absent", 2_000),
        ("signed", 10_000),
        ("wrong-key", 10_000),
        ("wrong-descriptor", 10_000),
        ("wrong-connection", 10_000),
        ("wrong-ordinal", 10_000),
        ("wrong-profile-count", 10_000),
    ] {
        let accepted = matches!(mode, "valid" | "signed");
        let signed = mode == "signed" || mode.starts_with("wrong-");
        let root = TempDir::new()?;
        let a = TcpListener::bind("127.0.0.1:0").await?;
        let b = TcpListener::bind("127.0.0.1:0").await?;
        let path = pooled_descriptor(
            root.path(),
            a.local_addr()?.port(),
            b.local_addr()?.port(),
            &STATIONS[..2],
            &metadata("2000", "Authored deferred capture"),
        )?;
        replace_profile_limits(&path, "max_records = 18", "max_records = 6")?;
        replace_profile_limits(
            &path,
            "max_duration_millis = 5000",
            "max_duration_millis = 20000",
        )?;
        replace_profile_limits(&path, "frame_timeout_ms = 5000", "frame_timeout_ms = 12000")?;
        attach_capture_successor(&path, 0, None)?;
        let mut document: Value = serde_json::from_slice(&fs::read(&path)?)?;
        let next_root = root.path().join("runs/a-successor");
        let planned = &mut document["connections"][0]["verified_capture_successors"][0];
        let profile = Path::new(
            planned["profiles"][0]["path"]
                .as_str()
                .ok_or("successor profile")?,
        )
        .to_path_buf();
        let staged = profile.with_extension("staged");
        fs::rename(&profile, &staged)?;
        planned["deferred"] = json!({
            "run_directory":next_root,"wait_millis":wait,
            "max_records":if mode == "storage" { 5 } else { 4 },"stop_free_bytes":8_388_608,
        });
        let authorization_path = root.path().join("next-capture.json");
        let signer = grant_signer()?;
        let profile_pin: ProfilePin = serde_json::from_value(planned["profiles"][0].clone())?;
        if signed {
            planned
                .as_object_mut()
                .ok_or("successor")?
                .remove("profiles");
            planned["deferred"]["authorization"] = json!({
                "path":authorization_path,"public_key_hex":signer.public_key_hex(),"profile_count":1
            });
        }
        let original_descriptor = serde_json::to_vec(&document)?;
        fs::write(&path, &original_descriptor)?;
        let context = ConfigValidationContext::new(None, root.path().join("unused-platform"));
        let (_stop, shutdown) = watch::channel(false);
        let producer_identity = producer()?;
        let current = path.clone();
        let daemon = tokio::spawn(async move {
            run_with_options(
                &current,
                &context,
                producer_identity,
                Arc::new(SystemClock::new()),
                shutdown,
                RegionalRunOptions {
                    working_retirement: true,
                    checkpoint: true,
                    ..Default::default()
                },
            )
            .await
        });
        let ((mut first, _), (mut healthy, _)) =
            tokio::time::timeout(Duration::from_secs(7), async {
                tokio::try_join!(a.accept(), b.accept())
            })
            .await??;
        tokio::try_join!(negotiate(&mut first), negotiate(&mut healthy))
            .map_err(|error| error.to_string())?;
        let a_input = frames(&STATIONS[..1], 2)?;
        let b_input = frames(&STATIONS[1..2], 2)?;
        for input in &b_input[..3] {
            healthy.write_all(input).await?;
        }
        for input in &a_input {
            first.write_all(input).await?;
        }
        assert_eq!(first.read(&mut [0]).await?, 0);
        let journal = root.path().join("runs/a/regional.jsonl");
        wait_for_grant_journal(&journal, |row| {
            row["record_type"] == "capture_successor_waiting" && row["connection"] == "a"
        })
        .await?;
        assert!(!profile.exists());
        assert!(!next_root.exists());
        for input in &b_input[3..] {
            healthy.write_all(input).await?;
        }
        assert_eq!(healthy.read(&mut [0]).await?, 0);
        wait_for_grant_journal(&journal, |row| {
            row["record_type"] == "station_delivery"
                && row["connection"] == "b"
                && row["normalization"]["transport_sequence"] == 6
        })
        .await?;
        assert!(!next_root.exists());
        assert!(
            tokio::time::timeout(Duration::from_millis(50), a.accept())
                .await
                .is_err()
        );
        if signed {
            assert!(!authorization_path.exists());
            fs::rename(&staged, &profile)?;
            let signing_key = if mode == "wrong-key" {
                grant_signer()?
            } else {
                signer
            };
            let digest = if mode == "wrong-descriptor" {
                Sha256::digest(b"a different descriptor")
            } else {
                Sha256::digest(&original_descriptor)
            };
            let profiles = if mode == "wrong-profile-count" {
                vec![profile_pin.clone(), profile_pin]
            } else {
                vec![profile_pin]
            };
            publish_authorization(
                &authorization_path,
                &Authorization {
                    descriptor_sha256: Sha256Hex::from_content_hash(
                        eew_domain::ContentHash::from_bytes(digest.into()),
                    ),
                    connection: if mode == "wrong-connection" { "b" } else { "a" }.to_owned(),
                    ordinal: if mode == "wrong-ordinal" { 2 } else { 1 },
                    profiles,
                },
                &signing_key,
            )?;
        }
        match mode {
            "valid" | "signed" => {
                if !signed {
                    fs::rename(&staged, &profile)?;
                }
                let (mut successor, _) =
                    tokio::time::timeout(Duration::from_secs(8), a.accept()).await??;
                negotiate(&mut successor)
                    .await
                    .map_err(|error| error.to_string())?;
                for (index, channel) in CHANNELS.iter().enumerate() {
                    successor
                        .write_all(&frame(STATIONS[0], channel, 2, index as u64 + 7, 0)?)
                        .await?;
                }
                successor
                    .write_all(&frame(STATIONS[0], CHANNELS[0], 3, 10, 0)?)
                    .await?;
                assert_eq!(successor.read(&mut [0]).await?, 0);
            }
            "changed" => fs::write(&profile, b"a different profile")?,
            "storage" => fs::rename(&staged, &profile)?,
            _ => {}
        }
        let result = tokio::time::timeout(Duration::from_secs(12), daemon).await???;
        assert_eq!(result["status"], "stopped");
        assert_eq!(result["capture_successors_complete"], accepted);
        let healthy_station = result["stations"]
            .as_array()
            .ok_or("stations")?
            .iter()
            .find(|station| station["selected_connection"] == "b")
            .ok_or("healthy station")?;
        assert_eq!(healthy_station["counters"]["processed_records"], 6);
        assert_eq!(healthy_station["counters"]["generation_resets"], 0);
        let rows = fs::read_to_string(&journal)?
            .lines()
            .map(serde_json::from_str::<Value>)
            .collect::<Result<Vec<_>, _>>()?;
        if accepted {
            let captured = result["connections"]
                .as_array()
                .ok_or("capture connections")?
                .iter()
                .find(|row| row["connection"] == "a" && row["capture_grant"]["ordinal"] == 1)
                .ok_or("admitted successor")?;
            assert_eq!(captured["read_back_verified_records"], 4);
            assert_eq!(
                fs::read(next_root.join("station-profile-0.toml"))?,
                fs::read(&profile)?
            );
            let waiting = rows
                .iter()
                .position(|row| row["record_type"] == "capture_successor_waiting")
                .ok_or("waiting row")?;
            let successor = rows
                .iter()
                .position(|row| {
                    row["record_type"] == "station_delivery"
                        && row["connection"] == "a"
                        && row["generation"] == 1
                })
                .ok_or("successor delivery")?;
            let admitted = rows
                .iter()
                .position(|row| row["record_type"] == "capture_successor_admitted")
                .ok_or("profile admission")?;
            assert!(waiting < admitted && admitted < successor);
            assert!(
                rows[waiting..admitted]
                    .iter()
                    .any(|row| row["record_type"] == "station_delivery"
                        && row["connection"] == "b"
                        && row["normalization"]["transport_sequence"] == 6)
            );
            if signed {
                let original = fs::read(&authorization_path)?;
                assert_eq!(
                    fs::read(next_root.join("capture-grant-authorization.json"))?,
                    original
                );
                let start: Value =
                    serde_json::from_slice(&fs::read(next_root.join("start.json"))?)?;
                assert_eq!(
                    start["capture_grant_authorization_sha256"],
                    format!("{:x}", Sha256::digest(&original))
                );
                fs::rename(
                    &authorization_path,
                    authorization_path.with_extension("withdrawn"),
                )?;
            }
            let next = continued_descriptor(root.path(), &path, None, "recovered-deferred")?;
            let mut next_document: Value = serde_json::from_slice(&fs::read(&next)?)?;
            next_document["connections"][0]
                .as_object_mut()
                .ok_or("connection")?
                .remove("verified_capture_successors");
            fs::write(&next, serde_json::to_vec(&next_document)?)?;
            fs::rename(profile, staged)?;
            let preceding = root.path().join("runs/a/result.json");
            let digest = format!("{:x}", Sha256::digest(fs::read(&preceding)?));
            let (_stop, shutdown) = watch::channel(true);
            let context = ConfigValidationContext::new(None, root.path().join("unused-platform"));
            let reopened = tokio::time::timeout(
                Duration::from_secs(7),
                run_with_options(
                    &next,
                    &context,
                    producer()?,
                    Arc::new(SystemClock::new()),
                    shutdown,
                    RegionalRunOptions {
                        working_retirement: true,
                        checkpoint: true,
                        predecessor: Some(eewd::development_regional::PredecessorInput {
                            result: preceding,
                            sha256: digest,
                        }),
                        ..Default::default()
                    },
                ),
            )
            .await??;
            assert_eq!(reopened["predecessor"]["verified_raw_records"], 16);
            assert_eq!(reopened["predecessor"]["restored_frontiers"], 2);
        } else {
            assert!(!next_root.exists());
            let refusal = rows
                .iter()
                .find(|row| row["record_type"] == "capture_successors_withheld")
                .and_then(|row| row["reason"].as_str())
                .ok_or("explicit successor refusal")?;
            assert!(refusal.contains(match mode {
                "changed" => "SHA-256 mismatch",
                "storage" => "root or storage policy differs",
                "absent" => "deadline expired",
                "wrong-key" => "signed capture grant authorization verification failed",
                _ => "signed capture grant authorization differs from the registered slot",
            }));
        }
    }
    Ok(())
}

#[tokio::test]
async fn capture_successor_keeps_station_owner_and_scopes_the_grant_cut()
-> Result<(), Box<dyn Error>> {
    use std::time::Duration;
    let root = TempDir::new()?;
    let a = Arc::new(TcpListener::bind("127.0.0.1:0").await?);
    let b = Arc::new(TcpListener::bind("127.0.0.1:0").await?);
    let station_a = STATIONS[0];
    let station_b = STATIONS[1];
    let path = pooled_descriptor(
        root.path(),
        a.local_addr()?.port(),
        b.local_addr()?.port(),
        &[station_a, station_b],
        &metadata("2000", "Authored finite capture grants"),
    )?;
    replace_profile_limits(&path, "max_records = 18", "max_records = 6")?;
    replace_profile_limits(
        &path,
        "max_duration_millis = 5000",
        "max_duration_millis = 20000",
    )?;
    replace_profile_limits(&path, "frame_timeout_ms = 5000", "frame_timeout_ms = 12000")?;
    attach_capture_successor(&path, 0, None)?;
    let journal = root.path().join("runs/a/regional.jsonl");
    let b_journal = journal.clone();
    let a_journal = journal.clone();
    let a_frames = frames(&[station_a], 2)?;
    let b_frames = frames(&[station_b], 2)?;
    let new_frames = CHANNELS
        .iter()
        .enumerate()
        .map(|(index, channel)| frame(station_a, channel, 4, 7 + index as u64, 0))
        .collect::<Result<Vec<_>, _>>()?;
    let initial_a = a.clone();
    let initial_b = b.clone();
    let a_peer = tokio::spawn(async move {
        let (mut first, _) = initial_a.accept().await?;
        negotiate(&mut first).await?;
        for frame in &a_frames {
            first.write_all(frame).await?;
        }
        assert_eq!(first.read(&mut [0]).await?, 0);
        let (mut second, _) = initial_a.accept().await?;
        negotiate(&mut second).await?;
        tokio::time::timeout(Duration::from_secs(6), async {
            while !fs::read_to_string(&a_journal).is_ok_and(|text| {
                text.lines()
                    .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                    .any(|row| {
                        row["record_type"] == "station_delivery"
                            && row["connection"] == "b"
                            && row["normalization"]["transport_sequence"] == 6
                    })
            }) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await?;
        second.write_all(&a_frames[5]).await?;
        for frame in &new_frames {
            second.write_all(frame).await?;
        }
        assert_eq!(second.read(&mut [0]).await?, 0);
        Ok::<_, PeerError>(())
    });
    let b_peer = tokio::spawn(async move {
        let (mut stream, _) = initial_b.accept().await?;
        negotiate(&mut stream).await?;
        for frame in &b_frames[..3] {
            stream.write_all(frame).await?;
        }
        tokio::time::timeout(Duration::from_secs(6), async {
            while !fs::read_to_string(&b_journal)
                .is_ok_and(|text| text.contains("\"record_type\":\"capture_grant_boundary\""))
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await?;
        for frame in &b_frames[3..] {
            stream.write_all(frame).await?;
        }
        assert_eq!(stream.read(&mut [0]).await?, 0);
        Ok::<_, PeerError>(())
    });
    let context = ConfigValidationContext::new(None, root.path().join("unused-platform"));
    let (_stop, shutdown) = watch::channel(false);
    let result = eewd::development_regional::run_selected(
        &path,
        &context,
        producer()?,
        Arc::new(SystemClock::new()),
        shutdown,
        true,
    )
    .await?;
    a_peer.await?.map_err(|error| error.to_string())?;
    b_peer.await?.map_err(|error| error.to_string())?;
    assert_eq!(result["status"], "stopped", "{result:#}");
    assert_eq!(result["capture_successors_complete"], true);
    let connections = result["connections"].as_array().ok_or("connections")?;
    assert_eq!(connections.len(), 3);
    let grants_a: Vec<_> = connections
        .iter()
        .filter(|row| row["connection"] == "a")
        .collect();
    for (ordinal, (row, records, directory)) in
        [(grants_a[0], 6, "a"), (grants_a[1], 4, "a-successor")]
            .into_iter()
            .enumerate()
    {
        assert_eq!(row["capture_grant"]["ordinal"], ordinal);
        assert_eq!(row["read_back_verified_records"], records);
        assert_eq!(
            row["acquisition"]["registered_run_policy"]["max_records"],
            records
        );
        let storage = FilesystemCaptureStorage::open_existing(
            root.path().join("runs").join(directory).join("raw"),
        )?;
        assert_eq!(verify_capture_directory(&storage)?.len(), records);
    }
    let rows = fs::read_to_string(&journal)?
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    let cut = rows
        .iter()
        .position(|row| row["record_type"] == "capture_grant_boundary")
        .ok_or("grant boundary")?;
    assert_eq!(rows[cut]["sample_loss"], "unknown");
    assert_eq!(rows[cut]["station_queue_drained"], true);
    assert_eq!(
        rows[..cut]
            .iter()
            .filter(|row| row["record_type"] == "station_delivery"
                && row["connection"] == "a"
                && row["generation"] == 0)
            .count(),
        6
    );
    assert!(
        rows[cut + 1..]
            .iter()
            .any(|row| row["reason"] == "transport_overlap" && row["connection"] == "a")
    );
    let stations = result["stations"].as_array().ok_or("stations")?;
    let primary = stations
        .iter()
        .find(|row| row["station"] == station_a)
        .ok_or("station a")?;
    let healthy = stations
        .iter()
        .find(|row| row["station"] == station_b)
        .ok_or("station b")?;
    assert_eq!(primary["counters"]["processed_records"], 9);
    assert_eq!(primary["counters"]["generation_resets"], 1);
    assert_eq!(healthy["counters"]["processed_records"], 6);
    assert_eq!(healthy["counters"]["generation_resets"], 0);
    verify_closed_grant_restart(root.path(), &path, a, b).await?;
    Ok(())
}

#[tokio::test]
async fn verified_capture_handoffs_gate_every_selected_channel_and_recover_scoped()
-> Result<(), Box<dyn Error>> {
    use std::time::Duration;

    for (mode, expected_refusal) in [
        ("verified", None),
        (
            "gap",
            Some("handoff records are separated by a sample gap or overlap"),
        ),
        (
            "epoch",
            Some("handoff metadata snapshot, epoch or response changed"),
        ),
        ("deadline", Some("successor_evidence_deadline")),
        ("capacity", Some("successor_evidence_capacity")),
    ] {
        let root = TempDir::new()?;
        let a = TcpListener::bind("127.0.0.1:0").await?;
        let b = TcpListener::bind("127.0.0.1:0").await?;
        let (station_a, station_b) = (STATIONS[0], STATIONS[1]);
        let xml = metadata("2000", "Authored station handoff proof");
        let path = pooled_descriptor(
            root.path(),
            a.local_addr()?.port(),
            b.local_addr()?.port(),
            &[station_a, station_b],
            &xml,
        )?;
        replace_profile_limits(&path, "max_records = 18", "max_records = 6")?;
        replace_profile_limits(
            &path,
            "max_duration_millis = 5000",
            "max_duration_millis = 20000",
        )?;
        replace_profile_limits(&path, "frame_timeout_ms = 5000", "frame_timeout_ms = 12000")?;
        attach_capture_successor(&path, 0, None)?;
        if mode == "epoch" {
            select_source_receiver_transition(
                root.path(),
                &path,
                &xml,
                "2017-01-10T00:00:02Z",
                "authored fixture",
            )?;
        }
        let mut config: Value = serde_json::from_slice(&fs::read(&path)?)?;
        config
            .as_object_mut()
            .ok_or("descriptor object")?
            .remove("verified_source");
        config["verified_capture_handoff_wait_millis"] =
            json!(if mode == "deadline" { 1600 } else { 3500 });
        config["verified_station_diagnostics"] = json!(true);
        if mode == "capacity" {
            config["station_queue_capacity"] = json!(32);
            let pin =
                &mut config["connections"][0]["verified_capture_successors"][0]["profiles"][0];
            let profile_path = pin["path"].as_str().ok_or("successor profile")?;
            let revised =
                fs::read_to_string(profile_path)?.replace("max_records = 4", "max_records = 15");
            fs::write(profile_path, &revised)?;
            pin["sha256"] = json!(format!("{:x}", Sha256::digest(revised.as_bytes())));
        }
        let triplets = [station_a, station_b].map(|station| {
            CHANNELS.map(|channel| format!("FDSN:XF_{station}_00_H_H_{}", &channel[2..]))
        });
        config["verified_station_assembly"] = json!({
            "maximum_wait_nanos": 2_000_000_000_u64,
            "release": "complete_triplet_or_deadline",
            "triplets": triplets,
        });
        fs::write(&path, serde_json::to_vec(&config)?)?;
        let journal = root.path().join("runs/a/regional.jsonl");
        let a_journal = journal.clone();
        let b_journal = journal.clone();
        let a_frames = frames(&[station_a], 2)?;
        let b_frames = frames(&[station_b], 2)?;
        let first_second = if mode == "gap" { 3 } else { 2 };
        let successor = if mode == "capacity" {
            let mut packets = (0..13_u8)
                .map(|offset| frame(station_a, CHANNELS[0], 2 + offset, 7 + u64::from(offset), 0))
                .collect::<Result<Vec<_>, _>>()?;
            packets.push(frame(station_a, CHANNELS[1], 2, 20, 0)?);
            packets.push(frame(station_a, CHANNELS[2], 2, 21, 0)?);
            packets
        } else {
            vec![
                frame(station_a, CHANNELS[0], first_second, 7, 0)?,
                frame(station_a, CHANNELS[1], 2, 8, 0)?,
                frame(station_a, CHANNELS[2], 2, 9, 0)?,
                frame(station_a, CHANNELS[0], first_second + 1, 10, 0)?,
            ]
        };
        let successor_count = successor.len();

        let a_peer = tokio::spawn(async move {
            let (mut first, _) = a.accept().await?;
            negotiate(&mut first).await?;
            for frame in a_frames {
                first.write_all(&frame).await?;
            }
            assert_eq!(first.read(&mut [0]).await?, 0);
            let (mut second, _) = a.accept().await?;
            negotiate(&mut second).await?;
            second.write_all(&successor[0]).await?;
            wait_for_grant_journal(&a_journal, |row| {
                row["record_type"] == "station_delivery"
                    && row["connection"] == "b"
                    && row["normalization"]["transport_sequence"] == 6
            })
            .await
            .map_err(|error| error.to_string())?;
            if mode == "deadline" {
                wait_for_grant_journal(&a_journal, |row| {
                    row["record_type"] == "station_grant_handoff"
                })
                .await
                .map_err(|error| error.to_string())?;
            }
            for frame in &successor[1..] {
                second.write_all(frame).await?;
            }
            assert_eq!(second.read(&mut [0]).await?, 0);
            Ok::<_, PeerError>(())
        });
        let b_peer = tokio::spawn(async move {
            let (mut stream, _) = b.accept().await?;
            negotiate(&mut stream).await?;
            for frame in &b_frames[..3] {
                stream.write_all(frame).await?;
            }
            wait_for_grant_journal(&b_journal, |row| {
                row["record_type"] == "capture_event"
                    && row["connection"] == "a"
                    && row["capture_event"]["event"] == "frame_received"
                    && row["capture_event"]["wire_sequence"] == 7
            })
            .await
            .map_err(|error| error.to_string())?;
            for frame in &b_frames[3..] {
                stream.write_all(frame).await?;
            }
            assert_eq!(stream.read(&mut [0]).await?, 0);
            Ok::<_, PeerError>(())
        });

        let context = ConfigValidationContext::new(None, root.path().join("unused-platform"));
        let (_stop, shutdown) = watch::channel(false);
        let result = tokio::time::timeout(
            Duration::from_secs(20),
            eewd::development_regional::run_selected(
                &path,
                &context,
                producer()?,
                Arc::new(SystemClock::new()),
                shutdown,
                true,
            ),
        )
        .await??;
        a_peer.await?.map_err(|error| error.to_string())?;
        b_peer.await?.map_err(|error| error.to_string())?;
        assert_eq!(result["status"], "stopped", "{mode}: {result:#}");
        assert_eq!(result["capture_successors_complete"], true, "{mode}");
        let rows = fs::read_to_string(&journal)?
            .lines()
            .map(serde_json::from_str::<Value>)
            .collect::<Result<Vec<_>, _>>()?;
        let cut = rows
            .iter()
            .position(|row| row["record_type"] == "capture_grant_boundary")
            .ok_or("grant cut")?;
        let decision = rows
            .iter()
            .position(|row| row["record_type"] == "station_grant_handoff")
            .ok_or("station handoff outcome")?;
        assert!(cut < decision, "{mode}");
        let outcome = &rows[decision];
        assert_eq!(outcome["refusal"], json!(expected_refusal), "{mode}");
        assert_eq!(outcome["prior_generation"], 0, "{mode}");
        assert_eq!(outcome["successor_generation"], 1, "{mode}");
        let admitted: Vec<_> = rows
            .iter()
            .filter(|row| {
                row["record_type"] == "station_delivery"
                    && row["connection"] == "a"
                    && row["capture_grant_ordinal"] == 1
            })
            .collect();
        assert_eq!(admitted.len(), successor_count, "{mode}");
        if mode == "capacity" {
            assert_eq!(outcome["retained_packets"], 12);
        }
        if mode == "deadline" {
            assert_eq!(outcome["retained_packets"], 1);
        }
        for pair in admitted.windows(2) {
            assert!(
                pair[0]["processing_started_at"]["monotonic"].as_u64()
                    <= pair[1]["processing_started_at"]["monotonic"].as_u64(),
                "{mode}: processing clocks must stay ordered across the retained batch"
            );
        }
        assert_eq!(
            admitted[0]["normalization"]["transport_sequence"], 7,
            "{mode}"
        );
        assert!(
            rows[..decision].iter().all(|row| {
                row["record_type"] != "station_delivery" || row["capture_grant_ordinal"] != 1
            }),
            "{mode}: successor released before proof or reset"
        );
        for (row, station, processed, resets) in [
            (
                "a",
                station_a,
                6 + successor_count,
                u64::from(expected_refusal.is_some()),
            ),
            ("b", station_b, 6, 0),
        ] {
            let station_result = result["stations"]
                .as_array()
                .ok_or("stations")?
                .iter()
                .find(|entry| entry["station"] == station)
                .ok_or("station result")?;
            assert_eq!(
                station_result["counters"]["processed_records"], processed,
                "{mode}/{row}"
            );
            assert_eq!(
                station_result["counters"]["generation_resets"], resets,
                "{mode}/{row}"
            );
            assert_eq!(station_result["counters"]["queue_drops"], 0, "{mode}/{row}");
        }
        if matches!(mode, "verified" | "deadline") {
            assert!(
                rows[cut + 1..decision]
                    .iter()
                    .any(|row| row["record_type"] == "station_delivery"
                        && row["connection"] == "b"
                        && row["generation"] == 0),
                "{mode}"
            );
        }
        let proofs = outcome["proved_channels"]
            .as_array()
            .ok_or("handoff proof bindings")?;
        if mode == "verified" {
            assert_eq!(proofs.len(), 3);
            assert!(
                admitted[..3]
                    .iter()
                    .all(|row| row["handoff_hold_nanos"].is_u64())
            );
            for channel in proofs {
                let proof = &channel["proof"];
                assert!(
                    rows[..cut]
                        .iter()
                        .any(|row| row["record_type"] == "station_delivery"
                            && row["capture"]["manifest_sha256"]
                                == proof["previous_capture_manifest_sha256"])
                );
                assert!(admitted.iter().any(|row| row["capture"]["manifest_sha256"]
                    == proof["current_capture_manifest_sha256"]));
            }
            let frame_components = admitted
                .iter()
                .flat_map(|row| row["frame_observations"].as_array().into_iter().flatten())
                .flat_map(|frame| {
                    frame["components"]["components"]
                        .as_array()
                        .into_iter()
                        .flatten()
                });
            assert_eq!(
                frame_components
                    .filter(
                        |component| component["verified_capture_handoff"].is_object()
                            && component["session_continuity"]["state"] == "changed"
                    )
                    .count(),
                3
            );
        } else {
            assert!(proofs.is_empty(), "{mode}");
        }
        for (directory, count) in [("a", 6), ("a-successor", successor_count), ("b", 6)] {
            let storage = FilesystemCaptureStorage::open_existing(
                root.path().join("runs").join(directory).join("raw"),
            )?;
            assert_eq!(verify_capture_directory(&storage)?.len(), count, "{mode}");
        }
    }
    Ok(())
}

async fn verify_closed_grant_restart(
    root: &Path,
    descriptor: &Path,
    a: Arc<TcpListener>,
    b: Arc<TcpListener>,
) -> Result<(), Box<dyn Error>> {
    use eewd::development_regional::{PredecessorInput, run_with_predecessor};
    let next = continued_descriptor(root, descriptor, None, "cold-grant")?;
    let mut next_config: Value = serde_json::from_slice(&fs::read(&next)?)?;
    let cold_profile = next_config["connections"][0]["profiles"][0]["path"]
        .as_str()
        .ok_or("recovered profile path")?;
    let cold_successor_source = fs::read_to_string(cold_profile)?
        .replace("/runs/cold-grant-a\"", "/runs/cold-grant-a-successor\"")
        .replace("max_records = 6", "max_records = 3");
    let cold_successor_profile = root.join("cold-grant-a-successor.toml");
    fs::write(&cold_successor_profile, &cold_successor_source)?;
    next_config["connections"][0]["verified_capture_successors"] = json!([{
        "profiles": [{"path":cold_successor_profile,
                       "sha256":format!("{:x}", Sha256::digest(cold_successor_source.as_bytes()))}]
    }]);
    fs::write(&next, serde_json::to_vec(&next_config)?)?;
    let old_config: Value = serde_json::from_slice(&fs::read(descriptor)?)?;
    for registration in [
        &old_config["connections"][0],
        &old_config["connections"][0]["verified_capture_successors"][0],
        &old_config["connections"][1],
    ] {
        for pin in registration["profiles"].as_array().ok_or("profile pins")? {
            let original = Path::new(pin["path"].as_str().ok_or("original profile path")?);
            fs::rename(original, original.with_extension("moved"))?;
        }
    }
    let first = root.join("runs/a/raw");
    let second = root.join("runs/a-successor/raw");
    let predecessor = root.join("runs/a/result.json");
    let preceding_sha = format!("{:x}", Sha256::digest(fs::read(&predecessor)?));

    let first_capture =
        verify_capture_directory(&FilesystemCaptureStorage::open_existing(&first)?)?;
    let second_capture =
        verify_capture_directory(&FilesystemCaptureStorage::open_existing(&second)?)?;
    let original = first_capture[0].receipt();
    let successor = second_capture[0].receipt();
    let swaps = [
        (
            first.join(&original.manifest_file),
            second.join(&original.manifest_file),
        ),
        (
            first.join(&original.chunk_file),
            second.join(&original.chunk_file),
        ),
        (
            second.join(&successor.manifest_file),
            first.join(&successor.manifest_file),
        ),
        (
            second.join(&successor.chunk_file),
            first.join(&successor.chunk_file),
        ),
    ];
    for (from, to) in &swaps {
        fs::rename(from, to)?;
    }
    let context = ConfigValidationContext::new(None, root.join("unused-platform"));
    let (_stop, shutdown) = watch::channel(false);
    let refused = tokio::time::timeout(
        std::time::Duration::from_secs(4),
        run_with_predecessor(
            &next,
            &context,
            producer()?,
            Arc::new(SystemClock::new()),
            shutdown,
            true,
            Some(PredecessorInput {
                result: predecessor.clone(),
                sha256: preceding_sha.clone(),
            }),
        ),
    )
    .await?;
    for (from, to) in swaps {
        fs::rename(to, from)?;
    }
    let refused = refused
        .err()
        .ok_or("intact raw receipts from the wrong grant must be refused")?;
    assert!(format!("{refused:#}").contains("receipt differs from its journal owner"));
    assert!(!root.join("runs/cold-grant-a").exists());
    assert!(!root.join("runs/cold-grant-b").exists());
    for peer in [&a, &b] {
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), peer.accept())
                .await
                .is_err()
        );
    }

    let mut tasks = Vec::new();
    for (listener, station, old_time, rotate) in
        [(a, STATIONS[0], 4, true), (b, STATIONS[1], 1, false)]
    {
        let mut inputs = Vec::new();
        for (window, second) in [old_time, 7].into_iter().enumerate() {
            for (channel_index, channel) in CHANNELS.iter().enumerate() {
                inputs.push(frame(
                    station,
                    channel,
                    second,
                    (3 * window + channel_index + 1) as u64,
                    0,
                )?);
            }
        }
        let successor = if rotate {
            CHANNELS
                .iter()
                .enumerate()
                .map(|(index, channel)| frame(station, channel, 8, index as u64 + 7, 0))
                .collect::<Result<Vec<_>, _>>()?
        } else {
            Vec::new()
        };
        tasks.push(tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await?;
            negotiate(&mut stream).await?;
            for frame in inputs {
                stream.write_all(&frame).await?;
            }
            assert_eq!(stream.read(&mut [0]).await?, 0);
            if rotate {
                let (mut stream, _) = listener.accept().await?;
                negotiate(&mut stream).await?;
                for frame in successor {
                    stream.write_all(&frame).await?;
                }
                assert_eq!(stream.read(&mut [0]).await?, 0);
            }
            Ok::<_, PeerError>(())
        }));
    }
    daemon_process_profile(
        &next,
        Some((&predecessor, &preceding_sha)),
        &root.join("cold-grant-process"),
        false,
        None,
        false,
    )
    .await?;
    for task in tasks {
        task.await?.map_err(|error| error.to_string())?;
    }
    let resumed: Value =
        serde_json::from_slice(&fs::read(root.join("runs/cold-grant-a/result.json"))?)?;
    assert_eq!(resumed["status"], "stopped");
    assert_eq!(resumed["capture_successors_complete"], true);
    assert_eq!(resumed["predecessor"]["verified_raw_records"], 16);
    assert_eq!(resumed["predecessor"]["restored_frontiers"], 2);
    assert_eq!(
        resumed["predecessor"]["old_monotonic_clock_restored"],
        false
    );
    let rows = verified_cold_journal(&root.join("runs/cold-grant-a"), &resumed)?;
    for station in resumed["stations"].as_array().ok_or("stations")? {
        verify_cold_grant_station_windows(station, &rows)?;
    }
    let final_raw = root
        .join("runs/cold-grant-a-successor/raw")
        .canonicalize()?;
    let witnesses = resumed["closed_progress_witnesses"]
        .as_array()
        .ok_or("recovered witnesses")?;
    assert_eq!(witnesses.len(), 2);
    let witness = witnesses
        .iter()
        .find(|entry| entry["frontier"]["group"]["station"] == STATIONS[0])
        .ok_or("rotating station witness")?;
    let recorded = Path::new(
        witness["raw_directory"]
            .as_str()
            .ok_or("witness capture root")?,
    );
    assert_eq!(recorded.canonicalize()?, final_raw);
    Ok(())
}

fn verify_cold_grant_station_windows(
    station: &Value,
    rows: &[Value],
) -> Result<(), Box<dyn Error>> {
    let name = station["station"].as_str().ok_or("cold station identity")?;
    let (connection, old_second, seconds): (&str, u8, &[u8]) = if name == STATIONS[0] {
        ("a", 4, &[4, 7, 8])
    } else {
        assert_eq!(name, STATIONS[1]);
        ("b", 1, &[1, 7])
    };
    assert_eq!(station["selected_connection"], connection);
    let previous_frontier = cold_fixture_sample_start(old_second)?;
    let belongs = |row: &Value| row["network"] == "XF" && row["station"] == name;
    let restored = rows
        .iter()
        .find(|row| row["record_type"] == "closed_progress_restored" && belongs(row))
        .ok_or("cold station restored frontier")?;
    let [prior] = restored["closed_progress"]
        .as_array()
        .ok_or("restored progress")?
        .as_slice()
    else {
        return Err("expected one restored instrument frontier".into());
    };
    assert_eq!(prior["finalized_through_start_utc"], previous_frontier);

    let working = &station["runtime"]["working_state"];
    assert_eq!(working["restored_frontiers"], 1);
    let delivery_rows = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row["record_type"] == "station_delivery" && belongs(row))
        .collect::<Vec<_>>();
    let expected_deliveries = seconds.len() * CHANNELS.len();
    assert_eq!(
        station["counters"]["processed_records"],
        expected_deliveries
    );
    assert_eq!(delivery_rows.len(), expected_deliveries);
    let mut late = 0;
    for (window, (&second, cohort)) in seconds
        .iter()
        .zip(delivery_rows.chunks_exact(CHANNELS.len()))
        .enumerate()
    {
        for (_, record) in cohort {
            assert_eq!(record["connection"], connection);
            assert_eq!(record["generation"], u64::from(window == 2));
        }
        late += verify_cold_window_records(
            name,
            second,
            window * CHANNELS.len() + 1,
            cohort,
            (window == 0).then_some(previous_frontier),
        )?;
    }
    assert_eq!(working["late_or_duplicate_inputs_withheld"], late);
    let resets = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row["record_type"] == "station_reset" && belongs(row))
        .collect::<Vec<_>>();
    let frames_before_fence = if connection == "a" {
        let [(reset_index, reset)] = resets.as_slice() else {
            return Err("expected exactly one rotating station generation reset".into());
        };
        assert_eq!(reset["generation"], 1);
        assert!(
            delivery_rows[..6]
                .iter()
                .all(|(index, _)| index < reset_index)
        );
        assert!(
            delivery_rows[6..]
                .iter()
                .all(|(index, _)| index > reset_index)
        );
        let [cut] = reset["closed_progress_snapshot"]
            .as_array()
            .ok_or("reset snapshot")?
            .as_slice()
        else {
            return Err("expected one rotating station at its reset".into());
        };
        let [closed] = cut["working_state"]["closed_progress"]
            .as_array()
            .ok_or("reset frontier")?
            .as_slice()
        else {
            return Err("expected one group at the rotating station reset".into());
        };
        assert_eq!(closed["group"], prior["group"]);
        let finalized = closed["finalized_through_start_utc"]
            .as_i64()
            .ok_or("reset sample frontier")?;
        let finalized_fresh = finalized == cold_fixture_sample_start(7)?;
        let frames = u64::from(finalized_fresh);
        if finalized_fresh {
            assert_eq!(cut["working_state"]["discarded_pending_records"], 0);
        } else {
            assert_eq!(finalized, previous_frontier);
            assert_eq!(
                cut["working_state"]["discarded_pending_records"],
                CHANNELS.len()
            );
        }
        assert_eq!(cut["processing"]["frames_consumed"], frames);
        frames
    } else {
        assert!(resets.is_empty());
        0
    };
    let [finalized] = working["closed_progress"]
        .as_array()
        .ok_or("final instrument frontier")?
        .as_slice()
    else {
        return Err("expected exactly one final instrument frontier".into());
    };
    assert_eq!(finalized["group"], prior["group"]);
    assert_eq!(
        finalized["finalized_through_start_utc"],
        cold_fixture_sample_start(if connection == "a" { 8 } else { 7 })?
    );
    assert_eq!(
        station["runtime"]["processing"]["frames_consumed"],
        frames_before_fence + 1
    );
    Ok(())
}

fn verified_cold_journal(root: &Path, result: &Value) -> Result<Vec<Value>, Box<dyn Error>> {
    let journal = fs::read(root.join("regional.jsonl"))?;
    assert_eq!(
        result["journal"]["sha256"],
        format!("{:x}", Sha256::digest(&journal))
    );
    let rows = std::str::from_utf8(&journal)?
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(result["journal"]["lines_written"], rows.len());
    Ok(rows)
}

fn cold_fixture_sample_start(second: u8) -> Result<i64, Box<dyn Error>> {
    let origin = eew_protocol::ProtocolTimestamp::parse("2017-01-10T00:00:00Z")?.unix_nanos();
    Ok(origin + i64::from(second) * 1_000_000_000)
}

fn verify_cold_window_records(
    station: &str,
    second: u8,
    first_sequence: usize,
    records: &[(usize, &Value)],
    restored_frontier: Option<i64>,
) -> Result<usize, Box<dyn Error>> {
    use eew_core::DEFAULT_COMPONENT_REORDER_WINDOW_NANOS;

    assert_eq!(records.len(), CHANNELS.len());
    let first_admission = records[0].1["assembly_started_at"]["monotonic"]
        .as_u64()
        .ok_or("first cold-window assembly clock")?;
    let deadline = first_admission
        .checked_add(DEFAULT_COMPONENT_REORDER_WINDOW_NANOS)
        .ok_or("cold-window deadline overflow")?;
    let sample_start = cold_fixture_sample_start(second)?;
    let mut late = 0;
    for (axis, (channel, (_, record))) in CHANNELS.iter().zip(records).enumerate() {
        let sequence = u64::try_from(first_sequence + axis)?;
        assert_eq!(record["normalization"]["transport_sequence"], sequence);
        assert_eq!(
            record["capture"]["payload_sha256"],
            format!(
                "{:x}",
                Sha256::digest(frame(station, channel, second, sequence, 0)?)
            )
        );
        let input = &record["input_observation"];
        assert_eq!(input["capture_record_id"], record["capture"]["record_id"]);
        assert_eq!(input["record_start_utc"], sample_start);
        let disposition = &input["disposition"];
        if let Some(frontier) = restored_frontier {
            assert!(sample_start <= frontier);
            assert_eq!(disposition["disposition"], "late");
            assert_eq!(disposition["finalized_through_start_utc"], frontier);
            late += 1;
        } else {
            let admitted = record["assembly_started_at"]["monotonic"]
                .as_u64()
                .ok_or("cold-window assembly clock")?;
            if disposition["disposition"] == "late" {
                assert!(
                    axis > 0 && admitted >= deadline,
                    "{station}/{second}/{channel}"
                );
                assert_eq!(disposition["finalized_through_start_utc"], sample_start);
                late += 1;
            } else {
                assert_eq!(disposition["disposition"], "accepted_pending");
                assert!(admitted < deadline, "{station}/{second}/{channel}");
            }
        }
    }
    Ok(late)
}

#[tokio::test]
async fn capture_successor_with_changed_endpoint_is_refused_before_reservation()
-> Result<(), Box<dyn Error>> {
    let root = TempDir::new()?;
    let a = TcpListener::bind("127.0.0.1:0").await?;
    let b = TcpListener::bind("127.0.0.1:0").await?;
    let path = pooled_descriptor(
        root.path(),
        a.local_addr()?.port(),
        b.local_addr()?.port(),
        &STATIONS[..2],
        &metadata("2000", "Refused successor"),
    )?;
    attach_capture_successor(&path, 0, Some(b.local_addr()?.port()))?;
    let context = ConfigValidationContext::new(None, root.path().join("unused-platform"));
    let (_stop, shutdown) = watch::channel(false);
    let failure = eewd::development_regional::run_selected(
        &path,
        &context,
        producer()?,
        Arc::new(SystemClock::new()),
        shutdown,
        true,
    )
    .await
    .expect_err("changed successor endpoint");
    assert!(failure.to_string().contains("retain the original provider"));
    assert_eq!(fs::read_dir(root.path().join("runs"))?.count(), 0);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), a.accept())
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn capture_successor_stays_unstarted_after_a_scoped_storage_stop()
-> Result<(), Box<dyn Error>> {
    let root = TempDir::new()?;
    let a = TcpListener::bind("127.0.0.1:0").await?;
    let b = TcpListener::bind("127.0.0.1:0").await?;
    let path = pooled_descriptor(
        root.path(),
        a.local_addr()?.port(),
        b.local_addr()?.port(),
        &STATIONS[..2],
        &metadata("2000", "Authored capture grant safety stop"),
    )?;
    replace_profile_limits(&path, "max_records = 18", "max_records = 6")?;
    attach_capture_successor(&path, 0, None)?;
    let mut config: Value = serde_json::from_slice(&fs::read(&path)?)?;
    let first = &mut config["connections"][0]["profiles"][0];
    let profile_path = first["path"].as_str().ok_or("profile path")?;
    let original =
        fs::read_to_string(profile_path)?.replace("max_file_count = 64", "max_file_count = 2");
    fs::write(profile_path, &original)?;
    first["sha256"] = json!(format!("{:x}", Sha256::digest(original.as_bytes())));
    fs::write(&path, serde_json::to_vec(&config)?)?;
    let a_frames = frames(&STATIONS[..1], 1)?;
    let b_frames = frames(&STATIONS[1..2], 2)?;
    let a_peer = tokio::spawn(async move {
        let (mut stream, _) = a.accept().await?;
        negotiate(&mut stream).await?;
        for frame in &a_frames[..2] {
            stream.write_all(frame).await?;
        }
        assert_eq!(stream.read(&mut [0]).await?, 0);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(200), a.accept())
                .await
                .is_err()
        );
        Ok::<_, PeerError>(())
    });
    let b_peer = tokio::spawn(async move {
        let (mut stream, _) = b.accept().await?;
        negotiate(&mut stream).await?;
        for frame in &b_frames {
            stream.write_all(frame).await?;
        }
        assert_eq!(stream.read(&mut [0]).await?, 0);
        Ok::<_, PeerError>(())
    });
    let context = ConfigValidationContext::new(None, root.path().join("unused-platform"));
    let (_stop, shutdown) = watch::channel(false);
    let result = eewd::development_regional::run_selected(
        &path,
        &context,
        producer()?,
        Arc::new(SystemClock::new()),
        shutdown,
        true,
    )
    .await?;
    a_peer.await?.map_err(|error| error.to_string())?;
    b_peer.await?.map_err(|error| error.to_string())?;
    assert_eq!(result["status"], "stopped");
    assert_eq!(result["capture_successors_complete"], false);
    let connections = result["connections"].as_array().ok_or("connections")?;
    assert_eq!(connections.len(), 2);
    let a = connections
        .iter()
        .find(|row| row["connection"] == "a")
        .ok_or("connection a")?;
    assert_eq!(a["acquisition"]["termination"], "run_safety");
    assert_eq!(a["read_back_verified_records"], 1);
    assert_eq!(a["observations"]["received_frames"], 2);
    assert_eq!(a["observations"]["captured_frames"], 1);
    assert_eq!(a["observations"]["excluded_frames"], 1);
    assert_eq!(a["unresolved_complete_frames"], 0);
    let healthy = result["stations"]
        .as_array()
        .ok_or("stations")?
        .iter()
        .find(|row| row["station"] == STATIONS[1])
        .ok_or("healthy station")?;
    assert_eq!(healthy["counters"]["processed_records"], 6);
    assert_eq!(healthy["counters"]["generation_resets"], 0);
    assert!(!root.path().join("runs/a-successor").exists());
    let journal = fs::read_to_string(root.path().join("runs/a/regional.jsonl"))?;
    assert!(
        journal
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .any(|row| row["record_type"] == "capture_successors_withheld"
                && row["unstarted_grants"] == 1)
    );
    Ok(())
}

#[cfg(windows)]
#[tokio::test]
async fn a_locked_capture_manifest_withholds_its_own_successor_and_healthy_route_rotates()
-> Result<(), Box<dyn Error>> {
    use std::{os::windows::fs::OpenOptionsExt, time::Duration};

    let root = TempDir::new()?;
    let a = TcpListener::bind("127.0.0.1:0").await?;
    let b = TcpListener::bind("127.0.0.1:0").await?;
    let path = pooled_descriptor(
        root.path(),
        a.local_addr()?.port(),
        b.local_addr()?.port(),
        &STATIONS[..2],
        &metadata("2000", "Authored read-back isolation"),
    )?;
    replace_profile_limits(&path, "max_records = 18", "max_records = 6")?;
    replace_profile_limits(
        &path,
        "max_duration_millis = 5000",
        "max_duration_millis = 20000",
    )?;
    replace_profile_limits(&path, "frame_timeout_ms = 5000", "frame_timeout_ms = 12000")?;
    attach_capture_successor(&path, 0, None)?;
    attach_capture_successor(&path, 1, None)?;

    let context = ConfigValidationContext::new(None, root.path().join("unused-platform"));
    let producer_identity = producer()?;
    let (_stop, shutdown) = watch::channel(false);
    let daemon = tokio::spawn(async move {
        eewd::development_regional::run_with_options(
            &path,
            &context,
            producer_identity,
            Arc::new(SystemClock::new()),
            shutdown,
            eewd::development_regional::RegionalRunOptions {
                working_retirement: true,
                checkpoint: true,
                station_motion: true,
                ..Default::default()
            },
        )
        .await
    });
    let ((mut affected, _), (mut healthy, _)) =
        tokio::time::timeout(Duration::from_secs(7), async {
            tokio::try_join!(a.accept(), b.accept())
        })
        .await??;
    tokio::try_join!(negotiate(&mut affected), negotiate(&mut healthy))
        .map_err(|error| error.to_string())?;
    let a_frames = frames(&STATIONS[..1], 2)?;
    let b_frames = frames(&STATIONS[1..2], 2)?;
    for packet in &b_frames[..3] {
        healthy.write_all(packet).await?;
    }
    for packet in &a_frames[..5] {
        affected.write_all(packet).await?;
    }
    let journal = root.path().join("runs/a/regional.jsonl");
    wait_for_grant_journal(&journal, |row| {
        row["record_type"] == "station_delivery"
            && row["connection"] == "a"
            && row["normalization"]["transport_sequence"] == 5
    })
    .await?;
    let capture_root = root.path().join("runs/a/raw");
    let manifest = fs::read_to_string(&journal)?
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|row| row["record_type"] == "station_delivery" && row["connection"] == "a")
        .and_then(|row| row["capture"]["manifest_file"].as_str().map(str::to_owned))
        .ok_or("already-processed manifest")?;
    let exclusive = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(capture_root.join(manifest))?;

    affected.write_all(&a_frames[5]).await?;
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(6), affected.read(&mut [0])).await??,
        0
    );
    wait_for_grant_journal(&journal, |row| {
        row["record_type"] == "capture_read_back_unconfirmed"
            && row["connection"] == "a"
            && row["capture_grant"]["ordinal"] == 0
            && row["reason"] == "storage_unavailable"
            && row["observed_at"]["monotonic"].is_u64()
    })
    .await?;
    wait_for_grant_journal(&journal, |row| {
        row["record_type"] == "capture_successors_withheld"
            && row["connection"] == "a"
            && row["reason"] == "prior_grant_read_back_unconfirmed"
    })
    .await?;
    for packet in &b_frames[3..] {
        healthy.write_all(packet).await?;
    }
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(7), healthy.read(&mut [0])).await??,
        0
    );
    let (mut successor, _) = tokio::time::timeout(Duration::from_secs(7), b.accept()).await??;
    negotiate(&mut successor)
        .await
        .map_err(|error| error.to_string())?;
    for (channel_index, channel) in CHANNELS.iter().enumerate() {
        successor
            .write_all(&frame(
                STATIONS[1],
                channel,
                2,
                7 + channel_index as u64,
                0,
            )?)
            .await?;
    }
    successor
        .write_all(&frame(STATIONS[1], CHANNELS[0], 3, 10, 0)?)
        .await?;
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(7), successor.read(&mut [0])).await??,
        0
    );
    let result = tokio::time::timeout(Duration::from_secs(12), daemon).await???;
    assert_eq!(result["status"], "failed");
    assert!(result["authority_failure"].is_null());
    assert_eq!(result["capture_successors_complete"], false);
    assert!(!root.path().join("runs/a-successor").exists());

    let grants = result["connections"].as_array().ok_or("grant results")?;
    assert_eq!(grants.len(), 3);
    let affected = grants
        .iter()
        .find(|row| row["connection"] == "a")
        .ok_or("route a")?;
    assert_eq!(affected["observations"]["captured_frames"], 6);
    assert_eq!(
        affected["read_back_unconfirmed_reason"],
        "storage_unavailable"
    );
    assert!(affected["read_back_verified_records"].is_null());
    for (ordinal, frames) in [(0, 6), (1, 4)] {
        let grant = grants
            .iter()
            .find(|row| row["connection"] == "b" && row["capture_grant"]["ordinal"] == ordinal)
            .ok_or("healthy grant")?;
        assert!(grant["failure"].is_null());
        assert_eq!(grant["read_back_verified_records"], frames);
    }
    let stations = result["stations"].as_array().ok_or("station results")?;
    let healthy = stations
        .iter()
        .find(|row| row["station"] == STATIONS[1])
        .ok_or("healthy station")?;
    assert_eq!(healthy["counters"]["processed_records"], 10);
    assert_eq!(healthy["counters"]["generation_resets"], 1);
    assert!(
        result["closed_progress_witnesses"]
            .as_array()
            .ok_or("closed witnesses")?
            .is_empty()
    );
    drop(exclusive);
    assert_eq!(
        verify_capture_directory(&FilesystemCaptureStorage::open_existing(capture_root)?)?.len(),
        6
    );
    Ok(())
}

async fn check_independent_provider_retirement(
    buffered: bool,
    raw_epochs: bool,
) -> Result<(), Box<dyn Error>> {
    use std::time::Duration;

    let root = TempDir::new()?;
    let a = TcpListener::bind("127.0.0.1:0").await?;
    let b = TcpListener::bind("127.0.0.1:0").await?;
    let station_a = STATIONS[0];
    let station_b = STATIONS[1];
    let path = pooled_descriptor(
        root.path(),
        a.local_addr()?.port(),
        b.local_addr()?.port(),
        &[station_a, station_b],
        &metadata("2000", "Independent provider retirement"),
    )?;
    replace_profile_limits(&path, "max_records = 18", "max_records = 6")?;
    replace_profile_limits(
        &path,
        "max_duration_millis = 5000",
        "max_duration_millis = 20000",
    )?;
    replace_profile_limits(&path, "frame_timeout_ms = 5000", "frame_timeout_ms = 12000")?;
    if buffered {
        let mut config: Value = serde_json::from_slice(&fs::read(&path)?)?;
        config["verified_buffered_capture"] = json!(true);
        if raw_epochs {
            config["verified_raw_capture_epochs"] =
                json!({"records_per_epoch":2,"maximum_epochs":3});
        }
        fs::write(&path, serde_json::to_vec(&config)?)?;
    }
    let journal = root.path().join("runs/a/regional.jsonl");
    let a_journal = journal.clone();
    let a_frames = frames(&[station_a], 2)?;
    let b_frames = frames(&[station_b], 2)?;
    let a_peer = tokio::spawn(async move {
        let (mut stream, _) = a.accept().await?;
        negotiate(&mut stream).await?;
        for frame in &a_frames[..3] {
            stream.write_all(frame).await?;
        }
        wait_for_station_motion(&a_journal, &[station_a]).await?;
        for frame in &a_frames[3..] {
            stream.write_all(frame).await?;
        }
        let mut reader = [0];
        assert_eq!(stream.read(&mut reader).await?, 0, "first capture closed");
        Ok::<_, PeerError>(())
    });
    let b_peer = tokio::spawn(async move {
        let (mut stream, _) = b.accept().await?;
        negotiate(&mut stream).await?;
        for frame in &b_frames[..3] {
            stream.write_all(frame).await?;
        }
        tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                let retained = fs::read(&journal).unwrap_or_default();
                let finished = retained
                    .split(|byte| *byte == b'\n')
                    .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
                    .any(|row| {
                        row["record_type"] == "station_finished"
                            && row["station"] == station_a
                            && row["products"].as_array().is_some_and(|products| {
                                products.iter().any(|product| {
                                    product["product_kind"] == "station_ground_motion"
                                        && product["lifecycle"] == "expired"
                                })
                            })
                    });
                if finished {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .map_err(|_| "station A did not close its motion while provider B remained connected")?;
        for frame in &b_frames[3..] {
            stream.write_all(frame).await?;
        }
        let mut reader = [0];
        assert_eq!(stream.read(&mut reader).await?, 0, "second capture closed");
        Ok::<_, PeerError>(())
    });
    let context = ConfigValidationContext::new(None, root.path().join("unused-platform"));
    let (_stop, shutdown) = watch::channel(false);
    let result = eewd::development_regional::run_with_options(
        &path,
        &context,
        producer()?,
        Arc::new(SystemClock::new()),
        shutdown,
        eewd::development_regional::RegionalRunOptions {
            working_retirement: true,
            checkpoint: buffered,
            station_motion: true,
            ..Default::default()
        },
    )
    .await?;
    a_peer.await?.map_err(|error| error.to_string())?;
    b_peer.await?.map_err(|error| error.to_string())?;
    assert_eq!(result["status"], "stopped", "{result:#}");
    assert_eq!(
        result["verified_station_motion"]["journal_terminal_state"],
        "closed"
    );
    for connection in result["connections"].as_array().ok_or("connections")? {
        assert_eq!(
            connection["acquisition"]["termination"],
            "registered_record_limit"
        );
        assert_eq!(connection["read_back_verified_records"], 6);
        if raw_epochs {
            let id = connection["connection"]
                .as_str()
                .ok_or("connection identity")?;
            assert_eq!(connection["observations"]["connection_attempts"], 1);
            assert_eq!(
                connection["acquisition"]["registered_run_policy"]["max_records"],
                6
            );
            let owned = root.path().join("runs").join(id);
            let start: Value = serde_json::from_slice(&fs::read(owned.join("start.json"))?)?;
            assert_eq!(
                start["verified_raw_capture_epochs"],
                json!({"records_per_epoch":2,"maximum_epochs":3})
            );
            let mut sessions = std::collections::BTreeSet::new();
            let mut verified_bytes = 0;
            for index in 0..3 {
                let raw = FilesystemCaptureStorage::open_existing(
                    owned.join("raw").join(format!("epoch-{index:04}")),
                )?;
                let verified = eew_capture::verify_capture_directory_bounded(&raw, 2)?;
                assert_eq!(verified.len(), 2);
                verified_bytes +=
                    eew_capture::CaptureStorageMonitor::snapshot(&raw)?.finalized_bytes();
                for capture in verified {
                    sessions.insert(capture.record().metadata().identity().session().clone());
                }
            }
            assert_eq!(sessions.len(), 1);
            assert!(!owned.join("raw/epoch-0003").exists());
            assert_eq!(connection["acquisition"]["finalized_file_count"], 12);
            assert_eq!(connection["acquisition"]["finalized_bytes"], verified_bytes);
            assert_eq!(connection["acquisition"]["temporary_file_count"], 0);
        }
        if buffered {
            let intake = &connection["acquisition"]["verified_intake"];
            assert_eq!(intake["pending_limit"], 4);
            assert!((1..=4).contains(&intake["maximum_pending"].as_u64().ok_or("peak intake")?));
            assert_eq!(
                connection["acquisition"]["schema_version"],
                "eew.seedlink.capture.summary/6"
            );
            assert!(
                connection["acquisition"]
                    .get("shadow_pending_limit")
                    .is_none()
            );
        }
    }
    for station in result["stations"].as_array().ok_or("stations")? {
        assert_eq!(station["counters"]["processed_records"], 6);
        assert_eq!(station["counters"]["generation_resets"], 0);
        assert_eq!(station["journal_admitted_motion_heads"], 0);
    }
    if buffered {
        assert_eq!(result["verified_buffered_capture"], true);
        assert_eq!(
            result["schema_version"],
            "eew.development-regional.result/5"
        );
        assert_eq!(
            result["closed_progress_witnesses"].as_array().map(Vec::len),
            Some(2),
        );
        assert!(result.get("shadow_dsp").is_none());
    }
    Ok(())
}

#[tokio::test]
async fn authority_loss_with_published_motion_leaves_its_terminal_status_unconfirmed()
-> Result<(), Box<dyn Error>> {
    use std::sync::atomic::{AtomicBool, Ordering};
    struct FaultClock {
        failed: Arc<AtomicBool>,
        host: SystemClock,
    }
    impl eew_core::Clock for FaultClock {
        fn now(&self) -> Result<eew_core::ClockReading, eew_core::ClockError> {
            if self.failed.load(Ordering::Acquire) {
                return Err(eew_core::ClockError::Overflow);
            }
            self.host.now()
        }
    }
    let root = TempDir::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let path = descriptor(root.path(), port, port)?;
    let mut cfg: Value = serde_json::from_slice(&fs::read(&path)?)?;
    cfg["connections"]
        .as_array_mut()
        .ok_or("connections")?
        .truncate(1);
    cfg["connections"][0]["profiles"]
        .as_array_mut()
        .ok_or("profiles")?
        .truncate(1);
    cfg["stations"]
        .as_array_mut()
        .ok_or("stations")?
        .truncate(1);
    fs::write(&path, serde_json::to_vec(&cfg)?)?;
    let failed = Arc::new(AtomicBool::new(false));
    let clock = Arc::new(FaultClock {
        failed: failed.clone(),
        host: SystemClock::new(),
    });
    let journal = root.path().join("runs/a/regional.jsonl");
    let packets = frames(&STATIONS[..1], 2)?;
    let peer = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        negotiate(&mut stream).await?;
        for frame in packets {
            stream.write_all(&frame).await?;
        }
        wait_for_station_motion(&journal, &STATIONS[..1]).await?;
        failed.store(true, Ordering::Release);
        Ok::<_, PeerError>(())
    });
    let context = ConfigValidationContext::new(None, root.path().join("unused-platform"));
    let (_stop, shutdown) = watch::channel(false);
    let result = eewd::development_regional::run_with_options(
        &path,
        &context,
        producer()?,
        clock,
        shutdown,
        eewd::development_regional::RegionalRunOptions {
            working_retirement: true,
            station_motion: true,
            ..Default::default()
        },
    )
    .await?;
    peer.await?.map_err(|e| e.to_string())?;
    assert_eq!(result["status"], "failed");
    assert!(
        result["authority_failure"]
            .as_str()
            .is_some_and(|s| s.contains("clock"))
    );
    assert_eq!(
        result["verified_station_motion"]["journal_terminal_state"],
        "unconfirmed"
    );
    assert_eq!(result["stations"][0]["journal_admitted_motion_heads"], 1);
    Ok(())
}

async fn run_daemon_case(
    working_retirement: bool,
    shadow_dsp: bool,
    journal_segment_bytes: Option<usize>,
    station_motion: bool,
    direct_comparisons: Option<u64>,
) -> Result<(), Box<dyn Error>> {
    let root = TempDir::new()?;
    let a = TcpListener::bind("127.0.0.1:0").await?;
    let b = TcpListener::bind("127.0.0.1:0").await?;
    let path = descriptor(root.path(), a.local_addr()?.port(), b.local_addr()?.port())?;
    if let Some(maximum_cell_comparisons) = direct_comparisons {
        // This case exercises projection pressure after verified transport and
        // complete station input. Let the authored record and comparison caps,
        // not fixture thread or storage scheduling, determine those cuts.
        replace_profile_limits(
            &path,
            "max_duration_millis = 5000",
            "max_duration_millis = 20000",
        )?;
        let mut descriptor: Value = serde_json::from_slice(&fs::read(&path)?)?;
        let triplets = STATIONS
            .map(|station| ["Z", "N", "E"].map(|axis| format!("FDSN:XF_{station}_00_H_H_{axis}")));
        descriptor["verified_station_assembly"] = json!({
            "maximum_wait_nanos": 2_000_000_000_u64,
            "release": "complete_triplet_or_deadline",
            "triplets": triplets,
        });
        let original = root.path().join("original-nowcast.json");
        let bytes = serde_json::to_vec(&json!({
            "grid": {"grid_id":"authored-live-nowcast","crs":"EPSG:4326","rows":3,"columns":3,
                "min_latitude_deg":33.95,"max_latitude_deg":34.10,
                "min_longitude_deg":-118.1,"max_longitude_deg":-117.9},
            "radius_km":35.0,"extrapolation_radius_km":10.0,"decay_exponent":1.0,
            "maximum_data_age_nanos":60_000_000_000_u64,
        }))?;
        fs::write(&original, &bytes)?;
        descriptor["verified_direct_motion"] = json!({
            "path":original,"sha256":format!("{:x}",Sha256::digest(&bytes)),
            "authority":"authored.regional.direct","maximum_cell_comparisons":maximum_cell_comparisons,
        });
        if maximum_cell_comparisons == 18 {
            descriptor["verified_observed_policy"] = host_policy::policy_selection(root.path())?;
        }
        let source_bytes = serde_json::to_vec(&regional_fixture::source_config())?;
        let source_config = root.path().join("authored-source.json");
        fs::write(&source_config, &source_bytes)?;
        descriptor["verified_source"] = json!({
            "path":source_config,"sha256":format!("{:x}",Sha256::digest(&source_bytes)),
            "authority":"authored.regional.source",
        });
        fs::write(&path, serde_json::to_vec(&descriptor)?)?;
    }
    let a_frames = frames(&STATIONS[..3], 1)?;
    let b_frames = frames(&STATIONS[3..], 2)?;
    let journal_path = root.path().join("runs/a/regional.jsonl");
    let a_peer = tokio::spawn(async move {
        let mut transcripts = Vec::new();
        for attempt in 0..3 {
            let (mut stream, _) = a.accept().await?;
            transcripts.push(negotiate(&mut stream).await?);
            if attempt == 0 {
                for frame in &a_frames {
                    stream.write_all(frame).await?;
                }
            }
            if attempt == 0 && station_motion {
                // Disconnect only after the three actually admitted heads are visible on disk.
                // Earlier rows prove this withdrawal concerns a published generation.
                wait_for_station_motion(&journal_path, &STATIONS[..3]).await?;
            }
            stream.shutdown().await?;
        }
        Ok::<_, PeerError>(transcripts)
    });
    let b_peer = tokio::spawn(async move {
        let (mut stream, _) = b.accept().await?;
        let commands = negotiate(&mut stream).await?;
        for frame in b_frames {
            stream.write_all(&frame).await?;
        }
        Ok::<_, PeerError>(commands)
    });
    let context = ConfigValidationContext::new(None, root.path().join("unused-platform"));
    let (_stop, shutdown) = watch::channel(false);
    let result = eewd::development_regional::run_with_options(
        &path,
        &context,
        producer()?,
        Arc::new(SystemClock::new()),
        shutdown,
        eewd::development_regional::RegionalRunOptions {
            working_retirement,
            shadow_dsp,
            station_motion,
            journal_segment_bytes,
            ..Default::default()
        },
    )
    .await?;
    assert_eq!(result["status"], "stopped", "{result:#}");
    assert!(result["authority_failure"].is_null());
    assert_eq!(
        result["schema_version"],
        if working_retirement {
            "eew.development-regional.result/2"
        } else {
            "eew.development-regional.result/1"
        }
    );
    let a_commands = tokio::time::timeout(std::time::Duration::from_secs(5), a_peer)
        .await??
        .map_err(|e| e.to_string())?;
    let b_commands = tokio::time::timeout(std::time::Duration::from_secs(5), b_peer)
        .await??
        .map_err(|e| e.to_string())?;
    assert_eq!(
        result["stations"]
            .as_array()
            .ok_or("station results")?
            .len(),
        6
    );
    let connections = result["connections"]
        .as_array()
        .ok_or("connection results")?;
    assert_eq!(connections.len(), 2);
    for (id, count) in [("a", 9), ("b", 18)] {
        let connection = connections
            .iter()
            .find(|c| c["connection"] == id)
            .ok_or("connection result")?;
        assert_eq!(connection["read_back_verified_records"], count);
        assert!(connection["failure"].is_null());
        let storage =
            FilesystemCaptureStorage::open_existing(root.path().join("runs").join(id).join("raw"))?;
        let verified = verify_capture_directory(&storage)?;
        assert_eq!(verified.len(), usize::try_from(count)?);
        assert!(
            verified
                .iter()
                .all(|v| v.record().metadata().identity().provider().as_str()
                    == format!("authored-{id}"))
        );
    }
    for station in result["stations"].as_array().ok_or("stations")? {
        assert_eq!(
            station["runtime"]["working_state"].is_object(),
            working_retirement
        );
        assert_eq!(station["counters"]["queue_drops"], 0);
        if station["selected_connection"] == "b" {
            assert_eq!(station["counters"]["processed_records"], 6);
            assert_eq!(station["counters"]["generation_resets"], 0);
            assert!(station["runtime"]["runtime_failure"].is_null());
        } else {
            assert!(
                station["counters"]["generation_resets"]
                    .as_u64()
                    .ok_or("reset count")?
                    >= 1
            );
        }
    }
    assert!(
        a_commands[1]
            .iter()
            .filter(|c| c.as_str() == "DATA 3")
            .count()
            == 3
    );
    assert!(b_commands.iter().any(|c| c == "SELECT 00_H_H_Z.3D"));
    let lines = journal_rows(
        &root.path().join("runs/a/regional.jsonl"),
        &result["journal"],
        journal_segment_bytes,
    )?;
    for station in result["stations"].as_array().ok_or("station results")? {
        if station["selected_connection"] != "b" {
            continue;
        }
        let mut maximum = None;
        for row in lines.iter().filter(|row| {
            row["record_type"] == "station_delivery" && row["station"] == station["station"]
        }) {
            let receipt = row["normalization"]["transport_arrival_monotonic"]
                .as_u64()
                .ok_or("receipt monotonic time")?;
            let processing = row["processing_started_at"]["monotonic"]
                .as_u64()
                .ok_or("processing monotonic time")?;
            let queue = row["queue_residence_nanos"]
                .as_u64()
                .ok_or("actual queue time")?;
            let dispatch = processing.checked_sub(queue).ok_or("dispatch time")?;
            maximum = maximum.max(dispatch.checked_sub(receipt));
        }
        assert!(maximum.is_some());
        assert_eq!(
            station["counters"]["maximum_receipt_to_verified_dispatch_nanos"],
            json!(maximum)
        );
    }
    if journal_segment_bytes.is_some() {
        assert!(
            result["journal"]["segments"]["completed_segments"]
                .as_array()
                .is_some_and(|receipts| receipts.len() > 1)
        );
    }
    assert_eq!(
        lines.last().ok_or("journal end")?["record_type"],
        "finalization"
    );
    if station_motion {
        assert_eq!(
            result["verified_station_motion"]["journal_terminal_state"],
            "closed"
        );
        let mut heads = std::collections::BTreeMap::new();
        let mut loss_terminals = std::collections::BTreeSet::new();
        for row in &lines {
            let Some(products) = row["products"].as_array() else {
                continue;
            };
            for p in products
                .iter()
                .filter(|p| p["product_kind"] == "station_ground_motion")
            {
                let p: eew_protocol::ProductEnvelope = serde_json::from_value(p.clone())?;
                let prior = heads.insert(p.product_id.clone(), p.clone());
                match prior {
                    Some(old) => {
                        assert_eq!(old.lifecycle, eew_protocol::Lifecycle::Active);
                        assert_eq!(old.revision.next(), Some(p.revision));
                        if p.lifecycle == eew_protocol::Lifecycle::Expired {
                            assert_eq!(old.payload, p.payload);
                        }
                    }
                    None => {
                        assert_eq!(p.revision.get(), 1);
                        assert_eq!(p.lifecycle, eew_protocol::Lifecycle::Active);
                    }
                }
                if row["record_type"] == "station_motion_withdrawal" {
                    assert_eq!(p.lifecycle, eew_protocol::Lifecycle::Expired);
                    loss_terminals.insert(row["station"].as_str().ok_or("withdrawal station")?);
                }
            }
        }
        assert!(heads.len() >= 6);
        assert!(
            heads
                .values()
                .all(|p| p.lifecycle == eew_protocol::Lifecycle::Expired)
        );
        assert_eq!(loss_terminals, STATIONS[..3].iter().copied().collect());
    } else {
        assert!(result.get("verified_station_motion").is_none());
    }
    if let Some(limit) = direct_comparisons {
        check_direct_motion(root.path(), &result, &lines, limit)?;
        if limit == 18 {
            let policy = &result["verified_observed_policy"];
            assert_eq!(policy["terminal"], "upstream_lost", "{policy:#}");
            assert_eq!(policy["decision_revisions"], 0);
        } else {
            assert!(result.get("verified_observed_policy").is_none());
            assert!(!root.path().join("runs/a/regional-observed-policy").exists());
        }
        let configured_source = &result["verified_source"];
        assert_eq!(configured_source["journal_terminal_state"], "closed");
        assert!(
            configured_source["failure"].is_null(),
            "{configured_source:#}"
        );
        assert_eq!(configured_source["refused_batches"], 0);
        assert_eq!(configured_source["unprocessed_accepted_batches"], 0);
        // Only the unaffected connection still has current receiver epochs.
        assert_eq!(
            configured_source["processing"]["registered_epochs"], 9,
            "{configured_source:#}"
        );
        assert_eq!(configured_source["processing"]["source"]["births"], 0);
        assert!(
            root.path()
                .join("runs/a/regional-source.journal/finalization.jsonl")
                .is_file()
        );
    } else {
        assert!(result.get("verified_direct_motion").is_none());
    }
    assert_eq!(
        lines[0]["schema_version"],
        if working_retirement {
            "eew.development-regional/2"
        } else {
            DEVELOPMENT_REGIONAL_SCHEMA
        }
    );
    if working_retirement {
        assert!(
            lines
                .iter()
                .any(|line| line["record_type"] == "station_delivery"
                    && line["input_observation"].is_object())
        );
    }
    assert!(lines.iter().any(|l| {
        l["record_type"] == "station_delivery"
            && l["normalization"]["metadata_epoch_sha256"]
                .as_str()
                .is_some_and(|s| s.len() == 64)
    }));
    assert_eq!(result["warning_capability"], false);
    assert_eq!(result["continuous_runtime"], false);
    assert_eq!(result["data_age_qualified"], false);
    assert_eq!(
        result.get("segmented_journal"),
        lines[0].get("segmented_journal")
    );
    let shadow_path = root.path().join("runs/a/shadow-dsp.jsonl");
    for id in ["a", "b"] {
        let start: Value = serde_json::from_slice(&fs::read(
            root.path().join("runs").join(id).join("start.json"),
        )?)?;
        assert_eq!(start.get("shadow_dsp"), lines[0].get("shadow_dsp"));
        assert_eq!(
            start.get("segmented_journal"),
            lines[0].get("segmented_journal")
        );
    }
    if shadow_dsp {
        let selection = &lines[0]["shadow_dsp"];
        assert_eq!(
            selection["pending_intake_limits_by_connection"],
            json!({"a":4,"b":4})
        );
        for connection in result["connections"].as_array().ok_or("connections")? {
            let acquisition = &connection["acquisition"];
            assert_eq!(acquisition["shadow_pending_limit"], 4);
            assert!(
                acquisition["maximum_shadow_pending"]
                    .as_u64()
                    .is_some_and(|observed| (1..=4).contains(&observed))
            );
        }
        assert_eq!(result["shadow_dsp"]["selection"], *selection);
        if let Some(segment_bytes) = journal_segment_bytes {
            assert_eq!(lines[0]["shadow_dsp"]["journal"], "shadow-dsp.journal");
            assert_eq!(
                lines[0]["shadow_dsp"]["segmented_journal"]["data_segment_bytes"],
                segment_bytes
            );
            assert_eq!(result["shadow_dsp"]["directory"], "shadow-dsp.journal");
        } else {
            assert_eq!(
                *selection,
                json!({
                    "policy":"provisional_selected_station_dsp_v2", "journal":"shadow-dsp.jsonl",
                    "journal_schema":"eew.development-regional.shadow-dsp/2",
                    "journal_location":"primary_run_directory",
                    "pending_intake_limits_by_connection":{"a":4,"b":4}
                })
            );
        }
        assert!(
            result["qualification"]
                .as_str()
                .is_some_and(|text| text.contains("provisional DSP"))
        );
        assert!(
            result["shadow_dsp"]["shadow_failure"].is_null(),
            "{:#}",
            result["shadow_dsp"]
        );
        assert_eq!(
            result["shadow_dsp"]["persistence"],
            json!({
                "offered": 27, "committed": 27, "failed_before_offer": 0, "offered_not_written": 0,
                "outcome_unknown": 0, "offered_without_terminal_observation": 0,
            })
        );
        let shadow = journal_rows(
            &shadow_path,
            &result["shadow_dsp"]["journal"],
            journal_segment_bytes,
        )?;
        if journal_segment_bytes.is_some() {
            assert!(
                result["shadow_dsp"]["journal"]["segments"]["completed_segments"]
                    .as_array()
                    .is_some_and(|receipts| receipts.len() > 1)
            );
        }
        assert_eq!(shadow[0]["selection"], *selection);
        let mut offered = std::collections::BTreeMap::new();
        for entry in &shadow {
            if entry["record_type"] == "capture_persistence" {
                let id = entry["planned_record_id"]
                    .as_str()
                    .ok_or("prepared input identity")?;
                let manifest = entry["planned_manifest_sha256"]
                    .as_str()
                    .ok_or("prepared manifest hash")?;
                let payload = &entry["raw_payload_sha256"];
                let outcome = &entry["outcome"];
                if outcome["state"] == "pending" {
                    assert!(offered.insert((id, manifest), payload).is_none());
                } else {
                    assert_eq!(outcome["state"], "committed");
                    assert_eq!(offered.remove(&(id, manifest)), Some(payload));
                    assert_eq!(outcome["receipt"]["payload_sha256"], *payload);
                    assert_eq!(outcome["receipt"]["manifest_sha256"], manifest);
                    assert_eq!(outcome["receipt"]["record_id"], id);
                }
            }
        }
        assert!(offered.is_empty());
        assert!(
            shadow
                .iter()
                .any(|entry| entry["record_type"] == "shadow_dsp_frame"
                    && entry["frame"]["schema_version"]
                        == "eew.shadow-detector-input-frame.summary/1")
        );
        assert_eq!(
            shadow.last().ok_or("shadow finalization")?["record_type"],
            "finalization"
        );
    } else {
        assert!(lines[0].get("shadow_dsp").is_none());
        assert!(result.get("shadow_dsp").is_none());
        assert!(!shadow_path.exists());
    }
    assert!(
        !lines
            .iter()
            .any(|line| line.to_string().contains("shadow-detector-input-frame"))
    );
    // A retained run is never reused, including by a second application call.
    let (_stop, shutdown) = watch::channel(false);
    assert!(
        eewd::development_regional::run(
            &path,
            &context,
            producer()?,
            Arc::new(SystemClock::new()),
            shutdown
        )
        .await
        .is_err()
    );
    Ok(())
}

fn check_direct_motion(
    root: &Path,
    result: &Value,
    station_rows: &[Value],
    limit: u64,
) -> Result<(), Box<dyn Error>> {
    use eew_protocol::{Lifecycle, ProductEnvelope, ProductKind};
    use std::collections::BTreeMap;

    let selection = &station_rows[0]["verified_direct_motion"];
    let report = &result["verified_direct_motion"];
    let root = root.join("runs/a");
    assert_eq!(selection["maximum_cell_comparisons"], limit);
    assert_eq!(selection["comparison_budget_scope"], "per_projection");
    let bytes = fs::read(root.join("regional-direct-motion-config.json"))?;
    assert_eq!(
        selection["original_config_sha256"],
        format!("{:x}", Sha256::digest(&bytes))
    );
    assert_eq!(report["journal_terminal_state"], "closed", "{report:#}");
    assert_eq!(report["warning_capability"], false);
    if limit == 18 {
        assert!(
            report["failure"]
                .as_str()
                .is_some_and(|s| s.contains("projection comparison capacity"))
        );
    } else {
        assert!(report["failure"].is_null(), "{report:#}");
        assert_eq!(report["refused_batches"], 0);
        assert_eq!(report["unprocessed_accepted_batches"], 0);
    }
    let grid_rows = journal_rows(
        &root.join("regional-direct-motion.jsonl"),
        &report["journal"],
        Some(8 * 1024 * 1024),
    )?;
    assert_eq!(grid_rows[0]["selection"], *selection);
    let originals: BTreeMap<_, _> = station_rows
        .iter()
        .filter_map(|row| row["products"].as_array())
        .flatten()
        .filter(|p| p["product_kind"] == "station_ground_motion" && p["lifecycle"] == "active")
        .map(|p| {
            (
                (p["product_id"].as_str(), p["revision"].as_u64()),
                &p["payload"],
            )
        })
        .collect();
    let mut heads: BTreeMap<_, ProductEnvelope> = BTreeMap::new();
    let mut versions = 0;
    let mut comparisons = 0;
    for row in &grid_rows {
        for raw in row["products"].as_array().into_iter().flatten() {
            let grid: ProductEnvelope = serde_json::from_value(raw.clone())?;
            grid.validate()?;
            assert_eq!(grid.product_kind, ProductKind::GroundMotionGrid);
            assert_eq!(grid.payload["warning_capability"], false);
            let inputs = grid.payload["inputs"].as_array().ok_or("original inputs")?;
            for parent in inputs {
                let body = originals
                    .get(&(
                        parent["motion"]["observation_id"].as_str(),
                        parent["revision"].as_u64(),
                    ))
                    .ok_or("projected motion must appear in the station journal")?;
                assert_eq!(parent["motion"]["station_id"], body["station_id"]);
                assert_eq!(
                    parent["payload_sha256"],
                    format!("{:x}", Sha256::digest(serde_json::to_vec(body)?)),
                );
            }
            if grid.lifecycle == Lifecycle::Active {
                let per_measure = 9 * u64::try_from(inputs.len())?;
                assert!(2 * per_measure <= limit);
                comparisons += per_measure;
                versions += 1;
                heads.insert(grid.product_id.clone(), grid);
            } else {
                let prior = heads
                    .remove(&grid.product_id)
                    .ok_or("published grid head")?;
                assert_eq!(prior.revision.next(), Some(grid.revision));
                assert_eq!(prior.payload, grid.payload);
            }
        }
    }
    assert!(versions >= 2);
    assert_eq!(report["processing"]["cell_comparisons"], comparisons);
    assert!(heads.is_empty());
    if limit == 18 {
        assert_eq!(
            grid_rows.last().ok_or("projection finalization")?["products"]
                .as_array()
                .map(Vec::len),
            Some(2)
        );
    }
    Ok(())
}

struct CheckedSegment {
    seal: Value,
    rows: Vec<Value>,
    bytes: usize,
    sha256: String,
}

fn check_segment(path: &Path) -> Result<CheckedSegment, Box<dyn Error>> {
    let bytes = fs::read(path)?;
    let unterminated = bytes.strip_suffix(b"\n").ok_or("seal needs a newline")?;
    let seal_start = unterminated
        .iter()
        .rposition(|byte| *byte == b'\n')
        .ok_or("no events before seal")?
        + 1;
    let (body, seal_bytes) = bytes.split_at(seal_start);
    let seal: Value = serde_json::from_slice(seal_bytes)?;
    assert_eq!(seal["record_type"], "segment_seal");
    assert_eq!(
        seal["schema_version"],
        "eew.development-regional.journal-segment/1"
    );
    assert_eq!(seal["event_bytes"], body.len());
    assert_eq!(
        seal["event_bytes_sha256"],
        format!("{:x}", Sha256::digest(body))
    );
    let rows = std::str::from_utf8(body)?
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(seal["event_count"], rows.len());
    Ok(CheckedSegment {
        seal,
        rows,
        sha256: format!("{:x}", Sha256::digest(&bytes)),
        bytes: bytes.len(),
    })
}

fn journal_rows(
    legacy: &Path,
    result: &Value,
    segment_bytes: Option<usize>,
) -> Result<Vec<Value>, Box<dyn Error>> {
    let Some(segment_bytes) = segment_bytes else {
        assert!(result.get("segments").is_none());
        return Ok(fs::read_to_string(legacy)?
            .lines()
            .map(serde_json::from_str::<Value>)
            .collect::<Result<Vec<_>, _>>()?);
    };
    assert!(!legacy.exists());
    let directory = legacy.with_extension("journal");
    let state = &result["segments"];
    let receipts = state["completed_segments"]
        .as_array()
        .ok_or("journal receipts")?;
    assert!(!receipts.is_empty());
    let mut rows = Vec::new();
    let mut sealed_bytes = 0;
    for (number, receipt) in receipts.iter().enumerate() {
        let path = receipt["file"].as_str().ok_or("journal segment path")?;
        let segment = check_segment(&directory.join(path))?;
        assert_eq!(segment.seal["ordinal"], number);
        assert_eq!(segment.seal["first_event_ordinal"], rows.len());
        assert_eq!(
            segment.seal["event_bytes_sha256"],
            receipt["event_bytes_sha256"]
        );
        assert_eq!(
            segment.sha256,
            receipt["file_sha256"].as_str().ok_or("segment hash")?
        );
        assert_eq!(receipt["file_bytes"], segment.bytes);
        assert!(segment.bytes <= segment_bytes);
        sealed_bytes += segment.bytes;
        rows.extend(segment.rows);
    }
    assert_eq!(state["confirmed_event_count"], rows.len());
    assert_eq!(state["terminal_confirmed"], true);
    assert_eq!(state["suffix_outcome_unknown"], false);
    let terminal_bytes = fs::read(directory.join("finalization.jsonl"))?;
    let terminal: Value = serde_json::from_slice(&terminal_bytes)?;
    assert_eq!(
        terminal["segmented_journal"]["confirmed_data_bytes"],
        sealed_bytes
    );
    assert_eq!(result["bytes_written"], sealed_bytes + terminal_bytes.len());
    assert!((sealed_bytes + terminal_bytes.len()) <= 64 * 1024 * 1024);
    rows.push(terminal);
    Ok(rows)
}

#[tokio::test]
async fn killed_daemon_leaves_an_inspectable_completed_journal_prefix() -> Result<(), Box<dyn Error>>
{
    let root = TempDir::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let descriptor = descriptor(root.path(), listener.local_addr()?.port(), 1)?;
    let mut config: Value = serde_json::from_slice(&fs::read(&descriptor)?)?;
    config["connections"]
        .as_array_mut()
        .ok_or("connections")?
        .truncate(1);
    config["connections"][0]["profiles"]
        .as_array_mut()
        .ok_or("profiles")?
        .truncate(1);
    config["stations"]
        .as_array_mut()
        .ok_or("stations")?
        .truncate(1);
    fs::write(&descriptor, serde_json::to_vec(&config)?)?;
    let packets = frames(&STATIONS[..1], 4)?;
    let (release, held) = tokio::sync::oneshot::channel::<()>();
    let peer = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        negotiate(&mut stream).await?;
        for packet in packets {
            stream.write_all(&packet).await?;
        }
        held.await?;
        Ok::<_, PeerError>(())
    });
    let mut daemon = InterruptedDaemon(
        std::process::Command::new(env!("CARGO_BIN_EXE_eewd"))
            .arg("--development-regional")
            .arg(descriptor)
            .arg("--regional-journal-segment-bytes")
            .arg("8192")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()?,
    );
    let run = root.path().join("runs/a");
    let directory = run.join("regional.journal");
    let seal = directory.join("segment-00000000.jsonl");
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !seal.exists() {
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        }
    })
    .await?;
    assert!(daemon.0.try_wait()?.is_none());
    daemon.0.kill()?;
    daemon.0.wait()?;
    release
        .send(())
        .map_err(|()| "authored peer did not stay open")?;
    peer.await?.map_err(|error| error.to_string())?;
    let segment = check_segment(&seal)?;
    assert_eq!(segment.seal["first_event_ordinal"], 0);
    assert_eq!(segment.rows[0]["record_type"], "header");
    assert_eq!(
        segment.rows[0]["segmented_journal"]["data_segment_bytes"],
        8192
    );
    assert!(
        segment
            .rows
            .iter()
            .all(|row| row["record_type"] != "finalization")
    );
    assert!(!directory.join("finalization.jsonl").exists());
    assert!(!run.join("result.json").exists());
    Ok(())
}

#[tokio::test]
async fn pooled_daemon_admits_only_the_exact_blank_location_and_format()
-> Result<(), Box<dyn Error>> {
    for (mini2, format, suffix) in [(true, "mini_seed2", "2D"), (false, "mini_seed3", "3D")] {
        let root = TempDir::new()?;
        let peer = TcpListener::bind("127.0.0.1:0").await?;
        let port = peer.local_addr()?.port();
        let path = descriptor(root.path(), port, 1)?;
        let mut config: Value = serde_json::from_slice(&fs::read(&path)?)?;
        config["format"] = json!(format);
        config["connections"]
            .as_array_mut()
            .ok_or("connections")?
            .truncate(1);
        config["stations"]
            .as_array_mut()
            .ok_or("stations")?
            .truncate(1);
        let profiles = config["connections"][0]["profiles"]
            .as_array_mut()
            .ok_or("profiles")?;
        profiles.truncate(1);
        let profile = &mut profiles[0];
        let profile_path = profile["path"].as_str().ok_or("profile path")?;
        let original = fs::read_to_string(profile_path)?
            .replace(r#"["00_HHZ.D", "00_HHN.D", "00_HHE.D"]"#, r#"["_HHZ.D"]"#)
            .replace("max_records = 18", "max_records = 3");
        fs::write(profile_path, &original)?;
        let profile_hash = format!("{:x}", Sha256::digest(original.as_bytes()));
        profile["sha256"] = json!(profile_hash);

        // Both locations have valid metadata so a named packet reaches the
        // selector check rather than failing due to missing metadata.
        let xml = &mut config["metadata"][0];
        let xml_path = xml["path"].as_str().ok_or("StationXML path")?;
        let mut xml_bytes = fs::read_to_string(xml_path)?;
        let channel_start = xml_bytes.find(r#"<Channel code="HHZ""#).ok_or("channel")?;
        let channel_end = xml_bytes.find("</Channel>").ok_or("channel end")? + "</Channel>".len();
        let blank_epoch = xml_bytes[channel_start..channel_end]
            .replace(r#"locationCode="00""#, r#"locationCode="""#);
        xml_bytes.insert_str(channel_end, &blank_epoch);
        fs::write(xml_path, &xml_bytes)?;
        let metadata_hash = format!("{:x}", Sha256::digest(xml_bytes.as_bytes()));
        xml["sha256"] = json!(metadata_hash);
        fs::write(&path, serde_json::to_vec(&config)?)?;

        let context = ConfigValidationContext::new(None, root.path().join("unused-platform"));
        assert!(ValidatedConfig::from_toml_bytes(original.as_bytes(), &context).is_err());
        for invalid in ["?_HHZ.D", "--_HHZ.D", "0_HHZ.D", "_HH?.D", "_H_H_Z.3D"] {
            let invalid = original.replace("_HHZ.D", invalid);
            assert!(
                ValidatedConfig::from_regional_station_profile(invalid.as_bytes(), &context)
                    .is_err()
            );
        }
        let packets = [
            location_packet("", mini2, 1)?,
            location_packet("00", mini2, 2)?,
            location_packet("", !mini2, 3)?,
        ];
        let peer_task = tokio::spawn({
            let packets = packets.clone();
            async move {
                let (mut stream, _) = peer.accept().await?;
                let commands = negotiate(&mut stream).await?;
                for packet in packets {
                    stream.write_all(&packet).await?;
                }
                Ok::<_, PeerError>(commands)
            }
        });
        let (_stop, shutdown) = watch::channel(false);
        let result = eewd::development_regional::run(
            &path,
            &context,
            producer()?,
            Arc::new(SystemClock::new()),
            shutdown,
        )
        .await?;
        let commands = tokio::time::timeout(std::time::Duration::from_secs(5), peer_task)
            .await??
            .map_err(|error| error.to_string())?;
        let selector = format!("_H_H_Z.{suffix}");
        assert_eq!(
            commands
                .iter()
                .filter(|command| command.starts_with("SELECT "))
                .collect::<Vec<_>>(),
            [&format!("SELECT {selector}")]
        );
        assert_eq!(result["status"], "stopped", "{result:#}");
        assert_eq!(result["stations"][0]["counters"]["processed_records"], 1);
        assert_eq!(
            result["stations"][0]["counters"]["refused_normalizations"],
            2
        );
        let run = root.path().join("runs/a");
        let start: Value = serde_json::from_slice(&fs::read(run.join("start.json"))?)?;
        assert_eq!(start["original_profile_sha256"], json!([profile_hash]));
        assert_eq!(
            fs::read(run.join("station-profile-0.toml"))?,
            original.as_bytes()
        );
        assert_eq!(fs::read(run.join("metadata-0.xml"))?, xml_bytes.as_bytes());
        let storage = FilesystemCaptureStorage::open_existing(run.join("raw"))?;
        let verified = verify_capture_directory(&storage)?;
        assert_eq!(verified.len(), packets.len());
        let endpoint = format!("seedlink4+plaintext://127.0.0.1:{port}");
        let transport_source = format!("SEEDLINK:XF_REG01:{selector}");
        for capture in &verified {
            let raw = capture.record();
            let identity = raw.metadata().identity();
            let index = usize::try_from(identity.sequence().get())? - 1;
            assert_eq!(raw.payload(), packets[index]);
            assert_eq!(identity.source().original(), transport_source);
            assert_eq!(identity.provider().as_str(), "authored-a");
            assert_eq!(identity.endpoint().as_str(), endpoint);
        }
        let journal = fs::read_to_string(run.join("regional.jsonl"))?
            .lines()
            .map(serde_json::from_str::<Value>)
            .collect::<Result<Vec<_>, _>>()?;
        let delivery = journal
            .iter()
            .find(|line| line["record_type"] == "station_delivery")
            .ok_or("admitted blank location")?;
        let normalization = &delivery["normalization"];
        assert_eq!(normalization["canonical_source"], "FDSN:XF_REG01__H_H_Z");
        assert_eq!(normalization["transport_source_original"], transport_source);
        assert_eq!(normalization["metadata_snapshot_sha256"], metadata_hash);
        assert_eq!(normalization["input_units"], "M/S");
        for refused in journal
            .iter()
            .filter(|line| line["record_type"] == "normalization_refused")
        {
            assert_eq!(
                refused["reason"],
                "recorded ingress requires a subscribed exact channel/location data selector"
            );
        }
    }
    Ok(())
}

fn location_packet(location: &str, mini2: bool, sequence: u64) -> Result<Vec<u8>, Box<dyn Error>> {
    let record = if mini2 {
        MseedRecord::new().with_record_length(512)
    } else {
        MseedRecord::new_v3()
    };
    let payload = encode(
        &record
            .with_nslc("XF", STATIONS[0], location, "HHZ")
            .with_start_time(NanoTime {
                year: 2017,
                day: 10,
                hour: 0,
                minute: 0,
                second: u8::try_from(sequence)?,
                nanosecond: 0,
            })
            .with_sample_rate(100.0)
            .with_encoding(EncodingFormat::Int32)
            .with_samples(Samples::Int(vec![0; 100])),
    )?;
    let mut bytes = if mini2 {
        b"SE2D".to_vec()
    } else {
        b"SE3D".to_vec()
    };
    bytes.extend_from_slice(&u32::try_from(payload.len())?.to_le_bytes());
    bytes.extend_from_slice(&sequence.to_le_bytes());
    bytes.extend_from_slice(b"\x08XF_REG01");
    bytes.extend_from_slice(&payload);
    Ok(bytes)
}

#[tokio::test]
async fn changed_or_disabled_original_profiles_are_refused_before_reservation_and_contact()
-> Result<(), Box<dyn Error>> {
    for disabled in [false, true] {
        let root = TempDir::new()?;
        let a = TcpListener::bind("127.0.0.1:0").await?;
        let b = TcpListener::bind("127.0.0.1:0").await?;
        let path = descriptor(root.path(), a.local_addr()?.port(), b.local_addr()?.port())?;
        let mut config: Value = serde_json::from_slice(&fs::read(&path)?)?;
        let first = &mut config["connections"][0]["profiles"][0];
        if disabled {
            let profile_path = first["path"].as_str().ok_or("profile path")?;
            let bytes =
                fs::read_to_string(profile_path)?.replacen("enabled = true", "enabled = false", 1);
            fs::write(profile_path, &bytes)?;
            first["sha256"] = json!(format!("{:x}", Sha256::digest(bytes.as_bytes())));
        } else {
            first["sha256"] = json!("0".repeat(64));
        }
        fs::write(&path, serde_json::to_vec(&config)?)?;
        let context = ConfigValidationContext::new(None, root.path().join("unused-platform"));
        let (_stop, shutdown) = watch::channel(false);
        assert!(
            eewd::development_regional::run(
                &path,
                &context,
                producer()?,
                Arc::new(SystemClock::new()),
                shutdown
            )
            .await
            .is_err()
        );
        assert!(!root.path().join("runs/a").exists());
        assert!(!root.path().join("runs/b").exists());
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), a.accept())
                .await
                .is_err()
        );
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), b.accept())
                .await
                .is_err()
        );
    }
    Ok(())
}

#[tokio::test]
async fn insufficient_raw_epoch_capacity_is_refused_before_reservation_and_contact()
-> Result<(), Box<dyn Error>> {
    let root = TempDir::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let path = descriptor(root.path(), port, port)?;
    let mut config: Value = serde_json::from_slice(&fs::read(&path)?)?;
    config["verified_raw_capture_epochs"] = json!({"records_per_epoch":2,"maximum_epochs":2});
    fs::write(&path, serde_json::to_vec(&config)?)?;
    let context = ConfigValidationContext::new(None, root.path().join("unused-platform"));
    let (_stop, shutdown) = watch::channel(false);
    let error = eewd::development_regional::run(
        &path,
        &context,
        producer()?,
        Arc::new(SystemClock::new()),
        shutdown,
    )
    .await
    .expect_err("raw epoch layout must cover the registered record limit");
    assert!(
        error
            .to_string()
            .contains("does not cover the original capture record bound")
    );
    assert!(!root.path().join("runs/a").exists());
    assert!(!root.path().join("runs/b").exists());
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(20), listener.accept())
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn declared_vertical_only_station_journals_vertical_motion_and_counts_horizontals()
-> Result<(), Box<dyn Error>> {
    let root = TempDir::new()?;
    let listener = Arc::new(TcpListener::bind("127.0.0.1:0").await?);
    let port = listener.local_addr()?.port();
    let path = descriptor(root.path(), port, port)?;
    let mut config: Value = serde_json::from_slice(&fs::read(&path)?)?;
    config["connections"].as_array_mut().unwrap().truncate(1);
    config["connections"][0]["profiles"]
        .as_array_mut()
        .unwrap()
        .truncate(1);
    config["stations"].as_array_mut().unwrap().truncate(1);
    let source = "FDSN:XF_REG01_00_H_H_Z";
    config["verified_vertical_motion"] = json!({"stations":[{"source":source,
        "response":"compensated_anchor_v5","release":"complete_channel_or_deadline",
        "maximum_wait_nanos":500_000_000u64}]});
    let context = ConfigValidationContext::new(None, root.path().join("unused-platform"));
    let (stop, shutdown) = watch::channel(false);
    let working = || eewd::development_regional::RegionalRunOptions {
        working_retirement: true,
        station_motion: true,
        checkpoint: true,
        ..Default::default()
    };

    // One station is either a declared triplet or declared vertical-only.
    let mut both = config.clone();
    let triplet = CHANNELS.map(|channel| format!("FDSN:XF_REG01_00_H_H_{}", &channel[2..]));
    both["verified_station_assembly"] = json!({"maximum_wait_nanos":500_000_000u64,
        "release":"complete_triplet_or_deadline", "triplets":[triplet]});
    fs::write(&path, serde_json::to_vec(&both)?)?;
    let refusal = eewd::development_regional::run_with_options(
        &path,
        &context,
        producer()?,
        Arc::new(SystemClock::new()),
        shutdown.clone(),
        working(),
    )
    .await
    .unwrap_err();
    assert!(
        refusal.to_string().contains("declared vertical-only"),
        "{refusal}"
    );
    assert!(!root.path().join("runs/a").exists());

    fs::write(&path, serde_json::to_vec(&config)?)?;
    let journal = root.path().join("runs/a/regional.jsonl");
    let observed = journal.clone();
    let packets = frames(&STATIONS[..1], 2)?;
    let delivered = packets.len();
    let peer = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        negotiate(&mut stream).await?;
        for packet in &packets {
            stream.write_all(packet).await?;
        }
        StationDeliveryProgress::default()
            .wait(&observed, delivered)
            .await?;
        stop.send_replace(true);
        Ok::<_, PeerError>(())
    });
    let result = eewd::development_regional::run_with_options(
        &path,
        &context,
        producer()?,
        Arc::new(SystemClock::new()),
        shutdown,
        eewd::development_regional::RegionalRunOptions::default(),
    )
    .await?;
    peer.await?.map_err(|e| e.to_string())?;
    assert_eq!(result["status"], "stopped");
    assert_eq!(
        result["verified_vertical_motion"],
        config["verified_vertical_motion"]
    );
    let lane = &result["stations"][0]["vertical_motion"];
    assert_eq!(lane["canonical_source"], source);
    assert_eq!(lane["component_basis"], "vertical_only");
    assert_eq!(lane["warning_capability"], false);
    assert!(lane["failure"].is_null(), "{lane}");
    let per_channel = u64::try_from(delivered / CHANNELS.len())?;
    assert_eq!(lane["counters"]["records_admitted"], per_channel);
    assert_eq!(
        lane["counters"]["records_other_source"],
        per_channel * u64::try_from(CHANNELS.len() - 1)?
    );

    let rows: Vec<Value> = fs::read_to_string(journal)?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    let updates = rows
        .iter()
        .filter(|row| row["record_type"] == "vertical_motion_update")
        .collect::<Vec<_>>();
    assert!(!updates.is_empty(), "no vertical motion rows");
    let mut windows = 0;
    for row in &updates {
        assert_eq!(row["canonical_source"], source);
        assert_eq!(row["component_basis"], "vertical_only");
        assert_eq!(row["warning_capability"], false);
        for window in row["windows"].as_array().ok_or("windows")? {
            windows += 1;
            assert_eq!(window["motion"]["component_basis"], "vertical_only");
            assert!(
                window["reference_capture_record_id"]
                    .as_str()
                    .is_some_and(|id| !id.is_empty())
            );
        }
    }
    assert_eq!(lane["counters"]["windows"], windows);
    Ok(())
}

#[tokio::test]
async fn rolling_successors_pin_each_finished_run_and_keep_a_bounded_ring()
-> Result<(), Box<dyn Error>> {
    let root = TempDir::new()?;
    let listener = Arc::new(TcpListener::bind("127.0.0.1:0").await?);
    let port = listener.local_addr()?.port();
    let path = descriptor(root.path(), port, port)?;
    let mut config: Value = serde_json::from_slice(&fs::read(&path)?)?;
    config["connections"].as_array_mut().unwrap().truncate(1);
    config["connections"][0]["profiles"]
        .as_array_mut()
        .unwrap()
        .truncate(1);
    config["stations"].as_array_mut().unwrap().truncate(1);
    // Each run stops at its own record bound after one second of one station.
    let packets = frames(&STATIONS[..1], 1)?;
    let pin = &mut config["connections"][0]["profiles"][0];
    let profile_path = std::path::PathBuf::from(pin["path"].as_str().ok_or("profile path")?);
    let text = fs::read_to_string(&profile_path)?.replace(
        "max_records = 18",
        &format!("max_records = {}", packets.len()),
    );
    fs::write(&profile_path, &text)?;
    pin["sha256"] = json!(format!("{:x}", Sha256::digest(text.as_bytes())));
    fs::write(&path, serde_json::to_vec(&config)?)?;
    let context = ConfigValidationContext::new(None, root.path().join("unused-platform"));
    let rolling_root = root.path().join("rolling");
    let rolling = |terms: &str| eewd::development_regional::RollingConfig {
        root: rolling_root.clone(),
        public_source_terms: vec![terms.to_owned()],
        retained_runs: 2,
        failure_backoff_millis: 10,
        maximum_runs: Some(3),
        follow_saved_site: false,
        minimum_site_rotation_millis: 60_000,
    };
    let options = eewd::development_regional::RollingRunOptions {
        working_retirement: true,
        ..Default::default()
    };

    // A profile whose recorded terms are not declared public never rolls.
    let (_hold, shutdown) = watch::channel(false);
    let refusal = eewd::development_regional::run_rolling(
        &path,
        &context,
        producer()?,
        Arc::new(SystemClock::new()),
        shutdown,
        options,
        &rolling("another-provider-public-terms"),
    )
    .await
    .unwrap_err();
    assert!(
        refusal
            .to_string()
            .contains("operator-declared public source terms"),
        "{refusal}"
    );
    assert!(!rolling_root.exists());

    let peer = tokio::spawn(async move {
        for _ in 0..3 {
            let (mut stream, _) = listener.accept().await?;
            negotiate(&mut stream).await?;
            for packet in &packets {
                stream.write_all(packet).await?;
            }
            // Hold the session until the run closes it at its bound.
            let mut buffer = [0_u8; 256];
            while tokio::io::AsyncReadExt::read(&mut stream, &mut buffer).await? > 0 {}
        }
        Ok::<_, PeerError>(())
    });
    let (_hold, shutdown) = watch::channel(false);
    let summary = eewd::development_regional::run_rolling(
        &path,
        &context,
        producer()?,
        Arc::new(SystemClock::new()),
        shutdown,
        options,
        &rolling("example-only-not-provider-permission"),
    )
    .await?;
    peer.await?.map_err(|e| e.to_string())?;
    assert_eq!(summary["runs"], 3);
    assert_eq!(summary["reason"], "maximum_runs");
    assert_eq!(summary["warning_capability"], false);

    let rows: Vec<Value> = fs::read_to_string(rolling_root.join("rolling-ledger.jsonl"))?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    let events = rows
        .iter()
        .map(|row| row["event"].as_str().unwrap_or_default())
        .collect::<Vec<_>>();
    assert_eq!(
        events,
        [
            "supervisor_started",
            "run_started",
            "run_finished",
            "run_started",
            "run_finished",
            "run_started",
            "run_finished",
            "run_pruned",
            "supervisor_stopped",
        ]
    );
    let finished = rows
        .iter()
        .filter(|row| row["event"] == "run_finished")
        .collect::<Vec<_>>();
    let started = rows
        .iter()
        .filter(|row| row["event"] == "run_started")
        .collect::<Vec<_>>();
    assert!(started[0]["predecessor"].is_null());
    for (earlier, next) in finished.iter().zip(&started[1..]) {
        assert_eq!(earlier["status"], "stopped");
        // Each successor pins exactly the finished run before it.
        assert_eq!(next["predecessor"]["result"], earlier["result"]);
        assert_eq!(next["predecessor"]["sha256"], earlier["result_sha256"]);
    }
    let second = fs::read_to_string(finished[1]["result"].as_str().ok_or("result")?)?;
    assert!(second.contains("cold_finalized_predecessor"), "{second}");

    // The ring keeps two finished runs; the oldest is deleted and recorded.
    let pruned = rows
        .iter()
        .find(|row| row["event"] == "run_pruned")
        .ok_or("prune")?;
    assert_eq!(pruned["pruned_sequence"], 0);
    assert_eq!(pruned["result_sha256"], finished[0]["result_sha256"]);
    assert!(pruned["bytes"].as_u64().is_some_and(|bytes| bytes > 0));
    assert!(!rolling_root.join("runs/000000").exists());
    for kept in &finished[1..] {
        assert!(std::path::Path::new(kept["result"].as_str().ok_or("result")?).exists());
    }
    Ok(())
}

/// The default live setup (ADR-0115) is accepted end to end: `write` turns
/// admitted StationXML into profiles, a descriptor with grid and policy, and a
/// rolling configuration that a serving daemon runs with the saved site.
#[tokio::test]
async fn the_default_live_setup_runs_in_a_served_rolling_daemon() -> Result<(), Box<dyn Error>> {
    struct Daemon(std::process::Child);
    impl Drop for Daemon {
        fn drop(&mut self) {
            let _killed = self.0.kill();
            let _waited = self.0.wait();
        }
    }
    let root = TempDir::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let region = eewd::live_region::Region {
        id: "authored-live",
        network: "XF",
        stations: &["REG01", "REG02", "MISSING"],
        extent: [-118.1, 33.95, -117.9, 34.1],
        location: "00",
        channels: "HH",
        seedlink_host: "127.0.0.1",
        seedlink_port: port,
        security: "plaintext",
        metadata_host: "metadata.invalid",
        admission: eew_ingest::StationXmlAdmissionProfile::LegacyV2,
        source_terms_id: "example-only-not-provider-permission",
        rights_reference: "authored test metadata; no external retrieval",
    };
    let xml = metadata("2000", "Authored live region");
    let live = root.path().join("live");
    let prepared = eewd::live_region::write(
        &region,
        &live,
        xml.as_bytes(),
        1_800_000_000_000_000_000,
        "authored-live-session",
        "https://metadata.invalid/authored.xml",
    )?;
    // A station without all three components is left out, not refused.
    assert_eq!(prepared.stations, ["REG01", "REG02"]);
    assert_eq!(prepared.skipped, ["MISSING"]);
    let descriptor: Value = serde_json::from_slice(&fs::read(&prepared.descriptor)?)?;
    assert_eq!(descriptor["verified_station_diagnostics"], false);
    assert_eq!(
        descriptor["verified_journal_encoding"],
        "gzip_compact_epoch"
    );
    assert_eq!(
        descriptor["verified_station_assembly"]["triplets"][0]["sources"][2],
        "FDSN:XF_REG01_00_H_H_Z"
    );
    // Quiet records arrive up to about 7 s apart per component, and their
    // last component was processed up to 13.3 s after the first.
    assert_eq!(
        descriptor["verified_station_assembly"]["release"],
        "precision_aligned_triplet_or_deadline"
    );
    assert_eq!(
        descriptor["verified_station_assembly"]["triplets"][0]["maximum_wait_nanos"],
        15_000_000_000_u64
    );
    let profile = fs::read_to_string(
        descriptor["connections"][0]["profiles"][0]["path"]
            .as_str()
            .ok_or("profile path")?,
    )?;
    assert!(profile.contains(r#"selectors = ["00_HHE.D", "00_HHN.D", "00_HHZ.D"]"#));
    let mut rolling: Value = serde_json::from_slice(&fs::read(&prepared.rolling)?)?;
    assert_eq!(rolling["follow_saved_site"], true);
    rolling["maximum_runs"] = json!(1);
    fs::write(&prepared.rolling, serde_json::to_vec(&rolling)?)?;

    let time = "2017-01-01T00:00:00Z";
    let registry = root.path().join("sites.json");
    fs::write(
        &registry,
        serde_json::to_vec(
            &json!({"schema_version": eew_backend::site::SITE_REGISTRY_SCHEMA,
            "next_site_number": 2, "sites": [{
                "schema_version": eew_protocol::MONITORED_SITE_STATE_SCHEMA,
                "site_id": "site.local.00000000000000000001", "revision": 1,
                "label": "Saved test place", "latitude_degrees": 34.0, "longitude_degrees": -118.0,
                "horizontal_uncertainty_metres": 0.0, "location_source": "manual",
                "acquired_utc": time, "persistence": "local_file",
                "privacy": "private_local_exact", "active": true, "created_utc": time,
                "updated_utc": time}]}),
        )?,
    )?;
    #[cfg(windows)]
    let endpoint = format!(r"\\.\pipe\eewd-live-default-{}", std::process::id());
    #[cfg(not(windows))]
    let endpoint = root
        .path()
        .join("ipc")
        .join("l.sock")
        .to_string_lossy()
        .into_owned();
    let peer = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        negotiate(&mut stream).await?;
        let mut buffer = [0_u8; 256];
        while stream.read(&mut buffer).await? > 0 {}
        Ok::<_, PeerError>(())
    });
    let daemon = Daemon(
        std::process::Command::new(env!("CARGO_BIN_EXE_eewd"))
            .arg("--serve")
            .arg("--development-regional")
            .arg(&prepared.descriptor)
            .arg("--regional-rolling")
            .arg(&prepared.rolling)
            .args([
                "--regional-station-monitor",
                "--regional-working-state",
                "--regional-station-motion",
                "--regional-checkpoint",
                "--regional-journal-segment-bytes",
                &eewd::live_region::JOURNAL_SEGMENT_BYTES.to_string(),
            ])
            .args(["--endpoint", &endpoint])
            .arg("--site-registry")
            .arg(&registry)
            .stdout(fs::File::create(root.path().join("daemon.log"))?)
            .stderr(fs::File::create(root.path().join("daemon.err"))?)
            .spawn()?,
    );
    let connected = station_view::connect_local_monitor(&endpoint).await;
    let (_stream, initial, _) = connected.map_err(|error| {
        let log = fs::read_to_string(root.path().join("daemon.err")).unwrap_or_default();
        let ledger = fs::read_to_string(live.join("rolling").join("rolling-ledger.jsonl"))
            .unwrap_or_default();
        format!("{error}; daemon stderr: {log}; ledger: {ledger}")
    })?;
    assert!(
        initial
            .capabilities
            .product_schema_versions
            .iter()
            .any(|schema| schema == eew_backend::site::policy::current::SCHEMA)
    );
    let ledger = fs::read_to_string(live.join("rolling").join("rolling-ledger.jsonl"))?;
    assert!(ledger.contains(r#""site":"saved""#), "{ledger}");
    drop(daemon);
    peer.abort();
    Ok(())
}

/// ADR-0117 end to end: a serving, rolling daemon pins the registry's saved
/// site into its run's site policy, and the run admits that policy, so the
/// console is offered the site-decision view.
#[tokio::test]
async fn a_rolling_served_daemon_pins_the_saved_registry_site_into_its_run()
-> Result<(), Box<dyn Error>> {
    use eew_backend::{DEFAULT_MAX_FRAME_BYTES, read_frame, write_frame};
    use eew_core::Clock;
    use eew_protocol::{
        Command, CommandArguments, CommandStatus, CommandType, LogicalMessage, ProtocolTimestamp,
        Revision,
    };
    use std::time::Duration;

    struct Daemon(std::process::Child);
    impl Drop for Daemon {
        fn drop(&mut self) {
            let _killed = self.0.kill();
            let _waited = self.0.wait();
        }
    }
    let write_selection =
        |root: &Path, name: &str, document: &Value| -> Result<Value, Box<dyn Error>> {
            let path = root.join(format!("{name}.json"));
            let bytes = serde_json::to_vec(document)?;
            fs::write(&path, &bytes)?;
            Ok(
                json!({"path": path, "sha256": format!("{:x}", Sha256::digest(&bytes)),
            "authority": format!("authored.regional.{name}")}),
            )
        };

    let root = TempDir::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let path = pooled_descriptor(
        root.path(),
        port,
        port,
        &["REG01", "REG02"],
        &metadata("2000", "Authored rolling saved site"),
    )?;
    let mut config: Value = serde_json::from_slice(&fs::read(&path)?)?;
    config["stations"]
        .as_array_mut()
        .ok_or("stations")?
        .truncate(1);
    config["connections"]
        .as_array_mut()
        .ok_or("connections")?
        .truncate(1);
    config["station_queue_capacity"] = json!(32);
    config["verified_station_assembly"] = json!({"maximum_wait_nanos": 2_000_000_000_u64,
        "release": "complete_triplet_or_deadline",
        "triplets": [["FDSN:XF_REG01_00_H_H_Z", "FDSN:XF_REG01_00_H_H_N", "FDSN:XF_REG01_00_H_H_E"]]});
    let mut grid = write_selection(
        root.path(),
        "grid",
        &json!({"grid": {"grid_id": "host.test", "crs": "EPSG:4326", "rows": 3, "columns": 3,
                "min_latitude_deg": 33.95, "max_latitude_deg": 34.05,
                "min_longitude_deg": -118.05, "max_longitude_deg": -117.95},
            "radius_km": 25.0, "decay_exponent": 1.0, "extrapolation_radius_km": 12.0,
            "maximum_data_age_nanos": 60_000_000_000_u64}),
    )?;
    grid["maximum_cell_comparisons"] = json!(100_000);
    config["verified_direct_motion"] = grid;
    // The base policy has a placeholder. An ordinary saved location lacks
    // an explicit policy choice and uses the installed observed profile.
    use eew_backend::site::policy::current::{
        INSTALLED_OBSERVED_PROFILE, SCHEMA, WATCH_REGISTRY_LINEAGE,
    };
    host_policy::policy_selection(root.path())?;
    let mut base_policy: Value =
        serde_json::from_slice(&fs::read(root.path().join("policy.json"))?)?;
    base_policy["policy"]["profiles"][0]["policy_id"] = json!(INSTALLED_OBSERVED_PROFILE);
    base_policy["site"]["local_decision_profile_id"] = json!(INSTALLED_OBSERVED_PROFILE);
    config["verified_observed_policy"] = write_selection(root.path(), "policy", &base_policy)?;
    fs::write(&path, serde_json::to_vec(&config)?)?;

    replace_profile_limits(
        &path,
        "max_duration_millis = 5000",
        "max_duration_millis = 30000",
    )?;
    replace_profile_limits(&path, "frame_timeout_ms = 5000", "frame_timeout_ms = 20000")?;

    let time = "2017-01-01T00:00:00Z";
    let saved = json!({"schema_version": eew_protocol::MONITORED_SITE_STATE_SCHEMA,
        "site_id": "site.local.00000000000000000001", "revision": 1, "label": "Saved test place",
        "latitude_degrees": 34.0, "longitude_degrees": -118.0, "horizontal_uncertainty_metres": 0.0,
        "location_source": "manual", "acquired_utc": time, "persistence": "local_file",
        "privacy": "private_local_exact", "active": true, "created_utc": time, "updated_utc": time});
    let registry = root.path().join("sites.json");
    fs::write(
        &registry,
        serde_json::to_vec(&json!({"schema_version": "eew.monitored-site-registry/2",
            "registry_identity": "a5".repeat(32),
            "next_site_number": 2, "sites": [saved]}))?,
    )?;
    let rolling_root = root.path().join("rolling");
    let rolling = root.path().join("rolling.json");
    fs::write(
        &rolling,
        serde_json::to_vec(&json!({"root": rolling_root,
            "public_source_terms": ["example-only-not-provider-permission"],
            "retained_runs": 2, "minimum_site_rotation_millis": 8_000,
            "follow_saved_site": true}))?,
    )?;
    #[cfg(windows)]
    let endpoint = format!(r"\\.\pipe\eewd-rolling-site-{}", std::process::id());
    #[cfg(not(windows))]
    let endpoint = root
        .path()
        .join("ipc")
        .join("s.sock")
        .to_string_lossy()
        .into_owned();

    // Each authored connection stays open until the daemon drains that run.
    let peer = tokio::spawn(async move {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().await?;
            negotiate(&mut stream).await?;
            let mut buffer = [0_u8; 256];
            while stream.read(&mut buffer).await? > 0 {}
        }
        Ok::<_, PeerError>(())
    });
    let stop = root.path().join("stop");
    let mut daemon = Daemon(
        std::process::Command::new(env!("CARGO_BIN_EXE_eewd"))
            .arg("--serve")
            .arg("--development-regional")
            .arg(&path)
            .arg("--regional-rolling")
            .arg(&rolling)
            .args([
                "--regional-station-monitor",
                "--regional-working-state",
                "--regional-station-motion",
            ])
            .args(["--endpoint", &endpoint])
            .arg("--site-registry")
            .arg(&registry)
            .arg("--installed-stop-file")
            .arg(&stop)
            .stdout(fs::File::create(root.path().join("daemon.log"))?)
            .stderr(fs::File::create(root.path().join("daemon.err"))?)
            .spawn()?,
    );
    let connected = station_view::connect_local_monitor(&endpoint).await;
    let (mut stream, initial, client_instance_id) = connected.map_err(|error| {
        let log = fs::read_to_string(root.path().join("daemon.err")).unwrap_or_default();
        format!(
            "{error}; daemon stderr: {}",
            log.chars()
                .rev()
                .take(1500)
                .collect::<String>()
                .chars()
                .rev()
                .collect::<String>()
        )
    })?;
    // The run admitted the pinned policy: the site-decision view is offered.
    assert!(
        initial
            .capabilities
            .product_schema_versions
            .iter()
            .any(|schema| schema == eew_backend::site::policy::current::SCHEMA),
        "{:?}",
        initial.capabilities.product_schema_versions
    );

    let rows: Vec<Value> = fs::read_to_string(rolling_root.join("rolling-ledger.jsonl"))?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    let started = rows
        .iter()
        .find(|row| row["event"] == "run_started")
        .ok_or("run started")?;
    assert_eq!(started["site_policy"]["site"], "saved");
    assert_eq!(
        started["site_policy"]["site_id"],
        "site.local.00000000000000000001"
    );
    assert_eq!(started["site_policy"]["revision"], 1);
    let pinned: Value = serde_json::from_slice(&fs::read(
        rolling_root
            .join("runs")
            .join("000000")
            .join("observed-policy.json"),
    )?)?;
    assert_eq!(pinned["site"], saved);
    let base: Value = serde_json::from_slice(&fs::read(root.path().join("policy.json"))?)?;
    assert_eq!(pinned["policy"], base["policy"]);
    let bound_default = |product: &eew_protocol::ProductEnvelope, revision: u64| {
        product.payload_schema_version == SCHEMA
            && product.payload["site_revision"] == revision
            && product.payload["profile_id"] == INSTALLED_OBSERVED_PROFILE
            && product.payload["status"]["reason"] != "registry_mismatch"
            && product
                .lineage
                .iter()
                .any(|item| item.id.as_str() == WATCH_REGISTRY_LINEAGE)
    };
    if !initial
        .products
        .iter()
        .any(|product| bound_default(product, 1))
    {
        tokio::time::timeout(Duration::from_secs(4), async {
            loop {
                match read_frame(&mut stream, DEFAULT_MAX_FRAME_BYTES).await? {
                    LogicalMessage::Delta(delta)
                        if delta
                            .changes
                            .iter()
                            .any(|change| bound_default(&change.product, 1)) =>
                    {
                        break;
                    }
                    LogicalMessage::Snapshot(snapshot)
                        if snapshot
                            .products
                            .iter()
                            .any(|product| bound_default(product, 1)) =>
                    {
                        break;
                    }
                    _ => {}
                }
            }
            Ok::<_, Box<dyn Error>>(())
        })
        .await??;
    }

    let generated_utc = ProtocolTimestamp::from_utc(SystemClock::new().now()?.utc.utc());
    let command = Command {
        schema_version: eew_protocol::COMMAND_SCHEMA.to_owned(),
        protocol_version: eew_protocol::PROTOCOL_VERSION.to_owned(),
        message_id: OpaqueId::new("message_id", "message.rolling-site-edit")?,
        command_id: OpaqueId::new("command_id", "command.rolling-site-edit")?,
        generated_utc,
        client_instance_id,
        expected_service_instance_id: initial.service_instance_id.clone(),
        expected_stream_epoch: initial.stream_epoch.clone(),
        command_type: CommandType::ReplaceMonitoredSite,
        arguments: CommandArguments {
            replace_monitored_site: Some(eew_protocol::ReplaceMonitoredSite {
                site_id: OpaqueId::new("site_id", "site.local.00000000000000000001")?,
                expected_revision: Revision::FIRST,
                replacement: eew_protocol::MonitoredSiteDraft {
                    label: "Revised test place".to_owned(),
                    latitude_degrees: 34.01,
                    longitude_degrees: -118.01,
                    elevation_metres: None,
                    horizontal_uncertainty_metres: 0.0,
                    location_source: eew_protocol::LocationSource::Manual,
                    location_provider: None,
                    acquired_utc: generated_utc,
                    persistence: eew_protocol::SitePersistencePolicy::LocalFile,
                    privacy: eew_protocol::SitePrivacyPolicy::PrivateLocalExact,
                    active: true,
                    local_decision_profile_id: None,
                },
            }),
            ..CommandArguments::default()
        },
    };
    let command_id = command.command_id.clone();
    write_frame(
        &mut stream,
        &LogicalMessage::Command(Box::new(command)),
        DEFAULT_MAX_FRAME_BYTES,
    )
    .await?;
    tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            if let LogicalMessage::CommandResult(result) =
                read_frame(&mut stream, DEFAULT_MAX_FRAME_BYTES).await?
                && result.command_id == command_id
                && result.status != CommandStatus::Accepted
            {
                assert_eq!(result.status, CommandStatus::Completed, "{result:?}");
                return Ok::<_, Box<dyn Error>>(());
            }
        }
    })
    .await??;
    let registry_now: Value = serde_json::from_slice(&fs::read(&registry)?)?;
    assert_eq!(registry_now["sites"][0]["revision"], 2);
    let ledger = rolling_root.join("rolling-ledger.jsonl");
    assert!(!fs::read_to_string(&ledger)?.contains(r#""event":"site_rotation""#));

    let next = tokio::time::timeout(Duration::from_secs(24), async {
        loop {
            if let LogicalMessage::Snapshot(snapshot) =
                read_frame(&mut stream, DEFAULT_MAX_FRAME_BYTES).await?
                && snapshot.stream_epoch != initial.stream_epoch
            {
                return Ok::<_, Box<dyn Error>>(snapshot);
            }
        }
    })
    .await??;
    assert_eq!(next.service_instance_id, initial.service_instance_id);
    if !next
        .products
        .iter()
        .any(|product| bound_default(product, 2))
    {
        tokio::time::timeout(Duration::from_secs(4), async {
            loop {
                match read_frame(&mut stream, DEFAULT_MAX_FRAME_BYTES).await? {
                    LogicalMessage::Delta(delta)
                        if delta
                            .changes
                            .iter()
                            .any(|change| bound_default(&change.product, 2)) =>
                    {
                        break;
                    }
                    LogicalMessage::Snapshot(snapshot)
                        if snapshot
                            .products
                            .iter()
                            .any(|product| bound_default(product, 2)) =>
                    {
                        break;
                    }
                    _ => {}
                }
            }
            Ok::<_, Box<dyn Error>>(())
        })
        .await??;
    }
    let pinned_next: Value = serde_json::from_slice(&fs::read(
        rolling_root.join("runs/000001/observed-policy.json"),
    )?)?;
    assert_eq!(pinned_next["site"], registry_now["sites"][0]);

    fs::write(stop, [])?;
    let exit = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if let Some(exit) = daemon.0.try_wait()? {
                return Ok::<_, io::Error>(exit);
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await??;
    assert!(exit.success(), "daemon exit {exit}");
    peer.await?.map_err(|error| error.to_string())?;
    let rows: Vec<Value> = fs::read_to_string(&ledger)?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    assert!(rows.iter().any(|row| {
        row["event"] == "site_rotation" && row["sequence"] == 0 && row["revision"] == 2
    }));
    let first_result = rows
        .iter()
        .find(|row| row["event"] == "run_finished" && row["sequence"] == 0)
        .ok_or("first run result")?;
    let next_start = rows
        .iter()
        .find(|row| row["event"] == "run_started" && row["sequence"] == 1)
        .ok_or("successor start")?;
    assert_ne!(first_result["result_sha256"], Value::Null);
    assert_eq!(
        next_start["predecessor"]["sha256"],
        first_result["result_sha256"]
    );
    assert_eq!(rows.last().ok_or("shutdown record")?["reason"], "shutdown");
    Ok(())
}

#[tokio::test]
async fn a_served_console_follows_rolling_runs_to_a_fresh_epoch() -> Result<(), Box<dyn Error>> {
    use eew_backend::{DEFAULT_MAX_FRAME_BYTES, read_frame};
    use eew_protocol::LogicalMessage;

    struct Daemon(std::process::Child);
    impl Drop for Daemon {
        fn drop(&mut self) {
            let _killed = self.0.kill();
            let _waited = self.0.wait();
        }
    }

    let root = TempDir::new()?;
    let listener = Arc::new(TcpListener::bind("127.0.0.1:0").await?);
    let port = listener.local_addr()?.port();
    let path = descriptor(root.path(), port, port)?;
    let mut config: Value = serde_json::from_slice(&fs::read(&path)?)?;
    config["connections"].as_array_mut().unwrap().truncate(1);
    config["connections"][0]["profiles"]
        .as_array_mut()
        .unwrap()
        .truncate(1);
    config["stations"].as_array_mut().unwrap().truncate(1);
    // Each run stops at its own record bound after one second of one station.
    let packets = frames(&STATIONS[..1], 1)?;
    let pin = &mut config["connections"][0]["profiles"][0];
    let profile_path = std::path::PathBuf::from(pin["path"].as_str().ok_or("profile path")?);
    let text = fs::read_to_string(&profile_path)?.replace(
        "max_records = 18",
        &format!("max_records = {}", packets.len()),
    );
    fs::write(&profile_path, &text)?;
    pin["sha256"] = json!(format!("{:x}", Sha256::digest(text.as_bytes())));
    fs::write(&path, serde_json::to_vec(&config)?)?;
    let rolling_root = root.path().join("rolling");
    let rolling = root.path().join("rolling.json");
    fs::write(
        &rolling,
        serde_json::to_vec(&json!({"root": rolling_root,
            "public_source_terms": ["example-only-not-provider-permission"],
            "retained_runs": 2, "failure_backoff_millis": 10, "maximum_runs": 2}))?,
    )?;
    #[cfg(windows)]
    let endpoint = format!(r"\\.\pipe\eewd-rolling-serve-{}", std::process::id());
    #[cfg(not(windows))]
    let endpoint = root
        .path()
        .join("ipc")
        .join("r.sock")
        .to_string_lossy()
        .into_owned();

    // The first run's data waits until the console holds its first snapshot.
    let (go, released) = tokio::sync::oneshot::channel::<()>();
    let peer = tokio::spawn(async move {
        let mut released = Some(released);
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().await?;
            negotiate(&mut stream).await?;
            if let Some(released) = released.take() {
                released.await.map_err(|e| e.to_string())?;
            }
            for packet in &packets {
                stream.write_all(packet).await?;
            }
            let mut buffer = [0_u8; 256];
            while stream.read(&mut buffer).await? > 0 {}
        }
        Ok::<_, PeerError>(())
    });
    let _daemon = Daemon(
        std::process::Command::new(env!("CARGO_BIN_EXE_eewd"))
            .arg("--serve")
            .arg("--development-regional")
            .arg(&path)
            .arg("--regional-rolling")
            .arg(&rolling)
            .args(["--regional-station-monitor", "--regional-working-state"])
            .args(["--endpoint", &endpoint])
            .stdout(fs::File::create(root.path().join("daemon.log"))?)
            .stderr(std::process::Stdio::null())
            .spawn()?,
    );
    let (mut stream, first, _) = station_view::connect_local_monitor(&endpoint)
        .await
        .map_err(|error| {
            let log = fs::read_to_string(root.path().join("daemon.log")).unwrap_or_default();
            format!(
                "{error}; daemon log: {}",
                log.chars()
                    .rev()
                    .take(1500)
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect::<String>()
            )
        })?;
    go.send(()).map_err(|()| "peer stopped early")?;
    let next = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        loop {
            if let LogicalMessage::Snapshot(snapshot) =
                read_frame(&mut stream, DEFAULT_MAX_FRAME_BYTES).await?
                && snapshot.stream_epoch != first.stream_epoch
            {
                return Ok::<_, Box<dyn Error>>(snapshot);
            }
        }
    })
    .await??;
    // The same service, a new stream epoch for the successor run.
    assert_eq!(next.service_instance_id, first.service_instance_id);
    assert_ne!(next.stream_epoch, first.stream_epoch);
    peer.await?.map_err(|e| e.to_string())?;

    let rows: Vec<Value> = fs::read_to_string(rolling_root.join("rolling-ledger.jsonl"))?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    let finished = rows
        .iter()
        .filter(|row| row["event"] == "run_finished")
        .collect::<Vec<_>>();
    let started = rows
        .iter()
        .filter(|row| row["event"] == "run_started")
        .collect::<Vec<_>>();
    assert!(started.len() >= 2, "{rows:?}");
    assert_eq!(finished[0]["status"], "stopped");
    assert_eq!(
        started[1]["predecessor"]["sha256"],
        finished[0]["result_sha256"]
    );
    Ok(())
}
