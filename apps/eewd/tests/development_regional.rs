//! Production daemon/connector coverage against authored loopback peers only.
//! Neither the old sample UTC nor the host receipt clock is latency evidence.

use std::{error::Error, fs, path::Path, sync::Arc};

use eew_capture::{FilesystemCaptureStorage, verify_capture_directory};
use eew_core::{ConfigValidationContext, SystemClock};
use eew_domain::{
    EndpointId, ProviderId, ServerReceiptTimestamp, TransportSessionId, UtcTimestamp,
};
use eew_ingest::StationXmlSnapshotProvenance;
use eew_protocol::{BuildIdentity, OpaqueId, ProducerIdentity, Sha256Hex};
use eewd::development_regional::DEVELOPMENT_REGIONAL_SCHEMA;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::watch,
};

#[path = "common/regional.rs"]
mod regional_fixture;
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
    fs::create_dir(root.join("runs"))?;
    let xml = metadata("2000", "Authored daemon regional test");
    let xml_path = root.join("metadata.xml");
    fs::write(&xml_path, &xml)?;
    let retrieved_at =
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000)?);
    let provenance = StationXmlSnapshotProvenance::new(
        ProviderId::new("authored-metadata")?,
        EndpointId::new("authored-metadata-endpoint")?,
        TransportSessionId::new("authored-metadata-session")?,
        retrieved_at,
        "https://metadata.invalid/authored.xml",
    )?;
    let connections = [("a",a_port,&STATIONS[..3]),("b",b_port,&STATIONS[3..])].into_iter().map(|(id,port,stations)| {
        Ok(json!({"id":id,"profiles":stations.iter().map(|s|profile(root,id,s,port)).collect::<Result<Vec<_>,Box<dyn Error>>>()?}))
    }).collect::<Result<Vec<_>,Box<dyn Error>>>()?;
    let config = json!({"schema_version":DEVELOPMENT_REGIONAL_SCHEMA,"format":"mini_seed3","connections":connections,"stations":STATIONS.iter().enumerate().map(|(i,s)|json!({"network":"XF","station":s,"selected_connection":if i<3 {"a"}else{"b"}})).collect::<Vec<_>>(),"metadata":[{"path":xml_path,"sha256":format!("{:x}",Sha256::digest(xml.as_bytes())),"provider_id":"authored-metadata","endpoint_id":"authored-metadata-endpoint","session_id":"authored-metadata-session","retrieved_at":retrieved_at,"source_url":"https://metadata.invalid/authored.xml","parser_identity":provenance.parser_identity()}],"metadata_rights_reference":"authored test metadata; no external retrieval","station_queue_capacity":8});
    let path = root.join("regional.json");
    fs::write(&path, serde_json::to_vec_pretty(&config)?)?;
    Ok(path)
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

#[tokio::test]
async fn real_daemon_connections_keep_durable_identity_and_scope_provider_failure()
-> Result<(), Box<dyn Error>> {
    run_daemon_case(false).await
}

#[tokio::test]
async fn explicit_working_policy_uses_the_actual_provider_consumer_without_restart_authority()
-> Result<(), Box<dyn Error>> {
    run_daemon_case(true).await
}

async fn run_daemon_case(working_retirement: bool) -> Result<(), Box<dyn Error>> {
    let root = TempDir::new()?;
    let a = TcpListener::bind("127.0.0.1:0").await?;
    let b = TcpListener::bind("127.0.0.1:0").await?;
    let path = descriptor(root.path(), a.local_addr()?.port(), b.local_addr()?.port())?;
    let a_frames = frames(&STATIONS[..3], 1)?;
    let b_frames = frames(&STATIONS[3..], 2)?;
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
    let result = eewd::development_regional::run_selected(
        &path,
        &context,
        producer()?,
        Arc::new(SystemClock::new()),
        shutdown,
        working_retirement,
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
    let journal = fs::read_to_string(root.path().join("runs/a/regional.jsonl"))?;
    let lines = journal
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(
        lines.last().ok_or("journal end")?["record_type"],
        "finalization"
    );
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
