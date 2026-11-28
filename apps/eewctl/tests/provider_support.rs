use std::{error::Error, fs, path::Path, process::Command};

use eew_core::{ConfigValidationContext, SystemClock, ValidatedConfig, run_development_capture};
use serde_json::Value;
use tokio::sync::watch;

#[tokio::test]
async fn provider_support_reads_real_finalized_diagnostics_without_contact_or_terms_disclosure()
-> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let profile = include_str!("../../../config/development_capture.example.toml")
        .replace("enabled = false\nid", "enabled = true\nid")
        .replace("experimental-eew/development-run", "run")
        .replace(
            "Replace with the reviewed provider terms",
            "private test operator reference",
        );
    let config = ValidatedConfig::from_toml_bytes(
        profile.as_bytes(),
        &ConfigValidationContext::new(None, directory.path().to_owned()),
    )?;
    let (_stop, cancelled) = watch::channel(true);
    let result = run_development_capture(&config, &SystemClock::new(), cancelled).await?;
    assert!(!result.provider_contact_attempted);

    let root = directory.path().join("run");
    let before = fs::read(root.join("result.json"))?;
    let result = inspect(&root)?;
    assert_eq!(result["schema_version"], "eewctl.provider.stream-support/1");
    assert_eq!(
        result["streams"][0]["evidence"]["canonical_source"],
        "FDSN:FR_ABJF_00_H_H_Z"
    );
    assert_eq!(result["streams"][0]["waveform_admission"], "unobserved");
    assert!(result["streams"][0]["evidence"]["last_admitted"].is_null());
    assert_eq!(result["run"]["read_back_verified_records"], 0);
    assert_eq!(
        result["declared_data_use"]["rights_reference_recorded"],
        true
    );
    assert_eq!(
        result["declared_data_use"]["public_redistribution_authorized"],
        false
    );
    assert_eq!(
        result["scope_limits"]["scientific_support"],
        "unavailable_from_raw_capture_result"
    );
    assert_eq!(fs::read(root.join("result.json"))?, before);

    let discrepant = directory.path().join("discrepant");
    fs::create_dir(&discrepant)?;
    fs::copy(root.join("start.json"), discrepant.join("start.json"))?;
    let mut contradictory: Value = serde_json::from_slice(&before)?;
    contradictory["stream_admission"]["outside_configured_stream_frames"] = 1.into();
    fs::write(
        discrepant.join("result.json"),
        serde_json::to_vec(&contradictory)?,
    )?;
    let refused = command(&discrepant).output()?;
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr)
            .contains("counts do not match durable capture observations")
    );
    let mut invalid_start: Value = serde_json::from_slice(&fs::read(root.join("start.json"))?)?;
    invalid_start["public_redistribution_authorized"] = "private malformed value".into();
    fs::write(
        discrepant.join("start.json"),
        serde_json::to_vec(&invalid_start)?,
    )?;
    let refused = command(&discrepant).output()?;
    assert!(!refused.status.success());
    assert!(!String::from_utf8_lossy(&refused.stderr).contains("private malformed value"));

    let mut legacy: Value = serde_json::from_slice(&before)?;
    legacy
        .as_object_mut()
        .ok_or("capture result")?
        .remove("stream_admission");
    let older = directory.path().join("older");
    fs::create_dir(&older)?;
    fs::copy(root.join("start.json"), older.join("start.json"))?;
    fs::write(older.join("result.json"), serde_json::to_vec(&legacy)?)?;
    let view = inspect(&older)?;
    assert_eq!(view["stream_evidence"], "unavailable_in_finalized_result");
    assert!(view["streams"].is_null());

    let missing = directory.path().join("interrupted");
    fs::create_dir(&missing)?;
    fs::copy(root.join("start.json"), missing.join("start.json"))?;
    assert!(!command(&missing).output()?.status.success());
    assert!(!missing.join("result.json").exists());
    Ok(())
}

fn command(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_eewctl"));
    command
        .args(["--json", "provider", "support", "--run-directory"])
        .arg(root);
    command
}

fn inspect(root: &Path) -> Result<Value, Box<dyn Error>> {
    let captured = command(root).output()?;
    assert!(
        captured.status.success(),
        "{}",
        String::from_utf8_lossy(&captured.stderr)
    );
    let text = String::from_utf8(captured.stdout)?;
    assert!(!text.contains("private test operator reference"));
    assert!(!text.contains("rights_reference\""));
    assert!(!text.contains("source_terms_id"));
    Ok(serde_json::from_str(&text)?)
}
