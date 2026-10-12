use ring::signature::KeyPair;
use std::{error::Error, process::Command};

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
