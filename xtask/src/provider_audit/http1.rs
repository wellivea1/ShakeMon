use std::{
    fmt,
    io::{self, Cursor, Read},
};

use crate::parser_caller_limits::{
    SELECTED_HTTP_MAXIMUM_HEADER_BYTES, SELECTED_HTTP_MAXIMUM_HEADER_FIELDS,
    SELECTED_LARGE_MAXIMUM_RESPONSE_BYTES, SELECTED_STANDARD_MAXIMUM_RESPONSE_BYTES,
};

const READ_BUFFER_BYTES: usize = 4_096;
const MAXIMUM_CHUNK_LINE_BYTES: usize = 1_024;

#[derive(Debug, Clone, Copy)]
pub(crate) struct ResponseLimits {
    pub(crate) maximum_header_bytes: usize,
    pub(crate) maximum_header_fields: usize,
    pub(crate) maximum_body_bytes: usize,
}

pub(crate) const SELECTED_STANDARD_RESPONSE_LIMITS: ResponseLimits = ResponseLimits {
    maximum_header_bytes: SELECTED_HTTP_MAXIMUM_HEADER_BYTES,
    maximum_header_fields: SELECTED_HTTP_MAXIMUM_HEADER_FIELDS,
    maximum_body_bytes: SELECTED_STANDARD_MAXIMUM_RESPONSE_BYTES,
};

pub(crate) const SELECTED_LARGE_RESPONSE_LIMITS: ResponseLimits = ResponseLimits {
    maximum_header_bytes: SELECTED_HTTP_MAXIMUM_HEADER_BYTES,
    maximum_header_fields: SELECTED_HTTP_MAXIMUM_HEADER_FIELDS,
    maximum_body_bytes: SELECTED_LARGE_MAXIMUM_RESPONSE_BYTES,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BodyFraming {
    ContentLength(u64),
    Chunked,
    ConnectionClose,
}

impl BodyFraming {
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::ContentLength(_) => "content_length",
            Self::Chunked => "chunked",
            Self::ConnectionClose => "connection_close",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedResponse {
    pub(crate) status: u16,
    pub(crate) http_version: &'static str,
    pub(crate) framing: BodyFraming,
    pub(crate) media_type: Option<String>,
    pub(crate) content_encoding: Option<String>,
    pub(crate) location_header_present: bool,
    pub(crate) authentication_challenge_present: bool,
    pub(crate) set_cookie_present: bool,
    pub(crate) set_cookie_names: Vec<String>,
    pub(crate) upgrade_present: bool,
    pub(crate) declared_content_length: Option<u64>,
    pub(crate) header_bytes: usize,
    pub(crate) header_fields: usize,
    pub(crate) body: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Http1Error {
    category: &'static str,
    detail: String,
}

impl Http1Error {
    fn new(category: &'static str, detail: impl Into<String>) -> Self {
        Self {
            category,
            detail: detail.into(),
        }
    }

    pub(crate) fn category(&self) -> &'static str {
        self.category
    }
}

impl fmt::Display for Http1Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.category, self.detail)
    }
}

pub(crate) fn read_response(
    reader: &mut impl Read,
    limits: ResponseLimits,
) -> Result<ParsedResponse, Http1Error> {
    read_response_with_header_observer(reader, limits, || {})
}

pub(crate) fn read_response_with_header_observer(
    reader: &mut impl Read,
    limits: ResponseLimits,
    mut after_header: impl FnMut(),
) -> Result<ParsedResponse, Http1Error> {
    validate_limits(limits)?;
    let (head, initial_body) = read_head(reader, limits.maximum_header_bytes)?;
    let metadata = parse_head(&head, limits.maximum_header_fields)?;
    let framing = select_framing(&metadata)?;
    after_header();
    let body = read_body(reader, initial_body, &framing, limits)?;
    if metadata.status == 204 && !body.is_empty() {
        return Err(Http1Error::new(
            "body_on_no_content",
            "HTTP 204 response carried body bytes",
        ));
    }
    Ok(ParsedResponse {
        status: metadata.status,
        http_version: "HTTP/1.1",
        framing,
        media_type: metadata.media_type,
        content_encoding: metadata.content_encoding,
        location_header_present: metadata.location_header_present,
        authentication_challenge_present: metadata.authentication_challenge_present,
        set_cookie_present: !metadata.set_cookie_names.is_empty(),
        set_cookie_names: metadata.set_cookie_names,
        upgrade_present: metadata.upgrade_present,
        declared_content_length: metadata.content_length,
        header_bytes: head.len(),
        header_fields: metadata.header_fields,
        body,
    })
}

pub(crate) fn parse_response_bytes(
    bytes: &[u8],
    limits: ResponseLimits,
) -> Result<ParsedResponse, Http1Error> {
    read_response(&mut Cursor::new(bytes), limits)
}

fn validate_limits(limits: ResponseLimits) -> Result<(), Http1Error> {
    if limits.maximum_header_bytes < 4
        || limits.maximum_header_fields == 0
        || limits.maximum_body_bytes == 0
    {
        return Err(Http1Error::new(
            "invalid_limits",
            "HTTP response limits must be positive and permit a header terminator",
        ));
    }
    Ok(())
}

fn read_head(
    reader: &mut impl Read,
    maximum_header_bytes: usize,
) -> Result<(Vec<u8>, Vec<u8>), Http1Error> {
    let mut bytes = Vec::new();
    loop {
        if let Some(position) = find_bytes(&bytes, b"\r\n\r\n") {
            let header_end = position.checked_add(4).ok_or_else(|| {
                Http1Error::new("header_size_overflow", "HTTP header size overflow")
            })?;
            if header_end > maximum_header_bytes {
                return Err(Http1Error::new(
                    "response_header_too_large",
                    "HTTP response header exceeds its byte limit",
                ));
            }
            let body = bytes.split_off(header_end);
            return Ok((bytes, body));
        }
        if bytes.len() >= maximum_header_bytes {
            return Err(Http1Error::new(
                "response_header_too_large",
                "HTTP response header terminator was not found within its byte limit",
            ));
        }
        let remaining = maximum_header_bytes
            .checked_sub(bytes.len())
            .ok_or_else(|| Http1Error::new("header_size_overflow", "header size overflow"))?;
        let mut buffer = [0_u8; READ_BUFFER_BYTES];
        let read_capacity = remaining.min(buffer.len());
        let count = reader
            .read(&mut buffer[..read_capacity])
            .map_err(|source| map_io("response_header_io", source))?;
        if count == 0 {
            return Err(Http1Error::new(
                "incomplete_response_header",
                "connection ended before the complete HTTP response header",
            ));
        }
        bytes.extend_from_slice(&buffer[..count]);
    }
}

struct HeaderMetadata {
    status: u16,
    header_fields: usize,
    media_type: Option<String>,
    content_encoding: Option<String>,
    content_length: Option<u64>,
    transfer_encoding: Option<String>,
    location_header_present: bool,
    authentication_challenge_present: bool,
    set_cookie_names: Vec<String>,
    upgrade_present: bool,
}

fn parse_head(head: &[u8], maximum_header_fields: usize) -> Result<HeaderMetadata, Http1Error> {
    let mut headers = vec![httparse::EMPTY_HEADER; maximum_header_fields];
    let mut response = httparse::Response::new(&mut headers);
    let parsed = response
        .parse(head)
        .map_err(|source| Http1Error::new("malformed_response_header", source.to_string()))?;
    let consumed = match parsed {
        httparse::Status::Complete(consumed) => consumed,
        httparse::Status::Partial => {
            return Err(Http1Error::new(
                "incomplete_response_header",
                "HTTP parser reported a partial response header",
            ));
        }
    };
    if consumed != head.len() {
        return Err(Http1Error::new(
            "response_header_boundary",
            "HTTP parser did not consume the exact response header",
        ));
    }
    if response.version != Some(1) {
        return Err(Http1Error::new(
            "unsupported_http_version",
            "only HTTP/1.1 responses are accepted",
        ));
    }
    let status = response.code.ok_or_else(|| {
        Http1Error::new("missing_http_status", "HTTP response omitted its status")
    })?;
    let parsed_headers = response.headers;
    let media_type = unique_header(parsed_headers, "content-type")?;
    let content_encoding = unique_header(parsed_headers, "content-encoding")?;
    let content_length = unique_header(parsed_headers, "content-length")?
        .map(|value| parse_content_length(&value))
        .transpose()?;
    let transfer_encoding = unique_header(parsed_headers, "transfer-encoding")?;
    let set_cookie_names = parse_set_cookie_names(parsed_headers)?;
    Ok(HeaderMetadata {
        status,
        header_fields: parsed_headers.len(),
        media_type,
        content_encoding,
        content_length,
        transfer_encoding,
        location_header_present: has_header(parsed_headers, "location"),
        authentication_challenge_present: has_header(parsed_headers, "www-authenticate")
            || has_header(parsed_headers, "proxy-authenticate"),
        set_cookie_names,
        upgrade_present: has_header(parsed_headers, "upgrade")
            || header_contains_token(parsed_headers, "connection", "upgrade")?,
    })
}

fn unique_header(
    headers: &[httparse::Header<'_>],
    name: &str,
) -> Result<Option<String>, Http1Error> {
    let mut found = None;
    for header in headers
        .iter()
        .filter(|header| header.name.eq_ignore_ascii_case(name))
    {
        if found.is_some() {
            return Err(Http1Error::new(
                "duplicate_response_header",
                format!("HTTP response repeats `{name}`"),
            ));
        }
        let value = std::str::from_utf8(header.value).map_err(|_| {
            Http1Error::new(
                "invalid_response_header_value",
                format!("HTTP header `{name}` is not valid UTF-8"),
            )
        })?;
        if value
            .bytes()
            .any(|byte| byte.is_ascii_control() && byte != b'\t')
        {
            return Err(Http1Error::new(
                "invalid_response_header_value",
                format!("HTTP header `{name}` contains a control byte"),
            ));
        }
        found = Some(value.trim().to_owned());
    }
    Ok(found)
}

fn has_header(headers: &[httparse::Header<'_>], name: &str) -> bool {
    headers
        .iter()
        .any(|header| header.name.eq_ignore_ascii_case(name))
}

fn parse_set_cookie_names(headers: &[httparse::Header<'_>]) -> Result<Vec<String>, Http1Error> {
    headers
        .iter()
        .filter(|header| header.name.eq_ignore_ascii_case("set-cookie"))
        .map(|header| {
            let value = std::str::from_utf8(header.value).map_err(|_| {
                Http1Error::new("invalid_set_cookie", "Set-Cookie value is not valid UTF-8")
            })?;
            if value
                .bytes()
                .any(|byte| byte.is_ascii_control() && byte != b'\t')
            {
                return Err(Http1Error::new(
                    "invalid_set_cookie",
                    "Set-Cookie value contains a control byte",
                ));
            }
            let (name, _value_and_attributes) = value.trim().split_once('=').ok_or_else(|| {
                Http1Error::new("invalid_set_cookie", "Set-Cookie omits the name delimiter")
            })?;
            if name.is_empty() || !name.bytes().all(is_http_token_byte) {
                return Err(Http1Error::new(
                    "invalid_set_cookie",
                    "Set-Cookie name is not a valid HTTP token",
                ));
            }
            Ok(name.to_owned())
        })
        .collect()
}

fn is_http_token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

fn header_contains_token(
    headers: &[httparse::Header<'_>],
    name: &str,
    expected: &str,
) -> Result<bool, Http1Error> {
    let Some(value) = unique_header(headers, name)? else {
        return Ok(false);
    };
    Ok(value
        .split(',')
        .any(|token| token.trim().eq_ignore_ascii_case(expected)))
}

fn parse_content_length(value: &str) -> Result<u64, Http1Error> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(Http1Error::new(
            "invalid_content_length",
            "Content-Length must contain only decimal digits",
        ));
    }
    value.parse::<u64>().map_err(|_| {
        Http1Error::new(
            "invalid_content_length",
            "Content-Length does not fit the supported integer range",
        )
    })
}

fn select_framing(metadata: &HeaderMetadata) -> Result<BodyFraming, Http1Error> {
    if let Some(transfer_encoding) = &metadata.transfer_encoding {
        if metadata.content_length.is_some() {
            return Err(Http1Error::new(
                "ambiguous_response_framing",
                "response contains both Transfer-Encoding and Content-Length",
            ));
        }
        let codings = transfer_encoding
            .split(',')
            .map(str::trim)
            .collect::<Vec<_>>();
        if codings.len() != 1 || !codings[0].eq_ignore_ascii_case("chunked") {
            return Err(Http1Error::new(
                "unsupported_transfer_encoding",
                "only one terminal `chunked` transfer-coding is accepted",
            ));
        }
        return Ok(BodyFraming::Chunked);
    }
    Ok(metadata
        .content_length
        .map_or(BodyFraming::ConnectionClose, BodyFraming::ContentLength))
}

fn read_body(
    reader: &mut impl Read,
    initial: Vec<u8>,
    framing: &BodyFraming,
    limits: ResponseLimits,
) -> Result<Vec<u8>, Http1Error> {
    match framing {
        BodyFraming::ContentLength(length) => {
            read_content_length(reader, initial, *length, limits.maximum_body_bytes)
        }
        BodyFraming::Chunked => read_chunked(reader, initial, limits),
        BodyFraming::ConnectionClose => {
            read_connection_close(reader, initial, limits.maximum_body_bytes)
        }
    }
}

fn read_content_length(
    reader: &mut impl Read,
    mut body: Vec<u8>,
    declared: u64,
    maximum_body_bytes: usize,
) -> Result<Vec<u8>, Http1Error> {
    let declared = usize::try_from(declared).map_err(|_| {
        Http1Error::new(
            "response_too_large",
            "Content-Length does not fit the platform address space",
        )
    })?;
    if declared > maximum_body_bytes {
        return Err(Http1Error::new(
            "response_too_large",
            "Content-Length exceeds the registered body limit",
        ));
    }
    if body.len() > declared {
        return Err(Http1Error::new(
            "content_length_mismatch",
            "bytes received with the header exceed Content-Length",
        ));
    }
    body.reserve(declared.saturating_sub(body.len()));
    while body.len() < declared {
        let remaining = declared - body.len();
        let mut buffer = [0_u8; READ_BUFFER_BYTES];
        let read_capacity = remaining.min(buffer.len());
        let count = reader
            .read(&mut buffer[..read_capacity])
            .map_err(|source| map_io("response_body_io", source))?;
        if count == 0 {
            return Err(Http1Error::new(
                "truncated_response_body",
                "connection ended before Content-Length bytes arrived",
            ));
        }
        body.extend_from_slice(&buffer[..count]);
    }
    Ok(body)
}

fn read_connection_close(
    reader: &mut impl Read,
    mut body: Vec<u8>,
    maximum_body_bytes: usize,
) -> Result<Vec<u8>, Http1Error> {
    if body.len() > maximum_body_bytes {
        return Err(Http1Error::new(
            "response_too_large",
            "response body exceeds the registered limit",
        ));
    }
    let read_limit = maximum_body_bytes
        .checked_sub(body.len())
        .and_then(|remaining| remaining.checked_add(1))
        .ok_or_else(|| Http1Error::new("response_size_overflow", "body limit overflow"))?;
    let read_limit = u64::try_from(read_limit)
        .map_err(|_| Http1Error::new("response_size_overflow", "body limit does not fit u64"))?;
    reader
        .take(read_limit)
        .read_to_end(&mut body)
        .map_err(|source| map_io("response_body_io", source))?;
    if body.len() > maximum_body_bytes {
        return Err(Http1Error::new(
            "response_too_large",
            "close-delimited response exceeds the registered body limit",
        ));
    }
    Ok(body)
}

fn read_chunked(
    reader: &mut impl Read,
    initial: Vec<u8>,
    limits: ResponseLimits,
) -> Result<Vec<u8>, Http1Error> {
    let maximum_wire_bytes = limits
        .maximum_body_bytes
        .checked_add(limits.maximum_header_bytes)
        .ok_or_else(|| Http1Error::new("response_size_overflow", "chunk wire limit overflow"))?;
    let mut input = BufferedInput::new(reader, initial, maximum_wire_bytes);
    let mut body = Vec::new();
    loop {
        let line = input.read_crlf_line(MAXIMUM_CHUNK_LINE_BYTES)?;
        let (consumed, chunk_size) = match httparse::parse_chunk_size(&line)
            .map_err(|source| Http1Error::new("invalid_chunk_size", source.to_string()))?
        {
            httparse::Status::Complete(value) => value,
            httparse::Status::Partial => {
                return Err(Http1Error::new(
                    "invalid_chunk_size",
                    "chunk-size line is incomplete",
                ));
            }
        };
        if consumed != line.len() {
            return Err(Http1Error::new(
                "invalid_chunk_size",
                "chunk-size parser did not consume the exact CRLF line",
            ));
        }
        let chunk_size = usize::try_from(chunk_size).map_err(|_| {
            Http1Error::new(
                "response_too_large",
                "chunk size does not fit the platform address space",
            )
        })?;
        if chunk_size == 0 {
            let trailer_end = input.read_crlf_line(limits.maximum_header_bytes)?;
            if trailer_end != b"\r\n" {
                return Err(Http1Error::new(
                    "unsupported_chunk_trailer",
                    "HTTP chunk trailers are not accepted by this narrow client",
                ));
            }
            break;
        }
        let next_length = body.len().checked_add(chunk_size).ok_or_else(|| {
            Http1Error::new("response_size_overflow", "decoded chunk size overflow")
        })?;
        if next_length > limits.maximum_body_bytes {
            return Err(Http1Error::new(
                "response_too_large",
                "decoded chunked body exceeds the registered limit",
            ));
        }
        input.read_exact_into(&mut body, chunk_size)?;
        let delimiter = input.read_exact_vec(2)?;
        if delimiter != b"\r\n" {
            return Err(Http1Error::new(
                "invalid_chunk_delimiter",
                "chunk data is not followed by CRLF",
            ));
        }
    }
    if input.buffered_remaining() != 0 {
        return Err(Http1Error::new(
            "bytes_after_chunked_body",
            "bytes follow the terminal chunk",
        ));
    }
    Ok(body)
}

struct BufferedInput<'a, R> {
    reader: &'a mut R,
    buffer: Vec<u8>,
    offset: usize,
    wire_bytes: usize,
    maximum_wire_bytes: usize,
}

impl<'a, R: Read> BufferedInput<'a, R> {
    fn new(reader: &'a mut R, initial: Vec<u8>, maximum_wire_bytes: usize) -> Self {
        let wire_bytes = initial.len();
        Self {
            reader,
            buffer: initial,
            offset: 0,
            wire_bytes,
            maximum_wire_bytes,
        }
    }

    fn buffered_remaining(&self) -> usize {
        self.buffer.len().saturating_sub(self.offset)
    }

    fn read_byte(&mut self) -> Result<u8, Http1Error> {
        if self.offset < self.buffer.len() {
            let byte = self.buffer[self.offset];
            self.offset += 1;
            return Ok(byte);
        }
        let mut byte = [0_u8; 1];
        let count = self
            .reader
            .read(&mut byte)
            .map_err(|source| map_io("response_body_io", source))?;
        if count == 0 {
            return Err(Http1Error::new(
                "truncated_chunked_body",
                "connection ended inside chunked framing",
            ));
        }
        self.wire_bytes = self
            .wire_bytes
            .checked_add(1)
            .ok_or_else(|| Http1Error::new("response_size_overflow", "chunk wire size overflow"))?;
        if self.wire_bytes > self.maximum_wire_bytes {
            return Err(Http1Error::new(
                "chunk_framing_too_large",
                "chunked wire framing exceeds its overhead limit",
            ));
        }
        Ok(byte[0])
    }

    fn read_crlf_line(&mut self, maximum: usize) -> Result<Vec<u8>, Http1Error> {
        let mut line = Vec::new();
        loop {
            if line.len() >= maximum {
                return Err(Http1Error::new(
                    "chunk_line_too_large",
                    "chunk framing line exceeds its byte limit",
                ));
            }
            line.push(self.read_byte()?);
            if line.ends_with(b"\r\n") {
                return Ok(line);
            }
        }
    }

    fn read_exact_vec(&mut self, length: usize) -> Result<Vec<u8>, Http1Error> {
        let mut bytes = Vec::with_capacity(length);
        self.read_exact_into(&mut bytes, length)?;
        Ok(bytes)
    }

    fn read_exact_into(
        &mut self,
        destination: &mut Vec<u8>,
        length: usize,
    ) -> Result<(), Http1Error> {
        destination.reserve(length);
        for _ in 0..length {
            destination.push(self.read_byte()?);
        }
        Ok(())
    }
}

fn map_io(category: &'static str, source: io::Error) -> Http1Error {
    let category = if matches!(
        source.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    ) {
        "response_read_timeout"
    } else {
        category
    };
    Http1Error::new(category, source.to_string())
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

pub(crate) fn exercise_fuzz_input(data: &[u8]) {
    if let Some((profile, decoded)) = decode_selected_limit_overbound(data) {
        exercise_response_case(&decoded, profile.limits());
        return;
    }
    let decoded = decode_fuzz_seed(data);
    for limits in [
        SELECTED_STANDARD_RESPONSE_LIMITS,
        SELECTED_LARGE_RESPONSE_LIMITS,
    ] {
        exercise_response_case(&decoded, limits);
    }
}

fn exercise_response_case(data: &[u8], limits: ResponseLimits) {
    let _classification = parse_response_bytes(data, limits)
        .map(|response| response.framing.name())
        .map_err(|error| error.category());
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HttpFuzzProfile {
    Standard,
    Large,
}

impl HttpFuzzProfile {
    const fn limits(self) -> ResponseLimits {
        match self {
            Self::Standard => SELECTED_STANDARD_RESPONSE_LIMITS,
            Self::Large => SELECTED_LARGE_RESPONSE_LIMITS,
        }
    }
}

fn decode_selected_limit_overbound(data: &[u8]) -> Option<(HttpFuzzProfile, Vec<u8>)> {
    let data = data
        .strip_suffix(b"\r\n")
        .or_else(|| data.strip_suffix(b"\n"))
        .unwrap_or(data);
    match data {
        b"http-header-bytes-over" => {
            build_header_bytes_case(SELECTED_HTTP_MAXIMUM_HEADER_BYTES.checked_add(1)?)
                .map(|bytes| (HttpFuzzProfile::Standard, bytes))
        }
        b"http-header-fields-over" => {
            build_header_fields_case(SELECTED_HTTP_MAXIMUM_HEADER_FIELDS.checked_add(1)?)
                .map(|bytes| (HttpFuzzProfile::Standard, bytes))
        }
        b"http-body-standard-over" => Some((
            HttpFuzzProfile::Standard,
            content_length_header(SELECTED_STANDARD_MAXIMUM_RESPONSE_BYTES.checked_add(1)?),
        )),
        b"http-body-large-over" => Some((
            HttpFuzzProfile::Large,
            content_length_header(SELECTED_LARGE_MAXIMUM_RESPONSE_BYTES.checked_add(1)?),
        )),
        _ => None,
    }
}

fn build_header_bytes_case(length: usize) -> Option<Vec<u8>> {
    const PREFIX: &[u8] = b"HTTP/1.1 200 OK\r\nX-Fill: ";
    const SUFFIX: &[u8] = b"\r\n\r\n";
    let fill = length.checked_sub(PREFIX.len().checked_add(SUFFIX.len())?)?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(length).ok()?;
    bytes.extend_from_slice(PREFIX);
    bytes.resize(PREFIX.len().checked_add(fill)?, b'a');
    bytes.extend_from_slice(SUFFIX);
    Some(bytes)
}

fn build_header_fields_case(fields: usize) -> Option<Vec<u8>> {
    const PREFIX: &[u8] = b"HTTP/1.1 200 OK\r\n";
    const FIELD: &[u8] = b"X-A: a\r\n";
    const SUFFIX: &[u8] = b"\r\n";
    let capacity = FIELD
        .len()
        .checked_mul(fields)?
        .checked_add(PREFIX.len())?
        .checked_add(SUFFIX.len())?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(capacity).ok()?;
    bytes.extend_from_slice(PREFIX);
    for _ in 0..fields {
        bytes.extend_from_slice(FIELD);
    }
    bytes.extend_from_slice(SUFFIX);
    Some(bytes)
}

fn content_length_header(length: usize) -> Vec<u8> {
    format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n\r\n").into_bytes()
}

fn decode_fuzz_seed(data: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    let Some(encoded) = data.strip_prefix(b"lf-to-crlf:") else {
        return std::borrow::Cow::Borrowed(data);
    };
    let encoded = encoded.strip_suffix(b"\n").unwrap_or(encoded);
    let mut decoded = Vec::with_capacity(encoded.len().saturating_mul(2));
    for byte in encoded {
        if *byte == b'\n' {
            decoded.extend_from_slice(b"\r\n");
        } else {
            decoded.push(*byte);
        }
    }
    std::borrow::Cow::Owned(decoded)
}

#[cfg(test)]
mod tests {
    use std::io::{self, Read};

    use super::{
        BodyFraming, HttpFuzzProfile, ResponseLimits, SELECTED_LARGE_RESPONSE_LIMITS,
        SELECTED_STANDARD_RESPONSE_LIMITS, build_header_bytes_case, build_header_fields_case,
        content_length_header, decode_selected_limit_overbound, parse_response_bytes,
        read_response,
    };
    use crate::parser_caller_limits::{
        SELECTED_HTTP_MAXIMUM_HEADER_BYTES, SELECTED_HTTP_MAXIMUM_HEADER_FIELDS,
        SELECTED_LARGE_MAXIMUM_RESPONSE_BYTES, SELECTED_STANDARD_MAXIMUM_RESPONSE_BYTES,
    };

    const LIMITS: ResponseLimits = ResponseLimits {
        maximum_header_bytes: 1_024,
        maximum_header_fields: 16,
        maximum_body_bytes: 64,
    };

    #[test]
    fn parses_content_length_chunked_close_and_no_content() {
        let fixed = parse_response_bytes(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 3\r\n\r\nabc",
            LIMITS,
        )
        .expect("content-length response must parse");
        assert_eq!(fixed.body, b"abc");
        assert_eq!(fixed.framing, BodyFraming::ContentLength(3));

        let chunked = parse_response_bytes(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nab\r\n1\r\nc\r\n0\r\n\r\n",
            LIMITS,
        )
        .expect("chunked response must parse");
        assert_eq!(chunked.body, b"abc");
        assert_eq!(chunked.framing, BodyFraming::Chunked);

        let closed = parse_response_bytes(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\n\r\nabc",
            LIMITS,
        )
        .expect("close-delimited response must parse");
        assert_eq!(closed.body, b"abc");
        assert_eq!(closed.framing, BodyFraming::ConnectionClose);

        let empty = parse_response_bytes(
            b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n",
            LIMITS,
        )
        .expect("empty 204 must parse");
        assert!(empty.body.is_empty());
    }

    #[test]
    fn rejects_ambiguous_duplicate_truncated_and_oversized_framing() {
        let cases = [
            (
                b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n".as_slice(),
                "ambiguous_response_framing",
            ),
            (
                b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nContent-Length: 1\r\n\r\na".as_slice(),
                "duplicate_response_header",
            ),
            (
                b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nabc".as_slice(),
                "truncated_response_body",
            ),
            (
                b"HTTP/1.1 200 OK\r\nContent-Length: 65\r\n\r\n".as_slice(),
                "response_too_large",
            ),
            (
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nabcdXX0\r\n\r\n"
                    .as_slice(),
                "invalid_chunk_delimiter",
            ),
        ];
        for (bytes, category) in cases {
            assert_eq!(
                parse_response_bytes(bytes, LIMITS)
                    .expect_err("malformed response must fail")
                    .category(),
                category
            );
        }
    }

    #[test]
    fn records_forbidden_headers_without_interpreting_them() {
        let response = parse_response_bytes(
            b"HTTP/1.1 302 Found\r\nLocation: https://elsewhere.invalid/\r\nWWW-Authenticate: Basic\r\nSet-Cookie: a=b; Path=/\r\nSet-Cookie: session-token=secret; Secure\r\nUpgrade: h2c\r\nContent-Length: 0\r\n\r\n",
            LIMITS,
        )
        .expect("framing is syntactically valid");
        assert!(response.location_header_present);
        assert!(response.authentication_challenge_present);
        assert!(response.set_cookie_present);
        assert_eq!(response.set_cookie_names, ["a", "session-token"]);
        assert!(response.upgrade_present);
    }

    #[test]
    fn rejects_malformed_cookie_names_without_retaining_values() {
        for value in ["missing", "=empty", "bad name=value", "name,:=value"] {
            let bytes =
                format!("HTTP/1.1 200 OK\r\nSet-Cookie: {value}\r\nContent-Length: 0\r\n\r\n");
            assert_eq!(
                parse_response_bytes(bytes.as_bytes(), LIMITS)
                    .expect_err("malformed cookie name must fail")
                    .category(),
                "invalid_set_cookie"
            );
        }
    }

    struct TimeoutReader;

    impl Read for TimeoutReader {
        fn read(&mut self, _buffer: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::TimedOut, "injected timeout"))
        }
    }

    #[test]
    fn maps_stalled_reads_to_an_explicit_timeout() {
        assert_eq!(
            read_response(&mut TimeoutReader, LIMITS)
                .expect_err("timeout must fail")
                .category(),
            "response_read_timeout"
        );
    }

    #[test]
    fn arbitrary_bytes_are_always_bounded_and_panic_free() {
        for length in 0..512 {
            let bytes = (0..length)
                .map(|index| u8::try_from(index % 251).expect("bounded test byte"))
                .collect::<Vec<_>>();
            let _result = parse_response_bytes(&bytes, LIMITS);
        }
    }

    #[test]
    fn selected_header_byte_and_field_ceilings_are_exact() {
        let exact_bytes = build_header_bytes_case(SELECTED_HTTP_MAXIMUM_HEADER_BYTES)
            .expect("exact header-byte case must build");
        let parsed = parse_response_bytes(&exact_bytes, SELECTED_STANDARD_RESPONSE_LIMITS)
            .expect("exact selected header-byte ceiling must parse");
        assert_eq!(parsed.header_bytes, SELECTED_HTTP_MAXIMUM_HEADER_BYTES);

        let over_bytes = build_header_bytes_case(SELECTED_HTTP_MAXIMUM_HEADER_BYTES + 1)
            .expect("overbound header-byte case must build");
        assert_eq!(
            parse_response_bytes(&over_bytes, SELECTED_STANDARD_RESPONSE_LIMITS)
                .expect_err("selected header-byte maximum plus one must fail")
                .category(),
            "response_header_too_large"
        );

        let exact_fields = build_header_fields_case(SELECTED_HTTP_MAXIMUM_HEADER_FIELDS)
            .expect("exact header-field case must build");
        let parsed = parse_response_bytes(&exact_fields, SELECTED_STANDARD_RESPONSE_LIMITS)
            .expect("exact selected header-field ceiling must parse");
        assert_eq!(parsed.header_fields, SELECTED_HTTP_MAXIMUM_HEADER_FIELDS);

        let over_fields = build_header_fields_case(SELECTED_HTTP_MAXIMUM_HEADER_FIELDS + 1)
            .expect("overbound header-field case must build");
        assert_eq!(
            parse_response_bytes(&over_fields, SELECTED_STANDARD_RESPONSE_LIMITS)
                .expect_err("selected header-field maximum plus one must fail")
                .category(),
            "malformed_response_header"
        );
    }

    #[test]
    fn selected_body_ceilings_admit_maximum_and_refuse_maximum_plus_one() {
        for (limits, maximum) in [
            (
                SELECTED_STANDARD_RESPONSE_LIMITS,
                SELECTED_STANDARD_MAXIMUM_RESPONSE_BYTES,
            ),
            (
                SELECTED_LARGE_RESPONSE_LIMITS,
                SELECTED_LARGE_MAXIMUM_RESPONSE_BYTES,
            ),
        ] {
            assert_eq!(
                parse_response_bytes(&content_length_header(maximum), limits)
                    .expect_err("maximum-sized declared body is intentionally absent")
                    .category(),
                "truncated_response_body"
            );
            assert_eq!(
                parse_response_bytes(&content_length_header(maximum + 1), limits)
                    .expect_err("maximum-plus-one declared body must fail admission")
                    .category(),
                "response_too_large"
            );
        }
    }

    #[test]
    fn selected_limit_directives_are_exact_and_profiled() {
        for (directive, profile) in [
            (
                include_bytes!("../../../fuzz/corpus/http_response/header-bytes-over").as_slice(),
                HttpFuzzProfile::Standard,
            ),
            (
                include_bytes!("../../../fuzz/corpus/http_response/header-fields-over").as_slice(),
                HttpFuzzProfile::Standard,
            ),
            (
                include_bytes!("../../../fuzz/corpus/http_response/standard-body-over").as_slice(),
                HttpFuzzProfile::Standard,
            ),
            (
                include_bytes!("../../../fuzz/corpus/http_response/large-body-over").as_slice(),
                HttpFuzzProfile::Large,
            ),
        ] {
            let (observed, _bytes) = decode_selected_limit_overbound(directive)
                .expect("registered selected-limit directive must decode");
            assert_eq!(observed, profile);
        }
        for input in [
            b"http-header-bytes".as_slice(),
            b"http-header-fields-over-extra".as_slice(),
            b"http-body-standard".as_slice(),
            b"http-body-large-over-extra".as_slice(),
        ] {
            assert!(decode_selected_limit_overbound(input).is_none());
        }
    }
}
