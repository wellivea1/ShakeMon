//! Detached authentication of the exact application TOML loaded by `eewd`.

use ring::signature::{ED25519, UnparsedPublicKey};

use super::{DevelopmentSigner, decode_hex, digest};
use crate::Sha256Hex;

const FORMAT: ArtifactFormat = ArtifactFormat {
    identifier: "eew.eewd.application-toml-signature/1",
    label: "application",
};

/// Exact detached signature length, including the two LF delimiters.
pub const DETACHED_SIGNATURE_BYTES: usize = FORMAT.detached_bytes();

#[derive(Debug, thiserror::Error)]
pub enum ConfigurationSignatureError {
    #[error("invalid pinned configuration Ed25519 public key")]
    InvalidKey,
    #[error("unsupported detached {0} configuration signature format")]
    Format(&'static str),
    #[error("{0} configuration signature failed for the pinned key and original bytes")]
    Signature(&'static str),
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
        self.verify_for(FORMAT, original_toml, detached)
    }

    pub(super) fn verify_for(
        &self,
        format: ArtifactFormat,
        original: &[u8],
        detached: &[u8],
    ) -> Result<Sha256Hex, ConfigurationSignatureError> {
        let invalid = || ConfigurationSignatureError::Format(format.label);
        if detached.len() != format.detached_bytes() {
            return Err(invalid());
        }
        let signature = std::str::from_utf8(detached)
            .ok()
            .and_then(|text| text.strip_prefix(format.identifier))
            .and_then(|text| text.strip_prefix('\n'))
            .and_then(|text| text.strip_suffix('\n'))
            .ok_or_else(invalid)?;
        let signature = decode_hex::<64>(signature).map_err(|_| invalid())?;
        let sha256 = digest(original);
        UnparsedPublicKey::new(&ED25519, self.0)
            .verify(&format.message(sha256), &signature)
            .map_err(|_| ConfigurationSignatureError::Signature(format.label))?;
        Ok(sha256)
    }
}

/// Returns the detached signature and content identity for the exact input.
#[must_use]
pub fn sign(signer: &DevelopmentSigner, original_toml: &[u8]) -> (String, Sha256Hex) {
    FORMAT.sign(signer, original_toml)
}

#[derive(Clone, Copy)]
pub(super) struct ArtifactFormat {
    pub(super) identifier: &'static str,
    pub(super) label: &'static str,
}

impl ArtifactFormat {
    pub(super) const fn detached_bytes(self) -> usize {
        self.identifier.len() + 128 + 2
    }

    pub(super) fn sign(self, signer: &DevelopmentSigner, original: &[u8]) -> (String, Sha256Hex) {
        let sha256 = digest(original);
        let signature = signer.0.sign(&self.message(sha256));
        (
            format!("{}\n{}\n", self.identifier, hex::encode(signature.as_ref())),
            sha256,
        )
    }

    fn message(self, content: Sha256Hex) -> Vec<u8> {
        [
            self.identifier.as_bytes(),
            b"\0ed25519\0sha256\0",
            content.content_hash().as_bytes(),
        ]
        .concat()
    }
}
