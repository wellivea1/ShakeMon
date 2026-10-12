use std::fmt;

use serde::{Deserialize, Serialize};

use crate::DomainError;

const MAX_IDENTIFIER_BYTES: usize = 255;

fn validate_identifier(value: &str, kind: &'static str) -> Result<(), DomainError> {
    if value.is_empty() {
        return Err(DomainError::InvalidIdentifier {
            kind,
            reason: "value is empty",
        });
    }
    if value.len() > MAX_IDENTIFIER_BYTES {
        return Err(DomainError::InvalidIdentifier {
            kind,
            reason: "value exceeds 255 bytes",
        });
    }
    if value.trim() != value {
        return Err(DomainError::InvalidIdentifier {
            kind,
            reason: "leading or trailing whitespace is not allowed",
        });
    }
    if !value.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(DomainError::InvalidIdentifier {
            kind,
            reason: "only exact printable ASCII without whitespace is supported",
        });
    }
    Ok(())
}

macro_rules! validated_identifier {
    ($name:ident, $kind:literal, $doc:literal) => {
        #[doc = $doc]
        #[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
        pub struct $name(String);

        impl $name {
            #[doc = concat!("Validates and constructs a ", $kind, ".")]
            pub fn new(value: impl Into<String>) -> Result<Self, DomainError> {
                let value = value.into();
                validate_identifier(&value, $kind)?;
                Ok(Self(value))
            }

            /// Returns the exact validated representation.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(&self.0)
            }
        }
    };
}

validated_identifier!(
    ProviderId,
    "provider identifier",
    "Exact provider identity."
);
validated_identifier!(
    EndpointId,
    "endpoint identifier",
    "Exact transport endpoint identity."
);
validated_identifier!(
    TransportSessionId,
    "transport session identifier",
    "Identity of one transport connection or synthetic session."
);

/// Exact and separately supplied canonical source identity.
///
/// The original value is never normalized or replaced. The canonical value can be
/// added by a standards-aware boundary later without losing the received identity.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub struct SourceIdentity {
    original: String,
    canonical: String,
}

impl SourceIdentity {
    /// Validates exact original and canonical source identifiers.
    pub fn new(
        original: impl Into<String>,
        canonical: impl Into<String>,
    ) -> Result<Self, DomainError> {
        let original = original.into();
        let canonical = canonical.into();
        validate_identifier(&original, "original source identifier")?;
        validate_identifier(&canonical, "canonical source identifier")?;
        Ok(Self {
            original,
            canonical,
        })
    }

    /// Returns the exact original source identifier.
    #[must_use]
    pub fn original(&self) -> &str {
        &self.original
    }

    /// Returns the separately retained canonical source identifier.
    #[must_use]
    pub fn canonical(&self) -> &str {
        &self.canonical
    }
}

/// An exact record sequence within one transport session.
///
/// Zero is valid because transport protocols such as SeedLink use it for
/// rollover and explicit sequence-reset observations.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub struct RecordSequence(u64);

impl RecordSequence {
    /// Constructs an exact unsigned transport sequence number.
    pub const fn new(value: u64) -> Result<Self, DomainError> {
        Ok(Self(value))
    }

    /// Returns the sequence value.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// The exact tuple that determines duplicate transport-record identity.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub struct RecordIdentity {
    provider: ProviderId,
    endpoint: EndpointId,
    session: TransportSessionId,
    source: SourceIdentity,
    sequence: RecordSequence,
}

impl RecordIdentity {
    /// Constructs a record identity from already validated parts.
    #[must_use]
    pub const fn new(
        provider: ProviderId,
        endpoint: EndpointId,
        session: TransportSessionId,
        source: SourceIdentity,
        sequence: RecordSequence,
    ) -> Self {
        Self {
            provider,
            endpoint,
            session,
            source,
            sequence,
        }
    }

    /// Returns the provider identity.
    #[must_use]
    pub const fn provider(&self) -> &ProviderId {
        &self.provider
    }

    /// Returns the endpoint identity.
    #[must_use]
    pub const fn endpoint(&self) -> &EndpointId {
        &self.endpoint
    }

    /// Returns the transport session identity.
    #[must_use]
    pub const fn session(&self) -> &TransportSessionId {
        &self.session
    }

    /// Returns the source identity.
    #[must_use]
    pub const fn source(&self) -> &SourceIdentity {
        &self.source
    }

    /// Returns the record sequence.
    #[must_use]
    pub const fn sequence(&self) -> RecordSequence {
        self.sequence
    }
}

/// A validated SHA-256 digest used for immutable object identity.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub struct ContentHash([u8; 32]);

impl ContentHash {
    /// Constructs a digest from its exact 32 bytes.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Parses exactly 64 lower-case hexadecimal digits.
    pub fn from_hex(value: &str) -> Result<Self, DomainError> {
        if value.len() != 64 {
            return Err(DomainError::InvalidContentHash {
                reason: "expected exactly 64 hexadecimal digits",
            });
        }
        if !value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        {
            return Err(DomainError::InvalidContentHash {
                reason: "expected lower-case hexadecimal digits",
            });
        }
        let mut bytes = [0_u8; 32];
        hex::decode_to_slice(value, &mut bytes).map_err(|_| DomainError::InvalidContentHash {
            reason: "hexadecimal decoding failed",
        })?;
        Ok(Self(bytes))
    }

    /// Returns the raw 32-byte digest.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Returns the canonical lower-case hexadecimal representation.
    #[must_use]
    pub fn to_hex(self) -> String {
        hex::encode(self.0)
    }
}

impl fmt::Display for ContentHash {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&hex::encode(self.0))
    }
}

#[cfg(test)]
mod tests {
    use super::{ContentHash, ProviderId, RecordSequence, SourceIdentity};

    #[test]
    fn identifiers_preserve_exact_identity() -> Result<(), crate::DomainError> {
        let source = SourceIdentity::new("FDSN:XX_TEST_00_BHZ", "FDSN:XX_TEST_00_BHZ")?;
        assert_eq!(source.original(), "FDSN:XX_TEST_00_BHZ");
        assert_eq!(source.canonical(), "FDSN:XX_TEST_00_BHZ");
        Ok(())
    }

    #[test]
    fn identifiers_reject_ambiguous_whitespace() {
        assert!(ProviderId::new(" provider").is_err());
        assert!(ProviderId::new("provider\tname").is_err());
        assert!(ProviderId::new("").is_err());
    }

    #[test]
    fn sequence_preserves_zero_and_positive_values() {
        assert_eq!(RecordSequence::new(0).map(RecordSequence::get), Ok(0));
        assert_eq!(RecordSequence::new(1).map(RecordSequence::get), Ok(1));
    }

    #[test]
    fn content_hash_requires_canonical_hex() {
        let lower = "00".repeat(32);
        assert!(ContentHash::from_hex(&lower).is_ok());
        assert!(ContentHash::from_hex(&"AA".repeat(32)).is_err());
        assert!(ContentHash::from_hex("00").is_err());
    }
}
