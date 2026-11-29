use std::{error::Error, fs, path::Path, process::Command};

use miniseed_rs::{EncodingFormat, MseedRecord, NanoTime, Samples, encode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const START: i64 = 1_484_006_400_000_000_000;

#[test]
fn historical_input_reports_archived_station_aliases_and_preserves_digests()
-> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    let primary = waveform(root, "XF", "00", "HHZ")?;
    let same_site = waveform(root, "XF", "10", "HHN")?;
    let same_station_code_other_network = waveform(root, "XG", "00", "HHZ")?;
    let full = session(
        root,
        &[&primary, &same_site, &same_station_code_other_network],
    )?;
    assert_eq!(full["baseline"]["source_version"], "v0.11.0_pre-2");
    assert_eq!(full["baseline"]["executed"], false);
    assert_eq!(full["network_station_count"], 2);
    assert_eq!(full["archive"]["records_admitted"], 3);
    assert_eq!(full["archive"]["records_not_normalized"], 3);
    assert_eq!(full["station_routing"], "network_station_key_collisions");
    assert_eq!(
        full["collisions"],
        json!([{"network":"XF", "station":"TEST", "canonical_sources":[
            "FDSN:XF_TEST_00_H_H_Z", "FDSN:XF_TEST_10_H_H_N"
        ]}])
    );
    assert_eq!(
        full["channels"][0]["waveform_files"][0]["sha256"],
        primary["sha256"]
    );
    assert_eq!(
        full["channels"][0]["first_record_start_utc_unix_nanos"],
        START
    );
    assert_eq!(
        full["channels"][0]["last_record_end_exclusive_utc_unix_nanos"],
        START + 1_000_000_000
    );
    assert!(full["clocks"]["baseline_availability"].is_null());
    assert_eq!(full["matched_comparison_executed"], false);

    let selected = session(root, &[&primary, &same_station_code_other_network])?;
    assert_eq!(selected["station_routing"], "unique_network_station_keys");
    assert_eq!(selected["collisions"], json!([]));
    assert_eq!(selected["archive"]["records_admitted"], 2);
    assert_eq!(selected["warning_capability"], false);

    let file = primary["path"].as_str().ok_or("waveform file name")?;
    let mut altered = fs::read(root.join(file))?;
    altered[100] ^= 1;
    fs::write(root.join(file), altered)?;
    let refusal = Command::new(env!("CARGO_BIN_EXE_eewctl"))
        .args(["--json", "replay", "globalquake-input", "--session"])
        .arg(root.join("session.json"))
        .output()?;
    assert!(!refusal.status.success());
    assert!(refusal.stdout.is_empty());
    assert!(std::str::from_utf8(&refusal.stderr)?.contains("verify historical session"));
    Ok(())
}

fn waveform(
    root: &Path,
    network: &str,
    location: &str,
    channel: &str,
) -> Result<Value, Box<dyn Error>> {
    let record = MseedRecord::new_v3()
        .with_nslc(network, "TEST", location, channel)
        .with_start_time(NanoTime {
            year: 2017,
            day: 10,
            hour: 0,
            minute: 0,
            second: 0,
            nanosecond: 0,
        })
        .with_sample_rate(100.0)
        .with_encoding(EncodingFormat::Int32)
        .with_samples(Samples::Int((0..100).collect()));
    let raw = encode(&record)?;
    let path = format!("{network}-{location}-{channel}.ms");
    fs::write(root.join(&path), &raw)?;
    let band = channel.get(..1).ok_or("channel band")?;
    let instrument = channel.get(1..2).ok_or("channel instrument")?;
    let orientation = channel.get(2..).ok_or("channel orientation")?;
    Ok(json!({
        "kind": "waveform_object",
        "path": path,
        "sha256": format!("{:x}", Sha256::digest(raw)),
        "canonical_source": format!("FDSN:{network}_TEST_{location}_{band}_{instrument}_{orientation}"),
    }))
}

fn session(root: &Path, files: &[&Value]) -> Result<Value, Box<dyn Error>> {
    let channels: Vec<_> = files.iter().map(|file| &file["canonical_source"]).collect();
    let metadata_bytes = b"<FDSNStationXML xmlns=\"http://www.fdsn.org/xml/station/1\"/>";
    fs::write(root.join("station.xml"), metadata_bytes)?;
    let metadata = json!({
        "kind": "station_metadata",
        "path": "station.xml",
        "sha256": format!("{:x}", Sha256::digest(metadata_bytes)),
    });
    let mut members = files.to_vec();
    members.push(&metadata);
    let descriptor = json!({
        "schema_version": eew_backend::HISTORICAL_SESSION_SCHEMA,
        "session_id": "authored.globalquake.input",
        "evidence_class": "synthetic_fault_injection",
        "provider": "authored test",
        "endpoint": "offline",
        "start_unix_nanos": START,
        "end_exclusive_unix_nanos": START + 1_000_000_000,
        "channels": channels,
        "files": members,
    });
    let bytes = serde_json::to_vec(&descriptor)?;
    let path = root.join("session.json");
    fs::write(&path, &bytes)?;
    let output = Command::new(env!("CARGO_BIN_EXE_eewctl"))
        .args(["--json", "replay", "globalquake-input", "--session"])
        .arg(&path)
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read(&path)?, bytes);
    let report: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(
        report["session"]["sha256"],
        format!("{:x}", Sha256::digest(bytes))
    );
    Ok(report)
}
