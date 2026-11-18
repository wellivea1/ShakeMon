use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    time::Duration,
};

use eew_domain::{ContentHash, SourceIdentity, UtcTimestamp};
use miniseed_rs::{FormatVersion, MseedRecord, Samples};
use serde::Serialize;
use sha2::{Digest, Sha256};
use time::{Date, PrimitiveDateTime, Time};

use crate::{ExactSeedLinkFrame, MiniSeedError, SeedLinkPayloadFormat, SeedLinkPayloadSubformat};

mod steim;

const V2_HEADER_BYTES: usize = 48;
const V3_HEADER_BYTES: usize = 40;
const MAX_BLOCKETTES: usize = 64;
const MAX_CONFIGURED_RECORD_BYTES: usize = 16 * 1024 * 1024;
const MAX_CONFIGURED_SAMPLES: usize = 16 * 1024 * 1024;
const MAX_EXTRA_HEADERS_BYTES: usize = 65_535;
const PARSER_IDENTITY: &str = "miniseed-rs/0.2.1+eew-preflight/1";
const CURRENT_PARSER_IDENTITY: &str = "miniseed-rs/0.2.1+eew-preflight/2+eew-steim/1";

/// Current decoding is the default. Legacy decoding exists only to reproduce
/// already recorded evidence; it retains the known Steim initial-difference bug.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum MiniSeedAdmissionProfile {
    LegacyV1,
    #[default]
    CurrentV2,
}

impl MiniSeedAdmissionProfile {
    #[must_use]
    pub const fn parser_identity(self) -> &'static str {
        match self {
            Self::LegacyV1 => PARSER_IDENTITY,
            Self::CurrentV2 => CURRENT_PARSER_IDENTITY,
        }
    }
}
/// Header-only inspection identity used by exact-profile gates.
pub const MINISEED_PROFILE_INSPECTION_IDENTITY: &str =
    "eew-ingest/strict-miniseed-profile-inspection/1";
/// Stable identity of the normalized header-profile digest first registered
/// by EXP-0015 and qualified for six observed profiles by EXP-0016.
pub const NORMALIZED_MINISEED_HEADER_PROFILE_IDENTITY: &str =
    "eew-ingest/exp0015-normalized-miniseed-header-profile/1";

const NORMALIZED_HEADER_PROFILE_HASH_DOMAIN: &[u8] = b"eew-exp0015-normalized-header-profile-v1\0";

/// Conservative ceiling for one real-time miniSEED record (1 MiB).
pub const DEFAULT_MAX_MINISEED_RECORD_BYTES: usize = 1024 * 1024;
/// Independent decoded-sample allocation ceiling.
pub const DEFAULT_MAX_MINISEED_SAMPLES: usize = 262_144;

/// Resource bounds applied before invoking the selected sample decoder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MiniSeedLimits {
    max_record_bytes: usize,
    max_samples: usize,
    max_extra_headers_bytes: usize,
}

impl MiniSeedLimits {
    pub fn new(
        max_record_bytes: usize,
        max_samples: usize,
        max_extra_headers_bytes: usize,
    ) -> Result<Self, MiniSeedError> {
        if !(V2_HEADER_BYTES..=MAX_CONFIGURED_RECORD_BYTES).contains(&max_record_bytes) {
            return Err(MiniSeedError::InvalidLimits {
                reason: "record bound must be between 48 bytes and 16 MiB",
            });
        }
        if !(1..=MAX_CONFIGURED_SAMPLES).contains(&max_samples) {
            return Err(MiniSeedError::InvalidLimits {
                reason: "sample bound must be between 1 and 16,777,216",
            });
        }
        if max_extra_headers_bytes > MAX_EXTRA_HEADERS_BYTES
            || max_extra_headers_bytes > max_record_bytes
        {
            return Err(MiniSeedError::InvalidLimits {
                reason: "extra-header bound must fit u16 and the complete-record bound",
            });
        }
        Ok(Self {
            max_record_bytes,
            max_samples,
            max_extra_headers_bytes,
        })
    }

    #[must_use]
    pub const fn conservative() -> Self {
        Self {
            max_record_bytes: DEFAULT_MAX_MINISEED_RECORD_BYTES,
            max_samples: DEFAULT_MAX_MINISEED_SAMPLES,
            max_extra_headers_bytes: MAX_EXTRA_HEADERS_BYTES,
        }
    }

    #[must_use]
    pub const fn max_record_bytes(self) -> usize {
        self.max_record_bytes
    }

    #[must_use]
    pub const fn max_samples(self) -> usize {
        self.max_samples
    }

    #[must_use]
    pub const fn max_extra_headers_bytes(self) -> usize {
        self.max_extra_headers_bytes
    }
}

impl Default for MiniSeedLimits {
    fn default() -> Self {
        Self::conservative()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MiniSeedVersion {
    V2,
    V3,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MiniSeedEncoding {
    Int16,
    Int32,
    Float32,
    Float64,
    Steim1,
    Steim2,
}

impl MiniSeedEncoding {
    fn from_code(code: u8) -> Result<Self, MiniSeedError> {
        match code {
            1 => Ok(Self::Int16),
            3 => Ok(Self::Int32),
            4 => Ok(Self::Float32),
            5 => Ok(Self::Float64),
            10 => Ok(Self::Steim1),
            11 => Ok(Self::Steim2),
            _ => Err(MiniSeedError::UnsupportedEncoding { code }),
        }
    }

    const fn code(self) -> u8 {
        match self {
            Self::Int16 => 1,
            Self::Int32 => 3,
            Self::Float32 => 4,
            Self::Float64 => 5,
            Self::Steim1 => 10,
            Self::Steim2 => 11,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MiniSeedByteOrder {
    Big,
    Little,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct WaveformSourceIdentity {
    source: SourceIdentity,
    network: String,
    station: String,
    location: String,
    channel: String,
}

impl WaveformSourceIdentity {
    /// Parses the same canonical waveform identifier accepted in a miniSEED 3 header.
    pub fn from_fdsn_source_id(value: &str) -> Result<Self, MiniSeedError> {
        parse_v3_source(value)
    }

    #[must_use]
    pub const fn source(&self) -> &SourceIdentity {
        &self.source
    }

    #[must_use]
    pub fn network(&self) -> &str {
        &self.network
    }

    #[must_use]
    pub fn station(&self) -> &str {
        &self.station
    }

    #[must_use]
    pub fn location(&self) -> &str {
        &self.location
    }

    #[must_use]
    pub fn channel(&self) -> &str {
        &self.channel
    }
}

/// What determines the timestamp resolution a record can express.
///
/// This is a property of the wire format, not of the clock that produced the
/// data. It bounds how far two adjacent records may disagree purely because of
/// how their times were written down.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TimingPrecisionBasis {
    /// miniSEED 2 BTIME only, which resolves to 0.0001 s.
    MiniSeed2FixedHeader,
    /// miniSEED 2 with Blockette 1001, refining to one microsecond.
    MiniSeed2Blockette1001,
    /// miniSEED 3, which carries a nanosecond field.
    MiniSeed3Nanosecond,
}

impl TimingPrecisionBasis {
    /// The smallest time difference this basis can represent, in nanoseconds.
    #[must_use]
    pub const fn quantum_nanos(self) -> u64 {
        match self {
            Self::MiniSeed2FixedHeader => 100_000,
            Self::MiniSeed2Blockette1001 => 1_000,
            Self::MiniSeed3Nanosecond => 1,
        }
    }
}

/// The representational timing precision of one admitted record.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct TimingPrecision {
    basis: TimingPrecisionBasis,
    quantum_nanos: u64,
    duration_rounding_nanos: u64,
}

impl TimingPrecision {
    /// Nanosecond rounding applied when the record end time is computed.
    ///
    /// The end time is `start + samples / rate` evaluated in integer
    /// nanoseconds, so it carries at most one nanosecond of rounding. A sample
    /// rate that is not exactly representable would add more, but a changed or
    /// inexact rate is caught separately by the rate-continuity check rather
    /// than being absorbed into a timing allowance.
    pub const DURATION_ROUNDING_NANOS: u64 = 1;

    /// Builds a precision descriptor for a basis.
    ///
    /// Public so that continuity logic in dependent crates can be tested
    /// against each wire format without constructing a full record.
    #[must_use]
    pub const fn for_basis(basis: TimingPrecisionBasis) -> Self {
        Self::new(basis)
    }

    #[must_use]
    const fn new(basis: TimingPrecisionBasis) -> Self {
        Self {
            basis,
            quantum_nanos: basis.quantum_nanos(),
            duration_rounding_nanos: Self::DURATION_ROUNDING_NANOS,
        }
    }

    /// What determines this record's resolution.
    #[must_use]
    pub const fn basis(self) -> TimingPrecisionBasis {
        self.basis
    }

    /// Smallest representable time difference, in nanoseconds.
    #[must_use]
    pub const fn quantum_nanos(self) -> u64 {
        self.quantum_nanos
    }

    /// Rounding carried by the computed end time, in nanoseconds.
    #[must_use]
    pub const fn duration_rounding_nanos(self) -> u64 {
        self.duration_rounding_nanos
    }

    /// Largest boundary residual two adjacent records may show purely from how
    /// their times are represented.
    ///
    /// This is deliberately **not** a fraction of the sample interval. A
    /// fraction scales with rate, so the same rule would allow 5 ms at 100 Hz
    /// and 500 ms at 1 Hz, hiding real data loss at low rates.
    #[must_use]
    pub const fn allowed_boundary_residual_nanos(self, next: Self) -> u64 {
        self.quantum_nanos + next.quantum_nanos + self.duration_rounding_nanos
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct MiniSeedTimingQuality {
    pub activity_flags: u8,
    pub io_clock_flags: u8,
    pub data_quality_flags: u8,
    pub timing_quality_percent: Option<u8>,
    pub blockette_1001_frame_count: Option<u8>,
    pub v3_flags: u8,
}

/// Exact miniSEED 2 header fields needed to classify a bounded decoder profile.
///
/// This contains no waveform sample value. Variable record identity and time
/// fields remain on [`MiniSeedProfileInspection`]; these fields describe the
/// framing, rate, timing-correction, and extension topology of the record.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct MiniSeed2ProfileFields {
    pub fixed_header_bytes: usize,
    pub data_offset_bytes: usize,
    pub first_blockette_offset_bytes: usize,
    pub blockette_count: usize,
    pub blockette_types: Vec<u16>,
    pub sample_rate_factor: i16,
    pub sample_rate_multiplier: i16,
    pub time_correction_units_100_microseconds: i32,
    pub blockette_1000_word_order: u8,
    pub blockette_1000_record_length_exponent: u8,
    pub blockette_1000_reserved: u8,
    pub blockette_1001_microsecond_correction: Option<i8>,
    pub blockette_1001_reserved: Option<u8>,
}

/// Strict header-only profile inspection for one complete miniSEED record.
///
/// The same bounded preflight used before production decode validates the
/// complete record and every downstream header field, but the reviewed sample
/// decoder is never invoked. The raw digest is an immutable identity, not a
/// decoded amplitude observation.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct MiniSeedProfileInspection {
    pub inspection_identity: &'static str,
    pub parser_identity: &'static str,
    pub version: MiniSeedVersion,
    pub raw_sha256: ContentHash,
    pub record_length_bytes: usize,
    pub source: WaveformSourceIdentity,
    pub start_time_utc: UtcTimestamp,
    pub expected_next_sample_time_utc: UtcTimestamp,
    pub applied_time_correction_nanos: i64,
    pub wire_sample_rate: f64,
    pub effective_sample_rate_hz: f64,
    pub sample_count: usize,
    pub encoding: MiniSeedEncoding,
    pub byte_order: MiniSeedByteOrder,
    pub timing_quality: MiniSeedTimingQuality,
    pub sequence_number: Option<String>,
    pub data_quality_indicator: Option<char>,
    pub publication_version: Option<u8>,
    pub extra_headers_sha256: Option<ContentHash>,
    pub mini_seed_2: Option<MiniSeed2ProfileFields>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "sample_type", content = "values", rename_all = "snake_case")]
pub enum MiniSeedSamples {
    Integer(Vec<i32>),
    Float32(Vec<f32>),
    Float64(Vec<f64>),
}

impl MiniSeedSamples {
    #[must_use]
    pub fn len(&self) -> usize {
        match self {
            Self::Integer(values) => values.len(),
            Self::Float32(values) => values.len(),
            Self::Float64(values) => values.len(),
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AdmittedMiniSeedRecord {
    parser_identity: &'static str,
    version: MiniSeedVersion,
    raw_record: Box<[u8]>,
    raw_sha256: ContentHash,
    source: WaveformSourceIdentity,
    start_time_utc: UtcTimestamp,
    expected_next_sample_time_utc: UtcTimestamp,
    applied_time_correction_nanos: i64,
    wire_sample_rate: f64,
    effective_sample_rate_hz: f64,
    encoding: MiniSeedEncoding,
    byte_order: MiniSeedByteOrder,
    timing_quality: MiniSeedTimingQuality,
    sequence_number: Option<String>,
    data_quality_indicator: Option<char>,
    publication_version: Option<u8>,
    extra_headers: Option<String>,
    /// Value-free exact profile identity retained from the admission
    /// preflight. It is deliberately skipped from the legacy serialized
    /// record shape; downstream products read it through the typed accessor.
    #[serde(skip)]
    normalized_header_profile_sha256: ContentHash,
    samples: MiniSeedSamples,
}

impl AdmittedMiniSeedRecord {
    /// Exact selected decoder and project preflight identity.
    #[must_use]
    pub const fn parser_identity(&self) -> &'static str {
        self.parser_identity
    }

    /// The representational timing precision this record carries.
    #[must_use]
    pub const fn timing_precision(&self) -> TimingPrecision {
        let basis = match self.version {
            MiniSeedVersion::V3 => TimingPrecisionBasis::MiniSeed3Nanosecond,
            MiniSeedVersion::V2 => {
                if self.timing_quality.blockette_1001_frame_count.is_some() {
                    TimingPrecisionBasis::MiniSeed2Blockette1001
                } else {
                    TimingPrecisionBasis::MiniSeed2FixedHeader
                }
            }
        };
        TimingPrecision::new(basis)
    }

    #[must_use]
    pub const fn version(&self) -> MiniSeedVersion {
        self.version
    }

    #[must_use]
    pub fn raw_record(&self) -> &[u8] {
        &self.raw_record
    }

    #[must_use]
    pub const fn raw_sha256(&self) -> ContentHash {
        self.raw_sha256
    }

    #[must_use]
    pub const fn source(&self) -> &WaveformSourceIdentity {
        &self.source
    }

    #[must_use]
    pub const fn start_time_utc(&self) -> UtcTimestamp {
        self.start_time_utc
    }

    #[must_use]
    pub const fn expected_next_sample_time_utc(&self) -> UtcTimestamp {
        self.expected_next_sample_time_utc
    }

    #[must_use]
    pub const fn effective_sample_rate_hz(&self) -> f64 {
        self.effective_sample_rate_hz
    }

    #[must_use]
    pub const fn wire_sample_rate(&self) -> f64 {
        self.wire_sample_rate
    }

    #[must_use]
    pub const fn applied_time_correction_nanos(&self) -> i64 {
        self.applied_time_correction_nanos
    }

    #[must_use]
    pub const fn encoding(&self) -> MiniSeedEncoding {
        self.encoding
    }

    #[must_use]
    pub const fn byte_order(&self) -> MiniSeedByteOrder {
        self.byte_order
    }

    #[must_use]
    pub const fn timing_quality(&self) -> MiniSeedTimingQuality {
        self.timing_quality
    }

    #[must_use]
    pub fn sequence_number(&self) -> Option<&str> {
        self.sequence_number.as_deref()
    }

    #[must_use]
    pub const fn data_quality_indicator(&self) -> Option<char> {
        self.data_quality_indicator
    }

    #[must_use]
    pub const fn publication_version(&self) -> Option<u8> {
        self.publication_version
    }

    #[must_use]
    pub fn extra_headers(&self) -> Option<&str> {
        self.extra_headers.as_deref()
    }

    /// Domain-separated identity of the normalized miniSEED header profile.
    ///
    /// This is computed by the strict admission preflight before sample
    /// decoding. Variable source, sequence, sample-time, sample-count, and
    /// payload fields are excluded by the registered profile contract.
    #[must_use]
    pub const fn normalized_header_profile_sha256(&self) -> ContentHash {
        self.normalized_header_profile_sha256
    }

    #[must_use]
    pub const fn samples(&self) -> &MiniSeedSamples {
        &self.samples
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct RawTime {
    year: u16,
    day: u16,
    hour: u8,
    minute: u8,
    second: u8,
    nanosecond: u32,
}

#[derive(Debug)]
struct Preflight {
    version: MiniSeedVersion,
    source: WaveformSourceIdentity,
    raw_time: RawTime,
    start_time_utc: UtcTimestamp,
    applied_time_correction_nanos: i64,
    wire_sample_rate: f64,
    effective_sample_rate_hz: f64,
    decoder_sample_rate_crosscheck: Option<f64>,
    record_length: usize,
    data_offset: usize,
    sample_count: usize,
    encoding: MiniSeedEncoding,
    byte_order: MiniSeedByteOrder,
    timing_quality: MiniSeedTimingQuality,
    sequence_number: Option<String>,
    data_quality_indicator: Option<char>,
    publication_version: Option<u8>,
    extra_headers: Option<String>,
    mini_seed_2: Option<MiniSeed2ProfileFields>,
}

/// The immutable field order and names used by the EXP-0015 normalized
/// header-profile digest. Keep this representation byte-compatible with the
/// original public qualification artifact.
#[derive(Clone, Debug, PartialEq, Serialize)]
struct NormalizedHeaderProfileFields {
    mini_seed_version: MiniSeedVersion,
    data_quality_indicator: Option<char>,
    encoding: MiniSeedEncoding,
    encoding_code: u8,
    byte_order: MiniSeedByteOrder,
    record_length_bytes: usize,
    wire_sample_rate: f64,
    effective_sample_rate_hz: f64,
    applied_time_correction_nanos: i64,
    mini_seed_2: Option<MiniSeed2ProfileFields>,
    activity_flags: u8,
    io_clock_flags: u8,
    data_quality_flags: u8,
    v3_flags: u8,
    publication_version: Option<u8>,
    extra_headers_present: bool,
}

impl NormalizedHeaderProfileFields {
    fn from_preflight(value: &Preflight) -> Self {
        Self {
            mini_seed_version: value.version,
            data_quality_indicator: value.data_quality_indicator,
            encoding: value.encoding,
            encoding_code: value.encoding.code(),
            byte_order: value.byte_order,
            record_length_bytes: value.record_length,
            wire_sample_rate: value.wire_sample_rate,
            effective_sample_rate_hz: value.effective_sample_rate_hz,
            applied_time_correction_nanos: value.applied_time_correction_nanos,
            mini_seed_2: value.mini_seed_2.clone(),
            activity_flags: value.timing_quality.activity_flags,
            io_clock_flags: value.timing_quality.io_clock_flags,
            data_quality_flags: value.timing_quality.data_quality_flags,
            v3_flags: value.timing_quality.v3_flags,
            publication_version: value.publication_version,
            extra_headers_present: value.extra_headers.is_some(),
        }
    }

    fn from_inspection(value: &MiniSeedProfileInspection) -> Self {
        Self {
            mini_seed_version: value.version,
            data_quality_indicator: value.data_quality_indicator,
            encoding: value.encoding,
            encoding_code: value.encoding.code(),
            byte_order: value.byte_order,
            record_length_bytes: value.record_length_bytes,
            wire_sample_rate: value.wire_sample_rate,
            effective_sample_rate_hz: value.effective_sample_rate_hz,
            applied_time_correction_nanos: value.applied_time_correction_nanos,
            mini_seed_2: value.mini_seed_2.clone(),
            activity_flags: value.timing_quality.activity_flags,
            io_clock_flags: value.timing_quality.io_clock_flags,
            data_quality_flags: value.timing_quality.data_quality_flags,
            v3_flags: value.timing_quality.v3_flags,
            publication_version: value.publication_version,
            extra_headers_present: value.extra_headers_sha256.is_some(),
        }
    }
}

fn normalized_header_profile_hash(
    value: &NormalizedHeaderProfileFields,
) -> Result<ContentHash, MiniSeedError> {
    let encoded = serde_json::to_vec(value).map_err(|_| {
        invalid_field(
            "normalized_header_profile",
            "registered profile fields could not be serialized",
        )
    })?;
    let mut hasher = Sha256::new();
    hasher.update(NORMALIZED_HEADER_PROFILE_HASH_DOMAIN);
    hasher.update(encoded);
    Ok(ContentHash::from_bytes(hasher.finalize().into()))
}

/// Computes the exact value-free normalized header profile used by the
/// EXP-0015 inventory and EXP-0016 public qualification.
pub fn normalized_miniseed_header_profile_sha256(
    inspection: &MiniSeedProfileInspection,
) -> Result<ContentHash, MiniSeedError> {
    normalized_header_profile_hash(&NormalizedHeaderProfileFields::from_inspection(inspection))
}

/// Reads the record length that a candidate record declares for itself.
///
/// [`admit_miniseed`] requires a slice holding exactly one record and rejects
/// trailing bytes, so a caller walking a multi-record file must learn each
/// record's length before slicing it. This reads only the header fields that
/// carry the length — Blockette 1000 for version 2, the variable-length header
/// fields for version 3 — and performs no decoding.
///
/// `bytes` may extend beyond the first record. The returned length is what the
/// record claims; it is not evidence that many bytes are present or valid.
pub fn declared_record_length(bytes: &[u8]) -> Result<usize, MiniSeedError> {
    if bytes.is_empty() {
        return Err(MiniSeedError::Empty);
    }
    if bytes.get(..3) == Some(b"MS\x03") {
        require_length(bytes, V3_HEADER_BYTES)?;
        let sid_length = usize::from(bytes[33]);
        let extra_length = usize::from(read_u16_le(bytes, 34)?);
        let data_length = usize::try_from(read_u32_le(bytes, 36)?)
            .map_err(|_| invalid_field("data_length", "value is not representable"))?;
        if sid_length == 0 {
            return Err(invalid_field("source_identifier", "value is empty"));
        }
        return V3_HEADER_BYTES
            .checked_add(sid_length)
            .and_then(|value| value.checked_add(extra_length))
            .and_then(|value| value.checked_add(data_length))
            .ok_or_else(|| invalid_field("record_length", "length arithmetic overflowed"));
    }

    require_length(bytes, V2_HEADER_BYTES)?;
    if !bytes[..6].iter().all(u8::is_ascii_digit)
        || !matches!(bytes[6], b'D' | b'R' | b'Q' | b'M')
        || bytes[7] != b' '
    {
        return Err(MiniSeedError::UnrecognizedFormat);
    }
    let blockette_count = usize::from(bytes[39]);
    let data_offset = usize::from(read_u16_be(bytes, 44)?);
    let first_blockette = usize::from(read_u16_be(bytes, 46)?);
    if !(V2_HEADER_BYTES..=bytes.len()).contains(&data_offset) {
        return Err(invalid_field(
            "data_offset",
            "value is outside the available bytes",
        ));
    }
    Ok(walk_v2_blockettes(bytes, first_blockette, blockette_count, data_offset)?.record_length)
}

/// Strictly inspects one complete record without decoding waveform samples.
///
/// This executes the same bounded header preflight that guards
/// [`admit_miniseed`], including complete-record length, identity, rate, time,
/// blockette, sample-capacity, CRC, and resource checks. It deliberately stops
/// before `miniseed-rs::decode` and returns no amplitude value.
pub fn inspect_miniseed_profile(
    bytes: &[u8],
    limits: MiniSeedLimits,
) -> Result<MiniSeedProfileInspection, MiniSeedError> {
    if bytes.is_empty() {
        return Err(MiniSeedError::Empty);
    }
    if bytes.len() > limits.max_record_bytes {
        return Err(MiniSeedError::RecordTooLarge {
            actual: bytes.len(),
            maximum: limits.max_record_bytes,
        });
    }
    let preflight = if bytes.get(..3) == Some(b"MS\x03") {
        preflight_v3(bytes, limits)?
    } else {
        preflight_v2(bytes, limits)?
    };
    let expected_next_sample_time_utc = expected_next_sample_time(
        preflight.start_time_utc,
        preflight.sample_count,
        preflight.effective_sample_rate_hz,
    )?;
    let raw_sha256 = ContentHash::from_bytes(Sha256::digest(bytes).into());
    let extra_headers_sha256 = preflight
        .extra_headers
        .as_deref()
        .map(|value| ContentHash::from_bytes(Sha256::digest(value.as_bytes()).into()));
    Ok(MiniSeedProfileInspection {
        inspection_identity: MINISEED_PROFILE_INSPECTION_IDENTITY,
        parser_identity: PARSER_IDENTITY,
        version: preflight.version,
        raw_sha256,
        record_length_bytes: preflight.record_length,
        source: preflight.source,
        start_time_utc: preflight.start_time_utc,
        expected_next_sample_time_utc,
        applied_time_correction_nanos: preflight.applied_time_correction_nanos,
        wire_sample_rate: preflight.wire_sample_rate,
        effective_sample_rate_hz: preflight.effective_sample_rate_hz,
        sample_count: preflight.sample_count,
        encoding: preflight.encoding,
        byte_order: preflight.byte_order,
        timing_quality: preflight.timing_quality,
        sequence_number: preflight.sequence_number,
        data_quality_indicator: preflight.data_quality_indicator,
        publication_version: preflight.publication_version,
        extra_headers_sha256,
        mini_seed_2: preflight.mini_seed_2,
    })
}

/// Validates one complete waveform record and decodes its samples. The current
/// Steim path uses bounded project-owned decoding; other encodings retain the
/// guarded dependency decoder and header cross-checks.
pub fn admit_miniseed(
    bytes: &[u8],
    limits: MiniSeedLimits,
) -> Result<AdmittedMiniSeedRecord, MiniSeedError> {
    admit_miniseed_with_profile(bytes, limits, MiniSeedAdmissionProfile::CurrentV2)
}

/// Explicit parser selection for reproducing earlier evidence without changing
/// the current production default or the original record bytes.
pub fn admit_miniseed_with_profile(
    bytes: &[u8],
    limits: MiniSeedLimits,
    profile: MiniSeedAdmissionProfile,
) -> Result<AdmittedMiniSeedRecord, MiniSeedError> {
    if bytes.is_empty() {
        return Err(MiniSeedError::Empty);
    }
    if bytes.len() > limits.max_record_bytes {
        return Err(MiniSeedError::RecordTooLarge {
            actual: bytes.len(),
            maximum: limits.max_record_bytes,
        });
    }

    let preflight = if bytes.get(..3) == Some(b"MS\x03") {
        preflight_v3(bytes, limits)?
    } else {
        preflight_v2(bytes, limits)?
    };
    let samples = if profile == MiniSeedAdmissionProfile::CurrentV2
        && matches!(
            preflight.encoding,
            MiniSeedEncoding::Steim1 | MiniSeedEncoding::Steim2
        ) {
        // The bounded project header parser and CRC checks above are authoritative
        // for this path. Do not invoke the faulty dependency decoder first: its
        // signed accumulation can panic before a correction could be applied.
        MiniSeedSamples::Integer(steim::decode(
            &bytes[preflight.data_offset..],
            preflight.sample_count,
            preflight.encoding,
            preflight.byte_order,
        )?)
    } else {
        let decoded = guarded_decode(|| miniseed_rs::decode(bytes))?;
        validate_decoded(&preflight, &decoded)?;
        convert_samples(decoded.samples)?
    };
    let normalized_header_profile_sha256 =
        normalized_header_profile_hash(&NormalizedHeaderProfileFields::from_preflight(&preflight))?;
    let expected_next_sample_time_utc = expected_next_sample_time(
        preflight.start_time_utc,
        preflight.sample_count,
        preflight.effective_sample_rate_hz,
    )?;
    let raw_sha256 = ContentHash::from_bytes(Sha256::digest(bytes).into());

    Ok(AdmittedMiniSeedRecord {
        parser_identity: profile.parser_identity(),
        version: preflight.version,
        raw_record: bytes.to_vec().into_boxed_slice(),
        raw_sha256,
        source: preflight.source,
        start_time_utc: preflight.start_time_utc,
        expected_next_sample_time_utc,
        applied_time_correction_nanos: preflight.applied_time_correction_nanos,
        wire_sample_rate: preflight.wire_sample_rate,
        effective_sample_rate_hz: preflight.effective_sample_rate_hz,
        encoding: preflight.encoding,
        byte_order: preflight.byte_order,
        timing_quality: preflight.timing_quality,
        sequence_number: preflight.sequence_number,
        data_quality_indicator: preflight.data_quality_indicator,
        publication_version: preflight.publication_version,
        extra_headers: preflight.extra_headers,
        normalized_header_profile_sha256,
        samples,
    })
}

/// Admits a SeedLink data frame only when its declared payload format agrees
/// with the strictly decoded miniSEED version.
pub fn admit_seedlink_waveform(
    frame: &ExactSeedLinkFrame,
    limits: MiniSeedLimits,
) -> Result<AdmittedMiniSeedRecord, MiniSeedError> {
    admit_seedlink_waveform_with_profile(frame, limits, MiniSeedAdmissionProfile::CurrentV2)
}

/// Replays a selected decoder generation while retaining exact transport bytes.
pub fn admit_seedlink_waveform_with_profile(
    frame: &ExactSeedLinkFrame,
    limits: MiniSeedLimits,
    profile: MiniSeedAdmissionProfile,
) -> Result<AdmittedMiniSeedRecord, MiniSeedError> {
    if frame.subformat() != SeedLinkPayloadSubformat::Data {
        return Err(MiniSeedError::NotWaveformPayload {
            reason: "subformat is not data",
        });
    }
    let declared = match frame.format() {
        SeedLinkPayloadFormat::MiniSeed2 => MiniSeedVersion::V2,
        SeedLinkPayloadFormat::MiniSeed3 => MiniSeedVersion::V3,
        _ => {
            return Err(MiniSeedError::NotWaveformPayload {
                reason: "format is not miniSEED 2 or 3",
            });
        }
    };
    let admitted = admit_miniseed_with_profile(frame.payload(), limits, profile)?;
    if admitted.version() != declared {
        return Err(MiniSeedError::DeclaredVersionMismatch {
            declared: version_label(declared),
            decoded: version_label(admitted.version()),
        });
    }
    Ok(admitted)
}

const fn version_label(version: MiniSeedVersion) -> &'static str {
    match version {
        MiniSeedVersion::V2 => "2",
        MiniSeedVersion::V3 => "3",
    }
}

fn guarded_decode<F>(decode: F) -> Result<MseedRecord, MiniSeedError>
where
    F: FnOnce() -> miniseed_rs::Result<MseedRecord>,
{
    catch_unwind(AssertUnwindSafe(decode))
        .map_err(|_| MiniSeedError::DecoderPanicked)?
        .map_err(|error| MiniSeedError::DecoderRejected {
            reason: error.to_string(),
        })
}

fn preflight_v3(bytes: &[u8], limits: MiniSeedLimits) -> Result<Preflight, MiniSeedError> {
    require_length(bytes, V3_HEADER_BYTES)?;
    let raw_time = RawTime {
        year: read_u16_le(bytes, 8)?,
        day: read_u16_le(bytes, 10)?,
        hour: bytes[12],
        minute: bytes[13],
        second: bytes[14],
        nanosecond: read_u32_le(bytes, 4)?,
    };
    let encoding = MiniSeedEncoding::from_code(bytes[15])?;
    let wire_sample_rate = f64::from_le_bytes(
        bytes[16..24]
            .try_into()
            .map_err(|_| invalid_field("sample_rate", "field is truncated"))?,
    );
    let effective_sample_rate_hz = effective_v3_rate(wire_sample_rate)?;
    let sample_count = usize::try_from(read_u32_le(bytes, 24)?)
        .map_err(|_| invalid_field("sample_count", "value is not representable"))?;
    validate_sample_count(sample_count, limits)?;

    let sid_length = usize::from(bytes[33]);
    let extra_length = usize::from(read_u16_le(bytes, 34)?);
    let data_length = usize::try_from(read_u32_le(bytes, 36)?)
        .map_err(|_| invalid_field("data_length", "value is not representable"))?;
    if sid_length == 0 {
        return Err(invalid_field("source_identifier", "value is empty"));
    }
    if extra_length > limits.max_extra_headers_bytes {
        return Err(invalid_field(
            "extra_headers",
            "length exceeds configured bound",
        ));
    }
    let total_length = V3_HEADER_BYTES
        .checked_add(sid_length)
        .and_then(|value| value.checked_add(extra_length))
        .and_then(|value| value.checked_add(data_length))
        .ok_or_else(|| invalid_field("record_length", "length arithmetic overflowed"))?;
    if bytes.len() < total_length {
        return Err(MiniSeedError::Truncated {
            expected: total_length,
            actual: bytes.len(),
        });
    }
    if bytes.len() > total_length {
        return Err(MiniSeedError::TrailingBytes {
            expected: total_length,
            actual: bytes.len(),
        });
    }
    if !miniseed_rs::crc::verify_v3_crc(bytes) {
        return Err(MiniSeedError::CrcMismatch);
    }

    let sid_end = V3_HEADER_BYTES
        .checked_add(sid_length)
        .ok_or_else(|| invalid_field("source_identifier", "length overflowed"))?;
    let extra_end = sid_end
        .checked_add(extra_length)
        .ok_or_else(|| invalid_field("extra_headers", "length overflowed"))?;
    let sid = std::str::from_utf8(&bytes[V3_HEADER_BYTES..sid_end])
        .map_err(|_| invalid_field("source_identifier", "value is not ASCII"))?;
    let source = parse_v3_source(sid)?;
    let extra_headers = parse_extra_headers(&bytes[sid_end..extra_end])?;
    validate_sample_capacity(encoding, sample_count, data_length, true)?;
    let start_time_utc = raw_time_to_utc(raw_time, 0)?;

    Ok(Preflight {
        version: MiniSeedVersion::V3,
        source,
        raw_time,
        start_time_utc,
        applied_time_correction_nanos: 0,
        wire_sample_rate,
        effective_sample_rate_hz,
        decoder_sample_rate_crosscheck: Some(wire_sample_rate),
        record_length: total_length,
        data_offset: extra_end,
        sample_count,
        encoding,
        byte_order: if matches!(
            encoding,
            MiniSeedEncoding::Steim1 | MiniSeedEncoding::Steim2
        ) {
            MiniSeedByteOrder::Big
        } else {
            MiniSeedByteOrder::Little
        },
        timing_quality: MiniSeedTimingQuality {
            activity_flags: 0,
            io_clock_flags: 0,
            data_quality_flags: 0,
            timing_quality_percent: None,
            blockette_1001_frame_count: None,
            v3_flags: bytes[3],
        },
        sequence_number: None,
        data_quality_indicator: None,
        publication_version: Some(bytes[32]),
        extra_headers,
        mini_seed_2: None,
    })
}

fn parse_extra_headers(bytes: &[u8]) -> Result<Option<String>, MiniSeedError> {
    if bytes.is_empty() {
        return Ok(None);
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| invalid_field("extra_headers", "value is not UTF-8"))?;
    let value: serde_json::Value = serde_json::from_str(text)
        .map_err(|_| invalid_field("extra_headers", "value is not valid JSON"))?;
    if !value.is_object() {
        return Err(invalid_field(
            "extra_headers",
            "top-level JSON value is not an object",
        ));
    }
    Ok(Some(text.to_owned()))
}

#[derive(Debug)]
struct V2Blockettes {
    encoding_code: u8,
    byte_order: MiniSeedByteOrder,
    record_length: usize,
    record_length_exponent: u8,
    word_order: u8,
    blockette_1000_reserved: u8,
    blockette_types: Vec<u16>,
    sample_rate_override: Option<f64>,
    timing_quality_percent: Option<u8>,
    microsecond_correction: i8,
    blockette_1001_reserved: Option<u8>,
    frame_count: Option<u8>,
}

fn preflight_v2(bytes: &[u8], limits: MiniSeedLimits) -> Result<Preflight, MiniSeedError> {
    require_length(bytes, V2_HEADER_BYTES)?;
    if !bytes[..6].iter().all(u8::is_ascii_digit)
        || !matches!(bytes[6], b'D' | b'R' | b'Q' | b'M')
        || bytes[7] != b' '
    {
        return Err(MiniSeedError::UnrecognizedFormat);
    }

    let sequence_number = std::str::from_utf8(&bytes[..6])
        .map_err(|_| invalid_field("sequence_number", "value is not ASCII"))?
        .to_owned();
    let source = parse_v2_source(bytes)?;
    let raw_time = RawTime {
        year: read_u16_be(bytes, 20)?,
        day: read_u16_be(bytes, 22)?,
        hour: bytes[24],
        minute: bytes[25],
        second: bytes[26],
        nanosecond: u32::from(read_u16_be(bytes, 28)?)
            .checked_mul(100_000)
            .ok_or_else(|| invalid_field("fraction", "nanosecond conversion overflowed"))?,
    };
    let sample_count = usize::from(read_u16_be(bytes, 30)?);
    validate_sample_count(sample_count, limits)?;
    let sample_rate_factor = i16::from_be_bytes([bytes[32], bytes[33]]);
    let sample_rate_multiplier = i16::from_be_bytes([bytes[34], bytes[35]]);
    let activity_flags = bytes[36];
    let io_clock_flags = bytes[37];
    let data_quality_flags = bytes[38];
    let blockette_count = usize::from(bytes[39]);
    let time_correction = i32::from_be_bytes([bytes[40], bytes[41], bytes[42], bytes[43]]);
    let data_offset = usize::from(read_u16_be(bytes, 44)?);
    let first_blockette = usize::from(read_u16_be(bytes, 46)?);
    if !(V2_HEADER_BYTES..=bytes.len()).contains(&data_offset) {
        return Err(invalid_field(
            "data_offset",
            "value is outside the complete record",
        ));
    }
    let blockettes = walk_v2_blockettes(bytes, first_blockette, blockette_count, data_offset)?;
    if bytes.len() < blockettes.record_length {
        return Err(MiniSeedError::Truncated {
            expected: blockettes.record_length,
            actual: bytes.len(),
        });
    }
    if bytes.len() > blockettes.record_length {
        return Err(MiniSeedError::TrailingBytes {
            expected: blockettes.record_length,
            actual: bytes.len(),
        });
    }
    if data_offset > blockettes.record_length {
        return Err(invalid_field(
            "data_offset",
            "value exceeds the Blockette 1000 record length",
        ));
    }

    let encoding = MiniSeedEncoding::from_code(blockettes.encoding_code)?;
    let data_length = blockettes.record_length - data_offset;
    if matches!(
        encoding,
        MiniSeedEncoding::Steim1 | MiniSeedEncoding::Steim2
    ) && !data_offset.is_multiple_of(64)
    {
        return Err(invalid_field(
            "data_offset",
            "Steim data does not begin on a 64-byte boundary",
        ));
    }
    validate_sample_capacity(encoding, sample_count, data_length, false)?;

    let fixed_header_rate = compute_v2_sample_rate(sample_rate_factor, sample_rate_multiplier);
    let (wire_sample_rate, decoder_sample_rate_crosscheck) =
        if let Some(override_rate) = blockettes.sample_rate_override {
            (override_rate, None)
        } else {
            let rate = fixed_header_rate?;
            (rate, Some(rate))
        };
    let effective_sample_rate_hz = require_positive_rate(wire_sample_rate)?;

    let fixed_correction_nanos = if activity_flags & 0x02 == 0 {
        i64::from(time_correction)
            .checked_mul(100_000)
            .ok_or_else(|| invalid_field("time_correction", "value overflowed nanoseconds"))?
    } else {
        0
    };
    let microsecond_nanos = i64::from(blockettes.microsecond_correction)
        .checked_mul(1_000)
        .ok_or_else(|| invalid_field("microsecond_correction", "value overflowed"))?;
    let applied_time_correction_nanos = fixed_correction_nanos
        .checked_add(microsecond_nanos)
        .ok_or_else(|| invalid_field("time_correction", "combined value overflowed"))?;
    let start_time_utc = raw_time_to_utc(raw_time, applied_time_correction_nanos)?;

    Ok(Preflight {
        version: MiniSeedVersion::V2,
        source,
        raw_time,
        start_time_utc,
        applied_time_correction_nanos,
        wire_sample_rate,
        effective_sample_rate_hz,
        decoder_sample_rate_crosscheck,
        record_length: blockettes.record_length,
        data_offset,
        sample_count,
        encoding,
        byte_order: blockettes.byte_order,
        timing_quality: MiniSeedTimingQuality {
            activity_flags,
            io_clock_flags,
            data_quality_flags,
            timing_quality_percent: blockettes.timing_quality_percent,
            blockette_1001_frame_count: blockettes.frame_count,
            v3_flags: 0,
        },
        sequence_number: Some(sequence_number),
        data_quality_indicator: Some(char::from(bytes[6])),
        publication_version: None,
        extra_headers: None,
        mini_seed_2: Some(MiniSeed2ProfileFields {
            fixed_header_bytes: V2_HEADER_BYTES,
            data_offset_bytes: data_offset,
            first_blockette_offset_bytes: first_blockette,
            blockette_count,
            blockette_types: blockettes.blockette_types,
            sample_rate_factor,
            sample_rate_multiplier,
            time_correction_units_100_microseconds: time_correction,
            blockette_1000_word_order: blockettes.word_order,
            blockette_1000_record_length_exponent: blockettes.record_length_exponent,
            blockette_1000_reserved: blockettes.blockette_1000_reserved,
            blockette_1001_microsecond_correction: blockettes
                .timing_quality_percent
                .map(|_| blockettes.microsecond_correction),
            blockette_1001_reserved: blockettes.blockette_1001_reserved,
        }),
    })
}

fn walk_v2_blockettes(
    bytes: &[u8],
    first_offset: usize,
    declared_count: usize,
    data_offset: usize,
) -> Result<V2Blockettes, MiniSeedError> {
    if declared_count == 0 || declared_count > MAX_BLOCKETTES {
        return Err(MiniSeedError::InvalidBlocketteChain {
            reason: "declared count is zero or exceeds 64",
        });
    }
    if !(V2_HEADER_BYTES..data_offset).contains(&first_offset) {
        return Err(MiniSeedError::InvalidBlocketteChain {
            reason: "first offset is outside the blockette area",
        });
    }

    let mut offset = first_offset;
    let mut b1000: Option<(u8, MiniSeedByteOrder, usize)> = None;
    let mut record_length_exponent = None;
    let mut word_order = None;
    let mut blockette_1000_reserved = None;
    let mut blockette_types = Vec::with_capacity(declared_count);
    let mut sample_rate_override = None;
    let mut timing_quality_percent = None;
    let mut microsecond_correction = 0_i8;
    let mut blockette_1001_reserved = None;
    let mut frame_count = None;
    for index in 0..declared_count {
        require_blockette_bytes(bytes, offset, 4, data_offset)?;
        let blockette_type = read_u16_be(bytes, offset)?;
        let next_offset = usize::from(read_u16_be(bytes, offset + 2)?);
        blockette_types.push(blockette_type);
        match blockette_type {
            1000 => {
                if b1000.is_some() {
                    return Err(MiniSeedError::InvalidBlocketteChain {
                        reason: "Blockette 1000 appears more than once",
                    });
                }
                require_blockette_bytes(bytes, offset, 8, data_offset)?;
                let byte_order = match bytes[offset + 5] {
                    0 => MiniSeedByteOrder::Little,
                    1 => MiniSeedByteOrder::Big,
                    _ => {
                        return Err(invalid_field(
                            "byte_order",
                            "Blockette 1000 value is not 0 or 1",
                        ));
                    }
                };
                let power = u32::from(bytes[offset + 6]);
                let record_length = 1_usize
                    .checked_shl(power)
                    .ok_or_else(|| invalid_field("record_length", "power is not representable"))?;
                b1000 = Some((bytes[offset + 4], byte_order, record_length));
                record_length_exponent = Some(bytes[offset + 6]);
                word_order = Some(bytes[offset + 5]);
                blockette_1000_reserved = Some(bytes[offset + 7]);
            }
            100 => {
                if sample_rate_override.is_some() {
                    return Err(MiniSeedError::InvalidBlocketteChain {
                        reason: "Blockette 100 appears more than once",
                    });
                }
                require_blockette_bytes(bytes, offset, 12, data_offset)?;
                let value = f32::from_be_bytes(
                    bytes[offset + 4..offset + 8]
                        .try_into()
                        .map_err(|_| invalid_field("sample_rate", "Blockette 100 is truncated"))?,
                );
                sample_rate_override = Some(require_positive_rate(f64::from(value))?);
            }
            1001 => {
                if timing_quality_percent.is_some() {
                    return Err(MiniSeedError::InvalidBlocketteChain {
                        reason: "Blockette 1001 appears more than once",
                    });
                }
                require_blockette_bytes(bytes, offset, 8, data_offset)?;
                let quality = bytes[offset + 4];
                if quality > 100 {
                    return Err(invalid_field(
                        "timing_quality",
                        "Blockette 1001 value exceeds 100 percent",
                    ));
                }
                timing_quality_percent = Some(quality);
                microsecond_correction = bytes[offset + 5].cast_signed();
                blockette_1001_reserved = Some(bytes[offset + 6]);
                frame_count = Some(bytes[offset + 7]);
            }
            _ => {}
        }

        let last = index + 1 == declared_count;
        if last && next_offset != 0 {
            return Err(MiniSeedError::InvalidBlocketteChain {
                reason: "declared final blockette has a non-zero next offset",
            });
        }
        if !last
            && (next_offset <= offset
                || next_offset < V2_HEADER_BYTES
                || next_offset >= data_offset)
        {
            return Err(MiniSeedError::InvalidBlocketteChain {
                reason: "next offset is zero, backward, cyclic, or outside the blockette area",
            });
        }
        offset = next_offset;
    }

    let (encoding_code, byte_order, record_length) =
        b1000.ok_or(MiniSeedError::MissingBlockette1000)?;
    Ok(V2Blockettes {
        encoding_code,
        byte_order,
        record_length,
        record_length_exponent: record_length_exponent
            .ok_or(MiniSeedError::MissingBlockette1000)?,
        word_order: word_order.ok_or(MiniSeedError::MissingBlockette1000)?,
        blockette_1000_reserved: blockette_1000_reserved
            .ok_or(MiniSeedError::MissingBlockette1000)?,
        blockette_types,
        sample_rate_override,
        timing_quality_percent,
        microsecond_correction,
        blockette_1001_reserved,
        frame_count,
    })
}

fn invalid_field(field: &'static str, reason: &'static str) -> MiniSeedError {
    MiniSeedError::InvalidField { field, reason }
}

fn require_length(bytes: &[u8], expected: usize) -> Result<(), MiniSeedError> {
    if bytes.len() < expected {
        return Err(MiniSeedError::Truncated {
            expected,
            actual: bytes.len(),
        });
    }
    Ok(())
}

fn require_blockette_bytes(
    bytes: &[u8],
    offset: usize,
    length: usize,
    data_offset: usize,
) -> Result<(), MiniSeedError> {
    let end = offset
        .checked_add(length)
        .ok_or(MiniSeedError::InvalidBlocketteChain {
            reason: "blockette length overflowed",
        })?;
    if end > data_offset || end > bytes.len() {
        return Err(MiniSeedError::InvalidBlocketteChain {
            reason: "blockette overlaps data or exceeds the complete record",
        });
    }
    Ok(())
}

fn read_u16_be(bytes: &[u8], offset: usize) -> Result<u16, MiniSeedError> {
    let end = offset
        .checked_add(2)
        .ok_or_else(|| invalid_field("integer", "offset overflowed"))?;
    let value: [u8; 2] = bytes
        .get(offset..end)
        .ok_or_else(|| invalid_field("integer", "field is truncated"))?
        .try_into()
        .map_err(|_| invalid_field("integer", "field length is invalid"))?;
    Ok(u16::from_be_bytes(value))
}

fn read_u16_le(bytes: &[u8], offset: usize) -> Result<u16, MiniSeedError> {
    let end = offset
        .checked_add(2)
        .ok_or_else(|| invalid_field("integer", "offset overflowed"))?;
    let value: [u8; 2] = bytes
        .get(offset..end)
        .ok_or_else(|| invalid_field("integer", "field is truncated"))?
        .try_into()
        .map_err(|_| invalid_field("integer", "field length is invalid"))?;
    Ok(u16::from_le_bytes(value))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Result<u32, MiniSeedError> {
    let end = offset
        .checked_add(4)
        .ok_or_else(|| invalid_field("integer", "offset overflowed"))?;
    let value: [u8; 4] = bytes
        .get(offset..end)
        .ok_or_else(|| invalid_field("integer", "field is truncated"))?
        .try_into()
        .map_err(|_| invalid_field("integer", "field length is invalid"))?;
    Ok(u32::from_le_bytes(value))
}

fn validate_sample_count(count: usize, limits: MiniSeedLimits) -> Result<(), MiniSeedError> {
    if count == 0 {
        return Err(invalid_field(
            "sample_count",
            "waveform admission requires at least one sample",
        ));
    }
    if count > limits.max_samples {
        return Err(MiniSeedError::TooManySamples {
            actual: count,
            maximum: limits.max_samples,
        });
    }
    Ok(())
}

fn validate_sample_capacity(
    encoding: MiniSeedEncoding,
    samples: usize,
    data_bytes: usize,
    _is_v3: bool,
) -> Result<(), MiniSeedError> {
    let possible = match encoding {
        MiniSeedEncoding::Int16 => data_bytes / 2,
        MiniSeedEncoding::Int32 | MiniSeedEncoding::Float32 => data_bytes / 4,
        MiniSeedEncoding::Float64 => data_bytes / 8,
        MiniSeedEncoding::Steim1 | MiniSeedEncoding::Steim2 => {
            if data_bytes == 0 || !data_bytes.is_multiple_of(64) {
                return Err(invalid_field(
                    "data_length",
                    "Steim payload must contain complete 64-byte frames",
                ));
            }
            let differences_per_word = if encoding == MiniSeedEncoding::Steim1 {
                4
            } else {
                7
            };
            (data_bytes / 64)
                .checked_mul(15)
                .and_then(|words| words.checked_mul(differences_per_word))
                .and_then(|differences| differences.checked_add(1))
                .ok_or_else(|| invalid_field("sample_count", "capacity arithmetic overflowed"))?
        }
    };
    if samples > possible {
        return Err(MiniSeedError::ImpossibleSampleCapacity {
            encoding: encoding.code(),
            samples,
            data_bytes,
        });
    }
    Ok(())
}

fn compute_v2_sample_rate(factor: i16, multiplier: i16) -> Result<f64, MiniSeedError> {
    if factor == 0 || multiplier == 0 {
        return Err(invalid_field(
            "sample_rate",
            "factor and multiplier must be non-zero without Blockette 100",
        ));
    }
    let factor = f64::from(factor);
    let multiplier = f64::from(multiplier);
    let rate = match (factor.is_sign_positive(), multiplier.is_sign_positive()) {
        (true, true) => factor * multiplier,
        (true, false) => -factor / multiplier,
        (false, true) => -multiplier / factor,
        (false, false) => 1.0 / (factor * multiplier),
    };
    require_positive_rate(rate)
}

fn effective_v3_rate(wire_rate: f64) -> Result<f64, MiniSeedError> {
    if !wire_rate.is_finite() || wire_rate == 0.0 {
        return Err(invalid_field(
            "sample_rate",
            "rate/period must be finite and non-zero",
        ));
    }
    let effective = if wire_rate.is_sign_positive() {
        wire_rate
    } else {
        -1.0 / wire_rate
    };
    require_positive_rate(effective)
}

fn require_positive_rate(rate: f64) -> Result<f64, MiniSeedError> {
    if !rate.is_finite() || rate <= 0.0 {
        return Err(invalid_field(
            "sample_rate",
            "effective rate must be finite and positive",
        ));
    }
    Ok(rate)
}

fn parse_v2_source(bytes: &[u8]) -> Result<WaveformSourceIdentity, MiniSeedError> {
    let station = parse_padded_code(&bytes[8..13], "station", false, 1, 5)?;
    let location = parse_padded_code(&bytes[13..15], "location", true, 0, 2)?;
    let channel = parse_padded_code(&bytes[15..18], "channel", false, 3, 3)?;
    let network = parse_padded_code(&bytes[18..20], "network", false, 1, 2)?;
    let channel_bytes = channel.as_bytes();
    let canonical = format!(
        "FDSN:{network}_{station}_{location}_{}_{}_{}",
        char::from(channel_bytes[0]),
        char::from(channel_bytes[1]),
        char::from(channel_bytes[2])
    );
    let original = format!("{network}.{station}.{location}.{channel}");
    build_source(original, canonical, network, station, location, channel)
}

fn parse_padded_code(
    bytes: &[u8],
    field: &'static str,
    allow_empty: bool,
    minimum: usize,
    maximum: usize,
) -> Result<String, MiniSeedError> {
    let first_space = bytes
        .iter()
        .position(|byte| *byte == b' ')
        .unwrap_or(bytes.len());
    if !bytes[first_space..].iter().all(|byte| *byte == b' ') {
        return Err(invalid_field(
            field,
            "padding is not trailing and unambiguous",
        ));
    }
    let value = &bytes[..first_space];
    if value.is_empty() && allow_empty {
        return Ok(String::new());
    }
    if !(minimum..=maximum).contains(&value.len())
        || !value
            .iter()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
    {
        return Err(invalid_field(
            field,
            "code length or uppercase-alphanumeric profile is invalid",
        ));
    }
    String::from_utf8(value.to_vec()).map_err(|_| invalid_field(field, "value is not valid ASCII"))
}

fn parse_v3_source(sid: &str) -> Result<WaveformSourceIdentity, MiniSeedError> {
    if sid.len() > usize::from(u8::MAX)
        || !sid.bytes().all(|byte| byte.is_ascii_graphic())
        || !sid.starts_with("FDSN:")
    {
        return Err(invalid_field(
            "source_identifier",
            "expected a bounded printable FDSN identifier",
        ));
    }
    let components: Vec<&str> = sid[5..].split('_').collect();
    if components.len() != 6 {
        return Err(invalid_field(
            "source_identifier",
            "waveform profile requires six underscore-separated components",
        ));
    }
    validate_v3_component(components[0], "network", false)?;
    validate_v3_component(components[1], "station", false)?;
    validate_v3_component(components[2], "location", true)?;
    validate_v3_component(components[3], "band", false)?;
    validate_v3_component(components[4], "source", false)?;
    validate_v3_component(components[5], "subsource", false)?;

    let network = components[0].to_owned();
    let station = components[1].to_owned();
    let location = components[2].to_owned();
    let channel = format!("{}{}{}", components[3], components[4], components[5]);
    build_source(
        sid.to_owned(),
        sid.to_owned(),
        network,
        station,
        location,
        channel,
    )
}

fn validate_v3_component(
    value: &str,
    field: &'static str,
    allow_empty: bool,
) -> Result<(), MiniSeedError> {
    if value.is_empty() && allow_empty {
        return Ok(());
    }
    if value.is_empty()
        || value.len() > 8
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
    {
        return Err(invalid_field(
            field,
            "source component is outside the uppercase-alphanumeric waveform profile",
        ));
    }
    Ok(())
}

fn build_source(
    original: String,
    canonical: String,
    network: String,
    station: String,
    location: String,
    channel: String,
) -> Result<WaveformSourceIdentity, MiniSeedError> {
    let source = SourceIdentity::new(original, canonical)
        .map_err(|_| invalid_field("source_identifier", "domain identity validation failed"))?;
    Ok(WaveformSourceIdentity {
        source,
        network,
        station,
        location,
        channel,
    })
}

fn raw_time_to_utc(raw: RawTime, correction_nanos: i64) -> Result<UtcTimestamp, MiniSeedError> {
    if raw.second == 60 {
        return Err(MiniSeedError::UnsupportedLeapSecond);
    }
    if raw.nanosecond >= 1_000_000_000 {
        return Err(invalid_field(
            "nanosecond",
            "value must be less than one second",
        ));
    }
    let date = Date::from_ordinal_date(i32::from(raw.year), raw.day)
        .map_err(|_| invalid_field("start_time", "year/day-of-year is invalid"))?;
    let time = Time::from_hms_nano(raw.hour, raw.minute, raw.second, raw.nanosecond)
        .map_err(|_| invalid_field("start_time", "clock fields are invalid"))?;
    let base = PrimitiveDateTime::new(date, time)
        .assume_utc()
        .unix_timestamp_nanos();
    let corrected = base
        .checked_add(i128::from(correction_nanos))
        .ok_or_else(|| invalid_field("start_time", "time correction overflowed"))?;
    let corrected = i64::try_from(corrected)
        .map_err(|_| invalid_field("start_time", "timestamp is outside i64 nanoseconds"))?;
    UtcTimestamp::from_unix_nanos(corrected)
        .map_err(|_| invalid_field("start_time", "timestamp is outside supported UTC range"))
}

fn expected_next_sample_time(
    start: UtcTimestamp,
    sample_count: usize,
    sample_rate_hz: f64,
) -> Result<UtcTimestamp, MiniSeedError> {
    let count = u32::try_from(sample_count)
        .map_err(|_| invalid_field("sample_count", "value exceeds the admission profile"))?;
    let duration =
        Duration::try_from_secs_f64(f64::from(count) / sample_rate_hz).map_err(|_| {
            invalid_field(
                "sample_rate",
                "sample interval is not representable as a duration",
            )
        })?;
    let rounded = i64::try_from(duration.as_nanos())
        .map_err(|_| invalid_field("sample_rate", "sample interval exceeds i64 nanoseconds"))?;
    if rounded == 0 {
        return Err(invalid_field(
            "sample_rate",
            "sample interval is not representable in nanoseconds",
        ));
    }
    let expected = start
        .unix_nanos()
        .checked_add(rounded)
        .ok_or_else(|| invalid_field("end_time", "timestamp arithmetic overflowed"))?;
    UtcTimestamp::from_unix_nanos(expected)
        .map_err(|_| invalid_field("end_time", "timestamp is outside supported UTC range"))
}

fn validate_decoded(preflight: &Preflight, decoded: &MseedRecord) -> Result<(), MiniSeedError> {
    let expected_version = match preflight.version {
        MiniSeedVersion::V2 => FormatVersion::V2,
        MiniSeedVersion::V3 => FormatVersion::V3,
    };
    if decoded.format_version != expected_version {
        return Err(MiniSeedError::DecoderMismatch { field: "version" });
    }
    if usize::try_from(decoded.record_length).ok() != Some(preflight.record_length) {
        return Err(MiniSeedError::DecoderMismatch {
            field: "record_length",
        });
    }
    if decoded.network != preflight.source.network
        || decoded.station != preflight.source.station
        || decoded.location != preflight.source.location
        || decoded.channel != preflight.source.channel
    {
        return Err(MiniSeedError::DecoderMismatch { field: "source" });
    }
    if preflight.version == MiniSeedVersion::V3
        && decoded.source_id.as_str() != preflight.source.source.original()
    {
        return Err(MiniSeedError::DecoderMismatch {
            field: "source_identifier",
        });
    }
    let decoded_time = RawTime {
        year: decoded.start_time.year,
        day: decoded.start_time.day,
        hour: decoded.start_time.hour,
        minute: decoded.start_time.minute,
        second: decoded.start_time.second,
        nanosecond: decoded.start_time.nanosecond,
    };
    if decoded_time != preflight.raw_time {
        return Err(MiniSeedError::DecoderMismatch {
            field: "start_time",
        });
    }
    if let Some(expected) = preflight.decoder_sample_rate_crosscheck
        && decoded.sample_rate.to_bits() != expected.to_bits()
    {
        return Err(MiniSeedError::DecoderMismatch {
            field: "sample_rate",
        });
    }
    if decoded.samples.len() != preflight.sample_count {
        return Err(MiniSeedError::DecoderMismatch {
            field: "sample_count",
        });
    }
    if decoded.encoding.to_code() != preflight.encoding.code() {
        return Err(MiniSeedError::DecoderMismatch { field: "encoding" });
    }
    let decoded_byte_order = match decoded.byte_order {
        miniseed_rs::ByteOrder::Big => MiniSeedByteOrder::Big,
        miniseed_rs::ByteOrder::Little => MiniSeedByteOrder::Little,
    };
    if decoded_byte_order != preflight.byte_order {
        return Err(MiniSeedError::DecoderMismatch {
            field: "byte_order",
        });
    }
    if decoded.activity_flags != preflight.timing_quality.activity_flags
        || decoded.io_clock_flags != preflight.timing_quality.io_clock_flags
        || decoded.data_quality_flags != preflight.timing_quality.data_quality_flags
        || decoded.timing_quality != preflight.timing_quality.timing_quality_percent
        || decoded.flags != preflight.timing_quality.v3_flags
    {
        return Err(MiniSeedError::DecoderMismatch { field: "quality" });
    }
    if preflight
        .sequence_number
        .as_deref()
        .is_some_and(|value| decoded.sequence_number != value)
        || preflight
            .data_quality_indicator
            .is_some_and(|value| decoded.quality != value)
        || preflight
            .publication_version
            .is_some_and(|value| decoded.publication_version != value)
    {
        return Err(MiniSeedError::DecoderMismatch {
            field: "version_specific_header",
        });
    }
    let expected_extra = preflight.extra_headers.as_deref().unwrap_or("");
    if decoded.extra_headers != expected_extra {
        return Err(MiniSeedError::DecoderMismatch {
            field: "extra_headers",
        });
    }
    Ok(())
}

fn convert_samples(samples: Samples) -> Result<MiniSeedSamples, MiniSeedError> {
    match samples {
        Samples::Int(values) => Ok(MiniSeedSamples::Integer(values)),
        Samples::Float(values) => {
            if values.iter().any(|value| !value.is_finite()) {
                return Err(MiniSeedError::NonFiniteSample);
            }
            Ok(MiniSeedSamples::Float32(values))
        }
        Samples::Double(values) => {
            if values.iter().any(|value| !value.is_finite()) {
                return Err(MiniSeedError::NonFiniteSample);
            }
            Ok(MiniSeedSamples::Float64(values))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use miniseed_rs::{EncodingFormat, MseedRecord, NanoTime, Samples, encode};

    use crate::{FrameLimits, SeedLinkProtocol, parse_exact_frame};

    use super::{
        MAX_EXTRA_HEADERS_BYTES, MiniSeedEncoding, MiniSeedError, MiniSeedLimits, MiniSeedSamples,
        MiniSeedVersion, admit_miniseed, admit_seedlink_waveform, guarded_decode,
        inspect_miniseed_profile, normalized_miniseed_header_profile_sha256,
    };

    const QUALIFIED_PROFILE_FIXTURES: [(&[u8], &str); 7] = [
        (
            include_bytes!(
                "../../../tests/fixtures/miniseed-differential/v2/records/exp0016-21da-corr96-reserved70-frame6.mseed"
            ),
            "21da2bd1c5f0b65d535c707574d4c147d82b62bb1c205c499eac29d051736b0d",
        ),
        (
            include_bytes!(
                "../../../tests/fixtures/miniseed-differential/v2/records/exp0016-6b91-corr93-reserved70-samples692.mseed"
            ),
            "6b9114cf486cc9a9c0fd4e52ab9f7be976b081a001e8ac47e8ded40fa0545766",
        ),
        (
            include_bytes!(
                "../../../tests/fixtures/miniseed-differential/v2/records/exp0016-85bb-corr00-reserved00-samples200.mseed"
            ),
            "85bb6162de57353422cddbb37556351eb98adab5b08546f763146c3f8c43b75f",
        ),
        (
            include_bytes!(
                "../../../tests/fixtures/miniseed-differential/v2/records/exp0016-85bb-corr00-reserved00-samples4.mseed"
            ),
            "85bb6162de57353422cddbb37556351eb98adab5b08546f763146c3f8c43b75f",
        ),
        (
            include_bytes!(
                "../../../tests/fixtures/miniseed-differential/v2/records/exp0016-8e93-corr91-reserved70-frame3.mseed"
            ),
            "8e934d763f98c005315ef14e3270262241721b65ab9d87e36672a7ed5d736b3b",
        ),
        (
            include_bytes!(
                "../../../tests/fixtures/miniseed-differential/v2/records/exp0016-9622-corr89-reserved70-frame2.mseed"
            ),
            "96224b7d74bfb6f2908d65452ad674a3045f4b3701c29b0c7865d69d6b4bea35",
        ),
        (
            include_bytes!(
                "../../../tests/fixtures/miniseed-differential/v2/records/exp0016-ebb1-corr94-reserved70-frame5.mseed"
            ),
            "ebb13074bd98ef7e00f832ed74870d087c000929f1207dd30a16d5bf2e27ed13",
        ),
    ];

    fn start_time() -> NanoTime {
        NanoTime {
            year: 2026,
            day: 226,
            hour: 1,
            minute: 2,
            second: 3,
            nanosecond: 400_000_000,
        }
    }

    fn valid_extra_headers() -> String {
        serde_json::json!({
            "FDSN": {
                "Time": {
                    "Quality": 95
                }
            }
        })
        .to_string()
    }

    fn valid_v2() -> Result<Vec<u8>, miniseed_rs::MseedError> {
        encode(
            &MseedRecord::new()
                .with_nslc("FR", "ABJF", "00", "HHZ")
                .with_start_time(start_time())
                .with_sample_rate(100.0)
                .with_encoding(EncodingFormat::Int32)
                .with_samples(Samples::Int(vec![1, -2, 3, -4]))
                .with_clock_locked(true)
                .with_timing_quality(95),
        )
    }

    fn valid_v3() -> Result<Vec<u8>, miniseed_rs::MseedError> {
        let mut record = MseedRecord::new_v3()
            .with_nslc("FR", "ABJF", "00", "HHZ")
            .with_start_time(start_time())
            .with_sample_rate(-0.01)
            .with_encoding(EncodingFormat::Int32)
            .with_samples(Samples::Int(vec![10, 20, 30, 40]));
        record.publication_version = 2;
        record.extra_headers = valid_extra_headers();
        encode(&record)
    }

    #[test]
    fn admitted_and_header_only_profile_identities_preserve_exp0016_qualification()
    -> Result<(), Box<dyn Error>> {
        for (bytes, expected) in QUALIFIED_PROFILE_FIXTURES {
            let inspection = inspect_miniseed_profile(bytes, MiniSeedLimits::default())?;
            assert_eq!(
                normalized_miniseed_header_profile_sha256(&inspection)?.to_hex(),
                expected
            );
            let admitted = admit_miniseed(bytes, MiniSeedLimits::default())?;
            assert_eq!(
                admitted.normalized_header_profile_sha256().to_hex(),
                expected
            );
        }
        Ok(())
    }

    fn v4_frame(format: u8, subformat: u8, payload: &[u8]) -> Result<Vec<u8>, Box<dyn Error>> {
        let station = b"FR_ABJF";
        let payload_length = u32::try_from(payload.len())?;
        let station_length = u8::try_from(station.len())?;
        let mut bytes = Vec::with_capacity(17 + station.len() + payload.len());
        bytes.extend_from_slice(b"SE");
        bytes.push(format);
        bytes.push(subformat);
        bytes.extend_from_slice(&payload_length.to_le_bytes());
        bytes.extend_from_slice(&42_u64.to_le_bytes());
        bytes.push(station_length);
        bytes.extend_from_slice(station);
        bytes.extend_from_slice(payload);
        Ok(bytes)
    }

    #[test]
    fn admits_v2_with_exact_provenance_and_expected_next_time() -> Result<(), Box<dyn Error>> {
        let bytes = valid_v2()?;
        let admitted = admit_miniseed(&bytes, MiniSeedLimits::default())?;
        assert_eq!(admitted.version(), MiniSeedVersion::V2);
        assert_eq!(admitted.raw_record(), bytes);
        assert_eq!(admitted.source().network(), "FR");
        assert_eq!(admitted.source().station(), "ABJF");
        assert_eq!(admitted.source().location(), "00");
        assert_eq!(admitted.source().channel(), "HHZ");
        assert_eq!(
            admitted.source().source().canonical(),
            "FDSN:FR_ABJF_00_H_H_Z"
        );
        assert_eq!(admitted.sequence_number(), Some("000001"));
        assert_eq!(admitted.data_quality_indicator(), Some('D'));
        assert_eq!(admitted.effective_sample_rate_hz(), 100.0);
        assert_eq!(admitted.timing_quality().timing_quality_percent, Some(95));
        assert_eq!(admitted.timing_quality().io_clock_flags & 0x20, 0x20);
        assert_eq!(
            admitted.expected_next_sample_time_utc().unix_nanos()
                - admitted.start_time_utc().unix_nanos(),
            40_000_000
        );
        assert_eq!(
            admitted.samples(),
            &MiniSeedSamples::Integer(vec![1, -2, 3, -4])
        );
        Ok(())
    }

    #[test]
    fn header_only_profile_inspection_retains_exact_framing_without_samples()
    -> Result<(), Box<dyn Error>> {
        let bytes = valid_v2()?;
        let inspected = inspect_miniseed_profile(&bytes, MiniSeedLimits::default())?;
        assert_eq!(inspected.version, MiniSeedVersion::V2);
        assert_eq!(inspected.record_length_bytes, bytes.len());
        assert_eq!(inspected.sample_count, 4);
        assert_eq!(inspected.effective_sample_rate_hz, 100.0);
        assert_eq!(inspected.data_quality_indicator, Some('D'));
        assert_eq!(inspected.timing_quality.timing_quality_percent, Some(95));
        let profile = inspected
            .mini_seed_2
            .as_ref()
            .ok_or("miniSEED 2 profile fields are missing")?;
        assert_eq!(profile.fixed_header_bytes, 48);
        assert_eq!(profile.data_offset_bytes, 64);
        assert_eq!(profile.first_blockette_offset_bytes, 48);
        assert_eq!(profile.blockette_count, 2);
        assert_eq!(profile.blockette_types, [1000, 1001]);
        assert_eq!(profile.sample_rate_factor, 100);
        assert_eq!(profile.sample_rate_multiplier, 1);
        assert_eq!(profile.time_correction_units_100_microseconds, 0);
        assert_eq!(profile.blockette_1000_word_order, 1);
        assert_eq!(profile.blockette_1000_reserved, 0);
        assert_eq!(profile.blockette_1001_microsecond_correction, Some(0));
        assert_eq!(profile.blockette_1001_reserved, Some(0));
        let serialized = serde_json::to_value(&inspected)?;
        assert!(serialized.get("samples").is_none());
        assert!(serialized.get("raw_record").is_none());
        Ok(())
    }

    #[test]
    fn admits_v3_negative_period_crc_json_and_publication_version() -> Result<(), Box<dyn Error>> {
        let bytes = valid_v3()?;
        let admitted = admit_miniseed(&bytes, MiniSeedLimits::default())?;
        let expected_extra_headers = valid_extra_headers();
        assert_eq!(admitted.version(), MiniSeedVersion::V3);
        assert_eq!(admitted.wire_sample_rate(), -0.01);
        assert_eq!(admitted.effective_sample_rate_hz(), 100.0);
        assert_eq!(admitted.publication_version(), Some(2));
        assert_eq!(
            admitted.extra_headers(),
            Some(expected_extra_headers.as_str())
        );
        assert_eq!(admitted.encoding(), MiniSeedEncoding::Int32);
        assert_eq!(
            admitted.source().source().original(),
            "FDSN:FR_ABJF_00_H_H_Z"
        );
        assert_eq!(
            admitted.expected_next_sample_time_utc().unix_nanos()
                - admitted.start_time_utc().unix_nanos(),
            40_000_000
        );
        Ok(())
    }

    #[test]
    fn seedlink_declared_format_and_data_subformat_are_enforced() -> Result<(), Box<dyn Error>> {
        let payload = valid_v3()?;
        let valid_bytes = v4_frame(b'3', b'D', &payload)?;
        let valid_frame =
            parse_exact_frame(SeedLinkProtocol::V4, &valid_bytes, FrameLimits::default())?;
        let admitted = admit_seedlink_waveform(&valid_frame, MiniSeedLimits::default())?;
        assert_eq!(admitted.version(), MiniSeedVersion::V3);

        let mismatch_bytes = v4_frame(b'2', b'D', &payload)?;
        let mismatch_frame = parse_exact_frame(
            SeedLinkProtocol::V4,
            &mismatch_bytes,
            FrameLimits::default(),
        )?;
        assert_eq!(
            admit_seedlink_waveform(&mismatch_frame, MiniSeedLimits::default()),
            Err(MiniSeedError::DeclaredVersionMismatch {
                declared: "2",
                decoded: "3"
            })
        );

        let timing_bytes = v4_frame(b'3', b'T', &payload)?;
        let timing_frame =
            parse_exact_frame(SeedLinkProtocol::V4, &timing_bytes, FrameLimits::default())?;
        assert!(matches!(
            admit_seedlink_waveform(&timing_frame, MiniSeedLimits::default()),
            Err(MiniSeedError::NotWaveformPayload { .. })
        ));
        Ok(())
    }

    #[test]
    fn v2_applies_fixed_and_blockette_microsecond_corrections_once() -> Result<(), Box<dyn Error>> {
        let bytes = valid_v2()?;
        let baseline = admit_miniseed(&bytes, MiniSeedLimits::default())?;
        let mut corrected = bytes;
        corrected[40..44].copy_from_slice(&10_i32.to_be_bytes());
        corrected[61] = (-5_i8).to_ne_bytes()[0];
        let admitted = admit_miniseed(&corrected, MiniSeedLimits::default())?;
        assert_eq!(admitted.applied_time_correction_nanos(), 995_000);
        assert_eq!(
            admitted.start_time_utc().unix_nanos() - baseline.start_time_utc().unix_nanos(),
            995_000
        );
        Ok(())
    }

    #[test]
    fn rejects_cyclic_v2_blockette_chain_before_decoder() -> Result<(), Box<dyn Error>> {
        let mut bytes = valid_v2()?;
        bytes[50..52].copy_from_slice(&48_u16.to_be_bytes());
        assert!(matches!(
            admit_miniseed(&bytes, MiniSeedLimits::default()),
            Err(MiniSeedError::InvalidBlocketteChain { .. })
        ));
        Ok(())
    }

    #[test]
    fn rejects_v2_declared_length_and_sample_capacity_faults() -> Result<(), Box<dyn Error>> {
        let bytes = valid_v2()?;
        let mut wrong_length = bytes.clone();
        wrong_length[54] = 10;
        assert_eq!(
            admit_miniseed(&wrong_length, MiniSeedLimits::default()),
            Err(MiniSeedError::Truncated {
                expected: 1024,
                actual: 512
            })
        );

        let mut impossible_samples = bytes;
        impossible_samples[30..32].copy_from_slice(&300_u16.to_be_bytes());
        assert!(matches!(
            admit_miniseed(&impossible_samples, MiniSeedLimits::default()),
            Err(MiniSeedError::ImpossibleSampleCapacity { .. })
        ));
        Ok(())
    }

    #[test]
    fn rejects_unsupported_encoding_and_leap_second_explicitly() -> Result<(), Box<dyn Error>> {
        let bytes = valid_v2()?;
        let mut unsupported = bytes.clone();
        unsupported[52] = 99;
        assert_eq!(
            admit_miniseed(&unsupported, MiniSeedLimits::default()),
            Err(MiniSeedError::UnsupportedEncoding { code: 99 })
        );

        let mut leap_second = bytes;
        leap_second[26] = 60;
        assert_eq!(
            admit_miniseed(&leap_second, MiniSeedLimits::default()),
            Err(MiniSeedError::UnsupportedLeapSecond)
        );
        Ok(())
    }

    #[test]
    fn rejects_v3_trailing_bytes_and_crc_corruption() -> Result<(), Box<dyn Error>> {
        let bytes = valid_v3()?;
        let mut trailing = bytes.clone();
        trailing.push(0);
        assert!(matches!(
            admit_miniseed(&trailing, MiniSeedLimits::default()),
            Err(MiniSeedError::TrailingBytes { .. })
        ));

        let mut corrupt = bytes;
        if let Some(last) = corrupt.last_mut() {
            *last ^= 0x01;
        }
        assert_eq!(
            admit_miniseed(&corrupt, MiniSeedLimits::default()),
            Err(MiniSeedError::CrcMismatch)
        );
        Ok(())
    }

    #[test]
    fn rejects_non_object_extra_headers_and_non_profile_sid() -> Result<(), Box<dyn Error>> {
        let mut record = MseedRecord::new_v3()
            .with_nslc("FR", "ABJF", "00", "HHZ")
            .with_start_time(start_time())
            .with_sample_rate(100.0)
            .with_samples(Samples::Int(vec![1, 2]));
        record.extra_headers = "[]".to_owned();
        let non_object = encode(&record)?;
        assert!(matches!(
            admit_miniseed(&non_object, MiniSeedLimits::default()),
            Err(MiniSeedError::InvalidField {
                field: "extra_headers",
                ..
            })
        ));

        let mut bad_sid = valid_v3()?;
        bad_sid[45] = b'f';
        miniseed_rs::crc::compute_v3_crc(&mut bad_sid);
        assert!(matches!(
            admit_miniseed(&bad_sid, MiniSeedLimits::default()),
            Err(MiniSeedError::InvalidField {
                field: "network",
                ..
            })
        ));
        Ok(())
    }

    #[test]
    fn rejects_non_finite_decoded_samples() -> Result<(), Box<dyn Error>> {
        let bytes = encode(
            &MseedRecord::new_v3()
                .with_nslc("FR", "ABJF", "00", "HHZ")
                .with_start_time(start_time())
                .with_sample_rate(100.0)
                .with_encoding(EncodingFormat::Float32)
                .with_samples(Samples::Float(vec![f32::NAN])),
        )?;
        assert_eq!(
            admit_miniseed(&bytes, MiniSeedLimits::default()),
            Err(MiniSeedError::NonFiniteSample)
        );
        Ok(())
    }

    #[test]
    fn independent_record_and_sample_limits_fail_closed() -> Result<(), Box<dyn Error>> {
        let v2 = valid_v2()?;
        let tight_record = MiniSeedLimits::new(128, 16, 0)?;
        assert_eq!(
            admit_miniseed(&v2, tight_record),
            Err(MiniSeedError::RecordTooLarge {
                actual: 512,
                maximum: 128
            })
        );

        let v3 = valid_v3()?;
        let tight_samples = MiniSeedLimits::new(1024 * 1024, 2, MAX_EXTRA_HEADERS_BYTES)?;
        assert_eq!(
            admit_miniseed(&v3, tight_samples),
            Err(MiniSeedError::TooManySamples {
                actual: 4,
                maximum: 2
            })
        );
        Ok(())
    }

    #[test]
    fn reviewed_decoder_panics_are_contained() {
        let caught = guarded_decode(|| -> miniseed_rs::Result<MseedRecord> {
            std::panic::resume_unwind(Box::new("injected decoder panic"));
        });
        assert!(matches!(caught, Err(MiniSeedError::DecoderPanicked)));
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(512))]

        #[test]
        fn arbitrary_bounded_bytes_never_escape_as_a_panic(
            bytes in proptest::collection::vec(proptest::num::u8::ANY, 0..2048)
        ) {
            let outcome = std::panic::catch_unwind(|| {
                let _admission = admit_miniseed(&bytes, MiniSeedLimits::default());
            });
            proptest::prop_assert!(outcome.is_ok());
        }
    }
}
