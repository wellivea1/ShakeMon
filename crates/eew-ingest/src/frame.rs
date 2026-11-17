use std::{ops::Range, time::Duration};

use seedlink_rs_protocol::RawFrame;
use seedlink_rs_protocol::frame::{self as protocol_frame, v3, v4};
use serde::Serialize;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::time::Instant;

use crate::{FrameError, FrameReadError};

const SEEDLINK_V3_FRAME_BYTES: usize = 520;
const SEEDLINK_V4_HEADER_BYTES: usize = 17;
const MAX_STATION_ID_BYTES: usize = u8::MAX as usize;

/// Default maximum SeedLink 4 payload accepted before allocation (1 MiB).
pub const DEFAULT_MAX_V4_PAYLOAD_BYTES: usize = 1024 * 1024;
/// Default maximum complete frame, including the largest v4 station identifier.
pub const DEFAULT_MAX_SEEDLINK_FRAME_BYTES: usize =
    SEEDLINK_V4_HEADER_BYTES + MAX_STATION_ID_BYTES + DEFAULT_MAX_V4_PAYLOAD_BYTES;

/// Explicitly negotiated SeedLink data-transfer framing.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SeedLinkProtocol {
    /// Strict de facto legacy 520-byte packet profile.
    V3,
    /// FDSN SeedLink 4 variable-length packet profile.
    V4,
}

impl SeedLinkProtocol {
    /// Stable protocol label for metrics and errors.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::V3 => "3",
            Self::V4 => "4",
        }
    }
}

/// SeedLink payload format code without erasing future extensions.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SeedLinkPayloadFormat {
    MiniSeed2,
    MiniSeed3,
    Json,
    Xml,
    /// An otherwise valid uppercase-alphanumeric extension code.
    OtherAscii(u8),
}

impl SeedLinkPayloadFormat {
    fn from_code(code: u8) -> Result<Self, FrameError> {
        if !valid_v4_code(code) {
            return Err(FrameError::InvalidV4Code {
                field: "format",
                value: code,
            });
        }
        Ok(match code {
            b'2' => Self::MiniSeed2,
            b'3' => Self::MiniSeed3,
            b'J' => Self::Json,
            b'X' => Self::Xml,
            other => Self::OtherAscii(other),
        })
    }

    fn dependency_known(self) -> bool {
        !matches!(self, Self::OtherAscii(_))
    }
}

/// SeedLink payload subformat code without erasing future extensions.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SeedLinkPayloadSubformat {
    Data,
    Event,
    Calibration,
    Timing,
    Log,
    Opaque,
    Info,
    InfoError,
    /// An otherwise valid uppercase-alphanumeric extension code.
    OtherAscii(u8),
}

impl SeedLinkPayloadSubformat {
    fn from_code(code: u8) -> Result<Self, FrameError> {
        if !valid_v4_code(code) {
            return Err(FrameError::InvalidV4Code {
                field: "subformat",
                value: code,
            });
        }
        Ok(match code {
            b'D' => Self::Data,
            b'E' => Self::Event,
            b'C' => Self::Calibration,
            b'T' => Self::Timing,
            b'L' => Self::Log,
            b'O' => Self::Opaque,
            b'I' => Self::Info,
            b'R' => Self::InfoError,
            other => Self::OtherAscii(other),
        })
    }

    fn dependency_known(self) -> bool {
        !matches!(self, Self::OtherAscii(_))
    }
}

/// Validated finite limits applied before any wire-derived allocation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameLimits {
    max_v4_payload_bytes: usize,
    max_frame_bytes: usize,
    read_timeout: Duration,
}

impl FrameLimits {
    /// Constructs a coherent frame bound and single-frame deadline.
    pub fn new(
        max_v4_payload_bytes: usize,
        max_frame_bytes: usize,
        read_timeout: Duration,
    ) -> Result<Self, FrameError> {
        if max_v4_payload_bytes == 0 {
            return Err(FrameError::InvalidLimits {
                reason: "maximum v4 payload must be greater than zero",
            });
        }
        let largest_v4 = SEEDLINK_V4_HEADER_BYTES
            .checked_add(MAX_STATION_ID_BYTES)
            .and_then(|value| value.checked_add(max_v4_payload_bytes))
            .ok_or(FrameError::LengthOverflow)?;
        if max_frame_bytes < SEEDLINK_V3_FRAME_BYTES || max_frame_bytes < largest_v4 {
            return Err(FrameError::InvalidLimits {
                reason: "complete-frame bound does not contain v3 and worst-case configured v4 frames",
            });
        }
        if read_timeout.is_zero() {
            return Err(FrameError::InvalidLimits {
                reason: "read timeout must be greater than zero",
            });
        }
        Ok(Self {
            max_v4_payload_bytes,
            max_frame_bytes,
            read_timeout,
        })
    }

    /// Default conservative production-development limits.
    pub fn conservative() -> Self {
        Self {
            max_v4_payload_bytes: DEFAULT_MAX_V4_PAYLOAD_BYTES,
            max_frame_bytes: DEFAULT_MAX_SEEDLINK_FRAME_BYTES,
            read_timeout: Duration::from_secs(15),
        }
    }

    /// Maximum v4 payload accepted from a header.
    #[must_use]
    pub const fn max_v4_payload_bytes(self) -> usize {
        self.max_v4_payload_bytes
    }

    /// Maximum complete frame accepted from any protocol.
    #[must_use]
    pub const fn max_frame_bytes(self) -> usize {
        self.max_frame_bytes
    }

    /// One deadline spanning header and payload reads.
    #[must_use]
    pub const fn read_timeout(self) -> Duration {
        self.read_timeout
    }
}

impl Default for FrameLimits {
    fn default() -> Self {
        Self::conservative()
    }
}

/// One complete, bounded SeedLink packet with every received byte retained.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExactSeedLinkFrame {
    protocol: SeedLinkProtocol,
    raw_bytes: Vec<u8>,
    sequence: u64,
    station_id: Option<String>,
    format: SeedLinkPayloadFormat,
    subformat: SeedLinkPayloadSubformat,
    payload_range: Range<usize>,
}

impl ExactSeedLinkFrame {
    #[must_use]
    pub const fn protocol(&self) -> SeedLinkProtocol {
        self.protocol
    }

    #[must_use]
    pub fn raw_bytes(&self) -> &[u8] {
        &self.raw_bytes
    }

    #[must_use]
    pub const fn sequence(&self) -> u64 {
        self.sequence
    }

    #[must_use]
    pub fn station_id(&self) -> Option<&str> {
        self.station_id.as_deref()
    }

    #[must_use]
    pub const fn format(&self) -> SeedLinkPayloadFormat {
        self.format
    }

    #[must_use]
    pub const fn subformat(&self) -> SeedLinkPayloadSubformat {
        self.subformat
    }

    #[must_use]
    pub fn payload(&self) -> &[u8] {
        &self.raw_bytes[self.payload_range.clone()]
    }
}

/// Parses exactly one already-complete frame and rejects concatenated input.
pub fn parse_exact_frame(
    protocol: SeedLinkProtocol,
    bytes: &[u8],
    limits: FrameLimits,
) -> Result<ExactSeedLinkFrame, FrameError> {
    if bytes.len() > limits.max_frame_bytes {
        return Err(FrameError::LengthOverflow);
    }
    match protocol {
        SeedLinkProtocol::V3 => parse_v3(bytes),
        SeedLinkProtocol::V4 => parse_v4(bytes, limits),
    }
}

fn parse_v3(bytes: &[u8]) -> Result<ExactSeedLinkFrame, FrameError> {
    match bytes.len().cmp(&SEEDLINK_V3_FRAME_BYTES) {
        std::cmp::Ordering::Less => {
            return Err(FrameError::Truncated {
                expected: SEEDLINK_V3_FRAME_BYTES,
                actual: bytes.len(),
            });
        }
        std::cmp::Ordering::Greater => {
            return Err(FrameError::TrailingBytes {
                expected: SEEDLINK_V3_FRAME_BYTES,
                actual: bytes.len(),
            });
        }
        std::cmp::Ordering::Equal => {}
    }
    if bytes.get(..2) != Some(b"SL") {
        return Err(FrameError::InvalidSignature { protocol: "3" });
    }
    let sequence_text = std::str::from_utf8(bytes.get(2..8).ok_or(FrameError::InvalidV3Sequence)?)
        .map_err(|_| FrameError::InvalidV3Sequence)?;
    if !sequence_text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(FrameError::InvalidV3Sequence);
    }
    let sequence =
        u64::from_str_radix(sequence_text, 16).map_err(|_| FrameError::InvalidV3Sequence)?;

    let dependency = v3::parse(bytes).map_err(|_| FrameError::DependencyRejected)?;
    match dependency {
        RawFrame::V3 {
            sequence: dependency_sequence,
            payload,
        } if dependency_sequence.value() == sequence && payload == &bytes[8..] => {}
        _ => return Err(FrameError::DependencyMismatch),
    }

    Ok(ExactSeedLinkFrame {
        protocol: SeedLinkProtocol::V3,
        raw_bytes: bytes.to_vec(),
        sequence,
        station_id: None,
        format: SeedLinkPayloadFormat::MiniSeed2,
        subformat: SeedLinkPayloadSubformat::Data,
        payload_range: 8..SEEDLINK_V3_FRAME_BYTES,
    })
}

fn parse_v4(bytes: &[u8], limits: FrameLimits) -> Result<ExactSeedLinkFrame, FrameError> {
    if bytes.len() < SEEDLINK_V4_HEADER_BYTES {
        return Err(FrameError::Truncated {
            expected: SEEDLINK_V4_HEADER_BYTES,
            actual: bytes.len(),
        });
    }
    if bytes.get(..2) != Some(b"SE") {
        return Err(FrameError::InvalidSignature { protocol: "4" });
    }
    let format = SeedLinkPayloadFormat::from_code(bytes[2])?;
    let subformat = SeedLinkPayloadSubformat::from_code(bytes[3])?;
    let payload_length =
        usize::try_from(read_u32_le(bytes, 4)?).map_err(|_| FrameError::LengthOverflow)?;
    if payload_length > limits.max_v4_payload_bytes {
        return Err(FrameError::PayloadTooLarge {
            actual: payload_length,
            maximum: limits.max_v4_payload_bytes,
        });
    }
    let sequence = read_u64_le(bytes, 8)?;
    let station_length = usize::from(bytes[16]);
    let payload_start = SEEDLINK_V4_HEADER_BYTES
        .checked_add(station_length)
        .ok_or(FrameError::LengthOverflow)?;
    let total_length = payload_start
        .checked_add(payload_length)
        .ok_or(FrameError::LengthOverflow)?;
    if total_length > limits.max_frame_bytes {
        return Err(FrameError::LengthOverflow);
    }
    match bytes.len().cmp(&total_length) {
        std::cmp::Ordering::Less => {
            return Err(FrameError::Truncated {
                expected: total_length,
                actual: bytes.len(),
            });
        }
        std::cmp::Ordering::Greater => {
            return Err(FrameError::TrailingBytes {
                expected: total_length,
                actual: bytes.len(),
            });
        }
        std::cmp::Ordering::Equal => {}
    }
    let station_bytes = bytes
        .get(SEEDLINK_V4_HEADER_BYTES..payload_start)
        .ok_or(FrameError::InvalidStationId)?;
    if !station_bytes.iter().all(|byte| byte.is_ascii_graphic()) {
        return Err(FrameError::InvalidStationId);
    }
    let station_id = std::str::from_utf8(station_bytes)
        .map_err(|_| FrameError::InvalidStationId)?
        .to_owned();

    if format.dependency_known() && subformat.dependency_known() {
        validate_dependency_v4(
            bytes,
            format,
            subformat,
            sequence,
            &station_id,
            payload_start..total_length,
        )?;
    }

    Ok(ExactSeedLinkFrame {
        protocol: SeedLinkProtocol::V4,
        raw_bytes: bytes.to_vec(),
        sequence,
        station_id: Some(station_id),
        format,
        subformat,
        payload_range: payload_start..total_length,
    })
}

fn validate_dependency_v4(
    bytes: &[u8],
    format: SeedLinkPayloadFormat,
    subformat: SeedLinkPayloadSubformat,
    sequence: u64,
    station_id: &str,
    payload_range: Range<usize>,
) -> Result<(), FrameError> {
    let (dependency, consumed) = v4::parse(bytes).map_err(|_| FrameError::DependencyRejected)?;
    let RawFrame::V4 {
        format: dependency_format,
        subformat: dependency_subformat,
        sequence: dependency_sequence,
        station_id: dependency_station,
        payload: dependency_payload,
    } = dependency
    else {
        return Err(FrameError::DependencyMismatch);
    };
    if consumed != bytes.len()
        || dependency_sequence.value() != sequence
        || dependency_station != station_id
        || dependency_payload != &bytes[payload_range]
        || !same_format(format, dependency_format)
        || !same_subformat(subformat, dependency_subformat)
    {
        return Err(FrameError::DependencyMismatch);
    }
    Ok(())
}

fn same_format(ours: SeedLinkPayloadFormat, dependency: protocol_frame::PayloadFormat) -> bool {
    matches!(
        (ours, dependency),
        (
            SeedLinkPayloadFormat::MiniSeed2,
            protocol_frame::PayloadFormat::MiniSeed2
        ) | (
            SeedLinkPayloadFormat::MiniSeed3,
            protocol_frame::PayloadFormat::MiniSeed3
        ) | (
            SeedLinkPayloadFormat::Json,
            protocol_frame::PayloadFormat::Json
        ) | (
            SeedLinkPayloadFormat::Xml,
            protocol_frame::PayloadFormat::Xml
        )
    )
}

fn same_subformat(
    ours: SeedLinkPayloadSubformat,
    dependency: protocol_frame::PayloadSubformat,
) -> bool {
    matches!(
        (ours, dependency),
        (
            SeedLinkPayloadSubformat::Data,
            protocol_frame::PayloadSubformat::Data
        ) | (
            SeedLinkPayloadSubformat::Event,
            protocol_frame::PayloadSubformat::Event
        ) | (
            SeedLinkPayloadSubformat::Calibration,
            protocol_frame::PayloadSubformat::Calibration
        ) | (
            SeedLinkPayloadSubformat::Timing,
            protocol_frame::PayloadSubformat::Timing
        ) | (
            SeedLinkPayloadSubformat::Log,
            protocol_frame::PayloadSubformat::Log
        ) | (
            SeedLinkPayloadSubformat::Opaque,
            protocol_frame::PayloadSubformat::Opaque
        ) | (
            SeedLinkPayloadSubformat::Info,
            protocol_frame::PayloadSubformat::Info
        ) | (
            SeedLinkPayloadSubformat::InfoError,
            protocol_frame::PayloadSubformat::InfoError
        )
    )
}

fn valid_v4_code(code: u8) -> bool {
    code.is_ascii_uppercase() || code.is_ascii_digit()
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Result<u32, FrameError> {
    let raw: [u8; 4] = bytes
        .get(offset..offset + 4)
        .ok_or(FrameError::Truncated {
            expected: offset + 4,
            actual: bytes.len(),
        })?
        .try_into()
        .map_err(|_| FrameError::LengthOverflow)?;
    Ok(u32::from_le_bytes(raw))
}

fn read_u64_le(bytes: &[u8], offset: usize) -> Result<u64, FrameError> {
    let raw: [u8; 8] = bytes
        .get(offset..offset + 8)
        .ok_or(FrameError::Truncated {
            expected: offset + 8,
            actual: bytes.len(),
        })?
        .try_into()
        .map_err(|_| FrameError::LengthOverflow)?;
    Ok(u64::from_le_bytes(raw))
}

/// Reads one exact frame with a single deadline spanning every fragmented read.
/// Keep this one-shot future alive until completion or discard the stream.
/// Negotiated sessions retain partial bytes when a caller interrupts a wait.
pub async fn read_exact_frame<R>(
    reader: &mut R,
    protocol: SeedLinkProtocol,
    limits: FrameLimits,
) -> Result<ExactSeedLinkFrame, FrameReadError>
where
    R: AsyncRead + Unpin,
{
    FrameReadState::default()
        .next(reader, protocol, limits)
        .await
}

/// A negotiated stream owns its partial packet and original deadline. A dropped
/// wait must not consume a prefix and make the next call start in its payload.
#[derive(Default)]
pub(crate) struct FrameReadState {
    bytes: Vec<u8>,
    received: usize,
    deadline: Option<Instant>,
}

impl FrameReadState {
    pub(crate) async fn next<R: AsyncRead + Unpin>(
        &mut self,
        reader: &mut R,
        protocol: SeedLinkProtocol,
        limits: FrameLimits,
    ) -> Result<ExactSeedLinkFrame, FrameReadError> {
        let deadline = *self
            .deadline
            .get_or_insert_with(|| Instant::now() + limits.read_timeout);
        if self.bytes.is_empty() {
            self.bytes.resize(
                match protocol {
                    SeedLinkProtocol::V3 => SEEDLINK_V3_FRAME_BYTES,
                    SeedLinkProtocol::V4 => SEEDLINK_V4_HEADER_BYTES,
                },
                0,
            );
        }
        let result = self.complete(reader, protocol, limits, deadline).await;
        *self = Self::default();
        result
    }

    async fn complete<R: AsyncRead + Unpin>(
        &mut self,
        reader: &mut R,
        protocol: SeedLinkProtocol,
        limits: FrameLimits,
        deadline: Instant,
    ) -> Result<ExactSeedLinkFrame, FrameReadError> {
        if protocol == SeedLinkProtocol::V4 && self.bytes.len() == SEEDLINK_V4_HEADER_BYTES {
            self.fill(reader, deadline, limits.read_timeout).await?;
            let total = declared_v4_length(&self.bytes, limits)?;
            self.bytes.resize(total, 0);
        }
        self.fill(reader, deadline, limits.read_timeout).await?;
        Ok(parse_exact_frame(protocol, &self.bytes, limits)?)
    }

    async fn fill<R: AsyncRead + Unpin>(
        &mut self,
        reader: &mut R,
        deadline: Instant,
        timeout: Duration,
    ) -> Result<(), FrameReadError> {
        while self.received < self.bytes.len() {
            let count = tokio::select! {
                biased;
                () = tokio::time::sleep_until(deadline) => return Err(FrameReadError::Timeout {
                    timeout, received: self.received,
                }),
                result = reader.read(&mut self.bytes[self.received..]) => result.map_err(|source| FrameReadError::Io {
                    received: self.received, source,
                })?,
            };
            if count == 0 {
                return if self.received == 0 {
                    Err(FrameReadError::CleanEof)
                } else {
                    Err(FrameReadError::Truncated {
                        expected: self.bytes.len(),
                        actual: self.received,
                    })
                };
            }
            // AsyncRead cannot return more bytes than its destination slice.
            self.received += count;
        }
        Ok(())
    }
}

fn declared_v4_length(header: &[u8], limits: FrameLimits) -> Result<usize, FrameError> {
    if header.len() < SEEDLINK_V4_HEADER_BYTES {
        return Err(FrameError::Truncated {
            expected: SEEDLINK_V4_HEADER_BYTES,
            actual: header.len(),
        });
    }
    if header.get(..2) != Some(b"SE") {
        return Err(FrameError::InvalidSignature { protocol: "4" });
    }
    let _format = SeedLinkPayloadFormat::from_code(header[2])?;
    let _subformat = SeedLinkPayloadSubformat::from_code(header[3])?;
    let payload_length =
        usize::try_from(read_u32_le(header, 4)?).map_err(|_| FrameError::LengthOverflow)?;
    if payload_length > limits.max_v4_payload_bytes {
        return Err(FrameError::PayloadTooLarge {
            actual: payload_length,
            maximum: limits.max_v4_payload_bytes,
        });
    }
    let total = SEEDLINK_V4_HEADER_BYTES
        .checked_add(usize::from(header[16]))
        .and_then(|value| value.checked_add(payload_length))
        .ok_or(FrameError::LengthOverflow)?;
    if total > limits.max_frame_bytes {
        return Err(FrameError::LengthOverflow);
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::io::{AsyncWriteExt, duplex};

    use super::{
        FrameError, FrameLimits, FrameReadError, SeedLinkPayloadFormat, SeedLinkPayloadSubformat,
        SeedLinkProtocol, parse_exact_frame, read_exact_frame,
    };

    fn limits(payload: usize, timeout: Duration) -> Result<FrameLimits, FrameError> {
        FrameLimits::new(
            payload,
            (17 + 255 + payload).max(super::SEEDLINK_V3_FRAME_BYTES),
            timeout,
        )
    }

    fn v3_frame(sequence: &[u8; 6], fill: u8) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(520);
        bytes.extend_from_slice(b"SL");
        bytes.extend_from_slice(sequence);
        bytes.extend_from_slice(&[fill; 512]);
        bytes
    }

    fn v4_frame(format: u8, subformat: u8, sequence: u64, station: &str, data: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(17 + station.len() + data.len());
        bytes.extend_from_slice(b"SE");
        bytes.push(format);
        bytes.push(subformat);
        bytes.extend_from_slice(&u32::try_from(data.len()).unwrap_or(u32::MAX).to_le_bytes());
        bytes.extend_from_slice(&sequence.to_le_bytes());
        bytes.push(u8::try_from(station.len()).unwrap_or(u8::MAX));
        bytes.extend_from_slice(station.as_bytes());
        bytes.extend_from_slice(data);
        bytes
    }

    #[test]
    fn v3_preserves_every_byte_and_zero_sequence() -> Result<(), Box<dyn std::error::Error>> {
        let bytes = v3_frame(b"000000", 0xa5);
        let frame = parse_exact_frame(SeedLinkProtocol::V3, &bytes, FrameLimits::default())?;
        assert_eq!(frame.sequence(), 0);
        assert_eq!(frame.raw_bytes(), bytes);
        assert_eq!(frame.payload(), &[0xa5; 512]);
        assert_eq!(frame.format(), SeedLinkPayloadFormat::MiniSeed2);
        Ok(())
    }

    #[test]
    fn v3_rejects_bad_sequence_and_concatenation() {
        let mut bad = v3_frame(b"00000Z", 0);
        assert_eq!(
            parse_exact_frame(SeedLinkProtocol::V3, &bad, FrameLimits::default()),
            Err(FrameError::InvalidV3Sequence)
        );
        bad.push(0);
        assert!(matches!(
            parse_exact_frame(SeedLinkProtocol::V3, &bad, FrameLimits::default()),
            Err(FrameError::TrailingBytes { .. })
        ));
    }

    #[test]
    fn v4_preserves_unknown_extension_codes() -> Result<(), Box<dyn std::error::Error>> {
        let bytes = v4_frame(b'9', b'Z', u64::MAX, "FR_ABJF", b"future");
        let frame = parse_exact_frame(
            SeedLinkProtocol::V4,
            &bytes,
            limits(64, Duration::from_secs(1))?,
        )?;
        assert_eq!(frame.sequence(), u64::MAX);
        assert_eq!(frame.station_id(), Some("FR_ABJF"));
        assert_eq!(frame.format(), SeedLinkPayloadFormat::OtherAscii(b'9'));
        assert_eq!(
            frame.subformat(),
            SeedLinkPayloadSubformat::OtherAscii(b'Z')
        );
        assert_eq!(frame.raw_bytes(), bytes);
        Ok(())
    }

    #[test]
    fn v4_rejects_oversize_from_header() -> Result<(), Box<dyn std::error::Error>> {
        let bytes = v4_frame(b'2', b'D', 1, "FR_ABJF", &[0; 65]);
        assert_eq!(
            parse_exact_frame(
                SeedLinkProtocol::V4,
                &bytes,
                limits(64, Duration::from_secs(1))?
            ),
            Err(FrameError::PayloadTooLarge {
                actual: 65,
                maximum: 64
            })
        );
        Ok(())
    }

    #[tokio::test]
    async fn fragmented_v4_read_is_byte_exact() -> Result<(), Box<dyn std::error::Error>> {
        let expected = v4_frame(b'2', b'D', 42, "FR_ABJF", b"record");
        let (mut client, mut server) = duplex(8);
        let sent = expected.clone();
        let writer = tokio::spawn(async move {
            for chunk in sent.chunks(3) {
                server.write_all(chunk).await?;
                tokio::task::yield_now().await;
            }
            Ok::<(), std::io::Error>(())
        });
        let frame = read_exact_frame(
            &mut client,
            SeedLinkProtocol::V4,
            limits(64, Duration::from_secs(1))?,
        )
        .await?;
        writer.await??;
        assert_eq!(frame.raw_bytes(), expected);
        assert_eq!(frame.payload(), b"record");
        Ok(())
    }

    #[tokio::test]
    async fn eof_and_partial_frame_are_distinct() -> Result<(), Box<dyn std::error::Error>> {
        let (mut empty_reader, empty_writer) = duplex(8);
        drop(empty_writer);
        assert!(matches!(
            read_exact_frame(
                &mut empty_reader,
                SeedLinkProtocol::V3,
                limits(1024, Duration::from_secs(1))?
            )
            .await,
            Err(FrameReadError::CleanEof)
        ));

        let (mut partial_reader, mut partial_writer) = duplex(8);
        partial_writer.write_all(b"SL0").await?;
        drop(partial_writer);
        assert!(matches!(
            read_exact_frame(
                &mut partial_reader,
                SeedLinkProtocol::V3,
                limits(1024, Duration::from_secs(1))?
            )
            .await,
            Err(FrameReadError::Truncated {
                expected: 520,
                actual: 3
            })
        ));
        Ok(())
    }

    #[tokio::test]
    async fn one_deadline_bounds_a_stalled_frame() -> Result<(), Box<dyn std::error::Error>> {
        let (mut reader, _writer) = duplex(8);
        let result = read_exact_frame(
            &mut reader,
            SeedLinkProtocol::V3,
            limits(1024, Duration::from_millis(20))?,
        )
        .await;
        assert!(matches!(
            result,
            Err(FrameReadError::Timeout { received: 0, .. })
        ));
        Ok(())
    }
}
