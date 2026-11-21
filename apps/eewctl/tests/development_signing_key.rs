use ring::signature::KeyPair;
use std::{error::Error, process::Command};

use eew_protocol::signed::application_config::TrustedConfigurationKey;

#[test]
fn explicit_cli_creates_a_private_development_key_and_only_outputs_its_public_pin()
-> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("private.pkcs8");
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_eewctl"))
            .args(["development-signing-key", "--output"])
            .arg(&path)
            .arg("--json")
            .output()
    };
    let output = run()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let body: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(
        body["schema_version"],
        "eew.development-signing-key-result/1"
    );
    assert_eq!(body["warning_capability"], false);
    assert_eq!(body["protective_action_capability"], false);
    assert!(body.get("private_key").is_none() && body.get("private_key_path").is_none());
    let original = std::fs::read(&path)?;
    let key = ring::signature::Ed25519KeyPair::from_pkcs8(&original).map_err(|_| "key decode")?;
    let public: String = key
        .public_key()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(body["public_key_hex"], public);
    let refused = run()?;
    assert!(!refused.status.success());
    assert_eq!(std::fs::read(&path)?, original);
    Ok(())
}

#[test]
fn config_sign_publishes_exact_valid_toml_with_the_selected_development_key()
-> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let signing_key = directory.path().join("private.pkcs8");
    let config = directory.path().join("application.toml");
    let output = directory.path().join("application.sig");
    let key = Command::new(env!("CARGO_BIN_EXE_eewctl"))
        .args(["--json", "development-signing-key", "--output"])
        .arg(&signing_key)
        .output()?;
    assert!(
        key.status.success(),
        "{}",
        String::from_utf8_lossy(&key.stderr)
    );
    let public: serde_json::Value = serde_json::from_slice(&key.stdout)?;
    let public_hex = public["public_key_hex"]
        .as_str()
        .ok_or("missing public key")?;
    let trust = TrustedConfigurationKey::from_hex(public_hex)?;
    let original = include_bytes!("../../../config/example.toml");
    std::fs::write(&config, original)?;
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_eewctl"))
            .args(["--json", "--config"])
            .arg(&config)
            .args(["config", "sign", "--signing-key"])
            .arg(&signing_key)
            .arg("--output")
            .arg(&output)
            .output()
    };
    let signed = run()?;
    assert!(
        signed.status.success(),
        "{}",
        String::from_utf8_lossy(&signed.stderr)
    );
    let receipt: serde_json::Value = serde_json::from_slice(&signed.stdout)?;
    let signature = std::fs::read(&output)?;
    let identity = trust.verify(original, &signature)?;
    assert_eq!(receipt["configuration_sha256"], identity.to_hex());
    assert_eq!(receipt["signer_sha256"], public["key_sha256"]);
    assert!(!run()?.status.success());
    assert_eq!(std::fs::read(&output)?, signature);
    std::fs::remove_file(&output)?;
    std::fs::write(&config, b"invalid TOML for application configuration")?;
    assert!(!run()?.status.success());
    assert!(!output.exists());
    Ok(())
}
