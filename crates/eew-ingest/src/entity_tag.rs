//! HTTP entity tags, kept opaque.
//!
//! An entity tag is a validator the origin server chooses. RFC 9110 §8.8.3 is
//! explicit that its contents are opaque to the client: the server may derive
//! it however it likes, and a client may only compare one tag with another.
//!
//! That warning has teeth for this project. Amazon S3 sets an object's ETag to
//! the MD5 of the body for a single-part upload, and to a digest-of-digests
//! with a `-N` part-count suffix for a multipart one. A program that treats an
//! ETag as a content digest is therefore correct for some objects in a bucket
//! and quietly wrong for others — and the ones it is wrong about are the large
//! ones, which are exactly the ones whose integrity is hardest to check any
//! other way.
//!
//! So this type carries the header value and offers no way to read it as a
//! hash. It compares; it does not decode. Content integrity is established by
//! the SHA-256 the transport computes over the body it actually received, and
//! an entity tag answers a different question: whether the object served is the
//! object that was listed.

use std::fmt;

use serde::{Deserialize, Serialize};

/// An opaque HTTP entity tag, exactly as the origin sent it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct EntityTag {
    /// The full header value, including quotes and any weakness prefix.
    raw: String,
    /// Whether the tag is a weak validator.
    weak: bool,
    /// The opaque quoted string, without the weakness prefix or the quotes.
    opaque: String,
}

impl EntityTag {
    /// Parses a header value, or reports that it is not a well-formed tag.
    ///
    /// A malformed value is rejected rather than stored as-is. Retaining
    /// something that is not a tag would let it later compare unequal to a
    /// valid tag and read as "the object changed", when what actually happened
    /// is that a header could not be understood.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        let trimmed = value.trim();
        let (weak, quoted) = match trimmed.strip_prefix("W/") {
            Some(rest) => (true, rest),
            None => (false, trimmed),
        };
        let opaque = quoted.strip_prefix('"')?.strip_suffix('"')?;
        // etagc = %x21 / %x23-7E / obs-text. Notably not the quote itself,
        // which is what keeps the delimiters unambiguous.
        if opaque
            .bytes()
            .any(|byte| byte == b'"' || byte < 0x21 || byte == 0x7F)
        {
            return None;
        }
        Some(Self {
            raw: trimmed.to_owned(),
            weak,
            opaque: opaque.to_owned(),
        })
    }

    /// Builds a tag from an opaque value recorded without its delimiters.
    ///
    /// Some records keep the opaque part and drop the quotes: this project's
    /// own S3 listing parser stores `<ETag>` after `trim_matches('"')`, so a
    /// manifest holds `abc` where the header said `"abc"`. Comparing that
    /// stored value against a served header therefore needs a way back to a
    /// tag, and without one the comparison silently never happens — the stored
    /// value fails to parse, the listing reads as having carried no tag, and an
    /// object that changed between listing and retrieval passes unnoticed.
    ///
    /// The value is taken as a **strong** tag. Weakness lives in the header
    /// form, and a record that dropped the delimiters also mangled any `W/`
    /// prefix rather than preserving it, so anything still carrying one is
    /// rejected instead of being quietly promoted to strong.
    #[must_use]
    pub fn from_opaque(value: &str) -> Option<Self> {
        let trimmed = value.trim();
        if trimmed.is_empty() || trimmed.starts_with("W/") || trimmed.contains('"') {
            return None;
        }
        Self::parse(&format!("\"{trimmed}\""))
    }

    /// The header value as received, for the record.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    /// Whether the origin marked this tag as a weak validator.
    #[must_use]
    pub const fn is_weak(&self) -> bool {
        self.weak
    }

    /// Strong comparison, RFC 9110 §8.8.3.2.
    ///
    /// Both tags must be strong and their opaque parts must be identical. A
    /// weak validator explicitly does *not* promise byte-for-byte equality, so
    /// it can never establish that a body is the same body — which is the only
    /// question this project asks an entity tag.
    #[must_use]
    pub fn strongly_matches(&self, other: &Self) -> bool {
        !self.weak && !other.weak && self.opaque == other.opaque
    }
}

impl fmt::Display for EntityTag {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.raw)
    }
}

/// What comparing a listed tag with a served tag established.
///
/// Absence has its own variants. Treating a missing tag as agreement is the
/// mistake this enum exists to make unrepresentable: it would turn "no evidence
/// either way" into "confirmed the same object".
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntityTagAgreement {
    /// Both present, both strong, opaque parts identical.
    StrongMatch,
    /// Both present and not a strong match. The object may have changed.
    Mismatch,
    /// The listing carried no tag.
    ListingAbsent,
    /// The object response carried no tag.
    ResponseAbsent,
    /// Neither carried one.
    BothAbsent,
}

impl EntityTagAgreement {
    /// Compares an optional listed tag with an optional served tag.
    #[must_use]
    pub fn compare(listed: Option<&EntityTag>, served: Option<&EntityTag>) -> Self {
        match (listed, served) {
            (Some(listed), Some(served)) => {
                if listed.strongly_matches(served) {
                    Self::StrongMatch
                } else {
                    Self::Mismatch
                }
            }
            (None, Some(_)) => Self::ListingAbsent,
            (Some(_), None) => Self::ResponseAbsent,
            (None, None) => Self::BothAbsent,
        }
    }

    /// Whether this outcome positively contradicts the listing.
    ///
    /// Only a mismatch does. Absence is silence, not contradiction, and the
    /// caller decides separately whether silence is acceptable.
    #[must_use]
    pub const fn contradicts_listing(self) -> bool {
        matches!(self, Self::Mismatch)
    }

    /// Whether this outcome positively confirms the listing.
    #[must_use]
    pub const fn confirms_listing(self) -> bool {
        matches!(self, Self::StrongMatch)
    }
}

#[cfg(test)]
mod tests {
    use super::{EntityTag, EntityTagAgreement};

    fn tag(value: &str) -> EntityTag {
        EntityTag::parse(value).expect("a well-formed tag")
    }

    #[test]
    fn a_strong_tag_parses_and_keeps_its_header_form() {
        let parsed = tag("\"9faaeccc\"");
        assert!(!parsed.is_weak());
        assert_eq!(parsed.as_str(), "\"9faaeccc\"");
    }

    #[test]
    fn a_weak_tag_is_recognised_as_weak() {
        let parsed = tag("W/\"9faaeccc\"");
        assert!(parsed.is_weak());
        assert_eq!(parsed.as_str(), "W/\"9faaeccc\"");
    }

    /// A value that is not a tag is rejected rather than stored. Storing it
    /// would later produce a mismatch, which reads as "the object changed"
    /// when the truth is "a header could not be understood".
    #[test]
    fn a_malformed_value_is_not_a_tag() {
        for malformed in [
            "9faaeccc",        // unquoted
            "\"unterminated",  // no closing quote
            "unopened\"",      // no opening quote
            "\"has\"quote\"",  // embedded delimiter
            "\"has space\"",   // space is outside etagc
            "w/\"lowercase\"", // the weakness prefix is case-sensitive
            "",
        ] {
            assert!(
                EntityTag::parse(malformed).is_none(),
                "{malformed:?} should not parse as an entity tag"
            );
        }
    }

    /// RFC 9110 §8.8.3.2: strong comparison requires both tags to be strong.
    /// A weak validator does not promise byte equality, and byte equality is
    /// the only thing this project asks a tag about.
    #[test]
    fn a_weak_tag_never_matches_strongly_even_against_itself() {
        let weak = tag("W/\"same\"");
        let strong = tag("\"same\"");
        assert!(!weak.strongly_matches(&weak));
        assert!(!weak.strongly_matches(&strong));
        assert!(!strong.strongly_matches(&weak));
        assert!(strong.strongly_matches(&strong));
    }

    #[test]
    fn different_opaque_parts_do_not_match() {
        assert!(!tag("\"a\"").strongly_matches(&tag("\"b\"")));
    }

    /// The property the whole module exists for: a missing tag is never
    /// agreement.
    #[test]
    fn absence_is_never_reported_as_a_match() {
        let present = tag("\"a\"");
        for (listed, served, expected) in [
            (
                Some(&present),
                Some(&present),
                EntityTagAgreement::StrongMatch,
            ),
            (None, Some(&present), EntityTagAgreement::ListingAbsent),
            (Some(&present), None, EntityTagAgreement::ResponseAbsent),
            (None, None, EntityTagAgreement::BothAbsent),
        ] {
            assert_eq!(EntityTagAgreement::compare(listed, served), expected);
        }
        for absent in [
            EntityTagAgreement::ListingAbsent,
            EntityTagAgreement::ResponseAbsent,
            EntityTagAgreement::BothAbsent,
        ] {
            assert!(!absent.confirms_listing(), "{absent:?} confirms nothing");
            assert!(
                !absent.contradicts_listing(),
                "{absent:?} contradicts nothing either"
            );
        }
    }

    #[test]
    fn only_a_mismatch_contradicts_the_listing() {
        let one = tag("\"a\"");
        let other = tag("\"b\"");
        let agreement = EntityTagAgreement::compare(Some(&one), Some(&other));
        assert_eq!(agreement, EntityTagAgreement::Mismatch);
        assert!(agreement.contradicts_listing());
        assert!(!agreement.confirms_listing());
    }

    /// A weak tag served against a strong listed tag is a mismatch, not a
    /// match with a caveat. The point is that it establishes nothing.
    #[test]
    fn a_weak_served_tag_cannot_confirm_a_strong_listed_one() {
        let listed = tag("\"same\"");
        let served = tag("W/\"same\"");
        assert_eq!(
            EntityTagAgreement::compare(Some(&listed), Some(&served)),
            EntityTagAgreement::Mismatch
        );
    }

    /// The defect this constructor exists for: a stored opaque value must be
    /// comparable with a served header, or the comparison never happens at all.
    #[test]
    fn a_stored_opaque_value_compares_with_a_served_header() {
        let stored = EntityTag::from_opaque("9faaeccc").expect("a bare opaque value is a tag");
        let served = tag("\"9faaeccc\"");
        assert!(stored.strongly_matches(&served));
        assert_eq!(
            EntityTagAgreement::compare(Some(&stored), Some(&served)),
            EntityTagAgreement::StrongMatch
        );
    }

    /// And it must still detect a change.
    #[test]
    fn a_stored_opaque_value_still_catches_a_different_object() {
        let stored = EntityTag::from_opaque("9faaeccc").expect("a bare opaque value is a tag");
        let served = tag("\"different\"");
        assert_eq!(
            EntityTagAgreement::compare(Some(&stored), Some(&served)),
            EntityTagAgreement::Mismatch
        );
    }

    /// A record that mangled a weak tag while dropping delimiters must not be
    /// silently promoted to a strong one.
    #[test]
    fn a_mangled_or_delimited_opaque_value_is_refused() {
        for refused in [
            "",
            "   ",
            // What `trim_matches('"')` leaves of `W/"abc"`.
            "W/\"abc",
            "W/abc",
            "has\"quote",
        ] {
            assert!(
                EntityTag::from_opaque(refused).is_none(),
                "{refused:?} should not become a strong tag"
            );
        }
    }

    /// The type offers comparison and nothing else. This test is a statement of
    /// intent as much as a check: an S3 tag looks exactly like an MD5 digest for
    /// a single-part upload, and if this type ever grows a `fn as_md5` someone
    /// will use it on a multipart object and get a confident wrong answer.
    #[test]
    fn a_tag_that_looks_like_a_digest_is_still_only_compared() {
        let looks_like_md5 = tag("\"d41d8cd98f00b204e9800998ecf8427e\"");
        let multipart = tag("\"d41d8cd98f00b204e9800998ecf8427e-3\"");
        assert!(!looks_like_md5.strongly_matches(&multipart));
        // Both are just strings to us, and the suffixed one is a perfectly
        // valid tag rather than a corrupt digest.
        assert_eq!(multipart.as_str(), "\"d41d8cd98f00b204e9800998ecf8427e-3\"");
    }
}
