use std::{fmt, str};

use serde::{Deserialize, Serialize};

pub(crate) const DATA_MAX_PAYLOAD_BYTES: usize = 65_536;
pub(crate) const INFO_MAX_PAYLOAD_BYTES: usize = 262_144;
pub(crate) const MAX_RESPONSE_LINE_BYTES: usize = 1_024;
pub(crate) const MAX_GREETING_BYTES: usize = MAX_RESPONSE_LINE_BYTES * 2;
pub(crate) const SEEDLINK3_INFO_HEADER_BYTES: usize = 8;
pub(crate) const SEEDLINK3_INFO_RECORD_BYTES: usize = 512;
pub(crate) const SEEDLINK3_INFO_FRAME_BYTES: usize =
    SEEDLINK3_INFO_HEADER_BYTES + SEEDLINK3_INFO_RECORD_BYTES;
pub(crate) const SEEDLINK3_INFO_MAX_FRAMES: usize =
    INFO_MAX_PAYLOAD_BYTES / SEEDLINK3_INFO_RECORD_BYTES;
pub(crate) const SEEDLINK3_INFO_MAX_WIRE_BYTES: usize =
    SEEDLINK3_INFO_FRAME_BYTES * SEEDLINK3_INFO_MAX_FRAMES;
const MAX_DECODED_SEED_BYTES: usize = SEEDLINK3_INFO_MAX_WIRE_BYTES + 1;
const HEADER_LENGTH: usize = 17;
const MAX_STATION_IDENTIFIER_BYTES: usize = 64;
const SEEDLINK3_INFO_SIGNATURE: &[u8; 6] = b"SLINFO";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ParseError {
    HeaderLength(usize),
    InvalidSignature,
    InvalidCode(&'static str),
    PayloadLengthPlatform,
    PayloadLengthBound { length: usize, maximum: usize },
    StationLengthBound { length: usize, required: bool },
    StationLengthMismatch { declared: usize, actual: usize },
    StationUtf8,
    InfoPayloadBound { length: usize, maximum: usize },
    InfoJson(String),
    InfoError { code: String, message: String },
    InfoErrorDetailsMissing,
    InfoSuccessCarriedError { code: String, message: String },
    InfoSubformat(char),
    ResponseLineBound(usize),
    ResponseLineTerminator,
    ResponseLineUtf8,
    GreetingLength(usize),
    GreetingLineCount,
    GreetingLineEmpty(usize),
    GreetingLineAscii(usize),
    GreetingServerPrefix,
    GreetingVersion,
    SeedLink3InfoFrameLength(usize),
    SeedLink3InfoSignature,
    SeedLink3InfoFiller(u8),
    SeedLink3InfoMarker(u8),
    SeedLink3InfoResponseEmpty,
    SeedLink3InfoResponseLength { length: usize, frame_length: usize },
    SeedLink3InfoFrameBound { frames: usize, maximum: usize },
    SeedLink3InfoWireBound { length: usize, maximum: usize },
    SeedLink3InfoMissingFinal { frames: usize },
    SeedLink3InfoTrailingAfterFinal { frame_index: usize },
    SeedLink3InfoAccountingOverflow,
}

impl fmt::Display for ParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HeaderLength(length) => write!(
                formatter,
                "SeedLink v4 header length {length} is not {HEADER_LENGTH} bytes"
            ),
            Self::InvalidSignature => formatter.write_str("invalid SeedLink v4 signature"),
            Self::InvalidCode(field) => write!(formatter, "invalid SeedLink {field} code"),
            Self::PayloadLengthPlatform => {
                formatter.write_str("payload length does not fit this platform")
            }
            Self::PayloadLengthBound { length, maximum } => write!(
                formatter,
                "payload length {length} is outside the registered bound 1..={maximum}"
            ),
            Self::StationLengthBound { length, required } => write!(
                formatter,
                "station identifier length {length} is outside the registered bound (required={required}, maximum={MAX_STATION_IDENTIFIER_BYTES})"
            ),
            Self::StationLengthMismatch { declared, actual } => write!(
                formatter,
                "station identifier length mismatch: declared {declared}, received {actual}"
            ),
            Self::StationUtf8 => formatter.write_str("station identifier is not UTF-8"),
            Self::InfoPayloadBound { length, maximum } => write!(
                formatter,
                "INFO payload length {length} is outside the registered bound 1..={maximum}"
            ),
            Self::InfoJson(detail) => write!(formatter, "parse bounded INFO JSON: {detail}"),
            Self::InfoError { code, message } => {
                write!(formatter, "provider INFO error {code}: {message}")
            }
            Self::InfoErrorDetailsMissing => {
                formatter.write_str("provider INFO error packet omitted error details")
            }
            Self::InfoSuccessCarriedError { code, message } => write!(
                formatter,
                "successful INFO packet carried error {code}: {message}"
            ),
            Self::InfoSubformat(subformat) => {
                write!(formatter, "unsupported INFO packet subformat `{subformat}`")
            }
            Self::ResponseLineBound(length) => write!(
                formatter,
                "provider response line length {length} exceeds {MAX_RESPONSE_LINE_BYTES} bytes"
            ),
            Self::ResponseLineTerminator => {
                formatter.write_str("provider response line is missing CRLF termination")
            }
            Self::ResponseLineUtf8 => formatter.write_str("provider response is not UTF-8"),
            Self::GreetingLength(length) => write!(
                formatter,
                "SeedLink greeting length {length} exceeds {MAX_GREETING_BYTES} bytes"
            ),
            Self::GreetingLineCount => formatter
                .write_str("SeedLink greeting must contain exactly two CRLF-terminated lines"),
            Self::GreetingLineEmpty(line) => {
                write!(formatter, "SeedLink greeting line {line} is empty")
            }
            Self::GreetingLineAscii(line) => write!(
                formatter,
                "SeedLink greeting line {line} contains non-printable ASCII"
            ),
            Self::GreetingServerPrefix => formatter.write_str(
                "SeedLink greeting first line does not begin with the exact `SeedLink v` token",
            ),
            Self::GreetingVersion => formatter
                .write_str("SeedLink greeting version is not a bounded decimal major.minor token"),
            Self::SeedLink3InfoFrameLength(length) => write!(
                formatter,
                "SeedLink 3 INFO frame length {length} is not {SEEDLINK3_INFO_FRAME_BYTES} bytes"
            ),
            Self::SeedLink3InfoSignature => {
                formatter.write_str("invalid SeedLink 3 INFO frame signature")
            }
            Self::SeedLink3InfoFiller(value) => write!(
                formatter,
                "invalid SeedLink 3 INFO filler byte 0x{value:02x}"
            ),
            Self::SeedLink3InfoMarker(value) => write!(
                formatter,
                "invalid SeedLink 3 INFO marker byte 0x{value:02x}"
            ),
            Self::SeedLink3InfoResponseEmpty => {
                formatter.write_str("SeedLink 3 INFO response is empty")
            }
            Self::SeedLink3InfoResponseLength {
                length,
                frame_length,
            } => write!(
                formatter,
                "SeedLink 3 INFO response length {length} is not a multiple of {frame_length} bytes"
            ),
            Self::SeedLink3InfoFrameBound { frames, maximum } => write!(
                formatter,
                "SeedLink 3 INFO frame count {frames} exceeds {maximum}"
            ),
            Self::SeedLink3InfoWireBound { length, maximum } => write!(
                formatter,
                "SeedLink 3 INFO wire length {length} exceeds {maximum} bytes"
            ),
            Self::SeedLink3InfoMissingFinal { frames } => write!(
                formatter,
                "SeedLink 3 INFO response ended without a final marker after {frames} frames"
            ),
            Self::SeedLink3InfoTrailingAfterFinal { frame_index } => write!(
                formatter,
                "SeedLink 3 INFO frame {frame_index} follows the final marker"
            ),
            Self::SeedLink3InfoAccountingOverflow => {
                formatter.write_str("SeedLink 3 INFO byte accounting overflow")
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedSeedLinkGreeting {
    pub(crate) server_line: String,
    pub(crate) organization_line: String,
    pub(crate) protocol_major: u16,
    pub(crate) protocol_minor: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedSeedLinkHeader {
    pub(crate) format: char,
    pub(crate) subformat: char,
    pub(crate) payload_length: usize,
    pub(crate) sequence: u64,
    pub(crate) station_length: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SeedLink3InfoMarker {
    Continued,
    Final,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ParsedSeedLink3InfoFrame<'a> {
    pub(crate) marker: SeedLink3InfoMarker,
    pub(crate) record: &'a [u8; SEEDLINK3_INFO_RECORD_BYTES],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SeedLink3InfoSequenceSummary {
    pub(crate) frames: usize,
    pub(crate) record_bytes: usize,
    pub(crate) wire_bytes: usize,
}

#[derive(Debug, Default)]
pub(crate) struct SeedLink3InfoSequence {
    frames: usize,
    record_bytes: usize,
    wire_bytes: usize,
    finished: bool,
}

impl SeedLink3InfoSequence {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn accept<'a>(
        &mut self,
        frame: &'a [u8],
    ) -> Result<ParsedSeedLink3InfoFrame<'a>, ParseError> {
        let next_frame = self
            .frames
            .checked_add(1)
            .ok_or(ParseError::SeedLink3InfoAccountingOverflow)?;
        if self.finished {
            return Err(ParseError::SeedLink3InfoTrailingAfterFinal {
                frame_index: next_frame,
            });
        }
        if next_frame > SEEDLINK3_INFO_MAX_FRAMES {
            return Err(ParseError::SeedLink3InfoFrameBound {
                frames: next_frame,
                maximum: SEEDLINK3_INFO_MAX_FRAMES,
            });
        }

        let parsed = parse_seedlink3_info_frame(frame)?;
        let next_record_bytes = self
            .record_bytes
            .checked_add(SEEDLINK3_INFO_RECORD_BYTES)
            .ok_or(ParseError::SeedLink3InfoAccountingOverflow)?;
        let next_wire_bytes = self
            .wire_bytes
            .checked_add(SEEDLINK3_INFO_FRAME_BYTES)
            .ok_or(ParseError::SeedLink3InfoAccountingOverflow)?;

        self.frames = next_frame;
        self.record_bytes = next_record_bytes;
        self.wire_bytes = next_wire_bytes;
        self.finished = parsed.marker == SeedLink3InfoMarker::Final;
        Ok(parsed)
    }

    pub(crate) fn finish(&self) -> Result<SeedLink3InfoSequenceSummary, ParseError> {
        if self.frames == 0 {
            return Err(ParseError::SeedLink3InfoResponseEmpty);
        }
        if !self.finished {
            return Err(ParseError::SeedLink3InfoMissingFinal {
                frames: self.frames,
            });
        }
        Ok(SeedLink3InfoSequenceSummary {
            frames: self.frames,
            record_bytes: self.record_bytes,
            wire_bytes: self.wire_bytes,
        })
    }
}

pub(crate) fn parse_seedlink3_info_frame(
    frame: &[u8],
) -> Result<ParsedSeedLink3InfoFrame<'_>, ParseError> {
    let frame: &[u8; SEEDLINK3_INFO_FRAME_BYTES] = frame
        .try_into()
        .map_err(|_| ParseError::SeedLink3InfoFrameLength(frame.len()))?;
    if &frame[..SEEDLINK3_INFO_SIGNATURE.len()] != SEEDLINK3_INFO_SIGNATURE {
        return Err(ParseError::SeedLink3InfoSignature);
    }
    if frame[6] != b' ' {
        return Err(ParseError::SeedLink3InfoFiller(frame[6]));
    }
    let marker = match frame[7] {
        b'*' => SeedLink3InfoMarker::Continued,
        b' ' => SeedLink3InfoMarker::Final,
        value => return Err(ParseError::SeedLink3InfoMarker(value)),
    };
    let record = frame[SEEDLINK3_INFO_HEADER_BYTES..]
        .try_into()
        .map_err(|_| ParseError::SeedLink3InfoFrameLength(frame.len()))?;
    Ok(ParsedSeedLink3InfoFrame { marker, record })
}

pub(crate) fn validate_seedlink3_info_response(
    response: &[u8],
) -> Result<SeedLink3InfoSequenceSummary, ParseError> {
    if response.is_empty() {
        return Err(ParseError::SeedLink3InfoResponseEmpty);
    }
    if response.len() > SEEDLINK3_INFO_MAX_WIRE_BYTES {
        return Err(ParseError::SeedLink3InfoWireBound {
            length: response.len(),
            maximum: SEEDLINK3_INFO_MAX_WIRE_BYTES,
        });
    }
    if !response.len().is_multiple_of(SEEDLINK3_INFO_FRAME_BYTES) {
        return Err(ParseError::SeedLink3InfoResponseLength {
            length: response.len(),
            frame_length: SEEDLINK3_INFO_FRAME_BYTES,
        });
    }

    let mut sequence = SeedLink3InfoSequence::new();
    for frame in response.chunks_exact(SEEDLINK3_INFO_FRAME_BYTES) {
        let _parsed = sequence.accept(frame)?;
    }
    sequence.finish()
}

pub(crate) fn parse_seedlink_header(
    header: &[u8],
    maximum_payload_bytes: usize,
    station_required: bool,
) -> Result<ParsedSeedLinkHeader, ParseError> {
    let header: &[u8; HEADER_LENGTH] = header
        .try_into()
        .map_err(|_| ParseError::HeaderLength(header.len()))?;
    if &header[0..2] != b"SE" {
        return Err(ParseError::InvalidSignature);
    }
    let format = ascii_code(header[2], "format")?;
    let subformat = ascii_code(header[3], "subformat")?;
    let payload_length = usize::try_from(u32::from_le_bytes(
        header[4..8]
            .try_into()
            .map_err(|_| ParseError::HeaderLength(header.len()))?,
    ))
    .map_err(|_| ParseError::PayloadLengthPlatform)?;
    if payload_length == 0 || payload_length > maximum_payload_bytes {
        return Err(ParseError::PayloadLengthBound {
            length: payload_length,
            maximum: maximum_payload_bytes,
        });
    }
    let sequence = u64::from_le_bytes(
        header[8..16]
            .try_into()
            .map_err(|_| ParseError::HeaderLength(header.len()))?,
    );
    let station_length = usize::from(header[16]);
    validate_station_length(station_length, station_required)?;
    Ok(ParsedSeedLinkHeader {
        format,
        subformat,
        payload_length,
        sequence,
        station_length,
    })
}

pub(crate) fn parse_station_identifier(
    bytes: &[u8],
    declared_length: usize,
    required: bool,
) -> Result<&str, ParseError> {
    validate_station_length(declared_length, required)?;
    if bytes.len() != declared_length {
        return Err(ParseError::StationLengthMismatch {
            declared: declared_length,
            actual: bytes.len(),
        });
    }
    str::from_utf8(bytes).map_err(|_| ParseError::StationUtf8)
}

pub(crate) fn parse_info_payload(
    payload: &[u8],
    maximum_payload_bytes: usize,
    subformat: char,
) -> Result<SeedLinkInfo, ParseError> {
    if payload.is_empty() || payload.len() > maximum_payload_bytes {
        return Err(ParseError::InfoPayloadBound {
            length: payload.len(),
            maximum: maximum_payload_bytes,
        });
    }
    let parsed: SeedLinkInfo = serde_json::from_slice(payload)
        .map_err(|source| ParseError::InfoJson(source.to_string()))?;
    match (subformat, parsed.error.as_ref()) {
        ('E', Some(error)) => Err(ParseError::InfoError {
            code: error.code.clone(),
            message: error.message.clone(),
        }),
        ('E', None) => Err(ParseError::InfoErrorDetailsMissing),
        ('I', Some(error)) => Err(ParseError::InfoSuccessCarriedError {
            code: error.code.clone(),
            message: error.message.clone(),
        }),
        ('I', None) => Ok(parsed),
        _ => Err(ParseError::InfoSubformat(subformat)),
    }
}

pub(crate) fn parse_response_line(bytes: &[u8]) -> Result<&str, ParseError> {
    if bytes.len() > MAX_RESPONSE_LINE_BYTES {
        return Err(ParseError::ResponseLineBound(bytes.len()));
    }
    let content = bytes
        .strip_suffix(b"\r\n")
        .ok_or(ParseError::ResponseLineTerminator)?;
    str::from_utf8(content).map_err(|_| ParseError::ResponseLineUtf8)
}

pub(crate) fn parse_seedlink_greeting(bytes: &[u8]) -> Result<ParsedSeedLinkGreeting, ParseError> {
    if bytes.len() > MAX_GREETING_BYTES {
        return Err(ParseError::GreetingLength(bytes.len()));
    }

    let first_end = find_crlf(bytes, 0).ok_or(ParseError::GreetingLineCount)?;
    let second_start = first_end
        .checked_add(2)
        .ok_or(ParseError::GreetingLineCount)?;
    let second_end = find_crlf(bytes, second_start).ok_or(ParseError::GreetingLineCount)?;
    let greeting_end = second_end
        .checked_add(2)
        .ok_or(ParseError::GreetingLineCount)?;
    if greeting_end != bytes.len() {
        return Err(ParseError::GreetingLineCount);
    }

    let first_framed = bytes
        .get(..second_start)
        .ok_or(ParseError::GreetingLineCount)?;
    let second_framed = bytes
        .get(second_start..greeting_end)
        .ok_or(ParseError::GreetingLineCount)?;
    if first_framed.len() > MAX_RESPONSE_LINE_BYTES {
        return Err(ParseError::ResponseLineBound(first_framed.len()));
    }
    if second_framed.len() > MAX_RESPONSE_LINE_BYTES {
        return Err(ParseError::ResponseLineBound(second_framed.len()));
    }

    let first = bytes
        .get(..first_end)
        .ok_or(ParseError::GreetingLineCount)?;
    let second = bytes
        .get(second_start..second_end)
        .ok_or(ParseError::GreetingLineCount)?;
    validate_greeting_line(first, 1)?;
    validate_greeting_line(second, 2)?;

    let version_bytes = first
        .strip_prefix(b"SeedLink v")
        .ok_or(ParseError::GreetingServerPrefix)?
        .split(|byte| byte.is_ascii_whitespace())
        .next()
        .ok_or(ParseError::GreetingVersion)?;
    let mut version_parts = version_bytes.split(|byte| *byte == b'.');
    let major = parse_version_component(version_parts.next())?;
    let minor = parse_version_component(version_parts.next())?;
    if version_parts.next().is_some() {
        return Err(ParseError::GreetingVersion);
    }

    Ok(ParsedSeedLinkGreeting {
        server_line: str::from_utf8(first)
            .map_err(|_| ParseError::GreetingLineAscii(1))?
            .to_owned(),
        organization_line: str::from_utf8(second)
            .map_err(|_| ParseError::GreetingLineAscii(2))?
            .to_owned(),
        protocol_major: major,
        protocol_minor: minor,
    })
}

pub(crate) fn exercise_fuzz_input(data: &[u8]) {
    exercise_one_input(data);
    if let Some(decoded) = decode_seed(data) {
        exercise_one_input(&decoded);
    }
}

fn exercise_one_input(data: &[u8]) {
    let station_required = data.first().is_some_and(|byte| byte & 1 == 1);
    let payload_limit = if data.get(1).is_some_and(|byte| byte & 1 == 1) {
        DATA_MAX_PAYLOAD_BYTES
    } else {
        INFO_MAX_PAYLOAD_BYTES
    };
    if let Ok(header) = parse_seedlink_header(data, payload_limit, station_required) {
        debug_assert!(header.payload_length > 0);
        debug_assert!(header.payload_length <= payload_limit);
        debug_assert!(!station_required || header.station_length > 0);
    }

    let declared_length = data.first().map_or(0, |byte| {
        usize::from(*byte) % (MAX_STATION_IDENTIFIER_BYTES + 2)
    });
    let _station_result = parse_station_identifier(data, declared_length, station_required);
    if let Ok(info) = parse_info_payload(data, INFO_MAX_PAYLOAD_BYTES, 'I') {
        observe_info_shape(&info);
    }
    let _error_info_result = parse_info_payload(data, INFO_MAX_PAYLOAD_BYTES, 'E');
    let _unsupported_info_result = parse_info_payload(data, INFO_MAX_PAYLOAD_BYTES, 'X');
    let _response_result = parse_response_line(data);
    let _greeting_result = parse_seedlink_greeting(data);
    let _seedlink3_frame_result = parse_seedlink3_info_frame(data);
    let _seedlink3_response_result = validate_seedlink3_info_response(data);
}

fn find_crlf(bytes: &[u8], start: usize) -> Option<usize> {
    bytes
        .get(start..)?
        .windows(2)
        .position(|window| window == b"\r\n")
        .and_then(|relative| start.checked_add(relative))
}

fn validate_greeting_line(bytes: &[u8], line: usize) -> Result<(), ParseError> {
    if bytes.is_empty() {
        return Err(ParseError::GreetingLineEmpty(line));
    }
    if !bytes
        .iter()
        .all(|byte| byte.is_ascii_graphic() || *byte == b' ')
    {
        return Err(ParseError::GreetingLineAscii(line));
    }
    Ok(())
}

fn parse_version_component(bytes: Option<&[u8]>) -> Result<u16, ParseError> {
    let bytes = bytes.ok_or(ParseError::GreetingVersion)?;
    if bytes.is_empty() || bytes.len() > 3 || !bytes.iter().all(u8::is_ascii_digit) {
        return Err(ParseError::GreetingVersion);
    }
    let mut value = 0_u16;
    for byte in bytes {
        value = value
            .checked_mul(10)
            .and_then(|current| current.checked_add(u16::from(*byte - b'0')))
            .ok_or(ParseError::GreetingVersion)?;
    }
    Ok(value)
}

fn observe_info_shape(info: &SeedLinkInfo) {
    let _identity = (&info.software, &info.organization, info.station.len());
    for station in &info.station {
        let _station = (&station.id, station.stream.len());
        for stream in &station.stream {
            let _stream = (
                &stream.id,
                &stream.format,
                &stream.subformat,
                &stream.start_time,
                &stream.end_time,
            );
        }
    }
}

fn decode_seed(data: &[u8]) -> Option<Vec<u8>> {
    decode_hex_seed(data).or_else(|| decode_repeat_seed(data))
}

fn decode_hex_seed(data: &[u8]) -> Option<Vec<u8>> {
    let encoded = trim_ascii_whitespace(data.strip_prefix(b"hex:")?);
    if encoded.is_empty()
        || !encoded.len().is_multiple_of(2)
        || encoded.len() / 2 > MAX_DECODED_SEED_BYTES
    {
        return None;
    }
    let mut decoded = Vec::with_capacity(encoded.len() / 2);
    for pair in encoded.chunks_exact(2) {
        let high = hex_nibble(pair[0])?;
        let low = hex_nibble(pair[1])?;
        decoded.push((high << 4) | low);
    }
    Some(decoded)
}

fn decode_repeat_seed(data: &[u8]) -> Option<Vec<u8>> {
    let encoded = trim_ascii_whitespace(data.strip_prefix(b"repeat:")?);
    let mut fields = encoded.split(|byte| *byte == b':');
    let byte = fields.next()?;
    let count = fields.next()?;
    if fields.next().is_some() || byte.len() != 2 {
        return None;
    }
    let repeated = (hex_nibble(byte[0])? << 4) | hex_nibble(byte[1])?;
    let count = parse_decimal_count(count)?;
    Some(vec![repeated; count])
}

fn parse_decimal_count(bytes: &[u8]) -> Option<usize> {
    if bytes.is_empty() {
        return None;
    }
    let mut value = 0_usize;
    for byte in bytes {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value
            .checked_mul(10)?
            .checked_add(usize::from(*byte - b'0'))?;
        if value > MAX_DECODED_SEED_BYTES {
            return None;
        }
    }
    (value > 0).then_some(value)
}

fn trim_ascii_whitespace(mut bytes: &[u8]) -> &[u8] {
    while bytes.first().is_some_and(u8::is_ascii_whitespace) {
        bytes = &bytes[1..];
    }
    while bytes.last().is_some_and(u8::is_ascii_whitespace) {
        bytes = &bytes[..bytes.len() - 1];
    }
    bytes
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn validate_station_length(length: usize, required: bool) -> Result<(), ParseError> {
    if (required && length == 0) || length > MAX_STATION_IDENTIFIER_BYTES {
        Err(ParseError::StationLengthBound { length, required })
    } else {
        Ok(())
    }
}

fn ascii_code(value: u8, field: &'static str) -> Result<char, ParseError> {
    if value.is_ascii_digit() || value.is_ascii_uppercase() {
        Ok(char::from(value))
    } else {
        Err(ParseError::InvalidCode(field))
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct SeedLinkInfo {
    pub(crate) software: String,
    pub(crate) organization: String,
    #[serde(default)]
    pub(crate) error: Option<SeedLinkInfoError>,
    #[serde(default)]
    pub(crate) station: Vec<SeedLinkInfoStation>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct SeedLinkInfoError {
    pub(crate) code: String,
    pub(crate) message: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct SeedLinkInfoStation {
    pub(crate) id: String,
    #[serde(default)]
    pub(crate) stream: Vec<SeedLinkInfoStream>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct SeedLinkInfoStream {
    pub(crate) id: String,
    pub(crate) format: String,
    pub(crate) subformat: String,
    pub(crate) start_time: String,
    pub(crate) end_time: String,
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::{
        DATA_MAX_PAYLOAD_BYTES, INFO_MAX_PAYLOAD_BYTES, MAX_DECODED_SEED_BYTES, MAX_GREETING_BYTES,
        MAX_RESPONSE_LINE_BYTES, ParseError, SEEDLINK3_INFO_FRAME_BYTES, SEEDLINK3_INFO_MAX_FRAMES,
        SEEDLINK3_INFO_MAX_WIRE_BYTES, SEEDLINK3_INFO_RECORD_BYTES, SeedLink3InfoMarker,
        SeedLink3InfoSequence, decode_seed, exercise_fuzz_input, parse_info_payload,
        parse_response_line, parse_seedlink_greeting, parse_seedlink_header,
        parse_seedlink3_info_frame, parse_station_identifier, validate_seedlink3_info_response,
    };

    fn header(payload_length: u32, station_length: u8) -> [u8; 17] {
        let mut header = [0_u8; 17];
        header[0..2].copy_from_slice(b"SE");
        header[2] = b'2';
        header[3] = b'D';
        header[4..8].copy_from_slice(&payload_length.to_le_bytes());
        header[8..16].copy_from_slice(&42_u64.to_le_bytes());
        header[16] = station_length;
        header
    }

    fn seedlink3_info_frame(
        record: &[u8; SEEDLINK3_INFO_RECORD_BYTES],
        marker: u8,
    ) -> [u8; SEEDLINK3_INFO_FRAME_BYTES] {
        let mut frame = [0_u8; SEEDLINK3_INFO_FRAME_BYTES];
        frame[..6].copy_from_slice(b"SLINFO");
        frame[6] = b' ';
        frame[7] = marker;
        frame[8..].copy_from_slice(record);
        frame
    }

    #[test]
    fn framing_boundaries_are_explicit() -> Result<(), ParseError> {
        assert!(matches!(
            parse_seedlink_header(&[], DATA_MAX_PAYLOAD_BYTES, true),
            Err(ParseError::HeaderLength(0))
        ));
        assert!(matches!(
            parse_seedlink_header(&header(0, 7), DATA_MAX_PAYLOAD_BYTES, true),
            Err(ParseError::PayloadLengthBound { length: 0, .. })
        ));
        let parsed = parse_seedlink_header(
            &header(
                u32::try_from(DATA_MAX_PAYLOAD_BYTES).unwrap_or(u32::MAX),
                64,
            ),
            DATA_MAX_PAYLOAD_BYTES,
            true,
        )?;
        assert_eq!(parsed.payload_length, DATA_MAX_PAYLOAD_BYTES);
        assert_eq!(parsed.station_length, 64);
        assert!(parse_seedlink_header(&header(1, 65), DATA_MAX_PAYLOAD_BYTES, true).is_err());
        Ok(())
    }

    #[test]
    fn station_and_response_text_boundaries_are_explicit() -> Result<(), ParseError> {
        assert_eq!(parse_station_identifier(b"IU_ANMO", 7, true)?, "IU_ANMO");
        assert!(parse_station_identifier(b"IU_ANMO", 6, true).is_err());
        assert_eq!(parse_response_line(b"OK\r\n")?, "OK");
        assert!(parse_response_line(b"OK\n").is_err());

        let mut maximum_response = vec![b'A'; MAX_RESPONSE_LINE_BYTES - 2];
        maximum_response.extend_from_slice(b"\r\n");
        assert_eq!(parse_response_line(&maximum_response)?.len(), 1_022);
        let mut oversized_response = vec![b'A'; MAX_RESPONSE_LINE_BYTES - 1];
        oversized_response.extend_from_slice(b"\r\n");
        assert!(matches!(
            parse_response_line(&oversized_response),
            Err(ParseError::ResponseLineBound(length)) if length == MAX_RESPONSE_LINE_BYTES + 1
        ));
        Ok(())
    }

    #[test]
    fn seedlink_greetings_support_bounded_v3_and_v4_identity() -> Result<(), ParseError> {
        let v3 = parse_seedlink_greeting(
            b"SeedLink v3.1 (mock legacy server)\r\nProject-authored fixture\r\n",
        )?;
        assert_eq!(v3.protocol_major, 3);
        assert_eq!(v3.protocol_minor, 1);
        assert_eq!(v3.server_line, "SeedLink v3.1 (mock legacy server)");
        assert_eq!(v3.organization_line, "Project-authored fixture");

        let v4 = parse_seedlink_greeting(
            b"SeedLink v4.0 (mock current server) :: SLPROTO:4.0\r\nFixture organization\r\n",
        )?;
        assert_eq!((v4.protocol_major, v4.protocol_minor), (4, 0));
        Ok(())
    }

    #[test]
    fn seedlink_greeting_rejects_ambiguous_or_unsafe_framing() {
        for invalid in [
            b"SeedLink v3.1\nFixture\n".as_slice(),
            b"SeedLink v3.1\r\n".as_slice(),
            b"SeedLink v3.1\r\nFixture\r\nextra".as_slice(),
            b"SeedLink v3.1\r\n\r\n".as_slice(),
            b"SeedLink v3.1\r\nFixture\x7f\r\n".as_slice(),
            b"Other v3.1\r\nFixture\r\n".as_slice(),
            b"SeedLink v3\r\nFixture\r\n".as_slice(),
            b"SeedLink v3.1.2\r\nFixture\r\n".as_slice(),
            b"SeedLink v1234.1\r\nFixture\r\n".as_slice(),
        ] {
            assert!(parse_seedlink_greeting(invalid).is_err());
        }

        let mut oversized = b"SeedLink v3.1 ".to_vec();
        oversized.resize(MAX_GREETING_BYTES + 1, b'A');
        assert!(matches!(
            parse_seedlink_greeting(&oversized),
            Err(ParseError::GreetingLength(length)) if length == MAX_GREETING_BYTES + 1
        ));
    }

    #[test]
    fn seedlink3_info_frames_preserve_opaque_bytes_and_sequence() -> Result<(), ParseError> {
        let mut first_record = [0_u8; SEEDLINK3_INFO_RECORD_BYTES];
        for (index, byte) in first_record.iter_mut().enumerate() {
            *byte = u8::try_from(index % 251)
                .map_err(|_| ParseError::SeedLink3InfoAccountingOverflow)?;
        }
        let second_record = [0xa5_u8; SEEDLINK3_INFO_RECORD_BYTES];
        let first = seedlink3_info_frame(&first_record, b'*');
        let second = seedlink3_info_frame(&second_record, b' ');

        let parsed_first = parse_seedlink3_info_frame(&first)?;
        assert_eq!(parsed_first.marker, SeedLink3InfoMarker::Continued);
        assert_eq!(parsed_first.record, &first_record);
        let parsed_second = parse_seedlink3_info_frame(&second)?;
        assert_eq!(parsed_second.marker, SeedLink3InfoMarker::Final);
        assert_eq!(parsed_second.record, &second_record);

        let mut response = Vec::with_capacity(SEEDLINK3_INFO_FRAME_BYTES * 2);
        response.extend_from_slice(&first);
        response.extend_from_slice(&second);
        let summary = validate_seedlink3_info_response(&response)?;
        assert_eq!(summary.frames, 2);
        assert_eq!(summary.record_bytes, SEEDLINK3_INFO_RECORD_BYTES * 2);
        assert_eq!(summary.wire_bytes, response.len());
        Ok(())
    }

    #[test]
    fn seedlink3_info_exact_maximum_is_accepted_and_excess_is_rejected() -> Result<(), ParseError> {
        let record = [0x5a_u8; SEEDLINK3_INFO_RECORD_BYTES];
        let mut response = Vec::with_capacity(SEEDLINK3_INFO_MAX_WIRE_BYTES);
        for frame_index in 0..SEEDLINK3_INFO_MAX_FRAMES {
            let marker = if frame_index + 1 == SEEDLINK3_INFO_MAX_FRAMES {
                b' '
            } else {
                b'*'
            };
            response.extend_from_slice(&seedlink3_info_frame(&record, marker));
        }
        let summary = validate_seedlink3_info_response(&response)?;
        assert_eq!(summary.frames, SEEDLINK3_INFO_MAX_FRAMES);
        assert_eq!(summary.record_bytes, INFO_MAX_PAYLOAD_BYTES);
        assert_eq!(summary.wire_bytes, SEEDLINK3_INFO_MAX_WIRE_BYTES);

        response.extend_from_slice(&seedlink3_info_frame(&record, b' '));
        assert!(matches!(
            validate_seedlink3_info_response(&response),
            Err(ParseError::SeedLink3InfoWireBound { length, maximum })
                if length == SEEDLINK3_INFO_MAX_WIRE_BYTES + SEEDLINK3_INFO_FRAME_BYTES
                    && maximum == SEEDLINK3_INFO_MAX_WIRE_BYTES
        ));

        let continued = seedlink3_info_frame(&record, b'*');
        let final_frame = seedlink3_info_frame(&record, b' ');
        let mut sequence = SeedLink3InfoSequence::new();
        for _ in 0..SEEDLINK3_INFO_MAX_FRAMES {
            let _parsed = sequence.accept(&continued)?;
        }
        assert!(matches!(
            sequence.accept(&final_frame),
            Err(ParseError::SeedLink3InfoFrameBound { frames, maximum })
                if frames == SEEDLINK3_INFO_MAX_FRAMES + 1
                    && maximum == SEEDLINK3_INFO_MAX_FRAMES
        ));
        Ok(())
    }

    #[test]
    fn seedlink3_info_rejects_malformed_headers_and_lengths() {
        let record = [0x41_u8; SEEDLINK3_INFO_RECORD_BYTES];
        let valid = seedlink3_info_frame(&record, b' ');
        assert!(matches!(
            parse_seedlink3_info_frame(&valid[..SEEDLINK3_INFO_FRAME_BYTES - 1]),
            Err(ParseError::SeedLink3InfoFrameLength(length))
                if length == SEEDLINK3_INFO_FRAME_BYTES - 1
        ));
        let mut long = valid.to_vec();
        long.push(0);
        assert!(matches!(
            parse_seedlink3_info_frame(&long),
            Err(ParseError::SeedLink3InfoFrameLength(length))
                if length == SEEDLINK3_INFO_FRAME_BYTES + 1
        ));

        let mut invalid_signature = valid;
        invalid_signature[..8].copy_from_slice(b"SL000001");
        assert!(matches!(
            parse_seedlink3_info_frame(&invalid_signature),
            Err(ParseError::SeedLink3InfoSignature)
        ));
        let mut version4_header = valid;
        version4_header[..8].copy_from_slice(b"SEJI\0\0\0\0");
        assert!(matches!(
            parse_seedlink3_info_frame(&version4_header),
            Err(ParseError::SeedLink3InfoSignature)
        ));
        let mut invalid_filler = valid;
        invalid_filler[6] = b'X';
        assert!(matches!(
            parse_seedlink3_info_frame(&invalid_filler),
            Err(ParseError::SeedLink3InfoFiller(b'X'))
        ));
        let mut invalid_marker = valid;
        invalid_marker[7] = b'?';
        assert!(matches!(
            parse_seedlink3_info_frame(&invalid_marker),
            Err(ParseError::SeedLink3InfoMarker(b'?'))
        ));

        assert!(matches!(
            validate_seedlink3_info_response(&[]),
            Err(ParseError::SeedLink3InfoResponseEmpty)
        ));
        assert!(matches!(
            validate_seedlink3_info_response(&valid[..SEEDLINK3_INFO_FRAME_BYTES - 1]),
            Err(ParseError::SeedLink3InfoResponseLength { length, frame_length })
                if length == SEEDLINK3_INFO_FRAME_BYTES - 1
                    && frame_length == SEEDLINK3_INFO_FRAME_BYTES
        ));
    }

    #[test]
    fn seedlink3_info_sequence_requires_one_final_marker_at_the_end() -> Result<(), ParseError> {
        let record = [0x42_u8; SEEDLINK3_INFO_RECORD_BYTES];
        let continued = seedlink3_info_frame(&record, b'*');
        let final_frame = seedlink3_info_frame(&record, b' ');

        assert!(matches!(
            validate_seedlink3_info_response(&continued),
            Err(ParseError::SeedLink3InfoMissingFinal { frames: 1 })
        ));
        let mut early_final = Vec::with_capacity(SEEDLINK3_INFO_FRAME_BYTES * 2);
        early_final.extend_from_slice(&final_frame);
        early_final.extend_from_slice(&continued);
        assert!(matches!(
            validate_seedlink3_info_response(&early_final),
            Err(ParseError::SeedLink3InfoTrailingAfterFinal { frame_index: 2 })
        ));

        let empty = SeedLink3InfoSequence::new();
        assert!(matches!(
            empty.finish(),
            Err(ParseError::SeedLink3InfoResponseEmpty)
        ));
        Ok(())
    }

    proptest! {
        #[test]
        fn valid_bounded_greeting_versions_round_trip(
            major in 0_u16..=999,
            minor in 0_u16..=999,
            server_suffix in "[A-Z0-9]{1,32}",
            organization in "[A-Z0-9 ]{1,64}",
        ) {
            let greeting = format!(
                "SeedLink v{major}.{minor} {server_suffix}\r\n{organization}\r\n"
            );
            let parsed = match parse_seedlink_greeting(greeting.as_bytes()) {
                Ok(parsed) => parsed,
                Err(source) => return Err(TestCaseError::fail(source.to_string())),
            };
            prop_assert_eq!(parsed.protocol_major, major);
            prop_assert_eq!(parsed.protocol_minor, minor);
            prop_assert_eq!(parsed.organization_line, organization);
        }

        #[test]
        fn seedlink3_info_frame_preserves_arbitrary_record_bytes(
            record in prop::collection::vec(any::<u8>(), SEEDLINK3_INFO_RECORD_BYTES),
            final_frame in any::<bool>(),
        ) {
            let mut record_array = [0_u8; SEEDLINK3_INFO_RECORD_BYTES];
            record_array.copy_from_slice(&record);
            let marker = if final_frame { b' ' } else { b'*' };
            let frame = seedlink3_info_frame(&record_array, marker);
            let parsed = match parse_seedlink3_info_frame(&frame) {
                Ok(parsed) => parsed,
                Err(source) => return Err(TestCaseError::fail(source.to_string())),
            };
            let expected_marker = if final_frame {
                SeedLink3InfoMarker::Final
            } else {
                SeedLink3InfoMarker::Continued
            };
            prop_assert_eq!(parsed.marker, expected_marker);
            prop_assert_eq!(&parsed.record[..], record.as_slice());
        }

        #[test]
        fn seedlink3_info_arbitrary_inputs_are_fail_closed(
            input in prop::collection::vec(any::<u8>(), 0..=2_080),
        ) {
            let frame_result = parse_seedlink3_info_frame(&input);
            if let Ok(parsed) = frame_result {
                prop_assert_eq!(input.len(), SEEDLINK3_INFO_FRAME_BYTES);
                prop_assert!(matches!(
                    parsed.marker,
                    SeedLink3InfoMarker::Continued | SeedLink3InfoMarker::Final
                ));
                prop_assert_eq!(parsed.record.len(), SEEDLINK3_INFO_RECORD_BYTES);
            }
            let response_result = validate_seedlink3_info_response(&input);
            if let Ok(summary) = response_result {
                prop_assert!(summary.frames > 0);
                prop_assert!(summary.frames <= SEEDLINK3_INFO_MAX_FRAMES);
                prop_assert_eq!(
                    summary.record_bytes,
                    summary.frames * SEEDLINK3_INFO_RECORD_BYTES
                );
                prop_assert_eq!(summary.wire_bytes, input.len());
            }
        }
    }

    #[test]
    fn info_state_is_checked_after_bounded_json_parse() -> Result<(), ParseError> {
        let success = br#"{"software":"mock","organization":"test","station":[]}"#;
        let parsed = parse_info_payload(success, INFO_MAX_PAYLOAD_BYTES, 'I')?;
        assert!(parsed.station.is_empty());

        let provider_error = br#"{"software":"mock","organization":"test","error":{"code":"400","message":"bad query"}}"#;
        assert!(matches!(
            parse_info_payload(provider_error, INFO_MAX_PAYLOAD_BYTES, 'E'),
            Err(ParseError::InfoError { .. })
        ));
        assert!(parse_info_payload(success, INFO_MAX_PAYLOAD_BYTES, 'E').is_err());
        assert!(parse_info_payload(success, INFO_MAX_PAYLOAD_BYTES, 'X').is_err());

        let oversized = vec![0_u8; INFO_MAX_PAYLOAD_BYTES + 1];
        assert!(matches!(
            parse_info_payload(&oversized, INFO_MAX_PAYLOAD_BYTES, 'I'),
            Err(ParseError::InfoPayloadBound { length, maximum })
                if length == INFO_MAX_PAYLOAD_BYTES + 1 && maximum == INFO_MAX_PAYLOAD_BYTES
        ));
        Ok(())
    }

    #[test]
    fn compact_corpus_directives_are_bounded() {
        assert_eq!(decode_seed(b"hex:414243\n"), Some(b"ABC".to_vec()));
        assert_eq!(decode_seed(b"repeat:41:3\n"), Some(b"AAA".to_vec()));
        let maximum = format!("repeat:00:{MAX_DECODED_SEED_BYTES}");
        assert_eq!(
            decode_seed(maximum.as_bytes()).map(|decoded| decoded.len()),
            Some(MAX_DECODED_SEED_BYTES)
        );
        let oversized = format!("repeat:00:{}", MAX_DECODED_SEED_BYTES + 1);
        assert!(decode_seed(oversized.as_bytes()).is_none());
    }

    #[test]
    fn arbitrary_smoke_inputs_do_not_require_preconditions() {
        for input in [
            &[][..],
            b"SE",
            b"\0\xff\r\n",
            br#"{"software":null}"#,
            &[u8::MAX; 17],
        ] {
            exercise_fuzz_input(input);
        }
    }
}
