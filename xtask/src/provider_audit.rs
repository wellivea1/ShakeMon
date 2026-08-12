use std::{
    collections::HashSet,
    ffi::OsString,
    fs::OpenOptions,
    io::{Read, Write},
    net::{SocketAddr, TcpStream, ToSocketAddrs},
    path::{Path, PathBuf},
    str,
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::TaskError;

const AUDIT_SCHEMA_VERSION: &str = "eew.provider-audit-observation/1";
const AUDIT_PROTOCOL_VERSION: &str = "eew.provider-audit-protocol/1";
const INVENTORY_SCHEMA_VERSION: &str = "eew.provider-inventory-observation/1";
const INVENTORY_PROTOCOL_VERSION: &str = "eew.provider-inventory-query-protocol/1";
const EARTHSCOPE_HOST: &str = "rtserve.earthscope.org";
const EARTHSCOPE_PORT: u16 = 18000;
const EARTHSCOPE_STATION: &str = "IU_ANMO";
const EARTHSCOPE_STREAM: &str = "00_B_H_Z";
const PREFLIGHT_INFO_COMMAND: &str = "INFO STREAMS IU_ANMO 00_B_H_Z.2D";
const INVENTORY_INFO_COMMAND: &str = "INFO STREAMS IU_ANMO *";
const USER_AGENT_COMMAND: &str = "USERAGENT eew-iteration0-audit/0.1";
const AUDIT_MAX_PACKETS: usize = 4;
const AUDIT_MAX_PAYLOAD_BYTES: usize = 65_536;
const AUDIT_MAX_INFO_BYTES: usize = 262_144;
const AUDIT_TIMEOUT: Duration = Duration::from_secs(45);
const IO_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) fn run(
    root: &Path,
    mut arguments: impl Iterator<Item = OsString>,
) -> Result<(), TaskError> {
    let action = arguments.next().ok_or(TaskError::Usage)?;
    let output = output_argument(root, arguments)?;
    match action.to_string_lossy().as_ref() {
        "earthscope-preflight" => run_earthscope_preflight(&output),
        "earthscope-inventory" => run_earthscope_inventory(&output),
        _ => Err(TaskError::Usage),
    }
}

fn output_argument(
    root: &Path,
    mut arguments: impl Iterator<Item = OsString>,
) -> Result<PathBuf, TaskError> {
    let output_flag = arguments.next().ok_or(TaskError::Usage)?;
    if output_flag != "--output" {
        return Err(TaskError::Usage);
    }
    let output = PathBuf::from(arguments.next().ok_or(TaskError::Usage)?);
    if arguments.next().is_some() {
        return Err(TaskError::Usage);
    }
    Ok(if output.is_absolute() {
        output
    } else {
        root.join(output)
    })
}

fn run_earthscope_preflight(output: &Path) -> Result<(), TaskError> {
    ensure_new_output(output)?;
    let clock = SystemAuditClock::start();
    let started_at_utc = now_utc(&clock)?;
    let (mut stream, address) = connect_earthscope(&clock)?;
    configure_stream(&stream)?;
    let hello = negotiate_seedlink_v4(&mut stream, &clock)?;
    let info = query_registered_stream_info(&mut stream, &clock)?;
    send_expect_ok_before_deadline(&mut stream, &clock, "STATION IU_ANMO")?;
    send_expect_ok_before_deadline(&mut stream, &clock, "SELECT 00_B_H_Z.2D")?;
    send_expect_ok_before_deadline(&mut stream, &clock, "DATA")?;
    send_command_before_deadline(&mut stream, &clock, "END")?;

    let mut packets = Vec::new();
    let mut prior_arrival = Duration::ZERO;
    while packets.len() < AUDIT_MAX_PACKETS && clock.elapsed() < AUDIT_TIMEOUT {
        set_operation_timeout(&stream, &clock)?;
        let mut header = [0_u8; 17];
        stream
            .read_exact(&mut header)
            .map_err(|source| TaskError::Audit(format!("read SeedLink header: {source}")))?;
        let parsed_header = parse_seedlink_header(header, AUDIT_MAX_PAYLOAD_BYTES, true)?;
        set_operation_timeout(&stream, &clock)?;
        let station = read_station_id(&mut stream, parsed_header.station_length, "data packet")?;
        if station != EARTHSCOPE_STATION {
            return Err(TaskError::Audit(format!(
                "provider returned unregistered station `{station}`"
            )));
        }
        set_operation_timeout(&stream, &clock)?;
        let mut payload = vec![0_u8; parsed_header.payload_length];
        stream
            .read_exact(&mut payload)
            .map_err(|source| TaskError::Audit(format!("read SeedLink payload: {source}")))?;
        ensure_before_deadline(&clock)?;
        let arrived = clock.elapsed();
        let interarrival = arrived
            .checked_sub(prior_arrival)
            .ok_or_else(|| TaskError::Audit("monotonic audit clock moved backwards".to_owned()))?;
        packets.push(AuditPacket {
            ordinal: packets.len() + 1,
            arrival_utc: now_utc(&clock)?,
            arrival_monotonic_ns: duration_nanos(arrived)?,
            interarrival_ns: duration_nanos(interarrival)?,
            station_id: station,
            sequence: parsed_header.sequence,
            format: parsed_header.format,
            subformat: parsed_header.subformat,
            payload_length: parsed_header.payload_length,
            payload_sha256: sha256_hex(&payload),
        });
        prior_arrival = arrived;
    }

    if packets.is_empty() {
        return Err(TaskError::Audit(
            "no packets arrived within the registered observation window".to_owned(),
        ));
    }
    let sequence_strictly_increasing = packets
        .windows(2)
        .all(|pair| pair[1].sequence > pair[0].sequence);
    let sequence_consecutive = packets
        .windows(2)
        .all(|pair| pair[1].sequence == pair[0].sequence + 1);
    let observation = AuditObservation {
        schema_version: AUDIT_SCHEMA_VERSION,
        protocol_version: AUDIT_PROTOCOL_VERSION,
        audit_id: "iteration-0-earthscope-iu-anmo-bhz-preflight-2026-08-12",
        evidence_class: "component_only",
        observation_mode: "live_provider_preflight",
        terms: audit_terms(),
        provider: audit_provider(address, "none_public_data_preflight_only"),
        registered_limits: AuditLimits {
            concurrent_connections: 1,
            heartbeat_sent: false,
            maximum_packets: AUDIT_MAX_PACKETS,
            maximum_payload_bytes_per_packet: AUDIT_MAX_PAYLOAD_BYTES,
            observation_timeout_seconds: AUDIT_TIMEOUT.as_secs(),
            requested_station: EARTHSCOPE_STATION,
            requested_stream: EARTHSCOPE_STREAM,
        },
        started_at_utc,
        completed_at_utc: now_utc(&clock)?,
        duration_monotonic_ns: duration_nanos(clock.elapsed())?,
        hello,
        packets,
        continuity: AuditContinuity {
            sequence_strictly_increasing,
            sequence_consecutive,
            interpretation: "SeedLink v4 states that sequence gaps do not imply missing packets",
        },
        data_age: info.data_age,
        stream_inventory: info.stream_inventory,
        retention: AuditRetention {
            raw_payloads_persisted: false,
            raw_payloads_committed: false,
            hashes_only: true,
        },
        qualification: audit_qualification(),
    };
    write_json_evidence(output, &observation)
}

fn run_earthscope_inventory(output: &Path) -> Result<(), TaskError> {
    ensure_new_output(output)?;
    let clock = SystemAuditClock::start();
    let started_at_utc = now_utc(&clock)?;
    let (mut stream, address) = connect_earthscope(&clock)?;
    configure_stream(&stream)?;
    let hello = negotiate_seedlink_v4(&mut stream, &clock)?;
    let inventory = query_inventory_only(&mut stream, &clock)?;
    ensure_before_deadline(&clock)?;
    drop(stream);

    let observation = InventoryObservation {
        schema_version: INVENTORY_SCHEMA_VERSION,
        protocol_version: INVENTORY_PROTOCOL_VERSION,
        audit_id: "iteration-0-earthscope-iu-anmo-inventory-2026-08-12",
        evidence_class: "component_only",
        observation_mode: "live_provider_inventory_only",
        terms: inventory_terms(),
        provider: audit_provider(address, "none_public_data_inventory_only"),
        registered_query: InventoryQuery {
            wire_command: INVENTORY_INFO_COMMAND,
            station_pattern: EARTHSCOPE_STATION,
            stream_pattern: "*",
            maximum_info_payload_bytes: AUDIT_MAX_INFO_BYTES,
            maximum_info_requests: 1,
            maximum_successful_connections: 1,
            heartbeat_sent: false,
            retry_count: 0,
            timeout_seconds: AUDIT_TIMEOUT.as_secs(),
        },
        started_at_utc,
        completed_at_utc: now_utc(&clock)?,
        duration_monotonic_ns: duration_nanos(clock.elapsed())?,
        hello,
        inventory,
        execution: InventoryExecution {
            info_requests_sent: 1,
            station_commands_sent: 0,
            select_commands_sent: 0,
            data_requests_sent: 0,
            waveform_packets_requested: 0,
            retry_count: 0,
        },
        retention: InventoryRetention {
            raw_info_payload_persisted: false,
            raw_waveform_payloads_requested: false,
            raw_waveform_payloads_persisted: false,
            credentials_used: false,
            structured_inventory_persisted: true,
        },
        qualification: audit_qualification(),
    };
    write_json_evidence(output, &observation)
}

fn ensure_new_output(output: &Path) -> Result<(), TaskError> {
    if output.exists() {
        return Err(TaskError::Audit(format!(
            "refusing to replace existing evidence `{}`",
            output.display()
        )));
    }
    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|source| TaskError::Io("create audit output directory", source))?;
    }
    Ok(())
}

fn write_json_evidence(output: &Path, value: &impl Serialize) -> Result<(), TaskError> {
    let json = serde_json::to_vec_pretty(value)
        .map_err(|source| TaskError::Audit(format!("serialize audit evidence: {source}")))?;
    let mut output_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)
        .map_err(|source| TaskError::Io("create audit evidence without replacement", source))?;
    output_file
        .write_all(&json)
        .and_then(|()| output_file.write_all(b"\n"))
        .and_then(|()| output_file.sync_all())
        .map_err(|source| TaskError::Io("write audit evidence", source))
}

fn connect_earthscope(clock: &impl AuditClock) -> Result<(TcpStream, SocketAddr), TaskError> {
    let remaining = ensure_before_deadline(clock)?;
    let (sender, receiver) = mpsc::sync_channel(1);
    let resolver = thread::Builder::new()
        .name("provider-audit-dns".to_owned())
        .spawn(move || {
            let result = (EARTHSCOPE_HOST, EARTHSCOPE_PORT)
                .to_socket_addrs()
                .map(|addresses| addresses.collect::<Vec<_>>())
                .map_err(|source| source.to_string());
            drop(sender.send(result));
        })
        .map_err(|source| TaskError::Io("start deadline-bounded DNS resolver", source))?;
    let addresses = match receiver.recv_timeout(remaining) {
        Ok(result) => {
            if resolver.join().is_err() {
                return Err(TaskError::Audit(
                    "provider DNS resolver thread panicked".to_owned(),
                ));
            }
            result.map_err(|detail| {
                TaskError::Audit(format!("resolve provider endpoint: {detail}"))
            })?
        }
        Err(RecvTimeoutError::Timeout) => {
            drop(resolver);
            return Err(TaskError::Audit(
                "provider DNS resolution exceeded the registered deadline".to_owned(),
            ));
        }
        Err(RecvTimeoutError::Disconnected) => {
            let panicked = resolver.join().is_err();
            let detail = if panicked {
                "resolver thread panicked"
            } else {
                "resolver channel closed without a result"
            };
            return Err(TaskError::Audit(format!(
                "resolve provider endpoint: {detail}"
            )));
        }
    };
    connect_provider(&addresses, clock)
}

fn configure_stream(stream: &TcpStream) -> Result<(), TaskError> {
    stream
        .set_read_timeout(Some(IO_TIMEOUT))
        .map_err(|source| TaskError::Io("set provider read timeout", source))?;
    stream
        .set_write_timeout(Some(IO_TIMEOUT))
        .map_err(|source| TaskError::Io("set provider write timeout", source))
}

fn negotiate_seedlink_v4(
    stream: &mut TcpStream,
    clock: &impl AuditClock,
) -> Result<Vec<String>, TaskError> {
    send_command_before_deadline(stream, clock, "HELLO")?;
    let hello = vec![
        read_line_before_deadline(stream, clock)?,
        read_line_before_deadline(stream, clock)?,
    ];
    if !hello[0].starts_with("SeedLink v4") || !hello[0].contains("SLPROTO:4.0") {
        return Err(TaskError::Audit(format!(
            "provider greeting does not advertise SeedLink 4.0: `{}`",
            hello[0]
        )));
    }
    send_expect_ok_before_deadline(stream, clock, "SLPROTO 4.0")?;
    send_expect_ok_before_deadline(stream, clock, USER_AGENT_COMMAND)?;
    Ok(hello)
}

fn query_registered_stream_info(
    stream: &mut TcpStream,
    clock: &impl AuditClock,
) -> Result<InfoObservation, TaskError> {
    let packet = query_info(stream, clock, PREFLIGHT_INFO_COMMAND)?;
    let station = packet
        .parsed
        .station
        .iter()
        .find(|candidate| candidate.id == EARTHSCOPE_STATION)
        .ok_or_else(|| TaskError::Audit("INFO response omitted registered station".to_owned()))?;
    let selected = station
        .stream
        .iter()
        .find(|candidate| {
            candidate.id == EARTHSCOPE_STREAM
                && candidate.format == "2"
                && candidate.subformat == "D"
        })
        .ok_or_else(|| TaskError::Audit("INFO response omitted registered stream".to_owned()))?;
    let stream_end = parse_info_time(&selected.end_time, "end")?;
    let age_ms = i64::try_from((packet.received_at - stream_end).whole_milliseconds())
        .map_err(|_| TaskError::Audit("observed data age exceeds evidence schema".to_owned()))?;
    Ok(InfoObservation {
        data_age: AuditDataAge {
            verdict: "observed_unqualified",
            source: "SeedLink v4 INFO STREAMS ring-buffer end_time",
            info_received_at_utc: format_utc(packet.received_at)?,
            age_ms,
            clock_quality: "host UTC offset and provider timestamp accuracy were not independently measured",
            interpretation: "not packet-specific and not a transport-latency or EEW-latency claim",
        },
        stream_inventory: AuditStreamInventory {
            station_id: station.id.clone(),
            stream_id: selected.id.clone(),
            format: selected.format.clone(),
            subformat: selected.subformat.clone(),
            start_time: selected.start_time.clone(),
            end_time: selected.end_time.clone(),
            info_arrival_monotonic_ns: packet.arrival_monotonic_ns,
            info_payload_length: packet.payload_length,
            info_payload_sha256: packet.payload_sha256,
        },
    })
}

fn query_inventory_only(
    stream: &mut TcpStream,
    clock: &impl AuditClock,
) -> Result<InventoryInfo, TaskError> {
    let mut packet = query_info(stream, clock, INVENTORY_INFO_COMMAND)?;
    if packet.parsed.software.is_empty() || packet.parsed.organization.is_empty() {
        return Err(TaskError::Audit(
            "INFO response omitted required software or organization identity".to_owned(),
        ));
    }
    if packet.parsed.station.len() > 1 {
        return Err(TaskError::Audit(
            "inventory response returned more than the one registered station".to_owned(),
        ));
    }
    let mut stream_keys = HashSet::new();
    for station in &mut packet.parsed.station {
        if station.id != EARTHSCOPE_STATION {
            return Err(TaskError::Audit(format!(
                "inventory response carried unexpected station `{}`",
                station.id
            )));
        }
        for candidate in &station.stream {
            validate_inventory_stream(candidate)?;
            let key = (
                candidate.id.clone(),
                candidate.format.clone(),
                candidate.subformat.clone(),
            );
            if !stream_keys.insert(key) {
                return Err(TaskError::Audit(
                    "inventory response contained duplicate stream identity".to_owned(),
                ));
            }
        }
        station.stream.sort_by(|left, right| {
            (&left.id, &left.format, &left.subformat).cmp(&(
                &right.id,
                &right.format,
                &right.subformat,
            ))
        });
    }
    let outcome = match packet.parsed.station.first() {
        None => "no_station_match",
        Some(station) if station.stream.is_empty() => "station_match_no_streams",
        Some(_) => "station_match_with_streams",
    };
    let stream_count = packet
        .parsed
        .station
        .iter()
        .map(|station| station.stream.len())
        .sum();
    Ok(InventoryInfo {
        outcome,
        info_received_at_utc: format_utc(packet.received_at)?,
        info_arrival_monotonic_ns: packet.arrival_monotonic_ns,
        info_payload_length: packet.payload_length,
        info_payload_sha256: packet.payload_sha256,
        software: packet.parsed.software,
        organization: packet.parsed.organization,
        station_count: packet.parsed.station.len(),
        stream_count,
        stations: packet.parsed.station,
    })
}

fn query_info(
    stream: &mut TcpStream,
    clock: &impl AuditClock,
    command: &str,
) -> Result<InfoPacket, TaskError> {
    send_command_before_deadline(stream, clock, command)?;
    set_operation_timeout(stream, clock)?;
    let mut header = [0_u8; 17];
    stream
        .read_exact(&mut header)
        .map_err(|source| TaskError::Audit(format!("read INFO packet header: {source}")))?;
    let header = parse_seedlink_header(header, AUDIT_MAX_INFO_BYTES, false)?;
    if header.format != 'J' || !matches!(header.subformat, 'I' | 'E') {
        return Err(TaskError::Audit(format!(
            "expected SeedLink INFO JI or JE packet, received {}{}",
            header.format, header.subformat
        )));
    }
    set_operation_timeout(stream, clock)?;
    let station_id = read_station_id(stream, header.station_length, "INFO packet")?;
    if !station_id.is_empty() && station_id != EARTHSCOPE_STATION {
        return Err(TaskError::Audit(format!(
            "INFO response carried unexpected station `{station_id}`"
        )));
    }
    set_operation_timeout(stream, clock)?;
    let mut payload = vec![0_u8; header.payload_length];
    stream
        .read_exact(&mut payload)
        .map_err(|source| TaskError::Audit(format!("read INFO payload: {source}")))?;
    let received_at = clock.utc_now()?;
    let parsed: SeedLinkInfo = serde_json::from_slice(&payload)
        .map_err(|source| TaskError::Audit(format!("parse bounded INFO JSON: {source}")))?;
    match (header.subformat, parsed.error.as_ref()) {
        ('E', Some(error)) => {
            return Err(TaskError::Audit(format!(
                "provider INFO error {}: {}",
                error.code, error.message
            )));
        }
        ('E', None) => {
            return Err(TaskError::Audit(
                "provider INFO error packet omitted error details".to_owned(),
            ));
        }
        ('I', Some(error)) => {
            return Err(TaskError::Audit(format!(
                "successful INFO packet carried error {}: {}",
                error.code, error.message
            )));
        }
        ('I', None) => {}
        _ => {
            return Err(TaskError::Audit("unsupported INFO packet state".to_owned()));
        }
    }
    Ok(InfoPacket {
        parsed,
        received_at,
        arrival_monotonic_ns: duration_nanos(clock.elapsed())?,
        payload_length: payload.len(),
        payload_sha256: sha256_hex(&payload),
    })
}

fn validate_inventory_stream(candidate: &SeedLinkInfoStream) -> Result<(), TaskError> {
    if candidate.id.is_empty() {
        return Err(TaskError::Audit(
            "inventory stream identity is empty".to_owned(),
        ));
    }
    validate_info_code(&candidate.format, "format")?;
    validate_info_code(&candidate.subformat, "subformat")?;
    let start = parse_info_time(&candidate.start_time, "start")?;
    let end = parse_info_time(&candidate.end_time, "end")?;
    if end < start {
        return Err(TaskError::Audit(format!(
            "inventory stream `{}` ends before it starts",
            candidate.id
        )));
    }
    Ok(())
}

fn validate_info_code(value: &str, field: &str) -> Result<(), TaskError> {
    let bytes = value.as_bytes();
    if bytes.len() == 1 && (bytes[0].is_ascii_digit() || bytes[0].is_ascii_uppercase()) {
        Ok(())
    } else {
        Err(TaskError::Audit(format!(
            "invalid INFO stream {field} code"
        )))
    }
}

fn parse_info_time(value: &str, field: &str) -> Result<OffsetDateTime, TaskError> {
    OffsetDateTime::parse(value, &Rfc3339)
        .map_err(|source| TaskError::Audit(format!("parse INFO stream {field} time: {source}")))
}

fn read_station_id(
    stream: &mut TcpStream,
    station_length: usize,
    context: &str,
) -> Result<String, TaskError> {
    let mut station_bytes = vec![0_u8; station_length];
    stream.read_exact(&mut station_bytes).map_err(|source| {
        TaskError::Audit(format!("read {context} station identifier: {source}"))
    })?;
    str::from_utf8(&station_bytes)
        .map(str::to_owned)
        .map_err(|source| {
            TaskError::Audit(format!(
                "{context} station identifier is not UTF-8: {source}"
            ))
        })
}

fn connect_provider(
    addresses: &[SocketAddr],
    clock: &impl AuditClock,
) -> Result<(TcpStream, SocketAddr), TaskError> {
    let address = *addresses
        .first()
        .ok_or_else(|| TaskError::Audit("provider endpoint resolved to no address".to_owned()))?;
    let timeout = ensure_before_deadline(clock)?.min(IO_TIMEOUT);
    let stream = TcpStream::connect_timeout(&address, timeout)
        .map_err(|source| TaskError::Audit(format!("connect to provider: {source}")))?;
    Ok((stream, address))
}

fn set_operation_timeout(stream: &TcpStream, clock: &impl AuditClock) -> Result<(), TaskError> {
    let remaining = ensure_before_deadline(clock)?;
    let timeout = remaining.min(IO_TIMEOUT);
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|source| TaskError::Io("set deadline-bounded read timeout", source))?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|source| TaskError::Io("set deadline-bounded write timeout", source))
}

fn ensure_before_deadline(clock: &impl AuditClock) -> Result<Duration, TaskError> {
    let remaining = AUDIT_TIMEOUT.checked_sub(clock.elapsed()).ok_or_else(|| {
        TaskError::Audit("registered audit observation deadline expired".to_owned())
    })?;
    if remaining.is_zero() {
        Err(TaskError::Audit(
            "registered audit observation deadline expired".to_owned(),
        ))
    } else {
        Ok(remaining)
    }
}

fn send_command_before_deadline(
    stream: &mut TcpStream,
    clock: &impl AuditClock,
    command: &str,
) -> Result<(), TaskError> {
    set_operation_timeout(stream, clock)?;
    send_command(stream, command)
}

fn read_line_before_deadline(
    stream: &mut TcpStream,
    clock: &impl AuditClock,
) -> Result<String, TaskError> {
    set_operation_timeout(stream, clock)?;
    read_line(stream)
}

fn send_expect_ok_before_deadline(
    stream: &mut TcpStream,
    clock: &impl AuditClock,
    command: &str,
) -> Result<(), TaskError> {
    send_command_before_deadline(stream, clock, command)?;
    let response = read_line_before_deadline(stream, clock)?;
    if response == "OK" {
        Ok(())
    } else {
        Err(TaskError::Audit(format!(
            "provider rejected `{command}` with `{response}`"
        )))
    }
}

fn parse_seedlink_header(
    header: [u8; 17],
    maximum_payload_bytes: usize,
    station_required: bool,
) -> Result<ParsedSeedLinkHeader, TaskError> {
    if &header[0..2] != b"SE" {
        return Err(TaskError::Audit("invalid SeedLink v4 signature".to_owned()));
    }
    let format = ascii_code(header[2], "format")?;
    let subformat = ascii_code(header[3], "subformat")?;
    let payload_length =
        usize::try_from(u32::from_le_bytes(header[4..8].try_into().map_err(
            |_| TaskError::Audit("invalid payload length field".to_owned()),
        )?))
        .map_err(|_| TaskError::Audit("payload length does not fit this platform".to_owned()))?;
    if payload_length == 0 || payload_length > maximum_payload_bytes {
        return Err(TaskError::Audit(format!(
            "payload length {payload_length} is outside the registered bound"
        )));
    }
    let sequence = u64::from_le_bytes(
        header[8..16]
            .try_into()
            .map_err(|_| TaskError::Audit("invalid sequence field".to_owned()))?,
    );
    let station_length = usize::from(header[16]);
    if (station_required && station_length == 0) || station_length > 64 {
        return Err(TaskError::Audit(format!(
            "station identifier length {station_length} is outside the registered bound"
        )));
    }
    Ok(ParsedSeedLinkHeader {
        format,
        subformat,
        payload_length,
        sequence,
        station_length,
    })
}

fn send_command(stream: &mut TcpStream, command: &str) -> Result<(), TaskError> {
    stream
        .write_all(format!("{command}\r\n").as_bytes())
        .map_err(|source| TaskError::Audit(format!("send `{command}`: {source}")))
}

fn read_line(stream: &mut TcpStream) -> Result<String, TaskError> {
    let mut bytes = Vec::new();
    loop {
        if bytes.len() >= 1024 {
            return Err(TaskError::Audit(
                "provider response line exceeded 1024 bytes".to_owned(),
            ));
        }
        let mut byte = [0_u8; 1];
        stream
            .read_exact(&mut byte)
            .map_err(|source| TaskError::Audit(format!("read provider response: {source}")))?;
        bytes.push(byte[0]);
        if bytes.ends_with(b"\r\n") {
            bytes.truncate(bytes.len() - 2);
            break;
        }
    }
    String::from_utf8(bytes)
        .map_err(|source| TaskError::Audit(format!("provider response is not UTF-8: {source}")))
}

fn ascii_code(value: u8, field: &str) -> Result<char, TaskError> {
    if value.is_ascii_digit() || value.is_ascii_uppercase() {
        Ok(char::from(value))
    } else {
        Err(TaskError::Audit(format!("invalid SeedLink {field} code")))
    }
}

trait AuditClock {
    fn utc_now(&self) -> Result<OffsetDateTime, TaskError>;
    fn elapsed(&self) -> Duration;
}

struct SystemAuditClock {
    started: Instant,
}

impl SystemAuditClock {
    fn start() -> Self {
        Self {
            started: Instant::now(),
        }
    }
}

impl AuditClock for SystemAuditClock {
    fn utc_now(&self) -> Result<OffsetDateTime, TaskError> {
        system_utc()
    }

    fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }
}

fn now_utc(clock: &impl AuditClock) -> Result<String, TaskError> {
    format_utc(clock.utc_now()?)
}

fn system_utc() -> Result<OffsetDateTime, TaskError> {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|source| {
            TaskError::Audit(format!("system clock predates Unix epoch: {source}"))
        })?;
    let nanos = i128::try_from(duration.as_nanos())
        .map_err(|_| TaskError::Audit("UTC timestamp exceeds supported range".to_owned()))?;
    OffsetDateTime::from_unix_timestamp_nanos(nanos)
        .map_err(|source| TaskError::Audit(format!("convert UTC timestamp: {source}")))
}

fn format_utc(timestamp: OffsetDateTime) -> Result<String, TaskError> {
    timestamp
        .format(&Rfc3339)
        .map_err(|source| TaskError::Audit(format!("format UTC timestamp: {source}")))
}

fn duration_nanos(duration: Duration) -> Result<u64, TaskError> {
    u64::try_from(duration.as_nanos())
        .map_err(|_| TaskError::Audit("monotonic duration exceeds evidence schema".to_owned()))
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn audit_terms() -> AuditTerms<'static> {
    AuditTerms {
        reviewed_at_utc_date: "2026-08-12",
        access_verdict: "permitted_with_conditions",
        local_retention_verdict: "not_exercised",
        redistribution_verdict: "not_authorized_for_repository",
        service_terms_url: "https://www.earthscope.org/terms-of-service/",
        service_documentation_url: "https://docs.earthscope.org/service/seedlink",
        network_access_url: "https://www.earthscope.org/gsn/",
        network_registry_url: "https://fdsn.org/networks/detail/IU/",
        citation_url: "https://www.earthscope.org/how-to-cite/",
    }
}

fn audit_provider(address: SocketAddr, transport_security: &'static str) -> AuditProvider<'static> {
    AuditProvider {
        name: "EarthScope SeedLink Export Service",
        host: EARTHSCOPE_HOST,
        port: EARTHSCOPE_PORT,
        transport_security,
        seedlink_protocol: "4.0",
        endpoint_ip_observed: address.ip().to_string(),
    }
}

fn inventory_terms() -> InventoryTerms<'static> {
    InventoryTerms {
        reviewed_at_utc_date: "2026-08-12",
        access_verdict: "permitted_with_conditions",
        local_retention_verdict: "structured_inventory_only",
        redistribution_verdict: "raw_provider_payload_not_authorized_for_repository",
        service_terms_url: "https://www.earthscope.org/terms-of-service/",
        service_documentation_url: "https://docs.earthscope.org/service/seedlink",
        network_access_url: "https://www.earthscope.org/gsn/",
        network_registry_url: "https://fdsn.org/networks/detail/IU/",
        citation_url: "https://www.earthscope.org/how-to-cite/",
        protocol_url: "https://docs.fdsn.org/projects/seedlink/en/v4.0-d0/protocol.html",
    }
}

fn audit_qualification() -> AuditQualification {
    AuditQualification {
        earthquake_detector_exists: false,
        warning_capability: false,
        latency_claim: false,
        availability_claim: false,
        scientific_gate_satisfied: false,
        public_candidate_gate_satisfied: false,
    }
}

struct ParsedSeedLinkHeader {
    format: char,
    subformat: char,
    payload_length: usize,
    sequence: u64,
    station_length: usize,
}

struct InfoPacket {
    parsed: SeedLinkInfo,
    received_at: OffsetDateTime,
    arrival_monotonic_ns: u64,
    payload_length: usize,
    payload_sha256: String,
}

struct InfoObservation {
    data_age: AuditDataAge<'static>,
    stream_inventory: AuditStreamInventory,
}

#[derive(Deserialize)]
struct SeedLinkInfo {
    software: String,
    organization: String,
    #[serde(default)]
    error: Option<SeedLinkInfoError>,
    #[serde(default)]
    station: Vec<SeedLinkInfoStation>,
}

#[derive(Deserialize)]
struct SeedLinkInfoError {
    code: String,
    message: String,
}

#[derive(Deserialize, Serialize)]
struct SeedLinkInfoStation {
    id: String,
    #[serde(default)]
    stream: Vec<SeedLinkInfoStream>,
}

#[derive(Deserialize, Serialize)]
struct SeedLinkInfoStream {
    id: String,
    format: String,
    subformat: String,
    start_time: String,
    end_time: String,
}

#[derive(Serialize)]
struct AuditObservation<'a> {
    schema_version: &'a str,
    protocol_version: &'a str,
    audit_id: &'a str,
    evidence_class: &'a str,
    observation_mode: &'a str,
    terms: AuditTerms<'a>,
    provider: AuditProvider<'a>,
    registered_limits: AuditLimits<'a>,
    started_at_utc: String,
    completed_at_utc: String,
    duration_monotonic_ns: u64,
    hello: Vec<String>,
    packets: Vec<AuditPacket>,
    continuity: AuditContinuity<'a>,
    data_age: AuditDataAge<'a>,
    stream_inventory: AuditStreamInventory,
    retention: AuditRetention,
    qualification: AuditQualification,
}

#[derive(Serialize)]
struct InventoryObservation<'a> {
    schema_version: &'a str,
    protocol_version: &'a str,
    audit_id: &'a str,
    evidence_class: &'a str,
    observation_mode: &'a str,
    terms: InventoryTerms<'a>,
    provider: AuditProvider<'a>,
    registered_query: InventoryQuery<'a>,
    started_at_utc: String,
    completed_at_utc: String,
    duration_monotonic_ns: u64,
    hello: Vec<String>,
    inventory: InventoryInfo,
    execution: InventoryExecution,
    retention: InventoryRetention,
    qualification: AuditQualification,
}

#[derive(Serialize)]
struct AuditTerms<'a> {
    reviewed_at_utc_date: &'a str,
    access_verdict: &'a str,
    local_retention_verdict: &'a str,
    redistribution_verdict: &'a str,
    service_terms_url: &'a str,
    service_documentation_url: &'a str,
    network_access_url: &'a str,
    network_registry_url: &'a str,
    citation_url: &'a str,
}

#[derive(Serialize)]
struct InventoryTerms<'a> {
    reviewed_at_utc_date: &'a str,
    access_verdict: &'a str,
    local_retention_verdict: &'a str,
    redistribution_verdict: &'a str,
    service_terms_url: &'a str,
    service_documentation_url: &'a str,
    network_access_url: &'a str,
    network_registry_url: &'a str,
    citation_url: &'a str,
    protocol_url: &'a str,
}

#[derive(Serialize)]
struct AuditProvider<'a> {
    name: &'a str,
    host: &'a str,
    port: u16,
    transport_security: &'a str,
    seedlink_protocol: &'a str,
    endpoint_ip_observed: String,
}

#[derive(Serialize)]
struct AuditLimits<'a> {
    concurrent_connections: u8,
    heartbeat_sent: bool,
    maximum_packets: usize,
    maximum_payload_bytes_per_packet: usize,
    observation_timeout_seconds: u64,
    requested_station: &'a str,
    requested_stream: &'a str,
}

#[derive(Serialize)]
struct InventoryQuery<'a> {
    wire_command: &'a str,
    station_pattern: &'a str,
    stream_pattern: &'a str,
    maximum_info_payload_bytes: usize,
    maximum_info_requests: u8,
    maximum_successful_connections: u8,
    heartbeat_sent: bool,
    retry_count: u8,
    timeout_seconds: u64,
}

#[derive(Serialize)]
struct AuditPacket {
    ordinal: usize,
    arrival_utc: String,
    arrival_monotonic_ns: u64,
    interarrival_ns: u64,
    station_id: String,
    sequence: u64,
    format: char,
    subformat: char,
    payload_length: usize,
    payload_sha256: String,
}

#[derive(Serialize)]
struct AuditContinuity<'a> {
    sequence_strictly_increasing: bool,
    sequence_consecutive: bool,
    interpretation: &'a str,
}

#[derive(Serialize)]
struct AuditDataAge<'a> {
    verdict: &'a str,
    source: &'a str,
    info_received_at_utc: String,
    age_ms: i64,
    clock_quality: &'a str,
    interpretation: &'a str,
}

#[derive(Serialize)]
struct AuditStreamInventory {
    station_id: String,
    stream_id: String,
    format: String,
    subformat: String,
    start_time: String,
    end_time: String,
    info_arrival_monotonic_ns: u64,
    info_payload_length: usize,
    info_payload_sha256: String,
}

#[derive(Serialize)]
struct InventoryInfo {
    outcome: &'static str,
    info_received_at_utc: String,
    info_arrival_monotonic_ns: u64,
    info_payload_length: usize,
    info_payload_sha256: String,
    software: String,
    organization: String,
    station_count: usize,
    stream_count: usize,
    stations: Vec<SeedLinkInfoStation>,
}

#[derive(Serialize)]
struct AuditRetention {
    raw_payloads_persisted: bool,
    raw_payloads_committed: bool,
    hashes_only: bool,
}

#[derive(Serialize)]
struct InventoryExecution {
    info_requests_sent: u8,
    station_commands_sent: u8,
    select_commands_sent: u8,
    data_requests_sent: u8,
    waveform_packets_requested: u8,
    retry_count: u8,
}

#[derive(Serialize)]
struct InventoryRetention {
    raw_info_payload_persisted: bool,
    raw_waveform_payloads_requested: bool,
    raw_waveform_payloads_persisted: bool,
    credentials_used: bool,
    structured_inventory_persisted: bool,
}

#[derive(Serialize)]
struct AuditQualification {
    earthquake_detector_exists: bool,
    warning_capability: bool,
    latency_claim: bool,
    availability_claim: bool,
    scientific_gate_satisfied: bool,
    public_candidate_gate_satisfied: bool,
}

#[cfg(test)]
mod tests {
    use std::{
        io::{self, Write},
        net::{TcpListener, TcpStream},
        thread::{self, JoinHandle},
        time::Duration,
    };

    use time::OffsetDateTime;

    use super::{
        AUDIT_MAX_PAYLOAD_BYTES, AUDIT_TIMEOUT, AuditClock, INVENTORY_INFO_COMMAND, IO_TIMEOUT,
        PREFLIGHT_INFO_COMMAND, TaskError, configure_stream, ensure_before_deadline,
        negotiate_seedlink_v4, parse_seedlink_header, query_inventory_only,
        query_registered_stream_info,
    };

    const MATCHED_INFO: &[u8] = br#"{
        "software":"mock-seedlink/1.0",
        "organization":"deterministic local test",
        "station":[{
            "id":"IU_ANMO",
            "stream":[{
                "id":"00_B_H_Z",
                "format":"2",
                "subformat":"D",
                "start_time":"2023-11-14T22:13:19Z",
                "end_time":"2023-11-14T22:13:20Z"
            }]
        }]
    }"#;
    const EMPTY_INFO: &[u8] = br#"{
        "software":"mock-seedlink/1.0",
        "organization":"deterministic local test",
        "station":[]
    }"#;

    struct ManualAuditClock;

    struct ExpiredAuditClock;

    impl AuditClock for ManualAuditClock {
        fn utc_now(&self) -> Result<OffsetDateTime, TaskError> {
            OffsetDateTime::from_unix_timestamp(1_700_000_000)
                .map_err(|source| TaskError::Audit(format!("fixed UTC test clock: {source}")))
        }

        fn elapsed(&self) -> Duration {
            Duration::from_millis(25)
        }
    }

    impl AuditClock for ExpiredAuditClock {
        fn utc_now(&self) -> Result<OffsetDateTime, TaskError> {
            OffsetDateTime::from_unix_timestamp(1_700_000_000)
                .map_err(|source| TaskError::Audit(format!("fixed UTC test clock: {source}")))
        }

        fn elapsed(&self) -> Duration {
            AUDIT_TIMEOUT
        }
    }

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

    fn spawn_info_server(
        payload: &'static [u8],
        expected_info_command: &'static str,
    ) -> io::Result<(std::net::SocketAddr, JoinHandle<io::Result<Vec<String>>>)> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let address = listener.local_addr()?;
        let handle = thread::spawn(move || serve_info(listener, payload, expected_info_command));
        Ok((address, handle))
    }

    fn serve_info(
        listener: TcpListener,
        payload: &[u8],
        expected_info_command: &str,
    ) -> io::Result<Vec<String>> {
        let (mut stream, _peer) = listener.accept()?;
        let mut commands = Vec::new();
        expect_command(&mut stream, "HELLO", &mut commands)?;
        stream.write_all(
            b"SeedLink v4.0 (mock/1.0) :: SLPROTO:4.0\r\nDeterministic local test\r\n",
        )?;
        expect_command(&mut stream, "SLPROTO 4.0", &mut commands)?;
        stream.write_all(b"OK\r\n")?;
        expect_command(
            &mut stream,
            "USERAGENT eew-iteration0-audit/0.1",
            &mut commands,
        )?;
        stream.write_all(b"OK\r\n")?;
        expect_command(&mut stream, expected_info_command, &mut commands)?;
        write_info_packet(&mut stream, payload)?;
        Ok(commands)
    }

    fn expect_command(
        stream: &mut TcpStream,
        expected: &str,
        commands: &mut Vec<String>,
    ) -> io::Result<()> {
        let observed =
            super::read_line(stream).map_err(|error| io::Error::other(error.to_string()))?;
        if observed != expected {
            return Err(io::Error::other(format!(
                "expected `{expected}`, observed `{observed}`"
            )));
        }
        commands.push(observed);
        Ok(())
    }

    fn write_info_packet(stream: &mut TcpStream, payload: &[u8]) -> io::Result<()> {
        let payload_length = u32::try_from(payload.len())
            .map_err(|_| io::Error::other("test INFO payload exceeds u32"))?;
        let mut header = [0_u8; 17];
        header[0..2].copy_from_slice(b"SE");
        header[2] = b'J';
        header[3] = b'I';
        header[4..8].copy_from_slice(&payload_length.to_le_bytes());
        header[8..16].copy_from_slice(&1_u64.to_le_bytes());
        stream.write_all(&header)?;
        stream.write_all(payload)
    }

    fn connect_local(address: std::net::SocketAddr) -> Result<TcpStream, TaskError> {
        let stream = TcpStream::connect_timeout(&address, IO_TIMEOUT)
            .map_err(|source| TaskError::Audit(format!("connect local mock: {source}")))?;
        configure_stream(&stream)?;
        Ok(stream)
    }

    #[test]
    fn parses_registered_seedlink_header() -> Result<(), TaskError> {
        let parsed = parse_seedlink_header(header(512, 7), AUDIT_MAX_PAYLOAD_BYTES, true)?;
        assert_eq!(parsed.format, '2');
        assert_eq!(parsed.subformat, 'D');
        assert_eq!(parsed.payload_length, 512);
        assert_eq!(parsed.sequence, 42);
        assert_eq!(parsed.station_length, 7);
        Ok(())
    }

    #[test]
    fn rejects_invalid_signature() {
        let mut candidate = header(512, 7);
        candidate[0] = b'X';
        assert!(parse_seedlink_header(candidate, AUDIT_MAX_PAYLOAD_BYTES, true).is_err());
    }

    #[test]
    fn rejects_oversized_payload_before_allocation() {
        let oversized = u32::try_from(AUDIT_MAX_PAYLOAD_BYTES + 1).unwrap_or(u32::MAX);
        assert!(
            parse_seedlink_header(header(oversized, 7), AUDIT_MAX_PAYLOAD_BYTES, true).is_err()
        );
    }

    #[test]
    fn rejects_empty_station_identity() {
        assert!(parse_seedlink_header(header(512, 0), AUDIT_MAX_PAYLOAD_BYTES, true).is_err());
    }

    #[test]
    fn permits_empty_station_identity_only_for_info_packet() -> Result<(), TaskError> {
        let parsed = parse_seedlink_header(header(512, 0), AUDIT_MAX_PAYLOAD_BYTES, false)?;
        assert_eq!(parsed.station_length, 0);
        Ok(())
    }

    #[test]
    fn expired_observation_deadline_fails_before_network_work() {
        let error = ensure_before_deadline(&ExpiredAuditClock)
            .expect_err("expired audit deadline must fail");
        assert_eq!(
            error.to_string(),
            "registered audit observation deadline expired"
        );
    }

    #[test]
    fn matched_info_response_round_trips_through_local_seedlink_mock() -> Result<(), TaskError> {
        let (address, server) = spawn_info_server(MATCHED_INFO, PREFLIGHT_INFO_COMMAND)
            .map_err(|source| TaskError::Io("start local SeedLink mock", source))?;
        let mut stream = connect_local(address)?;
        let hello = negotiate_seedlink_v4(&mut stream, &ManualAuditClock)?;
        let info = query_registered_stream_info(&mut stream, &ManualAuditClock)?;
        drop(stream);
        let commands = server
            .join()
            .expect("local SeedLink mock thread must not panic")
            .expect("local SeedLink mock must complete");

        assert_eq!(hello[1], "Deterministic local test");
        assert_eq!(info.stream_inventory.station_id, "IU_ANMO");
        assert_eq!(info.stream_inventory.stream_id, "00_B_H_Z");
        assert_eq!(info.stream_inventory.info_arrival_monotonic_ns, 25_000_000);
        assert_eq!(
            commands,
            [
                "HELLO",
                "SLPROTO 4.0",
                "USERAGENT eew-iteration0-audit/0.1",
                PREFLIGHT_INFO_COMMAND,
            ]
        );
        Ok(())
    }

    #[test]
    fn empty_info_response_fails_explicitly_through_local_seedlink_mock() -> Result<(), TaskError> {
        let (address, server) = spawn_info_server(EMPTY_INFO, PREFLIGHT_INFO_COMMAND)
            .map_err(|source| TaskError::Io("start local SeedLink mock", source))?;
        let mut stream = connect_local(address)?;
        let _hello = negotiate_seedlink_v4(&mut stream, &ManualAuditClock)?;
        let error = match query_registered_stream_info(&mut stream, &ManualAuditClock) {
            Ok(_) => {
                return Err(TaskError::Audit(
                    "empty exact-stream inventory unexpectedly succeeded".to_owned(),
                ));
            }
            Err(error) => error,
        };
        drop(stream);
        let commands = server
            .join()
            .expect("local SeedLink mock thread must not panic")
            .expect("local SeedLink mock must complete");

        assert_eq!(
            error.to_string(),
            "INFO response omitted registered station"
        );
        assert_eq!(
            commands.last().map(String::as_str),
            Some(PREFLIGHT_INFO_COMMAND)
        );
        Ok(())
    }

    #[test]
    fn inventory_only_query_accepts_empty_result_without_data_commands() -> Result<(), TaskError> {
        let (address, server) = spawn_info_server(EMPTY_INFO, INVENTORY_INFO_COMMAND)
            .map_err(|source| TaskError::Io("start local SeedLink mock", source))?;
        let mut stream = connect_local(address)?;
        let _hello = negotiate_seedlink_v4(&mut stream, &ManualAuditClock)?;
        let inventory = query_inventory_only(&mut stream, &ManualAuditClock)?;
        drop(stream);
        let commands = server
            .join()
            .expect("local SeedLink mock thread must not panic")
            .expect("local SeedLink mock must complete");

        assert_eq!(inventory.outcome, "no_station_match");
        assert_eq!(inventory.station_count, 0);
        assert_eq!(inventory.stream_count, 0);
        assert_eq!(
            commands,
            [
                "HELLO",
                "SLPROTO 4.0",
                "USERAGENT eew-iteration0-audit/0.1",
                INVENTORY_INFO_COMMAND,
            ]
        );
        Ok(())
    }

    #[test]
    fn inventory_only_query_records_matched_stream_without_data_commands() -> Result<(), TaskError>
    {
        let (address, server) = spawn_info_server(MATCHED_INFO, INVENTORY_INFO_COMMAND)
            .map_err(|source| TaskError::Io("start local SeedLink mock", source))?;
        let mut stream = connect_local(address)?;
        let _hello = negotiate_seedlink_v4(&mut stream, &ManualAuditClock)?;
        let inventory = query_inventory_only(&mut stream, &ManualAuditClock)?;
        drop(stream);
        let commands = server
            .join()
            .expect("local SeedLink mock thread must not panic")
            .expect("local SeedLink mock must complete");

        assert_eq!(inventory.outcome, "station_match_with_streams");
        assert_eq!(inventory.station_count, 1);
        assert_eq!(inventory.stream_count, 1);
        assert_eq!(inventory.stations[0].id, "IU_ANMO");
        assert_eq!(inventory.stations[0].stream[0].id, "00_B_H_Z");
        assert_eq!(
            commands.last().map(String::as_str),
            Some(INVENTORY_INFO_COMMAND)
        );
        assert!(
            commands
                .iter()
                .all(|command| !matches!(command.as_str(), "STATION" | "SELECT" | "DATA" | "END"))
        );
        Ok(())
    }

    #[test]
    fn committed_inventory_registration_matches_wire_contract() {
        let registration: serde_json::Value = serde_json::from_str(include_str!(
            "../../docs/audits/2026-08-12-earthscope-provider-inventory-registration.json"
        ))
        .expect("committed inventory registration must be valid JSON");

        assert_eq!(
            registration["protocol_version"],
            "eew.provider-inventory-query-protocol/1"
        );
        assert_eq!(registration["execution_state"], "registered_not_executed");
        assert_eq!(registration["provider"]["host"], "rtserve.earthscope.org");
        assert_eq!(registration["provider"]["port"], 18_000);
        assert_eq!(registration["query"]["station_pattern"], "IU_ANMO");
        assert_eq!(registration["query"]["stream_pattern"], "*");
        assert_eq!(
            registration["wire_sequence"],
            serde_json::json!([
                "HELLO",
                "SLPROTO 4.0",
                "USERAGENT eew-iteration0-audit/0.1",
                INVENTORY_INFO_COMMAND,
            ])
        );
        assert_eq!(
            registration["limits"]["maximum_info_payload_bytes"],
            super::AUDIT_MAX_INFO_BYTES
        );
        assert_eq!(registration["limits"]["retry_count"], 0);
        assert_eq!(
            registration["retention"]["raw_info_payload_persisted"],
            false
        );
        assert_eq!(
            registration["retention"]["raw_waveform_payloads_requested"],
            false
        );
    }
}
