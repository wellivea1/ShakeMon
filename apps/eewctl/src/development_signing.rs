//! Local development Ed25519 key generation and application TOML signing.
use crate::{CommandStatus, read_bounded_file, write_output};
use anyhow::{Context, Result};
use eew_core::{ConfigValidationContext, ValidatedConfig};
use eew_protocol::signed::{DevelopmentSigner, application_config};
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
    let signer =
        DevelopmentSigner::from_pkcs8(&read_bounded_file(signing_key, 4096, "development key")?)?;
    let (signature, configuration_sha256) = application_config::sign(&signer, &original);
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
    let signer_sha256 = signer.identity();
    write_output(
        json,
        &serde_json::json!({"schema_version":"eew.eewctl.config-sign-result/1",
            "configuration_sha256": configuration_sha256, "signer_sha256": signer_sha256}),
        || format!("Signed application TOML {configuration_sha256} with key {signer_sha256}"),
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
