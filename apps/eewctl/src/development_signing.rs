//! Local development Ed25519 key generation and configuration signing.
use crate::{CommandStatus, read_bounded_file, write_output};
use anyhow::{Context, Result};
use eew_backend::{live_station::nowcast, source::live as live_source};
use eew_core::{ConfigValidationContext, ValidatedConfig};
use eew_protocol::{
    Sha256Hex,
    signed::{DevelopmentSigner, application_config, direct_nowcast_config, source_fitting_config},
};
use ring::{
    rand::SystemRandom,
    signature::{Ed25519KeyPair, KeyPair},
};
use sha2::{Digest, Sha256};
use std::{io::Write, path::Path};

pub(super) fn run(json: bool, output: &Path) -> Result<CommandStatus> {
    let (public, identity) = create(output)?;
    let value = serde_json::json!({"schema_version":"eew.development-signing-key-result/1",
        "public_key_hex":public,"key_sha256":identity,
        "qualification":"local development sender only; no operator or deployment authorization",
        "warning_capability":false,"protective_action_capability":false});
    write_output(json, &value, || {
        format!(
            "Development sender public key: {public}\nKey SHA-256: {identity}\nWarning/protective capability disabled"
        )
    })?;
    Ok(CommandStatus::Success)
}

pub(super) fn sign_config(
    json: bool,
    configuration: &Path,
    context: &ConfigValidationContext,
    signing_key: &Path,
    output: &Path,
) -> Result<CommandStatus> {
    let original = ValidatedConfig::read_toml_bytes(configuration)?;
    let _validated = ValidatedConfig::from_toml_bytes(&original, context)?;
    let signer = load_key(signing_key)?;
    publish_signature(
        json,
        "application TOML",
        output,
        application_config::sign(&signer, &original),
        signer.identity(),
    )
}

pub(super) fn sign_direct_nowcast(
    json: bool,
    input: &Path,
    signing_key: &Path,
    output: &Path,
) -> Result<CommandStatus> {
    let original = read_bounded_file(
        input,
        nowcast::MAX_CONFIG_BYTES,
        "direct-nowcast configuration",
    )?;
    let _validated = nowcast::decode_configuration(&original)?;
    let signer = load_key(signing_key)?;
    publish_signature(
        json,
        "direct-nowcast JSON",
        output,
        direct_nowcast_config::sign(&signer, &original),
        signer.identity(),
    )
}

fn load_key(path: &Path) -> Result<DevelopmentSigner> {
    Ok(DevelopmentSigner::from_pkcs8(&read_bounded_file(
        path,
        4096,
        "development key",
    )?)?)
}

pub(super) fn sign_source_fitting(
    json: bool,
    input: &Path,
    signing_key: &Path,
    output: &Path,
) -> Result<CommandStatus> {
    let original = read_bounded_file(
        input,
        live_source::MAX_CONFIG_BYTES,
        "source-fitting configuration",
    )?;
    let _validated = live_source::decode_configuration(&original)?;
    let signer = load_key(signing_key)?;
    publish_signature(
        json,
        "source-fitting JSON",
        output,
        source_fitting_config::sign(&signer, &original),
        signer.identity(),
    )
}

fn publish_signature(
    json: bool,
    label: &str,
    output: &Path,
    (signature, configuration_sha256): (String, Sha256Hex),
    signer_sha256: Sha256Hex,
) -> Result<CommandStatus> {
    let parent = output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut staged =
        tempfile::NamedTempFile::new_in(parent).context("stage configuration signature")?;
    staged.write_all(signature.as_bytes())?;
    staged.as_file().sync_all()?;
    staged
        .persist_noclobber(output)
        .context("publish configuration signature without replacement")?;
    write_output(
        json,
        &serde_json::json!({"schema_version":"eew.eewctl.config-sign-result/1",
            "configuration_sha256": configuration_sha256, "signer_sha256": signer_sha256}),
        || format!("Signed {label} {configuration_sha256} with key {signer_sha256}"),
    )?;
    Ok(CommandStatus::Success)
}

fn create(output: &Path) -> Result<(String, String)> {
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let document = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
        .map_err(|_| anyhow::anyhow!("generate development signing key"))?;
    let key = Ed25519KeyPair::from_pkcs8(document.as_ref())
        .map_err(|_| anyhow::anyhow!("validate development signing key"))?;
    // Secure temporary creation uses owner-only Unix permissions and the local
    // user's inherited Windows ACL. No existing output is replaced.
    let mut staged =
        tempfile::NamedTempFile::new_in(parent).context("stage private development signing key")?;
    staged
        .write_all(document.as_ref())
        .context("write private development signing key")?;
    staged
        .as_file()
        .sync_all()
        .context("sync private development signing key")?;
    staged
        .persist_noclobber(output)
        .context("publish new private development signing key without replacement")?;
    let public = key.public_key().as_ref();
    Ok((encode_hex(public), format!("{:x}", Sha256::digest(public))))
}
fn encode_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn generated_key_is_usable_and_existing_output_is_never_replaced() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("private.pkcs8");
        let (public, identity) = create(&path).unwrap();
        let original = std::fs::read(&path).unwrap();
        let key = Ed25519KeyPair::from_pkcs8(&original).unwrap();
        assert_eq!(public, encode_hex(key.public_key().as_ref()));
        assert_eq!(
            identity,
            format!("{:x}", Sha256::digest(key.public_key().as_ref()))
        );
        assert!(create(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
}
