//! Bounded opaque identities and ordered sequence numbers.
//!
//! Every identity on this protocol is opaque to the client: it may be compared
//! and it may not be parsed. That is deliberate. A client that reads meaning out
//! of an identifier becomes coupled to how the backend happens to mint them, and
//! then the backend cannot change its minting without breaking clients that were
//! never told they depended on it.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, de::Error as _};

/// Longest accepted opaque identifier.
///
/// Identifiers arrive from the network and index maps, so they are bounded
/// before they are stored rather than after.
pub const MAX_IDENTIFIER_BYTES: usize = 160;

/// Why an identity or sequence was refused.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum IdentityError {
    #[error("{field} identifier is empty")]
    Empty { field: &'static str },
    #[error("{field} identifier is {observed} bytes, over the {maximum} byte limit")]
    TooLong {
        field: &'static str,
        observed: usize,
        maximum: usize,
    },
    #[error("{field} identifier contains a character outside the permitted set")]
    UnsupportedCharacter { field: &'static str },
    #[error("sequence {observed} is not greater than previous sequence {previous}")]
    SequenceNotAdvancing { previous: u64, observed: u64 },
    #[error("revision must be positive")]
    RevisionNotPositive,
}

/// One bounded opaque identifier.
///
/// Printable ASCII without whitespace or control characters: enough for the
/// identifiers the backend mints, restrictive enough that an identifier cannot
/// carry a newline into a log line or a control byte into a terminal.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct OpaqueId(String);

impl OpaqueId {
    /// Validates one identifier for the named field.
    ///
    /// # Errors
    ///
    /// Returns [`IdentityError`] when the value is empty, over
    /// [`MAX_IDENTIFIER_BYTES`], or contains an unsupported character.
    pub fn new(field: &'static str, value: impl Into<String>) -> Result<Self, IdentityError> {
        let value = value.into();
        if value.is_empty() {
            return Err(IdentityError::Empty { field });
        }
        if value.len() > MAX_IDENTIFIER_BYTES {
            return Err(IdentityError::TooLong {
                field,
                observed: value.len(),
                maximum: MAX_IDENTIFIER_BYTES,
            });
        }
        if !value.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(IdentityError::UnsupportedCharacter { field });
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for OpaqueId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::new("opaque", value).map_err(D::Error::custom)
    }
}

impl fmt::Display for OpaqueId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// A journal position.
///
/// Sequences are compared, never arithmetically extrapolated: a client that
/// computes the sequence it expects to see next is guessing, and this protocol
/// requires it to be told.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Sequence(u64);

impl Sequence {
    /// The position before any entry has been written.
    pub const ORIGIN: Self = Self(0);

    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// The next sequence, or `None` at the end of the range.
    #[must_use]
    pub const fn next(self) -> Option<Self> {
        match self.0.checked_add(1) {
            Some(value) => Some(Self(value)),
            None => None,
        }
    }

    /// Checks that `self` immediately follows `previous`.
    ///
    /// # Errors
    ///
    /// Returns [`IdentityError::SequenceNotAdvancing`] when it does not.
    pub const fn ensure_advances_from(self, previous: Self) -> Result<(), IdentityError> {
        if self.0 > previous.0 {
            Ok(())
        } else {
            Err(IdentityError::SequenceNotAdvancing {
                previous: previous.0,
                observed: self.0,
            })
        }
    }
}

impl fmt::Display for Sequence {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

/// A product revision, which starts at one and only increases.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(try_from = "u64", into = "u64")]
pub struct Revision(u64);

impl Revision {
    /// The first revision of any product.
    pub const FIRST: Self = Self(1);

    /// Validates a positive revision.
    ///
    /// # Errors
    ///
    /// Returns [`IdentityError::RevisionNotPositive`] for zero.
    pub const fn new(value: u64) -> Result<Self, IdentityError> {
        if value == 0 {
            return Err(IdentityError::RevisionNotPositive);
        }
        Ok(Self(value))
    }

    /// The next revision, when one is representable.
    ///
    /// `None` at the ceiling rather than wrapping: a revision that went
    /// backwards would be refused by every consumer as a stale duplicate,
    /// which is a confusing way to learn that a counter overflowed.
    #[must_use]
    pub const fn next(self) -> Option<Self> {
        match self.0.checked_add(1) {
            Some(value) => Some(Self(value)),
            None => None,
        }
    }

    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl TryFrom<u64> for Revision {
    type Error = IdentityError;

    fn try_from(value: u64) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<Revision> for u64 {
    fn from(value: Revision) -> Self {
        value.0
    }
}

impl fmt::Display for Revision {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::{IdentityError, MAX_IDENTIFIER_BYTES, OpaqueId, Revision, Sequence};

    #[test]
    fn an_identifier_is_bounded_and_printable() {
        assert!(OpaqueId::new("product_id", "event.demo.source").is_ok());
        assert_eq!(
            OpaqueId::new("product_id", ""),
            Err(IdentityError::Empty {
                field: "product_id"
            })
        );
        assert_eq!(
            OpaqueId::new("product_id", "a".repeat(MAX_IDENTIFIER_BYTES + 1)),
            Err(IdentityError::TooLong {
                field: "product_id",
                observed: MAX_IDENTIFIER_BYTES + 1,
                maximum: MAX_IDENTIFIER_BYTES,
            })
        );
        // A newline in an identifier is a log-injection waiting to happen, and
        // a tab or a control byte is a terminal's problem. Neither is refused
        // because it is exotic; both are refused because an identifier that
        // needs them is not an identifier.
        for hostile in ["with space", "with\nnewline", "with\ttab", "with\u{0}nul"] {
            assert_eq!(
                OpaqueId::new("product_id", hostile),
                Err(IdentityError::UnsupportedCharacter {
                    field: "product_id"
                })
            );
        }

        let encoded = format!("\"{}\"", "x".repeat(MAX_IDENTIFIER_BYTES + 1));
        assert!(
            serde_json::from_str::<OpaqueId>(&encoded).is_err(),
            "deserialization must pass through the same constructor"
        );
    }

    #[test]
    fn a_sequence_only_moves_forward() {
        let previous = Sequence::new(100);
        assert!(Sequence::new(101).ensure_advances_from(previous).is_ok());
        // Equal is not advancing. A repeated sequence carrying different
        // content is the conflicting-duplicate case, and it must not pass here
        // and be sorted out later.
        assert_eq!(
            Sequence::new(100).ensure_advances_from(previous),
            Err(IdentityError::SequenceNotAdvancing {
                previous: 100,
                observed: 100,
            })
        );
        assert!(Sequence::new(99).ensure_advances_from(previous).is_err());
        assert_eq!(Sequence::new(u64::MAX).next(), None);
    }

    #[test]
    fn a_revision_is_positive() {
        assert_eq!(Revision::new(1), Ok(Revision::FIRST));
        assert_eq!(Revision::new(0), Err(IdentityError::RevisionNotPositive));
    }
}
