//! Digests as the protocol spells them: 64 lower-case hexadecimal digits.
//!
//! `eew_domain::ContentHash` is the project's digest type and stays
//! authoritative for the bytes. It is not used directly on the wire because its
//! derived serialization is a thirty-two element byte array, and a
//! language-neutral protocol that has to be read by a human in a log, matched
//! against a manifest, or pasted into a bug report needs the hexadecimal form.
//! Wrapping it here keeps the wire spelling a protocol decision rather than a
//! consequence of a derive on a shared type.

use std::fmt;

use eew_domain::ContentHash;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};

/// A SHA-256 digest carried as lower-case hexadecimal.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Sha256Hex(ContentHash);

impl Sha256Hex {
    #[must_use]
    pub const fn from_content_hash(value: ContentHash) -> Self {
        Self(value)
    }

    #[must_use]
    pub const fn content_hash(self) -> ContentHash {
        self.0
    }

    /// Parses exactly 64 lower-case hexadecimal digits.
    ///
    /// # Errors
    ///
    /// Returns the reason the text is not a digest.
    pub fn parse(text: &str) -> Result<Self, &'static str> {
        ContentHash::from_hex(text)
            .map(Self)
            .map_err(|_| "expected 64 lower-case hexadecimal digits")
    }

    #[must_use]
    pub fn to_hex(self) -> String {
        self.0.to_hex()
    }
}

impl fmt::Display for Sha256Hex {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

impl Serialize for Sha256Hex {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0.to_hex())
    }
}

impl<'de> Deserialize<'de> for Sha256Hex {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).map_err(D::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::Sha256Hex;

    #[test]
    fn a_digest_travels_as_hexadecimal() {
        let text = "d13f80895da78600711da1d297fbca54481d5fc79610fa58028629009cf28fb4";
        let parsed = Sha256Hex::parse(text).expect("valid digest");
        assert_eq!(parsed.to_hex(), text);
        let rendered = serde_json::to_string(&parsed).expect("serializable");
        assert_eq!(rendered, format!("\"{text}\""));
        let round_tripped: Sha256Hex = serde_json::from_str(&rendered).expect("deserializable");
        assert_eq!(round_tripped, parsed);
    }

    #[test]
    fn a_digest_that_is_not_one_is_refused() {
        // Upper case, short, long, and non-hexadecimal all fail. The protocol
        // has one spelling so that two records of the same bytes compare equal
        // as strings as well as as digests.
        for hostile in [
            "D13F80895DA78600711DA1D297FBCA54481D5FC79610FA58028629009CF28FB4",
            "d13f",
            "d13f80895da78600711da1d297fbca54481d5fc79610fa58028629009cf28fb44",
            "zzzf80895da78600711da1d297fbca54481d5fc79610fa58028629009cf28fb4",
        ] {
            assert!(Sha256Hex::parse(hostile).is_err(), "{hostile} was accepted");
        }
    }
}
