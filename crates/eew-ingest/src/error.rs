use std::{io, time::Duration};

use thiserror::Error;

/// Deterministic failures while validating one complete SeedLink frame.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum FrameError {
    /// Input ended before a fixed or declared frame boundary.
    #[error("SeedLink frame is truncated: expected {expected} bytes, received {actual}")]
    Truncated { expected: usize, actual: usize },
    /// A complete frame was followed by bytes that belong to another frame.
    #[error("SeedLink frame has trailing bytes: expected {expected}, received {actual}")]
    TrailingBytes { expected: usize, actual: usize },
    /// The protocol signature did not match the negotiated protocol.
    #[error("invalid SeedLink {protocol} signature")]
    InvalidSignature { protocol: &'static str },
    /// A legacy sequence was not exactly six hexadecimal ASCII digits.
    #[error("invalid SeedLink 3 sequence field")]
    InvalidV3Sequence,
    /// A SeedLink 4 format or subformat code was outside the standard ASCII range.
    #[error("invalid SeedLink 4 {field} code 0x{value:02x}")]
    InvalidV4Code { field: &'static str, value: u8 },
    /// A SeedLink 4 station identifier was not bounded printable ASCII.
    #[error("invalid SeedLink 4 station identifier")]
    InvalidStationId,
    /// The advertised v4 payload exceeds the configured admission bound.
    #[error("SeedLink 4 payload length {actual} exceeds configured maximum {maximum}")]
    PayloadTooLarge { actual: usize, maximum: usize },
    /// Complete frame arithmetic overflowed or exceeded its independent bound.
    #[error("SeedLink frame length is not representable within configured bounds")]
    LengthOverflow,
    /// The reviewed dependency rejected a frame accepted by project preflight.
    #[error("reviewed SeedLink protocol parser rejected the preflighted frame")]
    DependencyRejected,
    /// The reviewed dependency disagreed with project-owned header parsing.
    #[error("reviewed SeedLink protocol parser disagreed with exact-frame fields")]
    DependencyMismatch,
    /// A limits object was internally inconsistent.
    #[error("invalid SeedLink frame limits: {reason}")]
    InvalidLimits { reason: &'static str },
}

/// Transport failures while assembling one exact frame.
#[derive(Debug, Error)]
pub enum FrameReadError {
    /// The peer closed before sending any byte of the next frame.
    #[error("SeedLink peer closed between frames")]
    CleanEof,
    /// The peer closed after sending only part of a frame.
    #[error("SeedLink peer closed mid-frame: expected {expected} bytes, received {actual}")]
    Truncated { expected: usize, actual: usize },
    /// The single-frame read deadline expired.
    #[error("SeedLink frame read timed out after {timeout:?} with {received} bytes received")]
    Timeout { timeout: Duration, received: usize },
    /// A socket or test transport returned an I/O failure.
    #[error("SeedLink frame read failed after {received} bytes: {source}")]
    Io {
        received: usize,
        #[source]
        source: io::Error,
    },
    /// The complete bytes failed deterministic frame validation.
    #[error(transparent)]
    Frame(#[from] FrameError),
}

/// Bounded station-level sequence tracker failures.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum SequenceError {
    /// Tracker capacity must be non-zero and finite.
    #[error("sequence tracker capacity must be between 1 and {maximum}, not {actual}")]
    InvalidCapacity { actual: usize, maximum: usize },
    /// An identity cannot be empty, whitespace-bearing, or unbounded.
    #[error("invalid station sequence identity")]
    InvalidStationId,
    /// A new station would exceed the bounded map.
    #[error("sequence tracker station capacity {capacity} is exhausted")]
    CapacityExceeded { capacity: usize },
    /// A sequence cannot be represented by the negotiated legacy protocol.
    #[error("sequence {value} exceeds SeedLink 3 maximum {maximum}")]
    V3SequenceOutOfRange { value: u64, maximum: u64 },
}

/// Strict miniSEED waveform-admission failures.
#[derive(Clone, Debug, Error, PartialEq)]
pub enum MiniSeedError {
    #[error("miniSEED record is empty")]
    Empty,
    #[error("miniSEED record length {actual} exceeds configured maximum {maximum}")]
    RecordTooLarge { actual: usize, maximum: usize },
    #[error("miniSEED record is truncated: expected at least {expected} bytes, received {actual}")]
    Truncated { expected: usize, actual: usize },
    #[error("miniSEED record has trailing bytes: expected {expected}, received {actual}")]
    TrailingBytes { expected: usize, actual: usize },
    #[error("unrecognized miniSEED record format")]
    UnrecognizedFormat,
    #[error("invalid miniSEED {field}: {reason}")]
    InvalidField {
        field: &'static str,
        reason: &'static str,
    },
    #[error("invalid miniSEED blockette chain: {reason}")]
    InvalidBlocketteChain { reason: &'static str },
    #[error("miniSEED blockette 1000 is missing")]
    MissingBlockette1000,
    #[error("unsupported miniSEED encoding code {code}")]
    UnsupportedEncoding { code: u8 },
    #[error("miniSEED sample count {actual} exceeds configured maximum {maximum}")]
    TooManySamples { actual: usize, maximum: usize },
    #[error("miniSEED encoding {encoding} cannot contain {samples} samples in {data_bytes} bytes")]
    ImpossibleSampleCapacity {
        encoding: u8,
        samples: usize,
        data_bytes: usize,
    },
    #[error(
        "miniSEED leap-second timestamp is preserved in raw capture but unsupported for semantic admission"
    )]
    UnsupportedLeapSecond,
    #[error("miniSEED 3 CRC-32C verification failed")]
    CrcMismatch,
    #[error("reviewed miniSEED decoder panicked after project preflight")]
    DecoderPanicked,
    #[error("reviewed miniSEED decoder rejected the preflighted record: {reason}")]
    DecoderRejected { reason: String },
    #[error("reviewed miniSEED decoder disagreed with preflight field {field}")]
    DecoderMismatch { field: &'static str },
    #[error("decoded miniSEED floating-point samples contain a non-finite value")]
    NonFiniteSample,
    #[error("SeedLink payload is not an admitted miniSEED waveform: {reason}")]
    NotWaveformPayload { reason: &'static str },
    #[error("SeedLink declared miniSEED {declared}, but payload decoded as miniSEED {decoded}")]
    DeclaredVersionMismatch {
        declared: &'static str,
        decoded: &'static str,
    },
    #[error("invalid miniSEED limits: {reason}")]
    InvalidLimits { reason: &'static str },
}

/// Bounded FDSN StationXML snapshot and epoch-admission failures.
#[derive(Clone, Debug, Error, PartialEq)]
pub enum StationXmlError {
    #[error("StationXML document is empty")]
    Empty,
    #[error("StationXML document length {actual} exceeds configured maximum {maximum}")]
    DocumentTooLarge { actual: usize, maximum: usize },
    #[error("StationXML document is not UTF-8")]
    InvalidUtf8,
    #[error("StationXML contains prohibited XML construct: {construct}")]
    ProhibitedConstruct { construct: &'static str },
    #[error("invalid StationXML syntax: {reason}")]
    InvalidXmlSyntax { reason: String },
    #[error("invalid StationXML root contract: {reason}")]
    InvalidRoot { reason: &'static str },
    #[error("StationXML {kind} count {actual} exceeds configured maximum {maximum}")]
    LimitExceeded {
        kind: &'static str,
        actual: usize,
        maximum: usize,
    },
    #[error("StationXML {field} must be an explicit-offset RFC 3339 timestamp")]
    InvalidTimestamp { field: &'static str },
    #[error("reviewed StationXML decoder panicked after project preflight")]
    DecoderPanicked,
    #[error("reviewed StationXML decoder rejected the preflighted snapshot: {reason}")]
    DecoderRejected { reason: String },
    #[error("reviewed StationXML decoder disagreed with preflight field {field}")]
    DecoderMismatch { field: &'static str },
    #[error("invalid StationXML metadata {field}: {reason}")]
    InvalidMetadata {
        field: &'static str,
        reason: &'static str,
    },
    #[error("duplicate or overlapping StationXML channel epochs for {canonical_source}")]
    OverlappingEpoch { canonical_source: String },
    #[error("invalid StationXML snapshot provenance: {reason}")]
    InvalidProvenance { reason: &'static str },
    #[error("invalid StationXML limits: {reason}")]
    InvalidLimits { reason: &'static str },
}
