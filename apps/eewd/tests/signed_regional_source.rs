use std::{
    fs,
    process::{Command, Output},
};

use eew_domain::{ServerReceiptTimestamp, UtcTimestamp};
use serde_json::json;
use sha2::{Digest, Sha256};

#[test]
fn regional_daemon_requires_both_source_pins_before_preparing_provider_profiles()
-> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let source = root.path().join("source.json");
    let signature_path = root.path().join("source.sig");
    let descriptor_path = root.path().join("regional.json");
    let metadata_path = root.path().join("authored-metadata-stop.xml");
    let original = include_bytes!("../../../tests/fixtures/source-fitting-config.json");
    let detached = include_bytes!("../../../tests/fixtures/regional-source-fitting.signature.bin");
    // Public RFC 8032 TEST 1 key used only by this authored control.
    let public = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
    fs::write(&source, original)?;
    fs::write(&signature_path, detached)?;
    fs::write(&metadata_path, b"authored metadata stop sentinel")?;
    let retrieved =
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000)?);
    let mut descriptor = json!({
        "schema_version": "eew.development-regional/1",
        "format": "mini_seed3",
        // No executable input profile. The mismatched metadata digest stops
        // successful source admissions before any profile preparation.
        "connections": [{"id": "authored", "profiles": []}],
        "stations": [{"network": "XF", "station": "AUTH", "selected_connection": "authored"}],
        "metadata": [{
            "path": metadata_path,
            "sha256": "0".repeat(64), "provider_id": "authored", "endpoint_id": "authored",
            "session_id": "authored", "retrieved_at": retrieved,
            "source_url": "https://metadata.invalid/authored.xml", "parser_identity": "authored",
        }],
        "metadata_rights_reference": "authored control without retrieval",
        "station_queue_capacity": 8,
        "verified_source": {"path": source, "sha256": format!("{:x}", Sha256::digest(original)), "authority": "authored-source"},
    });
    let save = |descriptor: &serde_json::Value| fs::write(&descriptor_path, descriptor.to_string());
    let run = |key: Option<&str>| {
        let mut daemon = Command::new(env!("CARGO_BIN_EXE_eewd"));
        daemon
            .arg("--development-regional")
            .arg(&descriptor_path)
            .arg("--regional-working-state");
        if let Some(key) = key {
            daemon
                .arg("--regional-source-signature")
                .arg(&signature_path)
                .arg("--trusted-regional-source-key")
                .arg(key);
        }
        daemon.output()
    };

    save(&descriptor)?;
    assert_stopped(run(Some(public))?, "metadata SHA-256 mismatch");
    assert_stopped(run(None)?, "metadata SHA-256 mismatch");
    assert_stopped(
        run(Some(&"11".repeat(32)))?,
        "source-fitting configuration signature failed",
    );

    let mut changed_signature = String::from_utf8(detached.to_vec())?;
    changed_signature = changed_signature.replacen("/1\n", "/2\n", 1);
    fs::write(&signature_path, &changed_signature)?;
    assert_stopped(
        run(Some(public))?,
        "unsupported detached source-fitting configuration signature format",
    );
    fs::write(&signature_path, detached)?;

    let changed = [original.as_slice(), b"\n"].concat();
    fs::write(&source, &changed)?;
    assert_stopped(
        run(Some(public))?,
        "native source configuration SHA-256 differs",
    );
    descriptor["verified_source"]["sha256"] = json!(format!("{:x}", Sha256::digest(changed)));
    save(&descriptor)?;
    assert_stopped(
        run(Some(public))?,
        "source-fitting configuration signature failed",
    );

    descriptor["verified_source"] = serde_json::Value::Null;
    save(&descriptor)?;
    assert_stopped(
        run(Some(public))?,
        "regional source signature requires verified_source",
    );
    assert!(
        !fs::read_dir(root.path())?.any(|entry| entry.is_ok_and(|entry| entry.path().is_dir()))
    );
    Ok(())
}

fn assert_stopped(output: Output, reason: &str) {
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!output.status.success(), "{text}");
    assert!(text.contains(reason), "{text}");
}
