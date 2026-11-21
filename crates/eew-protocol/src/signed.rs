//! Opt-in authenticated local backend messages, retaining original /3 bytes.
//! Keys identify experimental senders, not qualified operators or science.
//! Client commands remain protected by the existing platform-local endpoint.
use std::sync::Arc;

use eew_domain::{ContentHash, MonotonicTimestamp};
use ring::{
    rand::{SecureRandom, SystemRandom},
    signature::{self, KeyPair},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{ClientHello, LogicalMessage, OpaqueId, ProtocolTimestamp, Sha256Hex};

pub mod application_config;
pub mod capture_grant;
pub mod direct_nowcast_config;
pub mod source_fitting_config;

pub const REQUEST_SCHEMA: &str = "eew.local-client.development-signed-session/1";
pub const MESSAGE_SCHEMA: &str = "eew.local-client.development-signed-message/1";
pub const QUALIFICATION: &str = "authenticated experimental local-message bytes; host UTC unqualified; no operator, scientific qualification, warning-delivery or protective-action authority";
const DOMAIN: &[u8] = b"eew.local-client.development-signed-message/1\0ed25519\0";
pub const MAXIMUM_LIFETIME_NANOS: i64 = 30_000_000_000;
const MAX_CLOCK_STEP_NANOS: i128 = 1_000_000_000;

#[derive(Debug, thiserror::Error)]
pub enum SignedError {
    #[error("invalid signed-message format or limits")]
    InvalidFormat,
    #[error("invalid development signing key")]
    InvalidKey,
    #[error("secure session challenge generation failed")]
    Randomness,
    #[error("backend signing key is not trusted")]
    UntrustedKey,
    #[error("backend message signature failed")]
    Signature,
    #[error("backend message belongs to another connection")]
    SessionMismatch,
    #[error("backend signed-message sequence is missing, old or conflicting")]
    Sequence,
    #[error("backend signed message is future-dated or expired")]
    Expired,
    #[error("receiver clock discontinuity")]
    ClockDiscontinuity,
    #[error("signed message is not a supported server logical message")]
    UnsupportedMessage,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordedPolicyStart {
    pub stream_epoch: OpaqueId,
    /// Zero-based ordinal in the pinned recorded policy archive.
    pub cut: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedSessionRequest {
    pub schema_version: String,
    /// Fresh client-generated 256-bit challenge, carried as lowercase hex.
    pub session_nonce: Sha256Hex,
    pub hello: ClientHello,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_policy_start: Option<RecordedPolicyStart>,
}
impl SignedSessionRequest {
    pub fn new(hello: ClientHello) -> Result<Self, SignedError> {
        let mut nonce = [0; 32];
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| SignedError::Randomness)?;
        let request = Self {
            schema_version: REQUEST_SCHEMA.to_owned(),
            session_nonce: Sha256Hex::from_content_hash(ContentHash::from_bytes(nonce)),
            hello,
            recorded_policy_start: None,
        };
        request.validate()?;
        Ok(request)
    }
    pub fn validate(&self) -> Result<(), SignedError> {
        if self.schema_version != REQUEST_SCHEMA {
            return Err(SignedError::InvalidFormat);
        }
        self.hello
            .validate()
            .map_err(|_| SignedError::InvalidFormat)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrustedBackendKey {
    public_key: [u8; 32],
    identity: Sha256Hex,
}
impl TrustedBackendKey {
    /// Pin raw Ed25519 public-key bytes; never trust a key supplied in a frame.
    pub fn from_hex(text: &str) -> Result<Self, SignedError> {
        let public_key = decode_hex::<32>(text).map_err(|_| SignedError::InvalidKey)?;
        Ok(Self {
            public_key,
            identity: digest(&public_key),
        })
    }
    #[must_use]
    pub const fn identity(&self) -> Sha256Hex {
        self.identity
    }
}

#[derive(Clone)]
pub struct DevelopmentSigner(Arc<signature::Ed25519KeyPair>);
impl DevelopmentSigner {
    pub fn from_pkcs8(bytes: &[u8]) -> Result<Self, SignedError> {
        signature::Ed25519KeyPair::from_pkcs8(bytes)
            .map(|key| Self(Arc::new(key)))
            .map_err(|_| SignedError::InvalidKey)
    }
    #[must_use]
    pub fn public_key_hex(&self) -> String {
        hex::encode(self.0.public_key().as_ref())
    }
    #[must_use]
    pub fn identity(&self) -> Sha256Hex {
        digest(self.0.public_key().as_ref())
    }
    #[must_use]
    pub fn session(&self, nonce: Sha256Hex) -> SignedSender {
        SignedSender {
            signer: self.clone(),
            nonce,
            sequence: 0,
        }
    }
}

/// All mutable metadata and the original UTF-8 logical message are signed.
/// Sequence uses canonical decimal text for lossless language-neutral uint64.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedMessage {
    pub schema_version: String,
    pub signature_algorithm: String,
    pub key_sha256: Sha256Hex,
    pub session_nonce: Sha256Hex,
    pub sequence: String,
    pub issued_utc: ProtocolTimestamp,
    pub expires_utc: ProtocolTimestamp,
    pub message_utf8: String,
    pub signature_hex: String,
    pub qualification: String,
}
impl SignedMessage {
    fn validate(&self, maximum: u32) -> Result<u64, SignedError> {
        let sequence = self
            .sequence
            .parse::<u64>()
            .map_err(|_| SignedError::InvalidFormat)?;
        let lifetime = self
            .expires_utc
            .unix_nanos()
            .checked_sub(self.issued_utc.unix_nanos());
        if self.schema_version != MESSAGE_SCHEMA
            || self.signature_algorithm != "ed25519"
            || self.qualification != QUALIFICATION
            || sequence == 0
            || sequence.to_string() != self.sequence
            || self.message_utf8.is_empty()
            || self.message_utf8.len() > maximum as usize
            || lifetime.is_none_or(|n| !(1..=MAXIMUM_LIFETIME_NANOS).contains(&n))
        {
            return Err(SignedError::InvalidFormat);
        }
        decode_hex::<64>(&self.signature_hex)?;
        Ok(sequence)
    }
    fn signing_bytes(&self, sequence: u64) -> Result<Vec<u8>, SignedError> {
        let length =
            u64::try_from(self.message_utf8.len()).map_err(|_| SignedError::InvalidFormat)?;
        let mut bytes = Vec::with_capacity(DOMAIN.len() + 96 + self.message_utf8.len());
        bytes.extend_from_slice(DOMAIN);
        bytes.extend_from_slice(self.key_sha256.content_hash().as_bytes());
        bytes.extend_from_slice(self.session_nonce.content_hash().as_bytes());
        bytes.extend_from_slice(&sequence.to_be_bytes());
        bytes.extend_from_slice(&self.issued_utc.unix_nanos().to_be_bytes());
        bytes.extend_from_slice(&self.expires_utc.unix_nanos().to_be_bytes());
        bytes.extend_from_slice(&length.to_be_bytes());
        bytes.extend_from_slice(self.message_utf8.as_bytes());
        Ok(bytes)
    }
}

pub struct SignedSender {
    signer: DevelopmentSigner,
    nonce: Sha256Hex,
    sequence: u64,
}
impl SignedSender {
    /// Advances only after complete encoding/signing. A failed write ends its connection.
    pub fn sign(
        &mut self,
        message: &LogicalMessage,
        issued: ProtocolTimestamp,
        maximum: u32,
    ) -> Result<SignedMessage, SignedError> {
        if !server_message(message) {
            return Err(SignedError::UnsupportedMessage);
        }
        let sequence = self.sequence.checked_add(1).ok_or(SignedError::Sequence)?;
        let expiry = issued
            .unix_nanos()
            .checked_add(MAXIMUM_LIFETIME_NANOS)
            .and_then(|n| eew_domain::UtcTimestamp::from_unix_nanos(n).ok())
            .map(ProtocolTimestamp::from_utc)
            .ok_or(SignedError::InvalidFormat)?;
        let mut result = SignedMessage {
            schema_version: MESSAGE_SCHEMA.to_owned(),
            signature_algorithm: "ed25519".to_owned(),
            key_sha256: self.signer.identity(),
            session_nonce: self.nonce,
            sequence: sequence.to_string(),
            issued_utc: issued,
            expires_utc: expiry,
            message_utf8: serde_json::to_string(message).map_err(|_| SignedError::InvalidFormat)?,
            signature_hex: "0".repeat(128),
            qualification: QUALIFICATION.to_owned(),
        };
        result.validate(maximum)?;
        result.signature_hex = hex::encode(
            self.signer
                .0
                .sign(&result.signing_bytes(sequence)?)
                .as_ref(),
        );
        self.sequence = sequence;
        Ok(result)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ReceiveClock {
    pub utc: ProtocolTimestamp,
    pub monotonic: MonotonicTimestamp,
}
impl ReceiveClock {
    /// Check the authenticated transport time window and the continuity of
    /// receiver clocks, including after bounded decoding or queue residence.
    pub fn validate_window(
        self,
        issued: ProtocolTimestamp,
        expires: ProtocolTimestamp,
        prior: Option<Self>,
    ) -> Result<(), SignedError> {
        if self.utc < issued || self.utc >= expires {
            return Err(SignedError::Expired);
        }
        if let Some(prior) = prior {
            let elapsed = self
                .monotonic
                .nanos()
                .checked_sub(prior.monotonic.nanos())
                .ok_or(SignedError::ClockDiscontinuity)?;
            let wall = i128::from(self.utc.unix_nanos()) - i128::from(prior.utc.unix_nanos());
            if (wall - i128::from(elapsed)).abs() > MAX_CLOCK_STEP_NANOS {
                return Err(SignedError::ClockDiscontinuity);
            }
        }
        Ok(())
    }
}
#[derive(Debug)]
pub enum VerifiedMessage {
    New(Box<LogicalMessage>),
    Duplicate,
}
pub struct SignedReceiver {
    keys: Vec<TrustedBackendKey>,
    nonce: Sha256Hex,
    maximum: u32,
    sequence: u64,
    last_digest: Option<Sha256Hex>,
    last_clock: Option<ReceiveClock>,
}
impl SignedReceiver {
    pub fn new(
        keys: Vec<TrustedBackendKey>,
        nonce: Sha256Hex,
        maximum: u32,
    ) -> Result<Self, SignedError> {
        if keys.is_empty()
            || keys.len() > 8
            || maximum == 0
            || keys
                .iter()
                .enumerate()
                .any(|(i, k)| keys[..i].iter().any(|p| p.identity == k.identity))
        {
            return Err(SignedError::InvalidKey);
        }
        Ok(Self {
            keys,
            nonce,
            maximum,
            sequence: 0,
            last_digest: None,
            last_clock: None,
        })
    }
    /// Verify before any logical reducer adoption. An exact retry is not reapplied
    /// and does not renew a lease or advance a publication/receipt observation.
    pub fn verify(
        &mut self,
        message: &SignedMessage,
        now: ReceiveClock,
    ) -> Result<VerifiedMessage, SignedError> {
        let sequence = message.validate(self.maximum)?;
        let key = self
            .keys
            .iter()
            .find(|k| k.identity == message.key_sha256)
            .ok_or(SignedError::UntrustedKey)?;
        if message.session_nonce != self.nonce {
            return Err(SignedError::SessionMismatch);
        }
        let bytes = message.signing_bytes(sequence)?;
        signature::UnparsedPublicKey::new(&signature::ED25519, key.public_key)
            .verify(&bytes, &decode_hex::<64>(&message.signature_hex)?)
            .map_err(|_| SignedError::Signature)?;
        now.validate_window(message.issued_utc, message.expires_utc, self.last_clock)?;
        let content = digest(&bytes);
        if sequence == self.sequence && self.last_digest == Some(content) {
            return Ok(VerifiedMessage::Duplicate);
        }
        if self.sequence.checked_add(1) != Some(sequence) {
            return Err(SignedError::Sequence);
        }
        let decoded: LogicalMessage = serde_json::from_str(&message.message_utf8)
            .map_err(|_| SignedError::UnsupportedMessage)?;
        if !server_message(&decoded) {
            return Err(SignedError::UnsupportedMessage);
        }
        self.sequence = sequence;
        self.last_digest = Some(content);
        self.last_clock = Some(now);
        Ok(VerifiedMessage::New(Box::new(decoded)))
    }
}

/// Logical messages retain their negotiated bound. The signed JSON carrier
/// permits escaping of those exact bytes plus a bounded authentication header.
pub fn signed_frame_limit(logical_maximum: u32) -> Result<u32, SignedError> {
    if logical_maximum == 0 {
        return Err(SignedError::InvalidFormat);
    }
    logical_maximum
        .checked_mul(2)
        .and_then(|n| n.checked_add(4096))
        .ok_or(SignedError::InvalidFormat)
}
fn digest(bytes: &[u8]) -> Sha256Hex {
    Sha256Hex::from_content_hash(ContentHash::from_bytes(Sha256::digest(bytes).into()))
}
fn decode_hex<const N: usize>(text: &str) -> Result<[u8; N], SignedError> {
    if text.len() != N * 2
        || text
            .bytes()
            .any(|b| !b.is_ascii_hexdigit() || b.is_ascii_uppercase())
    {
        return Err(SignedError::InvalidFormat);
    }
    let mut bytes = [0; N];
    hex::decode_to_slice(text, &mut bytes).map_err(|_| SignedError::InvalidFormat)?;
    Ok(bytes)
}
fn server_message(message: &LogicalMessage) -> bool {
    matches!(
        message,
        LogicalMessage::ServerHello(_)
            | LogicalMessage::Snapshot(_)
            | LogicalMessage::Delta(_)
            | LogicalMessage::CommandResult(_)
            | LogicalMessage::ProtocolError(_)
    )
}

#[cfg(test)]
mod tests;
