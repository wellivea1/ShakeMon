use std::{borrow::Cow, fmt};

use quick_xml::{
    XmlVersion,
    events::{BytesDecl, BytesStart, Event, attributes::Attributes},
    reader::Reader,
};

use super::parser::{
    ParseError, RINGSERVER_V2020_INFO_MAX_EXTRACTED_BYTES, RingServerV2020InfoTimestamp,
    extract_ringserver_v2020_info_response,
};

pub(crate) const RINGSERVER_V2020_STREAMS_XML_MAX_BYTES: usize =
    RINGSERVER_V2020_INFO_MAX_EXTRACTED_BYTES;
pub(crate) const RINGSERVER_V2020_STREAMS_MAX_STATIONS: usize = 1_024;
pub(crate) const RINGSERVER_V2020_STREAMS_MAX_STREAMS: usize = 2_200;
const RINGSERVER_V2020_SOURCE_COMPONENT_MAX_BYTES: usize = 9;
const RINGSERVER_V2020_SOFTWARE: &str =
    "SeedLink v3.1 (2020.075 RingServer) :: SLPROTO:3.1 CAP EXTREPLY NSWILDCARD BATCH WS:13";

const RINGSERVER_V2020_XML_DECLARATION: &[u8] = b"xml version=\"1.0\" encoding=\"utf-8\"";
const ROOT_ATTRIBUTES: [(&str, &[u8]); 3] = [
    ("software", b"software"),
    ("organization", b"organization"),
    ("started", b"started"),
];
const STATION_ATTRIBUTES: [(&str, &[u8]); 6] = [
    ("name", b"name"),
    ("network", b"network"),
    ("description", b"description"),
    ("begin_seq", b"begin_seq"),
    ("end_seq", b"end_seq"),
    ("stream_check", b"stream_check"),
];
const STREAM_ATTRIBUTES: [(&str, &[u8]); 5] = [
    ("location", b"location"),
    ("seedname", b"seedname"),
    ("type", b"type"),
    ("begin_time", b"begin_time"),
    ("end_time", b"end_time"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RingServerV2020Streams {
    pub(crate) software: String,
    pub(crate) organization: String,
    pub(crate) started: RingServerProducerUtcSecond,
    pub(crate) stations: Vec<RingServerV2020Station>,
    pub(crate) stream_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RingServerV2020Station {
    pub(crate) name: String,
    pub(crate) network: String,
    pub(crate) begin_sequence: RingServerPacketSequence,
    pub(crate) end_sequence: RingServerPacketSequence,
    pub(crate) streams: Vec<RingServerV2020Stream>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RingServerV2020Stream {
    pub(crate) location: String,
    pub(crate) seedname: String,
    pub(crate) begin_time: RingServerProducerUtcSecond,
    pub(crate) end_time: RingServerProducerUtcSecond,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RingServerPacketSequence {
    pub(crate) text: String,
    pub(crate) value: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct RingServerProducerUtcSecond {
    pub(crate) year: u16,
    pub(crate) month: u8,
    pub(crate) day: u8,
    pub(crate) hour: u8,
    pub(crate) minute: u8,
    pub(crate) second: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ValidatedRingServerV2020StreamsResponse {
    pub(crate) records: usize,
    pub(crate) transport_timestamp: RingServerV2020InfoTimestamp,
    pub(crate) streams: RingServerV2020Streams,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum XmlEventKind {
    Start,
    End,
    Empty,
    Text,
    Cdata,
    Comment,
    Declaration,
    ProcessingInstruction,
    DocumentType,
    GeneralReference,
    EndOfFile,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StreamsXmlError {
    InputLength {
        length: usize,
        maximum: usize,
    },
    ByteOrderMark,
    XmlSyntax {
        position: u64,
    },
    Declaration(&'static str),
    UnexpectedEvent {
        context: &'static str,
        event: XmlEventKind,
    },
    ElementName {
        context: &'static str,
        expected: &'static str,
    },
    AttributeSyntax {
        element: &'static str,
        position: u64,
    },
    AttributeOrder {
        element: &'static str,
        position: usize,
    },
    AttributeCount {
        element: &'static str,
        expected: usize,
        actual: usize,
    },
    AttributeValue {
        field: &'static str,
        reason: &'static str,
    },
    Allocation {
        target: &'static str,
        requested: usize,
    },
    AccountingOverflow,
    RootEmptySyntax,
    EmptyStation,
    NonEmptyStreamSyntax,
    StationCount {
        count: usize,
        maximum: usize,
    },
    StreamCount {
        count: usize,
        maximum: usize,
    },
    DuplicateStation,
    StationOrder,
    DuplicateStream,
    StreamOrder,
    StreamTimeOrder,
    Transport(ParseError),
}

impl StreamsXmlError {
    pub(crate) const fn category(&self) -> &'static str {
        match self {
            Self::InputLength { .. } => "input_length",
            Self::ByteOrderMark => "byte_order_mark",
            Self::XmlSyntax { .. } => "xml_syntax",
            Self::Declaration(_) => "declaration",
            Self::UnexpectedEvent { .. } | Self::ElementName { .. } => "structure",
            Self::AttributeSyntax { .. }
            | Self::AttributeOrder { .. }
            | Self::AttributeCount { .. } => "attributes",
            Self::AttributeValue { .. } => "attribute_value",
            Self::Allocation { .. } => "allocation",
            Self::AccountingOverflow => "accounting",
            Self::RootEmptySyntax | Self::EmptyStation | Self::NonEmptyStreamSyntax => {
                "producer_shape"
            }
            Self::StationCount { .. } | Self::StreamCount { .. } => "count_bound",
            Self::DuplicateStation | Self::DuplicateStream => "duplicate_identity",
            Self::StationOrder | Self::StreamOrder => "identity_order",
            Self::StreamTimeOrder => "time_order",
            Self::Transport(_) => "transport",
        }
    }
}

impl fmt::Display for StreamsXmlError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InputLength { length, maximum } => write!(
                formatter,
                "RingServer v2020.075 STREAMS XML length {length} is outside 1..={maximum} bytes"
            ),
            Self::ByteOrderMark => formatter.write_str(
                "RingServer v2020.075 STREAMS XML must not begin with a byte-order mark",
            ),
            Self::XmlSyntax { position } => write!(
                formatter,
                "RingServer v2020.075 STREAMS XML is not well formed at byte {position}"
            ),
            Self::Declaration(field) => write!(
                formatter,
                "RingServer v2020.075 STREAMS XML declaration has an unsupported {field}"
            ),
            Self::UnexpectedEvent { context, event } => write!(
                formatter,
                "RingServer v2020.075 STREAMS XML has unexpected {event:?} in {context}"
            ),
            Self::ElementName { context, expected } => write!(
                formatter,
                "RingServer v2020.075 STREAMS XML expected `{expected}` in {context}"
            ),
            Self::AttributeSyntax { element, position } => write!(
                formatter,
                "RingServer v2020.075 `{element}` attributes are malformed at byte {position}"
            ),
            Self::AttributeOrder { element, position } => write!(
                formatter,
                "RingServer v2020.075 `{element}` attribute {position} is not the registered field"
            ),
            Self::AttributeCount {
                element,
                expected,
                actual,
            } => write!(
                formatter,
                "RingServer v2020.075 `{element}` has {actual} attributes instead of {expected}"
            ),
            Self::AttributeValue { field, reason } => write!(
                formatter,
                "RingServer v2020.075 `{field}` attribute is invalid: {reason}"
            ),
            Self::Allocation { target, requested } => write!(
                formatter,
                "reserve {requested} bytes or entries for RingServer v2020.075 {target}"
            ),
            Self::AccountingOverflow => formatter
                .write_str("RingServer v2020.075 STREAMS XML accounting overflow"),
            Self::RootEmptySyntax => formatter.write_str(
                "RingServer v2020.075 empty STREAMS inventory must use the producer empty-root syntax",
            ),
            Self::EmptyStation => formatter.write_str(
                "RingServer v2020.075 STREAMS station must contain at least one stream",
            ),
            Self::NonEmptyStreamSyntax => formatter.write_str(
                "RingServer v2020.075 STREAMS stream must use the producer empty-element syntax",
            ),
            Self::StationCount { count, maximum } => write!(
                formatter,
                "RingServer v2020.075 STREAMS station count {count} exceeds {maximum}"
            ),
            Self::StreamCount { count, maximum } => write!(
                formatter,
                "RingServer v2020.075 STREAMS stream count {count} exceeds {maximum}"
            ),
            Self::DuplicateStation => formatter.write_str(
                "RingServer v2020.075 STREAMS contains a duplicate station identity",
            ),
            Self::StationOrder => formatter.write_str(
                "RingServer v2020.075 STREAMS station identities are not strictly ordered",
            ),
            Self::DuplicateStream => formatter.write_str(
                "RingServer v2020.075 STREAMS contains a duplicate stream identity",
            ),
            Self::StreamOrder => formatter.write_str(
                "RingServer v2020.075 STREAMS stream identities are not strictly ordered",
            ),
            Self::StreamTimeOrder => formatter.write_str(
                "RingServer v2020.075 STREAMS begin time is later than its end time",
            ),
            Self::Transport(source) => write!(
                formatter,
                "validate RingServer v2020.075 INFO transport before XML: {source}"
            ),
        }
    }
}

impl std::error::Error for StreamsXmlError {}

#[derive(Debug, Clone, Copy)]
struct ParseLimits {
    stations: usize,
    streams: usize,
}

const REGISTERED_LIMITS: ParseLimits = ParseLimits {
    stations: RINGSERVER_V2020_STREAMS_MAX_STATIONS,
    streams: RINGSERVER_V2020_STREAMS_MAX_STREAMS,
};

pub(crate) fn parse_ringserver_v2020_streams_response(
    response: &[u8],
) -> Result<ValidatedRingServerV2020StreamsResponse, StreamsXmlError> {
    let extracted =
        extract_ringserver_v2020_info_response(response).map_err(StreamsXmlError::Transport)?;
    let streams = parse_ringserver_v2020_streams_xml(&extracted.bytes)?;
    Ok(ValidatedRingServerV2020StreamsResponse {
        records: extracted.records,
        transport_timestamp: extracted.timestamp,
        streams,
    })
}

pub(crate) fn parse_ringserver_v2020_streams_xml(
    input: &[u8],
) -> Result<RingServerV2020Streams, StreamsXmlError> {
    parse_with_limits(input, REGISTERED_LIMITS)
}

fn parse_with_limits(
    input: &[u8],
    limits: ParseLimits,
) -> Result<RingServerV2020Streams, StreamsXmlError> {
    if input.is_empty() || input.len() > RINGSERVER_V2020_STREAMS_XML_MAX_BYTES {
        return Err(StreamsXmlError::InputLength {
            length: input.len(),
            maximum: RINGSERVER_V2020_STREAMS_XML_MAX_BYTES,
        });
    }
    if input.starts_with(&[0xef, 0xbb, 0xbf]) {
        return Err(StreamsXmlError::ByteOrderMark);
    }

    let mut reader = Reader::from_reader(input);
    {
        let config = reader.config_mut();
        config.allow_dangling_amp = false;
        config.allow_unmatched_ends = false;
        config.enable_all_checks(true);
        config.expand_empty_elements = false;
        config.trim_markup_names_in_closing_tags = false;
        config.trim_text(false);
    }

    let declaration = read_event(&mut reader)?;
    let Event::Decl(declaration) = declaration else {
        return Err(StreamsXmlError::UnexpectedEvent {
            context: "document start",
            event: event_kind(&declaration),
        });
    };
    validate_declaration(&declaration, reader.buffer_position())?;

    let root = read_event(&mut reader)?;
    match root {
        Event::Empty(root) => {
            require_element_name(&root, b"seedlink", "document root", "seedlink")?;
            let (software, organization, started) =
                parse_root_attributes(&root, reader.buffer_position())?;
            require_eof(&mut reader)?;
            Ok(RingServerV2020Streams {
                software,
                organization,
                started,
                stations: Vec::new(),
                stream_count: 0,
            })
        }
        Event::Start(root) => {
            require_element_name(&root, b"seedlink", "document root", "seedlink")?;
            let (software, organization, started) =
                parse_root_attributes(&root, reader.buffer_position())?;
            parse_nonempty_root(&mut reader, software, organization, started, limits)
        }
        other => Err(StreamsXmlError::UnexpectedEvent {
            context: "document root",
            event: event_kind(&other),
        }),
    }
}

fn parse_nonempty_root(
    reader: &mut Reader<&[u8]>,
    software: String,
    organization: String,
    started: RingServerProducerUtcSecond,
    limits: ParseLimits,
) -> Result<RingServerV2020Streams, StreamsXmlError> {
    let mut stations = Vec::new();
    let mut stream_count = 0_usize;
    loop {
        let event = read_event(reader)?;
        match event {
            Event::Start(station) => {
                require_element_name(&station, b"station", "seedlink root", "station")?;
                let next_count = stations
                    .len()
                    .checked_add(1)
                    .ok_or(StreamsXmlError::AccountingOverflow)?;
                if next_count > limits.stations {
                    return Err(StreamsXmlError::StationCount {
                        count: next_count,
                        maximum: limits.stations,
                    });
                }
                let header = parse_station_attributes(&station, reader.buffer_position())?;
                validate_station_order(stations.last(), &header)?;
                let station = parse_station_contents(reader, header, &mut stream_count, limits)?;
                stations
                    .try_reserve(1)
                    .map_err(|_| StreamsXmlError::Allocation {
                        target: "station vector",
                        requested: next_count,
                    })?;
                stations.push(station);
            }
            Event::Empty(station) => {
                require_element_name(&station, b"station", "seedlink root", "station")?;
                return Err(StreamsXmlError::EmptyStation);
            }
            Event::End(end) => {
                if end.name().as_ref() != b"seedlink" {
                    return Err(StreamsXmlError::ElementName {
                        context: "seedlink root end",
                        expected: "seedlink",
                    });
                }
                if stations.is_empty() {
                    return Err(StreamsXmlError::RootEmptySyntax);
                }
                require_eof(reader)?;
                return Ok(RingServerV2020Streams {
                    software,
                    organization,
                    started,
                    stations,
                    stream_count,
                });
            }
            other => {
                return Err(StreamsXmlError::UnexpectedEvent {
                    context: "seedlink root",
                    event: event_kind(&other),
                });
            }
        }
    }
}

#[derive(Debug)]
struct StationHeader {
    name: String,
    network: String,
    begin_sequence: RingServerPacketSequence,
    end_sequence: RingServerPacketSequence,
}

fn parse_station_contents(
    reader: &mut Reader<&[u8]>,
    header: StationHeader,
    stream_count: &mut usize,
    limits: ParseLimits,
) -> Result<RingServerV2020Station, StreamsXmlError> {
    let mut streams = Vec::new();
    loop {
        let event = read_event(reader)?;
        match event {
            Event::Empty(stream) => {
                require_element_name(&stream, b"stream", "station", "stream")?;
                let next_count = stream_count
                    .checked_add(1)
                    .ok_or(StreamsXmlError::AccountingOverflow)?;
                if next_count > limits.streams {
                    return Err(StreamsXmlError::StreamCount {
                        count: next_count,
                        maximum: limits.streams,
                    });
                }
                let parsed = parse_stream_attributes(&stream, reader.buffer_position())?;
                validate_stream_order(streams.last(), &parsed)?;
                streams
                    .try_reserve(1)
                    .map_err(|_| StreamsXmlError::Allocation {
                        target: "stream vector",
                        requested: next_count,
                    })?;
                streams.push(parsed);
                *stream_count = next_count;
            }
            Event::Start(stream) => {
                require_element_name(&stream, b"stream", "station", "stream")?;
                return Err(StreamsXmlError::NonEmptyStreamSyntax);
            }
            Event::End(end) => {
                if end.name().as_ref() != b"station" {
                    return Err(StreamsXmlError::ElementName {
                        context: "station end",
                        expected: "station",
                    });
                }
                if streams.is_empty() {
                    return Err(StreamsXmlError::EmptyStation);
                }
                return Ok(RingServerV2020Station {
                    name: header.name,
                    network: header.network,
                    begin_sequence: header.begin_sequence,
                    end_sequence: header.end_sequence,
                    streams,
                });
            }
            other => {
                return Err(StreamsXmlError::UnexpectedEvent {
                    context: "station",
                    event: event_kind(&other),
                });
            }
        }
    }
}

fn validate_declaration(
    declaration: &BytesDecl<'_>,
    _position: u64,
) -> Result<(), StreamsXmlError> {
    if &**declaration != RINGSERVER_V2020_XML_DECLARATION {
        return Err(StreamsXmlError::Declaration("lexical profile"));
    }
    Ok(())
}

fn parse_root_attributes(
    root: &BytesStart<'_>,
    position: u64,
) -> Result<(String, String, RingServerProducerUtcSecond), StreamsXmlError> {
    let [software, organization, started] =
        exact_attributes(root.attributes(), "seedlink", position, &ROOT_ATTRIBUTES)?;
    if software != RINGSERVER_V2020_SOFTWARE {
        return Err(StreamsXmlError::AttributeValue {
            field: "software",
            reason: "not the exact tagged producer value",
        });
    }
    validate_organization(&organization)?;
    let started = parse_producer_utc_second(&started, "started")?;
    Ok((software, organization, started))
}

fn parse_station_attributes(
    station: &BytesStart<'_>,
    position: u64,
) -> Result<StationHeader, StreamsXmlError> {
    let [
        name,
        network,
        description,
        begin_sequence,
        end_sequence,
        stream_check,
    ] = exact_attributes(
        station.attributes(),
        "station",
        position,
        &STATION_ATTRIBUTES,
    )?;
    validate_source_component(&name, "station name", false)?;
    validate_source_component(&network, "network", false)?;
    if description
        .strip_suffix(" Station")
        .is_none_or(|prefix| prefix != network)
    {
        return Err(StreamsXmlError::AttributeValue {
            field: "description",
            reason: "not derived exactly from network",
        });
    }
    if stream_check != "enabled" {
        return Err(StreamsXmlError::AttributeValue {
            field: "stream_check",
            reason: "not `enabled`",
        });
    }
    Ok(StationHeader {
        name,
        network,
        begin_sequence: parse_packet_sequence(begin_sequence, "begin_seq")?,
        end_sequence: parse_packet_sequence(end_sequence, "end_seq")?,
    })
}

fn parse_stream_attributes(
    stream: &BytesStart<'_>,
    position: u64,
) -> Result<RingServerV2020Stream, StreamsXmlError> {
    let [location, seedname, stream_type, begin_time, end_time] =
        exact_attributes(stream.attributes(), "stream", position, &STREAM_ATTRIBUTES)?;
    validate_source_component(&location, "location", true)?;
    validate_source_component(&seedname, "seedname", false)?;
    if stream_type != "D" {
        return Err(StreamsXmlError::AttributeValue {
            field: "type",
            reason: "not `D`",
        });
    }
    let begin_time = parse_producer_utc_second(&begin_time, "begin_time")?;
    let end_time = parse_producer_utc_second(&end_time, "end_time")?;
    if begin_time > end_time {
        return Err(StreamsXmlError::StreamTimeOrder);
    }
    Ok(RingServerV2020Stream {
        location,
        seedname,
        begin_time,
        end_time,
    })
}

fn exact_attributes<const N: usize>(
    mut attributes: Attributes<'_>,
    element: &'static str,
    position: u64,
    expected: &[(&'static str, &'static [u8]); N],
) -> Result<[String; N], StreamsXmlError> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(N)
        .map_err(|_| StreamsXmlError::Allocation {
            target: "attribute value vector",
            requested: N,
        })?;
    for (index, (field, key)) in expected.iter().enumerate() {
        let Some(attribute) = attributes.next() else {
            return Err(StreamsXmlError::AttributeCount {
                element,
                expected: N,
                actual: index,
            });
        };
        let attribute =
            attribute.map_err(|_| StreamsXmlError::AttributeSyntax { element, position })?;
        if attribute.key.as_ref() != *key {
            return Err(StreamsXmlError::AttributeOrder {
                element,
                position: index + 1,
            });
        }
        let normalized = attribute
            .normalized_value(XmlVersion::Explicit1_0)
            .map_err(|_| StreamsXmlError::AttributeValue {
                field,
                reason: "not valid XML 1.0 UTF-8 attribute text",
            })?;
        values.push(copy_normalized_value(normalized, field)?);
    }
    if let Some(attribute) = attributes.next() {
        let _attribute =
            attribute.map_err(|_| StreamsXmlError::AttributeSyntax { element, position })?;
        return Err(StreamsXmlError::AttributeCount {
            element,
            expected: N,
            actual: N + 1,
        });
    }
    match values.try_into() {
        Ok(values) => Ok(values),
        Err(values) => Err(StreamsXmlError::AttributeCount {
            element,
            expected: N,
            actual: values.len(),
        }),
    }
}

fn copy_normalized_value(
    value: Cow<'_, str>,
    field: &'static str,
) -> Result<String, StreamsXmlError> {
    let mut owned = String::new();
    owned
        .try_reserve_exact(value.len())
        .map_err(|_| StreamsXmlError::Allocation {
            target: field,
            requested: value.len(),
        })?;
    owned.push_str(&value);
    Ok(owned)
}

fn validate_organization(value: &str) -> Result<(), StreamsXmlError> {
    if value.is_empty()
        || !value
            .as_bytes()
            .iter()
            .all(|byte| byte.is_ascii_graphic() || *byte == b' ')
    {
        return Err(StreamsXmlError::AttributeValue {
            field: "organization",
            reason: "not nonempty printable ASCII with ordinary spaces",
        });
    }
    Ok(())
}

fn validate_source_component(
    value: &str,
    field: &'static str,
    empty_allowed: bool,
) -> Result<(), StreamsXmlError> {
    if (!empty_allowed && value.is_empty())
        || value.len() > RINGSERVER_V2020_SOURCE_COMPONENT_MAX_BYTES
        || !value.as_bytes().iter().all(u8::is_ascii_graphic)
    {
        return Err(StreamsXmlError::AttributeValue {
            field,
            reason: "outside the exact visible-ASCII nine-byte component bound",
        });
    }
    Ok(())
}

fn parse_packet_sequence(
    text: String,
    field: &'static str,
) -> Result<RingServerPacketSequence, StreamsXmlError> {
    let bytes = text.as_bytes();
    if !(6..=16).contains(&bytes.len())
        || !bytes
            .iter()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'A'..=b'F'))
        || (bytes.len() > 6 && bytes.first() == Some(&b'0'))
    {
        return Err(StreamsXmlError::AttributeValue {
            field,
            reason: "not canonical uppercase hexadecimal of width six through sixteen",
        });
    }
    let mut value = 0_u64;
    for byte in bytes {
        let digit = match byte {
            b'0'..=b'9' => u64::from(*byte - b'0'),
            b'A'..=b'F' => u64::from(*byte - b'A' + 10),
            _ => {
                return Err(StreamsXmlError::AttributeValue {
                    field,
                    reason: "not canonical uppercase hexadecimal",
                });
            }
        };
        value = value
            .checked_mul(16)
            .and_then(|current| current.checked_add(digit))
            .ok_or(StreamsXmlError::AttributeValue {
                field,
                reason: "hexadecimal value overflow",
            })?;
    }
    if value == 0 {
        return Err(StreamsXmlError::AttributeValue {
            field,
            reason: "zero is not a RingServer packet identity",
        });
    }
    Ok(RingServerPacketSequence { text, value })
}

fn parse_producer_utc_second(
    text: &str,
    field: &'static str,
) -> Result<RingServerProducerUtcSecond, StreamsXmlError> {
    let bytes = text.as_bytes();
    if bytes.len() != 19
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b' '
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return Err(invalid_time(field, "not `YYYY-MM-DD HH:MM:SS`"));
    }
    let year = parse_decimal_u16(&bytes[0..4]).ok_or_else(|| invalid_time(field, "year"))?;
    let month = parse_decimal_u8(&bytes[5..7]).ok_or_else(|| invalid_time(field, "month"))?;
    let day = parse_decimal_u8(&bytes[8..10]).ok_or_else(|| invalid_time(field, "day"))?;
    let hour = parse_decimal_u8(&bytes[11..13]).ok_or_else(|| invalid_time(field, "hour"))?;
    let minute = parse_decimal_u8(&bytes[14..16]).ok_or_else(|| invalid_time(field, "minute"))?;
    let second = parse_decimal_u8(&bytes[17..19]).ok_or_else(|| invalid_time(field, "second"))?;
    if year == 0 {
        return Err(invalid_time(field, "year zero"));
    }
    let maximum_day = days_in_month(year, month).ok_or_else(|| invalid_time(field, "month"))?;
    if day == 0 || day > maximum_day {
        return Err(invalid_time(field, "Gregorian day"));
    }
    if hour > 23 || minute > 59 || second > 59 {
        return Err(invalid_time(field, "clock component"));
    }
    Ok(RingServerProducerUtcSecond {
        year,
        month,
        day,
        hour,
        minute,
        second,
    })
}

fn invalid_time(field: &'static str, reason: &'static str) -> StreamsXmlError {
    StreamsXmlError::AttributeValue { field, reason }
}

fn parse_decimal_u16(bytes: &[u8]) -> Option<u16> {
    let mut value = 0_u16;
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    for byte in bytes {
        value = value
            .checked_mul(10)?
            .checked_add(u16::from(*byte - b'0'))?;
    }
    Some(value)
}

fn parse_decimal_u8(bytes: &[u8]) -> Option<u8> {
    u8::try_from(parse_decimal_u16(bytes)?).ok()
}

fn days_in_month(year: u16, month: u8) -> Option<u8> {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => Some(31),
        4 | 6 | 9 | 11 => Some(30),
        2 if is_gregorian_leap_year(year) => Some(29),
        2 => Some(28),
        _ => None,
    }
}

fn is_gregorian_leap_year(year: u16) -> bool {
    year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
}

fn validate_station_order(
    previous: Option<&RingServerV2020Station>,
    next: &StationHeader,
) -> Result<(), StreamsXmlError> {
    let Some(previous) = previous else {
        return Ok(());
    };
    match (previous.network.as_str(), previous.name.as_str())
        .cmp(&(next.network.as_str(), next.name.as_str()))
    {
        std::cmp::Ordering::Less => Ok(()),
        std::cmp::Ordering::Equal => Err(StreamsXmlError::DuplicateStation),
        std::cmp::Ordering::Greater => Err(StreamsXmlError::StationOrder),
    }
}

fn validate_stream_order(
    previous: Option<&RingServerV2020Stream>,
    next: &RingServerV2020Stream,
) -> Result<(), StreamsXmlError> {
    let Some(previous) = previous else {
        return Ok(());
    };
    match (previous.location.as_str(), previous.seedname.as_str())
        .cmp(&(next.location.as_str(), next.seedname.as_str()))
    {
        std::cmp::Ordering::Less => Ok(()),
        std::cmp::Ordering::Equal => Err(StreamsXmlError::DuplicateStream),
        std::cmp::Ordering::Greater => Err(StreamsXmlError::StreamOrder),
    }
}

fn require_element_name(
    element: &BytesStart<'_>,
    expected_name: &[u8],
    context: &'static str,
    expected: &'static str,
) -> Result<(), StreamsXmlError> {
    if element.name().as_ref() == expected_name {
        Ok(())
    } else {
        Err(StreamsXmlError::ElementName { context, expected })
    }
}

fn require_eof(reader: &mut Reader<&[u8]>) -> Result<(), StreamsXmlError> {
    let event = read_event(reader)?;
    if matches!(event, Event::Eof) {
        Ok(())
    } else {
        Err(StreamsXmlError::UnexpectedEvent {
            context: "document trailing content",
            event: event_kind(&event),
        })
    }
}

fn read_event<'a>(reader: &mut Reader<&'a [u8]>) -> Result<Event<'a>, StreamsXmlError> {
    reader.read_event().map_err(|_| StreamsXmlError::XmlSyntax {
        position: reader.error_position(),
    })
}

const fn event_kind(event: &Event<'_>) -> XmlEventKind {
    match event {
        Event::Start(_) => XmlEventKind::Start,
        Event::End(_) => XmlEventKind::End,
        Event::Empty(_) => XmlEventKind::Empty,
        Event::Text(_) => XmlEventKind::Text,
        Event::CData(_) => XmlEventKind::Cdata,
        Event::Comment(_) => XmlEventKind::Comment,
        Event::Decl(_) => XmlEventKind::Declaration,
        Event::PI(_) => XmlEventKind::ProcessingInstruction,
        Event::DocType(_) => XmlEventKind::DocumentType,
        Event::GeneralRef(_) => XmlEventKind::GeneralReference,
        Event::Eof => XmlEventKind::EndOfFile,
    }
}

pub(crate) fn exercise_fuzz_input(data: &[u8]) {
    let xml_result = parse_ringserver_v2020_streams_xml(data);
    if let Err(error) = &xml_result {
        let _category = error.category();
    }
    let composed_result = parse_ringserver_v2020_streams_response(data);
    if let Err(error) = &composed_result {
        let _category = error.category();
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::{
        ParseLimits, RINGSERVER_V2020_SOFTWARE, RINGSERVER_V2020_STREAMS_MAX_STATIONS,
        RINGSERVER_V2020_STREAMS_MAX_STREAMS, RINGSERVER_V2020_STREAMS_XML_MAX_BYTES,
        RingServerProducerUtcSecond, StreamsXmlError, days_in_month, parse_packet_sequence,
        parse_producer_utc_second, parse_ringserver_v2020_streams_response,
        parse_ringserver_v2020_streams_xml, parse_with_limits, validate_source_component,
    };
    use crate::provider_audit::parser::{
        RINGSERVER_V2020_INFO_DATA_OFFSET, RINGSERVER_V2020_INFO_MAX_FRAGMENT_BYTES,
        SEEDLINK3_INFO_FRAME_BYTES, SEEDLINK3_INFO_RECORD_BYTES, decode_seed,
    };

    const DECLARATION: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>";
    const STARTED: &str = "2024-02-29 12:34:56";
    const BEGIN: &str = "2024-02-29 12:00:00";
    const END: &str = "2024-02-29 13:00:00";

    fn root_start(organization: &str, started: &str) -> String {
        format!(
            "{DECLARATION}<seedlink software=\"{RINGSERVER_V2020_SOFTWARE}\" organization=\"{organization}\" started=\"{started}\">"
        )
    }

    fn empty_document(organization: &str) -> String {
        format!(
            "{DECLARATION}<seedlink software=\"{RINGSERVER_V2020_SOFTWARE}\" organization=\"{organization}\" started=\"{STARTED}\"/>"
        )
    }

    fn stream(location: &str, seedname: &str, begin: &str, end: &str) -> String {
        format!(
            "<stream location=\"{location}\" seedname=\"{seedname}\" type=\"D\" begin_time=\"{begin}\" end_time=\"{end}\"/>"
        )
    }

    fn station(
        name: &str,
        network: &str,
        begin_sequence: &str,
        end_sequence: &str,
        streams: &str,
    ) -> String {
        format!(
            "<station name=\"{name}\" network=\"{network}\" description=\"{network} Station\" begin_seq=\"{begin_sequence}\" end_seq=\"{end_sequence}\" stream_check=\"enabled\">{streams}</station>"
        )
    }

    fn document(stations: &str) -> String {
        format!(
            "{}{stations}</seedlink>",
            root_start("Project Fixture", STARTED)
        )
    }

    fn valid_document() -> String {
        let first_streams = format!(
            "{}{}",
            stream("", "BHZ", BEGIN, END),
            stream("00", "BHN", BEGIN, END)
        );
        let stations = format!(
            "{}{}",
            station("AAA", "FR", "000001", "FFFFFF", &first_streams),
            station(
                "BBB",
                "GR",
                "1000000",
                "000001",
                &stream("10", "HHZ", BEGIN, END)
            )
        );
        document(&stations)
    }

    fn wrap_streams_xml(xml: &[u8]) -> Vec<u8> {
        let chunks = xml.chunks(RINGSERVER_V2020_INFO_MAX_FRAGMENT_BYTES);
        let chunk_count = chunks.len();
        let mut response = Vec::with_capacity(chunk_count * SEEDLINK3_INFO_FRAME_BYTES);
        for (index, fragment) in chunks.enumerate() {
            let sequence = index + 1;
            let sequence_text = format!("{sequence:06}");
            let sample_count = u16::try_from(fragment.len()).expect("fragment bound fits u16");
            let mut record = [0_u8; SEEDLINK3_INFO_RECORD_BYTES];
            record[..6].copy_from_slice(sequence_text.as_bytes());
            record[6] = b'D';
            record[7] = b' ';
            record[8..13].copy_from_slice(b"INFO ");
            record[13..15].copy_from_slice(b"  ");
            record[15..18].copy_from_slice(b"INF");
            record[18..20].copy_from_slice(b"SL");
            record[20..22].copy_from_slice(&2024_u16.to_be_bytes());
            record[22..24].copy_from_slice(&60_u16.to_be_bytes());
            record[24] = 12;
            record[25] = 34;
            record[26] = 56;
            record[28..30].copy_from_slice(&7_890_u16.to_be_bytes());
            record[30..32].copy_from_slice(&sample_count.to_be_bytes());
            record[39] = 1;
            record[44..46].copy_from_slice(&56_u16.to_be_bytes());
            record[46..48].copy_from_slice(&48_u16.to_be_bytes());
            record[48..50].copy_from_slice(&1_000_u16.to_be_bytes());
            record[53] = 1;
            record[54] = 9;
            let fragment_end = RINGSERVER_V2020_INFO_DATA_OFFSET + fragment.len();
            record[RINGSERVER_V2020_INFO_DATA_OFFSET..fragment_end].copy_from_slice(fragment);

            let mut frame = [0_u8; SEEDLINK3_INFO_FRAME_BYTES];
            frame[..6].copy_from_slice(b"SLINFO");
            frame[6] = b' ';
            frame[7] = if sequence == chunk_count { b' ' } else { b'*' };
            frame[8..].copy_from_slice(&record);
            response.extend_from_slice(&frame);
        }
        response
    }

    #[test]
    fn exact_empty_and_nonempty_documents_round_trip_deterministically()
    -> Result<(), StreamsXmlError> {
        let empty = parse_ringserver_v2020_streams_xml(empty_document("Ring Server").as_bytes())?;
        assert_eq!(empty.software, RINGSERVER_V2020_SOFTWARE);
        assert_eq!(empty.organization, "Ring Server");
        assert_eq!(empty.started.year, 2024);
        assert!(empty.stations.is_empty());
        assert_eq!(empty.stream_count, 0);

        let xml = valid_document();
        let parsed = parse_ringserver_v2020_streams_xml(xml.as_bytes())?;
        assert_eq!(parsed, parse_ringserver_v2020_streams_xml(xml.as_bytes())?);
        assert_eq!(parsed.organization, "Project Fixture");
        assert_eq!(parsed.stations.len(), 2);
        assert_eq!(parsed.stream_count, 3);
        assert_eq!(parsed.stations[0].network, "FR");
        assert_eq!(parsed.stations[0].name, "AAA");
        assert_eq!(parsed.stations[0].begin_sequence.text, "000001");
        assert_eq!(parsed.stations[0].begin_sequence.value, 1);
        assert_eq!(parsed.stations[0].end_sequence.value, 0x00ff_ffff);
        assert_eq!(parsed.stations[0].streams[0].location, "");
        assert_eq!(parsed.stations[0].streams[0].seedname, "BHZ");
        assert_eq!(parsed.stations[1].begin_sequence.value, 0x0100_0000);
        assert_eq!(parsed.stations[1].end_sequence.value, 1);
        Ok(())
    }

    #[test]
    fn predefined_and_numeric_attribute_references_preserve_decoded_identity()
    -> Result<(), StreamsXmlError> {
        let source = station(
            "A&#65;",
            "F&amp;",
            "000001",
            "000002",
            &stream("", "BH&#90;", BEGIN, END),
        );
        let xml = format!(
            "{}{}{}",
            root_start("Project &amp; Fixture", STARTED),
            source,
            "</seedlink>"
        );
        let parsed = parse_ringserver_v2020_streams_xml(xml.as_bytes())?;
        assert_eq!(parsed.organization, "Project & Fixture");
        assert_eq!(parsed.stations[0].network, "F&");
        assert_eq!(parsed.stations[0].name, "AA");
        assert_eq!(parsed.stations[0].streams[0].seedname, "BHZ");
        Ok(())
    }

    #[test]
    fn input_declaration_and_empty_shape_bounds_are_explicit() {
        assert!(matches!(
            parse_ringserver_v2020_streams_xml(&[]),
            Err(StreamsXmlError::InputLength { length: 0, .. })
        ));
        let oversized = vec![b' '; RINGSERVER_V2020_STREAMS_XML_MAX_BYTES + 1];
        assert!(matches!(
            parse_ringserver_v2020_streams_xml(&oversized),
            Err(StreamsXmlError::InputLength { length, maximum })
                if length == RINGSERVER_V2020_STREAMS_XML_MAX_BYTES + 1
                    && maximum == RINGSERVER_V2020_STREAMS_XML_MAX_BYTES
        ));

        for invalid in [
            empty_document("Ring Server").replacen("<?xml", " <?xml", 1),
            empty_document("Ring Server").replacen("version=\"1.0\"", "version=\"1.1\"", 1),
            empty_document("Ring Server").replacen("encoding=\"utf-8\"", "encoding=\"UTF-8\"", 1),
            empty_document("Ring Server").replacen(" encoding=\"utf-8\"", "", 1),
            empty_document("Ring Server").replacen(
                "encoding=\"utf-8\"",
                "encoding=\"utf-8\" standalone=\"yes\"",
                1,
            ),
        ] {
            assert!(parse_ringserver_v2020_streams_xml(invalid.as_bytes()).is_err());
        }
        let mut bom = vec![0xef, 0xbb, 0xbf];
        bom.extend_from_slice(empty_document("Ring Server").as_bytes());
        assert_eq!(
            parse_ringserver_v2020_streams_xml(&bom),
            Err(StreamsXmlError::ByteOrderMark)
        );

        let explicit_empty = format!("{}</seedlink>", root_start("Ring Server", STARTED));
        assert_eq!(
            parse_ringserver_v2020_streams_xml(explicit_empty.as_bytes()),
            Err(StreamsXmlError::RootEmptySyntax)
        );
    }

    #[test]
    fn non_producer_events_namespaces_and_trailing_content_are_rejected() {
        let valid = valid_document();
        let cases = [
            valid.replacen("?><seedlink", "?><!--comment--><seedlink", 1),
            valid.replacen("><station", ">\n<station", 1),
            valid.replacen("><stream", "><![CDATA[x]]><stream", 1),
            valid.replacen("><stream", ">text<stream", 1),
            valid.replacen("<seedlink ", "<seedlink xmlns=\"urn:test\" ", 1),
            format!("{valid}<!--trailing-->"),
            format!("{valid}<?extra value?>"),
            format!(
                "{DECLARATION}<!DOCTYPE seedlink>{}",
                &valid[DECLARATION.len()..]
            ),
            valid.replacen("</station>", "&amp;</station>", 1),
        ];
        for case in cases {
            assert!(parse_ringserver_v2020_streams_xml(case.as_bytes()).is_err());
        }
    }

    #[test]
    fn exact_attribute_order_sets_and_derived_values_are_enforced() {
        let valid = valid_document();
        let cases = [
            valid.replacen(
                "software=\"SeedLink",
                "unknown=\"x\" software=\"SeedLink",
                1,
            ),
            valid.replacen(
                "software=\"SeedLink v3.1 (2020.075 RingServer) :: SLPROTO:3.1 CAP EXTREPLY NSWILDCARD BATCH WS:13\" organization=\"Project Fixture\"",
                "organization=\"Project Fixture\" software=\"SeedLink v3.1 (2020.075 RingServer) :: SLPROTO:3.1 CAP EXTREPLY NSWILDCARD BATCH WS:13\"",
                1,
            ),
            valid.replacen("description=\"FR Station\"", "description=\"wrong\"", 1),
            valid.replacen("stream_check=\"enabled\"", "stream_check=\"disabled\"", 1),
            valid.replacen("type=\"D\"", "type=\"T\"", 1),
            valid.replacen("name=\"AAA\" ", "", 1),
            valid.replacen("location=\"\"", "location=\"\" location=\"00\"", 1),
            valid.replacen(
                "seedname=\"BHZ\" type=\"D\"",
                "type=\"D\" seedname=\"BHZ\"",
                1,
            ),
        ];
        for case in cases {
            let error = parse_ringserver_v2020_streams_xml(case.as_bytes())
                .expect_err("changed exact attributes must fail");
            assert!(matches!(error.category(), "attributes" | "attribute_value"));
        }
    }

    #[test]
    fn identity_sequence_and_time_validation_are_typed_and_exact() -> Result<(), StreamsXmlError> {
        validate_source_component("a_Z-9", "source", false)?;
        validate_source_component("", "location", true)?;
        for invalid in ["", "A A", "ABCDEFGHIJ", "é"] {
            assert!(validate_source_component(invalid, "source", false).is_err());
        }

        for (text, value) in [
            ("000001", 1_u64),
            ("00FFFF", 0x0000_ffff_u64),
            ("1000000", 0x0100_0000),
            ("FFFFFFFFFFFFFFFF", u64::MAX),
        ] {
            let sequence = parse_packet_sequence(text.to_owned(), "sequence")?;
            assert_eq!(sequence.text, text);
            assert_eq!(sequence.value, value);
        }
        for invalid in [
            "000000",
            "00001",
            "0000001",
            "abcdef",
            "ABCDEG",
            "10000000000000000",
        ] {
            assert!(parse_packet_sequence(invalid.to_owned(), "sequence").is_err());
        }

        let leap = parse_producer_utc_second("2000-02-29 23:59:59", "time")?;
        assert_eq!(leap.day, 29);
        assert!(parse_producer_utc_second("1900-02-29 00:00:00", "time").is_err());
        assert!(parse_producer_utc_second("0000-01-01 00:00:00", "time").is_err());
        assert!(parse_producer_utc_second("2024-04-31 00:00:00", "time").is_err());
        assert!(parse_producer_utc_second("2024-01-01 24:00:00", "time").is_err());
        assert!(parse_producer_utc_second("2024-01-01 23:60:00", "time").is_err());
        assert!(parse_producer_utc_second("2024-01-01 23:59:60", "time").is_err());
        assert!(parse_producer_utc_second("2024-01-01T00:00:00Z", "time").is_err());
        Ok(())
    }

    #[test]
    fn duplicates_ordering_and_time_reversal_fail_explicitly() {
        let one = station(
            "AAA",
            "FR",
            "000001",
            "000002",
            &stream("", "BHZ", BEGIN, END),
        );
        let duplicate_stations = document(&format!("{one}{one}"));
        assert_eq!(
            parse_ringserver_v2020_streams_xml(duplicate_stations.as_bytes()),
            Err(StreamsXmlError::DuplicateStation)
        );

        let earlier = station(
            "AAA",
            "FR",
            "000001",
            "000002",
            &stream("", "BHZ", BEGIN, END),
        );
        let later = station(
            "AAA",
            "GR",
            "000001",
            "000002",
            &stream("", "BHZ", BEGIN, END),
        );
        let reversed = document(&format!("{later}{earlier}"));
        assert_eq!(
            parse_ringserver_v2020_streams_xml(reversed.as_bytes()),
            Err(StreamsXmlError::StationOrder)
        );

        let duplicate = stream("", "BHZ", BEGIN, END);
        let duplicate_streams = document(&station(
            "AAA",
            "FR",
            "000001",
            "000002",
            &format!("{duplicate}{duplicate}"),
        ));
        assert_eq!(
            parse_ringserver_v2020_streams_xml(duplicate_streams.as_bytes()),
            Err(StreamsXmlError::DuplicateStream)
        );

        let reversed_streams = document(&station(
            "AAA",
            "FR",
            "000001",
            "000002",
            &format!(
                "{}{}",
                stream("10", "BHZ", BEGIN, END),
                stream("00", "BHZ", BEGIN, END)
            ),
        ));
        assert_eq!(
            parse_ringserver_v2020_streams_xml(reversed_streams.as_bytes()),
            Err(StreamsXmlError::StreamOrder)
        );

        let reversed_time = document(&station(
            "AAA",
            "FR",
            "FFFFFF",
            "000001",
            &stream("", "BHZ", END, BEGIN),
        ));
        assert_eq!(
            parse_ringserver_v2020_streams_xml(reversed_time.as_bytes()),
            Err(StreamsXmlError::StreamTimeOrder)
        );
    }

    #[test]
    fn producer_empty_element_and_defense_in_depth_count_limits_are_enforced() {
        let empty_station = document(
            "<station name=\"AAA\" network=\"FR\" description=\"FR Station\" begin_seq=\"000001\" end_seq=\"000002\" stream_check=\"enabled\"/>",
        );
        assert_eq!(
            parse_ringserver_v2020_streams_xml(empty_station.as_bytes()),
            Err(StreamsXmlError::EmptyStation)
        );
        let nonempty_stream = document(&station(
            "AAA",
            "FR",
            "000001",
            "000002",
            "<stream location=\"\" seedname=\"BHZ\" type=\"D\" begin_time=\"2024-02-29 12:00:00\" end_time=\"2024-02-29 13:00:00\"></stream>",
        ));
        assert_eq!(
            parse_ringserver_v2020_streams_xml(nonempty_stream.as_bytes()),
            Err(StreamsXmlError::NonEmptyStreamSyntax)
        );

        let valid = valid_document();
        assert_eq!(
            parse_with_limits(
                valid.as_bytes(),
                ParseLimits {
                    stations: 0,
                    streams: RINGSERVER_V2020_STREAMS_MAX_STREAMS,
                },
            ),
            Err(StreamsXmlError::StationCount {
                count: 1,
                maximum: 0,
            })
        );
        assert_eq!(
            parse_with_limits(
                valid.as_bytes(),
                ParseLimits {
                    stations: RINGSERVER_V2020_STREAMS_MAX_STATIONS,
                    streams: 0,
                },
            ),
            Err(StreamsXmlError::StreamCount {
                count: 1,
                maximum: 0,
            })
        );
    }

    #[test]
    fn registered_count_caps_exceed_the_response_bound_structural_maxima() {
        let minimum_stream = stream("", "A", "0001-01-01 00:00:00", "0001-01-01 00:00:00");
        let minimum_station = station("A", "A", "000001", "000001", &minimum_stream);
        assert!(
            RINGSERVER_V2020_STREAMS_XML_MAX_BYTES / minimum_stream.len()
                < RINGSERVER_V2020_STREAMS_MAX_STREAMS
        );
        assert!(
            RINGSERVER_V2020_STREAMS_XML_MAX_BYTES / minimum_station.len()
                < RINGSERVER_V2020_STREAMS_MAX_STATIONS
        );
    }

    #[test]
    fn complete_binary_to_typed_composition_reuses_both_prior_validators()
    -> Result<(), StreamsXmlError> {
        let xml = valid_document();
        assert!(xml.len() > RINGSERVER_V2020_INFO_MAX_FRAGMENT_BYTES);
        let response = wrap_streams_xml(xml.as_bytes());
        let parsed = parse_ringserver_v2020_streams_response(&response)?;
        assert_eq!(parsed.records, 2);
        assert_eq!(parsed.transport_timestamp.year, 2024);
        assert_eq!(parsed.transport_timestamp.day_of_year, 60);
        assert_eq!(parsed.streams.stream_count, 3);

        let mut corrupt = response;
        corrupt[0] = b'X';
        let error = parse_ringserver_v2020_streams_response(&corrupt)
            .expect_err("corrupt outer signature must fail before XML");
        assert_eq!(error.category(), "transport");
        assert!(matches!(error, StreamsXmlError::Transport(_)));
        Ok(())
    }

    #[test]
    fn reviewed_xml_fuzz_seeds_reach_registered_success_and_failure_paths()
    -> Result<(), StreamsXmlError> {
        let valid_empty = decode_seed(include_bytes!(
            "../../../fuzz/corpus/provider_audit/ringserver-streams-xml-valid-empty"
        ))
        .ok_or(StreamsXmlError::AccountingOverflow)?;
        assert!(
            parse_ringserver_v2020_streams_xml(&valid_empty)?
                .stations
                .is_empty()
        );

        let valid_station = decode_seed(include_bytes!(
            "../../../fuzz/corpus/provider_audit/ringserver-streams-xml-valid-station"
        ))
        .ok_or(StreamsXmlError::AccountingOverflow)?;
        let station = parse_ringserver_v2020_streams_xml(&valid_station)?;
        assert_eq!(station.stations.len(), 1);
        assert_eq!(station.stream_count, 1);

        let composed = decode_seed(include_bytes!(
            "../../../fuzz/corpus/provider_audit/ringserver-streams-composed-valid"
        ))
        .ok_or(StreamsXmlError::AccountingOverflow)?;
        let composed = parse_ringserver_v2020_streams_response(&composed)?;
        assert_eq!(composed.records, 1);
        assert!(composed.streams.stations.is_empty());

        let malformed: [(&[u8], &str); 11] = [
            (
                include_bytes!(
                    "../../../fuzz/corpus/provider_audit/ringserver-streams-xml-attribute-order"
                ),
                "attributes",
            ),
            (
                include_bytes!(
                    "../../../fuzz/corpus/provider_audit/ringserver-streams-xml-bad-declaration"
                ),
                "declaration",
            ),
            (
                include_bytes!(
                    "../../../fuzz/corpus/provider_audit/ringserver-streams-xml-bad-entity"
                ),
                "attribute_value",
            ),
            (
                include_bytes!(
                    "../../../fuzz/corpus/provider_audit/ringserver-streams-xml-bad-time"
                ),
                "attribute_value",
            ),
            (
                include_bytes!(
                    "../../../fuzz/corpus/provider_audit/ringserver-streams-xml-doctype"
                ),
                "structure",
            ),
            (
                include_bytes!(
                    "../../../fuzz/corpus/provider_audit/ringserver-streams-xml-duplicate-station"
                ),
                "duplicate_identity",
            ),
            (
                include_bytes!(
                    "../../../fuzz/corpus/provider_audit/ringserver-streams-xml-duplicate-stream"
                ),
                "duplicate_identity",
            ),
            (
                include_bytes!(
                    "../../../fuzz/corpus/provider_audit/ringserver-streams-xml-oversize"
                ),
                "input_length",
            ),
            (
                include_bytes!(
                    "../../../fuzz/corpus/provider_audit/ringserver-streams-xml-stream-start-end"
                ),
                "producer_shape",
            ),
            (
                include_bytes!("../../../fuzz/corpus/provider_audit/ringserver-streams-xml-text"),
                "structure",
            ),
            (
                include_bytes!(
                    "../../../fuzz/corpus/provider_audit/ringserver-streams-xml-invalid-utf8"
                ),
                "structure",
            ),
        ];
        for (encoded, expected_category) in malformed {
            let decoded = decode_seed(encoded).unwrap_or_else(|| encoded.to_vec());
            let error = parse_ringserver_v2020_streams_xml(&decoded)
                .expect_err("reviewed malformed seed must fail");
            assert_eq!(error.category(), expected_category);
        }
        Ok(())
    }

    #[test]
    fn error_categories_do_not_copy_rejected_identity_values() {
        let invalid = valid_document().replacen("name=\"AAA\"", "name=\"secret value\"", 1);
        let error = parse_ringserver_v2020_streams_xml(invalid.as_bytes())
            .expect_err("invalid identity must fail");
        assert_eq!(error.category(), "attribute_value");
        assert!(!error.to_string().contains("secret value"));
    }

    proptest! {
        #[test]
        fn arbitrary_bytes_are_bounded_and_panic_free(data in proptest::collection::vec(any::<u8>(), 0..4096)) {
            let _result = parse_ringserver_v2020_streams_xml(&data);
            let _composed = parse_ringserver_v2020_streams_response(&data);
        }

        #[test]
        fn valid_ascii_identity_and_sequence_values_round_trip_exactly(
            network in "[A-Z][A-Z0-9_]{0,8}",
            station_name in "[A-Z][A-Z0-9_]{0,8}",
            location in "[A-Z0-9]{0,2}",
            channel in "[A-Z][A-Z0-9]{0,2}",
            sequence in 1_u32..=u32::MAX,
        ) {
            let sequence = format!("{sequence:06X}");
            let xml = document(&station(
                &station_name,
                &network,
                &sequence,
                &sequence,
                &stream(&location, &channel, BEGIN, END),
            ));
            let parsed = parse_ringserver_v2020_streams_xml(xml.as_bytes())?;
            prop_assert_eq!(&parsed.stations[0].network, &network);
            prop_assert_eq!(&parsed.stations[0].name, &station_name);
            prop_assert_eq!(&parsed.stations[0].streams[0].location, &location);
            prop_assert_eq!(&parsed.stations[0].streams[0].seedname, &channel);
            prop_assert_eq!(&parsed.stations[0].begin_sequence.text, &sequence);
        }

        #[test]
        fn producer_station_order_is_a_strict_byte_order_invariant(
            first_network in "[A-Z]{1,3}",
            second_network in "[A-Z]{1,3}",
        ) {
            prop_assume!(first_network != second_network);
            let (earlier, later) = if first_network < second_network {
                (&first_network, &second_network)
            } else {
                (&second_network, &first_network)
            };
            let earlier_station = station(
                "AAA",
                earlier,
                "000001",
                "000002",
                &stream("", "BHZ", BEGIN, END),
            );
            let later_station = station(
                "AAA",
                later,
                "000001",
                "000002",
                &stream("", "BHZ", BEGIN, END),
            );
            let ordered = document(&format!("{earlier_station}{later_station}"));
            prop_assert!(parse_ringserver_v2020_streams_xml(ordered.as_bytes()).is_ok());
            let reversed = document(&format!("{later_station}{earlier_station}"));
            prop_assert_eq!(
                parse_ringserver_v2020_streams_xml(reversed.as_bytes()),
                Err(StreamsXmlError::StationOrder)
            );
        }

        #[test]
        fn gregorian_day_boundaries_are_validated_for_generated_years_and_months(
            year in 1_u16..=9_999,
            month in 1_u8..=12,
        ) {
            let maximum_day = days_in_month(year, month).expect("generated month is valid");
            let valid = format!("{year:04}-{month:02}-{maximum_day:02} 23:59:59");
            let parsed = parse_producer_utc_second(&valid, "generated")?;
            prop_assert_eq!(parsed.year, year);
            prop_assert_eq!(parsed.month, month);
            prop_assert_eq!(parsed.day, maximum_day);
            let invalid_day = maximum_day + 1;
            let invalid = format!("{year:04}-{month:02}-{invalid_day:02} 00:00:00");
            prop_assert!(parse_producer_utc_second(&invalid, "generated").is_err());
        }
    }

    #[test]
    fn typed_utc_values_have_only_like_clock_ordering() {
        let earlier = RingServerProducerUtcSecond {
            year: 2024,
            month: 1,
            day: 1,
            hour: 0,
            minute: 0,
            second: 0,
        };
        let later = RingServerProducerUtcSecond {
            second: 1,
            ..earlier
        };
        assert!(earlier < later);
    }
}
