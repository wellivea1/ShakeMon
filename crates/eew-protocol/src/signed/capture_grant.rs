//! Exact local authorization of one predeclared development capture grant.

use std::path::PathBuf;

use ring::signature::{ED25519, UnparsedPublicKey};
use serde::{Deserialize, Serialize};

use super::{DevelopmentSigner, SignedError, decode_hex};
use crate::Sha256Hex;

const DOMAIN: &[u8] = b"eew.development-regional.capture-grant/1\0ed25519\0";
pub const MAX_AUTHORIZATION_BYTES: usize = 1024 * 1024;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfilePin {
    pub path: PathBuf,
    pub sha256: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Authorization {
    pub descriptor_sha256: Sha256Hex,
    pub connection: String,
    pub ordinal: usize,
    pub profiles: Vec<ProfilePin>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    authorization_utf8: String,
    signature_hex: String,
}

pub struct PublicKey([u8; 32]);

impl PublicKey {
    pub fn from_hex(text: &str) -> Result<Self, SignedError> {
        decode_hex(text)
            .map(Self)
            .map_err(|_| SignedError::InvalidKey)
    }

    pub fn verify(&self, original: &[u8]) -> Result<Authorization, SignedError> {
        if original.len() > MAX_AUTHORIZATION_BYTES {
            return Err(SignedError::InvalidFormat);
        }
        let envelope: Envelope =
            serde_json::from_slice(original).map_err(|_| SignedError::InvalidFormat)?;
        let signature = decode_hex::<64>(&envelope.signature_hex)?;
        UnparsedPublicKey::new(&ED25519, self.0)
            .verify(&signing_bytes(&envelope.authorization_utf8), &signature)
            .map_err(|_| SignedError::Signature)?;
        let authorization: Authorization = serde_json::from_str(&envelope.authorization_utf8)
            .map_err(|_| SignedError::InvalidFormat)?;
        authorization.validate()?;
        Ok(authorization)
    }
}

impl Authorization {
    pub fn sign(&self, signer: &DevelopmentSigner) -> Result<Vec<u8>, SignedError> {
        self.validate()?;
        let authorization_utf8 =
            serde_json::to_string(self).map_err(|_| SignedError::InvalidFormat)?;
        let signature = signer.0.sign(&signing_bytes(&authorization_utf8));
        let bytes = serde_json::to_vec(&Envelope {
            authorization_utf8,
            signature_hex: hex::encode(signature.as_ref()),
        })
        .map_err(|_| SignedError::InvalidFormat)?;
        if bytes.len() > MAX_AUTHORIZATION_BYTES {
            return Err(SignedError::InvalidFormat);
        }
        Ok(bytes)
    }

    fn validate(&self) -> Result<(), SignedError> {
        if self.ordinal == 0
            || self.connection.is_empty()
            || !self
                .connection
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            || self.profiles.is_empty()
            || self.profiles.iter().any(|profile| {
                !profile.path.is_absolute() || Sha256Hex::parse(&profile.sha256).is_err()
            })
        {
            return Err(SignedError::InvalidFormat);
        }
        Ok(())
    }
}

fn signing_bytes(authorization_utf8: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(DOMAIN.len() + authorization_utf8.len());
    bytes.extend_from_slice(DOMAIN);
    bytes.extend_from_slice(authorization_utf8.as_bytes());
    bytes
}
