use std::{fmt, str};

use serde::{Deserialize, Serialize};

pub(crate) const DATA_MAX_PAYLOAD_BYTES: usize = 65_536;
pub(crate) const INFO_MAX_PAYLOAD_BYTES: usize = 262_144;
pub(crate) const MAX_RESPONSE_LINE_BYTES: usize = 1_024;
pub(crate) const MAX_GREETING_BYTES: usize = MAX_RESPONSE_LINE_BYTES * 2;
const MAX_DECODED_SEED_BYTES: usize = INFO_MAX_PAYLOAD_BYTES + 1;
const HEADER_LENGTH: usize = 17;
const MAX_STATION_IDENTIFIER_BYTES: usize = 64;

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
        MAX_RESPONSE_LINE_BYTES, ParseError, decode_seed, exercise_fuzz_input, parse_info_payload,
        parse_response_line, parse_seedlink_greeting, parse_seedlink_header,
        parse_station_identifier,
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
