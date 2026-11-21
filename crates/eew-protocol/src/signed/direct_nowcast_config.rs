//! Detached signatures for the daemon's live direct-nowcast JSON input.

use super::{
    DevelopmentSigner,
    application_config::{ArtifactFormat, ConfigurationSignatureError, TrustedConfigurationKey},
};
use crate::Sha256Hex;

const FORMAT: ArtifactFormat = ArtifactFormat {
    identifier: "eew.eewd.direct-nowcast-json-signature/1",
    label: "direct-nowcast",
};

pub const DETACHED_SIGNATURE_BYTES: usize = FORMAT.detached_bytes();

/// A public key independently pinned for the direct-nowcast input.
pub struct TrustedDirectNowcastKey(TrustedConfigurationKey);

impl TrustedDirectNowcastKey {
    pub fn from_hex(public_key: &str) -> Result<Self, ConfigurationSignatureError> {
        TrustedConfigurationKey::from_hex(public_key).map(Self)
    }

    #[must_use]
    pub fn identity(&self) -> Sha256Hex {
        self.0.identity()
    }

    pub fn verify(
        &self,
        original_json: &[u8],
        detached: &[u8],
    ) -> Result<Sha256Hex, ConfigurationSignatureError> {
        self.0.verify_for(FORMAT, original_json, detached)
    }
}

#[must_use]
pub fn sign(signer: &DevelopmentSigner, original_json: &[u8]) -> (String, Sha256Hex) {
    FORMAT.sign(signer, original_json)
}
