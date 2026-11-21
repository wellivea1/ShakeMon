use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

use eew_protocol::signed::{DevelopmentSigner, application_config};
use ring::{rand::SystemRandom, signature::Ed25519KeyPair};

#[test]
fn daemon_authenticates_the_same_config_bytes_it_consumes() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let config = temp.path().join("application.toml");
    let detached = temp.path().join("application.sig");
    let capture = temp.path().join("capture");
    let original = format!(
        "schema_version = 1\n[runtime]\nchannel_capacity = 64\n[capture]\nmax_payload_bytes = 1048576\n[capture.data_directory]\nkind = 'absolute'\npath = {:?}\n[provider]\nenabled = false\n",
        capture.to_string_lossy(),
    );
    fs::write(&config, &original)?;
    let key = test_key()?;
    let signer = DevelopmentSigner::from_pkcs8(&key)?;
    let other = DevelopmentSigner::from_pkcs8(&test_key()?)?;
    let trust = signer.public_key_hex();
    let (signature, identity) = application_config::sign(&signer, original.as_bytes());
    fs::write(&detached, &signature)?;

    let authenticated = |public_key: &str| {
        daemon(&config)
            .arg("--dry-run")
            .arg("--config-signature")
            .arg(&detached)
            .arg("--trusted-config-key")
            .arg(public_key)
            .output()
    };
    assert_failure(
        authenticated(&other.public_key_hex())?,
        "application configuration signature failed",
    );
    fs::write(
        &config,
        format!("{original}# An otherwise valid byte change\n"),
    )?;
    assert_failure(
        authenticated(&trust)?,
        "application configuration signature failed",
    );
    let shadow = daemon(&config)
        .args(["--serve", "--development-live-shadow", "--config-signature"])
        .arg(&detached)
        .arg("--trusted-config-key")
        .arg(&trust)
        .output()?;
    assert_failure(shadow, "application configuration signature failed");
    fs::write(&config, &original)?;

    let wrong_scope = Ed25519KeyPair::from_pkcs8(&key)
        .map_err(|_| anyhow::anyhow!("load authored test key"))?
        .sign(identity.content_hash().as_bytes());
    let wrong_scope_hex = wrong_scope
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let header = signature
        .lines()
        .next()
        .ok_or_else(|| anyhow::anyhow!("signature header"))?;
    fs::write(&detached, format!("{header}\n{wrong_scope_hex}\n"))?;
    assert_failure(
        authenticated(&trust)?,
        "application configuration signature failed",
    );

    fs::write(&detached, signature.replacen("/1\n", "/2\n", 1))?;
    assert_failure(
        authenticated(&trust)?,
        "unsupported detached application configuration signature format",
    );
    fs::write(&detached, format!("{signature}\n"))?;
    assert_failure(
        authenticated(&trust)?,
        "unsupported detached application configuration signature format",
    );

    let invalid = original.replace("schema_version = 1", "schema_version = 99");
    fs::write(&config, &invalid)?;
    fs::write(
        &detached,
        application_config::sign(&signer, invalid.as_bytes()).0,
    )?;
    assert_failure(
        authenticated(&trust)?,
        "validate authenticated application TOML",
    );
    fs::write(&config, &original)?;
    fs::write(&detached, &signature)?;
    let no_key = daemon(&config)
        .arg("--dry-run")
        .arg("--config-signature")
        .arg(&detached)
        .output()?;
    assert_failure(no_key, "--trusted-config-key");
    let ignored = daemon(&config)
        .arg("--serve")
        .arg("--config-signature")
        .arg(&detached)
        .arg("--trusted-config-key")
        .arg(&trust)
        .output()?;
    assert_failure(ignored, "requires an application TOML consumer");
    assert!(!capture.exists());

    let valid = authenticated(&trust)?;
    assert!(valid.status.success(), "{}", output_text(&valid));
    assert!(output_text(&valid).contains("authenticated and validated application TOML"));
    assert!(output_text(&valid).contains(&identity.to_hex()));
    assert!(output_text(&valid).contains(&signer.identity().to_hex()));
    let unsigned = daemon(&config).arg("--dry-run").output()?;
    assert!(unsigned.status.success(), "{}", output_text(&unsigned));
    assert!(!output_text(&unsigned).contains("authenticated and validated application TOML"));
    Ok(())
}

fn daemon(config: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_eewd"));
    command.arg("--config").arg(config).env("RUST_LOG", "info");
    command
}

fn test_key() -> anyhow::Result<Vec<u8>> {
    let document = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
        .map_err(|_| anyhow::anyhow!("generate authored test key"))?;
    Ok(document.as_ref().to_vec())
}

fn output_text(output: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn assert_failure(output: Output, reason: &str) {
    let text = output_text(&output);
    assert!(!output.status.success(), "{text}");
    assert!(text.contains(reason), "{text}");
    assert!(
        !text.contains("bounded experimental pipeline started"),
        "{text}"
    );
}
