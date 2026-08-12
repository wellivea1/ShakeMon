use std::{
    env,
    ffi::{OsStr, OsString},
    fmt,
    fs::OpenOptions,
    io::{self, Read, Write},
    net::{TcpStream, ToSocketAddrs},
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
    str,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

const AUDIT_SCHEMA_VERSION: &str = "eew.provider-audit-observation/1";
const AUDIT_PROTOCOL_VERSION: &str = "eew.provider-audit-protocol/1";
const EARTHSCOPE_HOST: &str = "rtserve.earthscope.org";
const EARTHSCOPE_PORT: u16 = 18000;
const EARTHSCOPE_STATION: &str = "IU_ANMO";
const EARTHSCOPE_STREAM: &str = "00_B_H_Z";
const AUDIT_MAX_PACKETS: usize = 4;
const AUDIT_MAX_PAYLOAD_BYTES: usize = 65_536;
const AUDIT_MAX_INFO_BYTES: usize = 262_144;
const AUDIT_TIMEOUT: Duration = Duration::from_secs(45);
const IO_TIMEOUT: Duration = Duration::from_secs(10);

fn main() {
    let code = match run() {
        Ok(()) => 0,
        Err(error) => {
            let _write_result = writeln!(io::stderr().lock(), "xtask: {error}");
            error.exit_code()
        }
    };
    std::process::exit(code);
}

fn run() -> Result<(), TaskError> {
    let mut arguments = env::args_os();
    let _program = arguments.next();
    let task = arguments.next().ok_or(TaskError::Usage)?;
    let root = workspace_root()?;
    match task.to_string_lossy().as_ref() {
        "fmt" if arguments.next().is_none() => run_fmt(&root),
        "lint" if arguments.next().is_none() => run_lint(&root),
        "test" if arguments.next().is_none() => run_test(&root),
        "docs" if arguments.next().is_none() => run_docs(&root),
        "deny" if arguments.next().is_none() => run_deny(&root),
        "check" if arguments.next().is_none() => run_check(&root),
        "ci" if arguments.next().is_none() => {
            run_check(&root)?;
            run_repository_lints(&root)
        }
        "provider-audit" => run_provider_audit(&root, arguments),
        _ => Err(TaskError::Usage),
    }
}

fn run_provider_audit(
    root: &Path,
    mut arguments: impl Iterator<Item = OsString>,
) -> Result<(), TaskError> {
    let action = arguments.next().ok_or(TaskError::Usage)?;
    if action != "earthscope-preflight" {
        return Err(TaskError::Usage);
    }
    let output_flag = arguments.next().ok_or(TaskError::Usage)?;
    if output_flag != "--output" {
        return Err(TaskError::Usage);
    }
    let output = PathBuf::from(arguments.next().ok_or(TaskError::Usage)?);
    if arguments.next().is_some() {
        return Err(TaskError::Usage);
    }
    let output = if output.is_absolute() {
        output
    } else {
        root.join(output)
    };
    run_earthscope_preflight(&output)
}

fn run_earthscope_preflight(output: &Path) -> Result<(), TaskError> {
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

    let started_at_utc = now_utc()?;
    let started = Instant::now();
    let addresses = (EARTHSCOPE_HOST, EARTHSCOPE_PORT)
        .to_socket_addrs()
        .map_err(|source| TaskError::Audit(format!("resolve provider endpoint: {source}")))?
        .collect::<Vec<_>>();
    let (mut stream, address) = connect_provider(&addresses)?;
    stream
        .set_read_timeout(Some(IO_TIMEOUT))
        .map_err(|source| TaskError::Io("set provider read timeout", source))?;
    stream
        .set_write_timeout(Some(IO_TIMEOUT))
        .map_err(|source| TaskError::Io("set provider write timeout", source))?;

    send_command(&mut stream, "HELLO")?;
    let hello = vec![read_line(&mut stream)?, read_line(&mut stream)?];
    send_expect_ok(&mut stream, "SLPROTO 4.0")?;
    send_expect_ok(&mut stream, "USERAGENT eew-iteration0-audit/0.1")?;
    let info = query_stream_info(&mut stream, started)?;
    send_expect_ok(&mut stream, "STATION IU_ANMO")?;
    send_expect_ok(&mut stream, "SELECT 00_B_H_Z.2D")?;
    send_expect_ok(&mut stream, "DATA")?;
    send_command(&mut stream, "END")?;

    let mut packets = Vec::new();
    let mut prior_arrival = started;
    while packets.len() < AUDIT_MAX_PACKETS && started.elapsed() < AUDIT_TIMEOUT {
        let mut header = [0_u8; 17];
        stream
            .read_exact(&mut header)
            .map_err(|source| TaskError::Audit(format!("read SeedLink header: {source}")))?;
        let parsed_header = parse_seedlink_header(header, AUDIT_MAX_PAYLOAD_BYTES, true)?;
        let mut station_bytes = vec![0_u8; parsed_header.station_length];
        stream
            .read_exact(&mut station_bytes)
            .map_err(|source| TaskError::Audit(format!("read station identifier: {source}")))?;
        let station = str::from_utf8(&station_bytes)
            .map_err(|source| {
                TaskError::Audit(format!("station identifier is not UTF-8: {source}"))
            })?
            .to_owned();
        if station != EARTHSCOPE_STATION {
            return Err(TaskError::Audit(format!(
                "provider returned unregistered station `{station}`"
            )));
        }
        let mut payload = vec![0_u8; parsed_header.payload_length];
        stream
            .read_exact(&mut payload)
            .map_err(|source| TaskError::Audit(format!("read SeedLink payload: {source}")))?;
        let arrived = Instant::now();
        let arrival_utc = now_utc()?;
        packets.push(AuditPacket {
            ordinal: packets.len() + 1,
            arrival_utc,
            arrival_monotonic_ns: duration_nanos(started.elapsed())?,
            interarrival_ns: duration_nanos(arrived.duration_since(prior_arrival))?,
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
    let completed_at_utc = now_utc()?;
    let observation = AuditObservation {
        schema_version: AUDIT_SCHEMA_VERSION,
        protocol_version: AUDIT_PROTOCOL_VERSION,
        audit_id: "iteration-0-earthscope-iu-anmo-bhz-preflight-2026-08-12",
        evidence_class: "component_only",
        observation_mode: "live_provider_preflight",
        terms: AuditTerms {
            reviewed_at_utc_date: "2026-08-12",
            access_verdict: "permitted_with_conditions",
            local_retention_verdict: "not_exercised",
            redistribution_verdict: "not_authorized_for_repository",
            service_terms_url: "https://www.earthscope.org/terms-of-service/",
            service_documentation_url: "https://docs.earthscope.org/service/seedlink",
            network_access_url: "https://www.earthscope.org/gsn/",
            network_registry_url: "https://fdsn.org/networks/detail/IU/",
            citation_url: "https://www.earthscope.org/how-to-cite/",
        },
        provider: AuditProvider {
            name: "EarthScope SeedLink Export Service",
            host: EARTHSCOPE_HOST,
            port: EARTHSCOPE_PORT,
            transport_security: "none_public_data_preflight_only",
            seedlink_protocol: "4.0",
            endpoint_ip_observed: address.ip().to_string(),
        },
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
        completed_at_utc,
        duration_monotonic_ns: duration_nanos(started.elapsed())?,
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
        qualification: AuditQualification {
            earthquake_detector_exists: false,
            warning_capability: false,
            latency_claim: false,
            availability_claim: false,
            scientific_gate_satisfied: false,
            public_candidate_gate_satisfied: false,
        },
    };
    let json = serde_json::to_vec_pretty(&observation)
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
        .map_err(|source| TaskError::Io("write audit evidence", source))?;
    Ok(())
}

fn query_stream_info(
    stream: &mut TcpStream,
    started: Instant,
) -> Result<InfoObservation<'static>, TaskError> {
    send_command(stream, "INFO STREAMS IU_ANMO 00_B_H_Z.2D")?;
    let mut header = [0_u8; 17];
    stream
        .read_exact(&mut header)
        .map_err(|source| TaskError::Audit(format!("read INFO packet header: {source}")))?;
    let header = parse_seedlink_header(header, AUDIT_MAX_INFO_BYTES, false)?;
    if header.format != 'J' || header.subformat != 'I' {
        return Err(TaskError::Audit(format!(
            "expected SeedLink INFO JI packet, received {}{}",
            header.format, header.subformat
        )));
    }
    let mut station_id = vec![0_u8; header.station_length];
    stream
        .read_exact(&mut station_id)
        .map_err(|source| TaskError::Audit(format!("read INFO station identifier: {source}")))?;
    if !station_id.is_empty() {
        let observed = str::from_utf8(&station_id).map_err(|source| {
            TaskError::Audit(format!("INFO station identifier is not UTF-8: {source}"))
        })?;
        if observed != EARTHSCOPE_STATION {
            return Err(TaskError::Audit(format!(
                "INFO response carried unexpected station `{observed}`"
            )));
        }
    }
    let mut payload = vec![0_u8; header.payload_length];
    stream
        .read_exact(&mut payload)
        .map_err(|source| TaskError::Audit(format!("read INFO payload: {source}")))?;
    let received = system_utc()?;
    let received_at_utc = format_utc(received)?;
    let parsed: SeedLinkInfo = serde_json::from_slice(&payload)
        .map_err(|source| TaskError::Audit(format!("parse bounded INFO JSON: {source}")))?;
    if let Some(error) = parsed.error {
        return Err(TaskError::Audit(format!(
            "provider INFO error {}: {}",
            error.code, error.message
        )));
    }
    let station = parsed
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
    let stream_end = OffsetDateTime::parse(&selected.end_time, &Rfc3339)
        .map_err(|source| TaskError::Audit(format!("parse INFO stream end time: {source}")))?;
    let age_ms = i64::try_from((received - stream_end).whole_milliseconds())
        .map_err(|_| TaskError::Audit("observed data age exceeds evidence schema".to_owned()))?;
    Ok(InfoObservation {
        data_age: AuditDataAge {
            verdict: "observed_unqualified",
            source: "SeedLink v4 INFO STREAMS ring-buffer end_time",
            info_received_at_utc: received_at_utc,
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
            info_arrival_monotonic_ns: duration_nanos(started.elapsed())?,
            info_payload_length: payload.len(),
            info_payload_sha256: sha256_hex(&payload),
        },
    })
}

fn connect_provider(
    addresses: &[std::net::SocketAddr],
) -> Result<(TcpStream, std::net::SocketAddr), TaskError> {
    if addresses.is_empty() {
        return Err(TaskError::Audit(
            "provider endpoint resolved to no address".to_owned(),
        ));
    }
    let mut last_error = None;
    for address in addresses {
        match TcpStream::connect_timeout(address, IO_TIMEOUT) {
            Ok(stream) => return Ok((stream, *address)),
            Err(source) => last_error = Some(source),
        }
    }
    let detail = last_error
        .map(|source| source.to_string())
        .unwrap_or_else(|| "no connection attempt completed".to_owned());
    Err(TaskError::Audit(format!("connect to provider: {detail}")))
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

fn send_expect_ok(stream: &mut TcpStream, command: &str) -> Result<(), TaskError> {
    send_command(stream, command)?;
    let response = read_line(stream)?;
    if response == "OK" {
        Ok(())
    } else {
        Err(TaskError::Audit(format!(
            "provider rejected `{command}` with `{response}`"
        )))
    }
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

struct ParsedSeedLinkHeader {
    format: char,
    subformat: char,
    payload_length: usize,
    sequence: u64,
    station_length: usize,
}

struct InfoObservation<'a> {
    data_age: AuditDataAge<'a>,
    stream_inventory: AuditStreamInventory,
}

#[derive(Deserialize)]
struct SeedLinkInfo {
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

#[derive(Deserialize)]
struct SeedLinkInfoStation {
    id: String,
    #[serde(default)]
    stream: Vec<SeedLinkInfoStream>,
}

#[derive(Deserialize)]
struct SeedLinkInfoStream {
    id: String,
    format: String,
    subformat: String,
    start_time: String,
    end_time: String,
}

fn now_utc() -> Result<String, TaskError> {
    format_utc(system_utc()?)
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
struct AuditRetention {
    raw_payloads_persisted: bool,
    raw_payloads_committed: bool,
    hashes_only: bool,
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

fn run_fmt(root: &Path) -> Result<(), TaskError> {
    run_command(root, cargo(), ["fmt", "--all", "--", "--check"], &[])
}

fn run_lint(root: &Path) -> Result<(), TaskError> {
    run_command(
        root,
        cargo(),
        ["check", "--workspace", "--all-targets", "--all-features"],
        &[],
    )?;
    run_command(
        root,
        cargo(),
        [
            "clippy",
            "--workspace",
            "--all-targets",
            "--all-features",
            "--",
            "-D",
            "warnings",
        ],
        &[],
    )
}

fn run_test(root: &Path) -> Result<(), TaskError> {
    run_command(
        root,
        cargo(),
        [
            "nextest",
            "run",
            "--workspace",
            "--all-features",
            "--profile",
            "ci",
        ],
        &[],
    )?;
    run_command(root, cargo(), ["test", "--workspace", "--doc"], &[])
}

fn run_docs(root: &Path) -> Result<(), TaskError> {
    run_command(
        root,
        cargo(),
        ["doc", "--workspace", "--all-features", "--no-deps"],
        &[(
            OsString::from("RUSTDOCFLAGS"),
            OsString::from("-D warnings"),
        )],
    )?;
    run_command(root, python(), ["tools/check_docs.py"], &[])
}

fn run_deny(root: &Path) -> Result<(), TaskError> {
    run_command(root, cargo(), ["deny", "check"], &[])
}

fn run_check(root: &Path) -> Result<(), TaskError> {
    run_fmt(root)?;
    run_lint(root)?;
    run_test(root)?;
    run_docs(root)?;
    run_deny(root)
}

fn run_repository_lints(root: &Path) -> Result<(), TaskError> {
    run_command(root, OsString::from("uv"), ["sync", "--locked"], &[])?;
    run_command(
        root,
        OsString::from("uv"),
        ["run", "ruff", "format", "--check", "."],
        &[],
    )?;
    run_command(
        root,
        OsString::from("uv"),
        ["run", "ruff", "check", "."],
        &[],
    )?;
    run_command(
        root,
        OsString::from("uv"),
        ["run", "mypy", "--strict", "tools"],
        &[],
    )?;
    run_command(root, OsString::from("uv"), ["run", "pytest"], &[])?;
    run_command(root, OsString::from("typos"), ["--format", "brief"], &[])?;
    run_command(
        root,
        npm(),
        [
            "exec",
            "--yes",
            "--package=markdownlint-cli2@0.23.2",
            "--",
            "markdownlint-cli2",
            "**/*.md",
            "#target/**",
            "#FULL_PLAN.md",
        ],
        &[],
    )?;
    run_command(
        root,
        OsString::from("actionlint"),
        std::iter::empty::<&str>(),
        &[],
    )?;
    run_command(
        root,
        OsString::from("taplo"),
        ["format", "--check", "--diff"],
        &[],
    )
}

fn run_command<I, S>(
    root: &Path,
    program: OsString,
    arguments: I,
    environment: &[(OsString, OsString)],
) -> Result<(), TaskError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let arguments: Vec<OsString> = arguments
        .into_iter()
        .map(|argument| argument.as_ref().to_os_string())
        .collect();
    let rendered = std::iter::once(program.to_string_lossy().into_owned())
        .chain(
            arguments
                .iter()
                .map(|argument| argument.to_string_lossy().into_owned()),
        )
        .collect::<Vec<_>>()
        .join(" ");
    writeln!(io::stdout().lock(), "> {rendered}")
        .map_err(|source| TaskError::Io("write command diagnostic", source))?;
    let mut command = Command::new(&program);
    command
        .args(&arguments)
        .current_dir(root)
        .envs(environment.iter().cloned());
    let status = command
        .status()
        .map_err(|source| TaskError::Spawn { program, source })?;
    if status.success() {
        Ok(())
    } else {
        Err(TaskError::CommandFailed { rendered, status })
    }
}

fn workspace_root() -> Result<PathBuf, TaskError> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(Path::to_path_buf)
        .ok_or(TaskError::WorkspaceRoot)
}

fn cargo() -> OsString {
    env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"))
}

fn python() -> OsString {
    env::var_os("PYTHON").unwrap_or_else(|| OsString::from("python"))
}

#[cfg(target_os = "windows")]
fn npm() -> OsString {
    OsString::from("npm.cmd")
}

#[cfg(not(target_os = "windows"))]
fn npm() -> OsString {
    OsString::from("npm")
}

#[derive(Debug)]
enum TaskError {
    Usage,
    WorkspaceRoot,
    Io(&'static str, io::Error),
    Spawn {
        program: OsString,
        source: io::Error,
    },
    CommandFailed {
        rendered: String,
        status: ExitStatus,
    },
    Audit(String),
}

impl TaskError {
    fn exit_code(&self) -> i32 {
        match self {
            Self::CommandFailed { status, .. } => status.code().unwrap_or(1),
            Self::Usage | Self::WorkspaceRoot | Self::Io(_, _) | Self::Spawn { .. } => 2,
            Self::Audit(_) => 1,
        }
    }
}

impl fmt::Display for TaskError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage => {
                formatter.write_str("usage: cargo xtask <fmt|lint|test|docs|deny|check|ci> | cargo xtask provider-audit earthscope-preflight --output <path>")
            }
            Self::WorkspaceRoot => formatter.write_str("could not resolve workspace root"),
            Self::Io(operation, source) => write!(formatter, "{operation}: {source}"),
            Self::Spawn { program, source } => {
                write!(
                    formatter,
                    "could not start `{}`: {source}",
                    program.to_string_lossy()
                )
            }
            Self::CommandFailed { rendered, status } => {
                write!(formatter, "`{rendered}` failed with {status}")
            }
            Self::Audit(message) => formatter.write_str(message),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{AUDIT_MAX_PAYLOAD_BYTES, TaskError, parse_seedlink_header};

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
}
