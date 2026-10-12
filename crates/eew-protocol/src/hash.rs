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
    fn scientific_payload_floats_and_digest_survive_json_wire_round_trip() {
        use sha2::{Digest, Sha256};
        // Finite-window motion and distance values from the configured service
        // regression. A one-ULP parse change invalidates an original-input hash.
        let values = [
            0.001_310_218_377_253_128_8_f64,
            0.002_042_368_768_556_217_5,
            10.764_182_738_772_34,
            7.435_708_117_169_986,
            0.022_684_069_069_293_39,
            0.000_252_714_313_386_893_77,
            11.275_546_930_910_737,
            0.001_750_940_962_914_235_9,
            15.528_973_664_561_489,
            11.292_389_789_225_771,
            20.978_341_876_711_678,
            2.479_834_748_362_675_4e-5,
            2.126_044_719_852_099_8e-5,
            1.504_680_875_624_322_3e-5,
        ];
        let payload = serde_json::json!({ "motion_values_si": values });
        let original = serde_json::to_vec(&payload).expect("finite payload");
        let message = serde_json::json!({ "payload": payload });
        let wire = serde_json::to_vec(&message).expect("wire encoding");
        let received: serde_json::Value = serde_json::from_slice(&wire).expect("wire decoding");
        let decoded = &received["payload"];
        for (i, expected) in values.iter().enumerate() {
            assert_eq!(
                decoded["motion_values_si"][i]
                    .as_f64()
                    .expect("number")
                    .to_bits(),
                expected.to_bits(),
                "motion value {i} changed in transit"
            );
        }
        assert_eq!(
            Sha256::digest(serde_json::to_vec(decoded).expect("payload")),
            Sha256::digest(&original)
        );
    }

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
