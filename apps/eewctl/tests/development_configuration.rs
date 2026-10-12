use std::{error::Error, fs, process::Command};

#[test]
fn development_validation_and_doctor_report_the_mode_without_claiming_a_run()
-> Result<(), Box<dyn Error>> {
    let temporary = tempfile::TempDir::new()?;
    let run_path = temporary
        .path()
        .join("run")
        .display()
        .to_string()
        .replace('\\', "/");
    let source = include_str!("../../../config/development_capture.example.toml")
        .replace("\r\n", "\n")
        .replace("enabled = false\nid", "enabled = true\nid")
        .replace(
            "kind = \"platform_data\"\nrelative = \"experimental-eew/development-run\"",
            &format!("kind = \"absolute\"\npath = \"{run_path}\""),
        );
    let path = temporary.path().join("config.toml");
    fs::write(&path, source)?;
    let output = Command::new(env!("CARGO_BIN_EXE_eewctl"))
        .args(["--config"])
        .arg(&path)
        .args(["config", "validate", "--json"])
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(value["capture_integration_mode"], "development_serial");
    assert_eq!(value["provider_connections_enabled"], true);
    let doctor = Command::new(env!("CARGO_BIN_EXE_eewctl"))
        .args(["--config"])
        .arg(&path)
        .args(["doctor", "--json"])
        .output()?;
    assert!(
        doctor.status.success(),
        "{}",
        String::from_utf8_lossy(&doctor.stderr)
    );
    assert!(!temporary.path().join("run").exists());
    Ok(())
}
