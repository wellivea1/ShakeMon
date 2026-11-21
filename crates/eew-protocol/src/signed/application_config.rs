//! Detached authentication of the exact application TOML loaded by `eewd`.

use ring::signature::{ED25519, UnparsedPublicKey};

use super::{DevelopmentSigner, decode_hex, digest};
use crate::Sha256Hex;

const HEADER: &str = "eew.eewd.application-toml-signature/1\n";
const DOMAIN: &[u8] = b"eew.eewd.application-toml-signature/1\0ed25519\0sha256\0";

/// Exact detached signature length, including the two LF delimiters.
pub const DETACHED_SIGNATURE_BYTES: usize = HEADER.len() + 128 + 1;

#[derive(Debug, thiserror::Error)]
pub enum ConfigurationSignatureError {
    #[error("invalid pinned configuration Ed25519 public key")]
    InvalidKey,
    #[error("unsupported detached application configuration signature format")]
    Format,
    #[error("application configuration signature failed for the pinned key and original bytes")]
    Signature,
}

/// The independently supplied configuration authority for this daemon process.
pub struct TrustedConfigurationKey([u8; 32]);

impl TrustedConfigurationKey {
    pub fn from_hex(public_key: &str) -> Result<Self, ConfigurationSignatureError> {
        decode_hex(public_key)
            .map(Self)
            .map_err(|_| ConfigurationSignatureError::InvalidKey)
    }

    #[must_use]
    pub fn identity(&self) -> Sha256Hex {
        digest(&self.0)
    }

    /// Authenticates the scoped digest of the exact supplied bytes.
    pub fn verify(
        &self,
        original_toml: &[u8],
        detached: &[u8],
    ) -> Result<Sha256Hex, ConfigurationSignatureError> {
        if detached.len() != DETACHED_SIGNATURE_BYTES {
            return Err(ConfigurationSignatureError::Format);
        }
        let signature = std::str::from_utf8(detached)
            .ok()
            .and_then(|text| text.strip_prefix(HEADER))
            .and_then(|text| text.strip_suffix('\n'))
            .ok_or(ConfigurationSignatureError::Format)?;
        let signature =
            decode_hex::<64>(signature).map_err(|_| ConfigurationSignatureError::Format)?;
        let sha256 = digest(original_toml);
        UnparsedPublicKey::new(&ED25519, self.0)
            .verify(&message(sha256), &signature)
            .map_err(|_| ConfigurationSignatureError::Signature)?;
        Ok(sha256)
    }
}

/// Returns the detached signature and content identity for the exact input.
#[must_use]
pub fn sign(signer: &DevelopmentSigner, original_toml: &[u8]) -> (String, Sha256Hex) {
    let sha256 = digest(original_toml);
    let signature = signer.0.sign(&message(sha256));
    (
        format!("{HEADER}{}\n", hex::encode(signature.as_ref())),
        sha256,
    )
}

fn message(content: Sha256Hex) -> Vec<u8> {
    [DOMAIN, content.content_hash().as_bytes()].concat()
}
