use thiserror::Error;

/// A validation or invariant failure in dependency-light domain data.
#[derive(Clone, Debug, Error, Eq, PartialEq)]
pub enum DomainError {
    /// A metadata epoch cannot be represented exactly within its calendar range.
    #[error("metadata timestamp must be exact UTC nanoseconds from 1900-01-01 through 9999-12-31")]
    InvalidMetadataTimestamp,
    /// An identifier was empty, ambiguous, or outside the accepted representation.
    #[error("invalid {kind}: {reason}")]
    InvalidIdentifier {
        /// The identifier type being validated.
        kind: &'static str,
        /// A stable description suitable for a field-level diagnostic.
        reason: &'static str,
    },

    /// A UTC nanosecond timestamp was outside the supported range.
    #[error("invalid UTC timestamp {value}: {reason}")]
    InvalidUtcTimestamp {
        /// The rejected Unix-epoch nanosecond value.
        value: i64,
        /// A stable validation reason.
        reason: &'static str,
    },

    /// A transport sequence number was zero.
    #[error("record sequence must be greater than zero")]
    InvalidSequence,

    /// A duration was requested in reverse clock order.
    #[error("{clock} clock moved backwards: earlier={earlier}, later={later}")]
    ClockMovedBackwards {
        /// The clock domain whose ordering failed.
        clock: &'static str,
        /// The earlier expected value.
        earlier: u64,
        /// The observed later value.
        later: u64,
    },

    /// A SHA-256 value was not exactly 32 bytes or 64 lower-case hexadecimal digits.
    #[error("invalid SHA-256 content hash: {reason}")]
    InvalidContentHash {
        /// A stable validation reason.
        reason: &'static str,
    },

    /// A semantic version identifier was malformed.
    #[error("invalid format version `{value}`: expected MAJOR.MINOR with unsigned 16-bit values")]
    InvalidVersion {
        /// The rejected input.
        value: String,
    },

    /// Transport payloads must contain at least one original byte.
    #[error("raw transport payload must not be empty")]
    EmptyPayload,
}
