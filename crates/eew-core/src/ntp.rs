//! Application-level SNTP (RFC 4330 / NTPv4) clock offset handling.
//!
//! Standard-user installations cannot modify the operating system clock. When a
//! host clock lags behind GPS-disciplined station waveforms, live station
//! motion validation rejects windows whose contributing samples appear in the
//! future relative to the host UTC clock.
//!
//! [`NtpClock`] queries public NTP servers over UDP port 123 using a bounded
//! multi-server consensus filter, anchors the resulting UTC offset to a
//! process-local monotonic origin, and keeps emitted UTC non-regressing across
//! refreshes. If NTP is unreachable or disabled, it falls back cleanly to the
//! host system clock and exposes the failure state explicitly. Public internet
//! SNTP does not qualify prospective scientific latency claims.

use std::{
    net::{SocketAddr, ToSocketAddrs, UdpSocket},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use eew_domain::{MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::{Clock, ClockError, ClockReading};

/// Default public NTP servers queried with bounded timeouts and rate limits.
pub const DEFAULT_NTP_SERVERS: &[&str] = &[
    "time.cloudflare.com:123",
    "time.google.com:123",
    "time.nist.gov:123",
    "pool.ntp.org:123",
];

/// Environment variable that disables outbound NTP queries (used by offline tests).
pub const DISABLE_NTP_ENV: &str = "EEW_DISABLE_NTP";

/// Default per-server UDP timeout during a sync cycle.
pub const DEFAULT_QUERY_TIMEOUT: Duration = Duration::from_millis(1_500);

/// Default interval between background NTP refresh cycles (15 minutes).
pub const DEFAULT_REFRESH_INTERVAL: Duration = Duration::from_secs(15 * 60);

const NTP_PACKET_BYTES: usize = 48;
/// Seconds between 1900-01-01T00:00:00Z (NTP epoch) and 1970-01-01T00:00:00Z (Unix epoch).
const NTP_UNIX_EPOCH_DELTA_SECS: i128 = 2_208_988_800;
const NANOS_PER_SEC: i128 = 1_000_000_000;
const NTP_ERA_SECS: i128 = 1_i128 << 32;
/// Reject replies whose round-trip delay exceeds one second.
const MAX_ROUND_TRIP_NANOS: i128 = 1_000_000_000;
/// Maximum offset spread between servers considered to agree in consensus (500 ms).
const CONSENSUS_SPREAD_NANOS: i128 = 500_000_000;
/// Sanity ceiling on accepted offset magnitude (~10 years).
const MAX_ABS_OFFSET_NANOS: i128 = 10 * 366 * 24 * 60 * 60 * NANOS_PER_SEC;
/// Cap how many valid replies we wait for before picking consensus.
const TARGET_CONSENSUS_SAMPLES: usize = 3;

/// One validated SNTPv4 measurement from a single server.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NtpMeasurement {
    pub server: String,
    pub stratum: u8,
    /// `ntp_utc - host_utc` in nanoseconds. Positive means the PC clock is slow.
    pub offset_nanos: i64,
    pub round_trip_nanos: u64,
    pub root_delay_nanos: u64,
    pub root_dispersion_nanos: u64,
    /// Conservative uncertainty estimate: `round_trip/2 + root_delay/2 + root_dispersion`.
    pub uncertainty_nanos: u64,
}

/// Client-visible summary of the daemon's NTP clock state.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NtpClockSnapshot {
    pub synced: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stratum: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset_nanos: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round_trip_nanos: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uncertainty_nanos: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_reason: Option<String>,
}

impl NtpClockSnapshot {
    /// Initial state before any NTP query has run.
    #[must_use]
    pub fn unsynchronized() -> Self {
        Self {
            synced: false,
            server: None,
            stratum: None,
            offset_nanos: None,
            round_trip_nanos: None,
            uncertainty_nanos: None,
            failure_reason: None,
        }
    }

    /// Explicit failure state when NTP queries were attempted and none succeeded.
    #[must_use]
    pub fn failed(reason: impl Into<String>) -> Self {
        let raw = reason.into();
        let trimmed = raw.trim();
        let bounded = if trimmed.is_empty() {
            "NTP sync unavailable".to_owned()
        } else {
            let mut out = String::new();
            for ch in trimmed.chars() {
                if out.len() + ch.len_utf8() > 200 {
                    break;
                }
                out.push(ch);
            }
            if out.is_empty() {
                "NTP sync unavailable".to_owned()
            } else {
                out
            }
        };
        Self {
            synced: false,
            server: None,
            stratum: None,
            offset_nanos: None,
            round_trip_nanos: None,
            uncertainty_nanos: None,
            failure_reason: Some(bounded),
        }
    }

    /// Snapshot derived from an accepted measurement.
    #[must_use]
    pub fn from_measurement(measurement: &NtpMeasurement) -> Self {
        Self {
            synced: true,
            server: Some(measurement.server.clone()),
            stratum: Some(measurement.stratum),
            offset_nanos: Some(measurement.offset_nanos),
            round_trip_nanos: Some(measurement.round_trip_nanos),
            uncertainty_nanos: Some(measurement.uncertainty_nanos),
            failure_reason: None,
        }
    }

    /// Validates bounded strings and consistent fields for protocol transport.
    pub fn is_valid(&self) -> bool {
        if self.synced {
            self.server
                .as_ref()
                .is_some_and(|s| !s.is_empty() && s.len() <= 256)
                && self.stratum.is_some_and(|s| (1..=15).contains(&s))
                && self.offset_nanos.is_some()
                && self.round_trip_nanos.is_some()
                && self.uncertainty_nanos.is_some()
                && self.failure_reason.is_none()
        } else {
            self.server.is_none()
                && self.stratum.is_none()
                && self.offset_nanos.is_none()
                && self.round_trip_nanos.is_none()
                && self.uncertainty_nanos.is_none()
                && self
                    .failure_reason
                    .as_ref()
                    .is_none_or(|r| !r.is_empty() && r.len() <= 256)
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct NtpAnchor {
    monotonic_nanos: u64,
    utc_nanos: i64,
}

#[derive(Debug)]
struct NtpState {
    anchor: Option<NtpAnchor>,
    last_utc_nanos: Option<i64>,
    snapshot: NtpClockSnapshot,
}

/// Monotonic-anchored NTP-corrected clock with graceful host-clock fallback.
#[derive(Debug)]
pub struct NtpClock {
    monotonic_origin: Instant,
    state: Mutex<NtpState>,
}

impl NtpClock {
    /// Creates an initially unsynchronized clock anchored to `Instant::now()`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            monotonic_origin: Instant::now(),
            state: Mutex::new(NtpState {
                anchor: None,
                last_utc_nanos: None,
                snapshot: NtpClockSnapshot::unsynchronized(),
            }),
        }
    }

    /// Whether outbound NTP queries are permitted in the current environment.
    #[must_use]
    pub fn enabled_from_env() -> bool {
        !matches!(
            std::env::var(DISABLE_NTP_ENV).ok().as_deref(),
            Some("1" | "true" | "TRUE" | "yes" | "YES")
        )
    }

    /// Returns the latest NTP synchronization summary.
    #[must_use]
    pub fn snapshot(&self) -> NtpClockSnapshot {
        self.state
            .lock()
            .map(|state| state.snapshot.clone())
            .unwrap_or_else(|_| NtpClockSnapshot::failed("clock state lock poisoned"))
    }

    /// Applies an externally validated measurement and re-anchors UTC to the
    /// process monotonic clock.
    pub fn apply_measurement(&self, measurement: NtpMeasurement) -> Result<(), ClockError> {
        let raw_utc = raw_host_utc_nanos()?;
        let elapsed = duration_to_u64_nanos(self.monotonic_origin.elapsed())?;
        let corrected = i128::from(raw_utc)
            .checked_add(i128::from(measurement.offset_nanos))
            .ok_or(ClockError::Overflow)?;
        let anchor_utc = i64::try_from(corrected).map_err(|_| ClockError::Overflow)?;
        // Validate the anchored UTC timestamp before adopting it.
        let _validated = UtcTimestamp::from_unix_nanos(anchor_utc)?;
        let mut state = self.state.lock().map_err(|_| ClockError::Poisoned)?;
        state.anchor = Some(NtpAnchor {
            monotonic_nanos: elapsed,
            utc_nanos: anchor_utc,
        });
        state.snapshot = NtpClockSnapshot::from_measurement(&measurement);
        Ok(())
    }

    /// Records an unsuccessful sync attempt without discarding a previously
    /// established anchor (if one exists).
    pub fn record_failure(&self, reason: impl Into<String>) {
        if let Ok(mut state) = self.state.lock()
            && state.anchor.is_none()
        {
            state.snapshot = NtpClockSnapshot::failed(reason);
        }
    }

    /// Synchronously queries `servers` and applies consensus if any valid
    /// replies arrive. Never fails the caller on network outage; returns the
    /// resulting snapshot.
    pub fn sync_blocking(&self, servers: &[&str], timeout: Duration) -> NtpClockSnapshot {
        if !Self::enabled_from_env() {
            self.record_failure("disabled by environment");
            return self.snapshot();
        }
        let mut samples = Vec::new();
        let mut last_error = String::from("no NTP servers configured");
        for server in servers {
            match query_server_blocking(server, timeout) {
                Ok(measurement) => {
                    samples.push(measurement);
                    if samples.len() >= TARGET_CONSENSUS_SAMPLES {
                        break;
                    }
                }
                Err(error) => {
                    last_error = error;
                }
            }
        }
        self.adopt_samples(&samples, &last_error)
    }

    /// Asynchronously queries `servers` concurrently and applies consensus.
    pub async fn sync_once(&self, servers: &[&str], timeout: Duration) -> NtpClockSnapshot {
        if !Self::enabled_from_env() {
            self.record_failure("disabled by environment");
            return self.snapshot();
        }
        let mut set = tokio::task::JoinSet::new();
        for server in servers {
            let server = (*server).to_owned();
            set.spawn(async move { query_server_async(&server, timeout).await });
        }
        let mut samples = Vec::new();
        let mut last_error = String::from("no NTP servers configured");
        while let Some(joined) = set.join_next().await {
            match joined {
                Ok(Ok(measurement)) => {
                    samples.push(measurement);
                    if samples.len() >= TARGET_CONSENSUS_SAMPLES {
                        set.abort_all();
                        break;
                    }
                }
                Ok(Err(error)) => last_error = error,
                Err(error) => last_error = format!("NTP query task failed: {error}"),
            }
        }
        self.adopt_samples(&samples, &last_error)
    }

    /// Spawns a bounded background refresh task that keeps the NTP offset
    /// current while the daemon runs.
    pub fn spawn_refresh(
        self: &Arc<Self>,
        interval: Duration,
        mut shutdown: watch::Receiver<bool>,
    ) -> tokio::task::JoinHandle<()> {
        let clock = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = tokio::time::sleep(interval) => {}
                    changed = shutdown.changed() => {
                        if changed.is_err() || *shutdown.borrow() {
                            break;
                        }
                        continue;
                    }
                }
                if *shutdown.borrow() {
                    break;
                }
                let snap = clock
                    .sync_once(DEFAULT_NTP_SERVERS, DEFAULT_QUERY_TIMEOUT)
                    .await;
                if snap.synced {
                    tracing::info!(
                        server = snap.server.as_deref().unwrap_or(""),
                        stratum = snap.stratum.unwrap_or(0),
                        offset_ms = snap.offset_nanos.unwrap_or(0) / 1_000_000,
                        uncertainty_ms = snap.uncertainty_nanos.unwrap_or(0) / 1_000_000,
                        "NTP clock offset refreshed"
                    );
                } else {
                    tracing::debug!(
                        reason = snap.failure_reason.as_deref().unwrap_or("unreachable"),
                        "NTP clock refresh skipped; keeping prior clock state"
                    );
                }
            }
        })
    }

    fn adopt_samples(&self, samples: &[NtpMeasurement], last_error: &str) -> NtpClockSnapshot {
        if let Some(best) = select_consensus(samples) {
            if let Err(error) = self.apply_measurement(best.clone()) {
                self.record_failure(format!("NTP offset rejected: {error}"));
            }
        } else {
            self.record_failure(last_error.to_owned());
        }
        self.snapshot()
    }
}

impl Default for NtpClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for NtpClock {
    fn now(&self) -> Result<ClockReading, ClockError> {
        let monotonic_nanos = duration_to_u64_nanos(self.monotonic_origin.elapsed())?;
        let mut state = self.state.lock().map_err(|_| ClockError::Poisoned)?;
        let candidate_utc = if let Some(anchor) = state.anchor {
            let delta = monotonic_nanos.saturating_sub(anchor.monotonic_nanos);
            let delta_i128 = i128::from(delta);
            let utc_i128 = i128::from(anchor.utc_nanos)
                .checked_add(delta_i128)
                .ok_or(ClockError::Overflow)?;
            i64::try_from(utc_i128).map_err(|_| ClockError::Overflow)?
        } else {
            raw_host_utc_nanos()?
        };
        // Never allow emitted UTC to regress within a running process, even if
        // an NTP refresh or host wall-clock adjustment steps backwards.
        let utc_nanos = state
            .last_utc_nanos
            .map_or(candidate_utc, |previous| candidate_utc.max(previous));
        state.last_utc_nanos = Some(utc_nanos);
        Ok(ClockReading {
            utc: ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(utc_nanos)?),
            monotonic: MonotonicTimestamp::from_nanos(monotonic_nanos),
        })
    }
}

/// Selects a consensus measurement from one or more valid server replies.
///
/// When multiple servers reply, prefers the largest cluster of servers whose
/// offsets agree within [`CONSENSUS_SPREAD_NANOS`] (rejecting a single rogue
/// outlier), breaking ties by lowest round-trip delay.
#[must_use]
pub fn select_consensus(samples: &[NtpMeasurement]) -> Option<NtpMeasurement> {
    if samples.is_empty() {
        return None;
    }
    if samples.len() == 1 {
        return samples.first().cloned();
    }
    let mut best_cluster: Vec<&NtpMeasurement> = Vec::new();
    for anchor in samples {
        let cluster: Vec<&NtpMeasurement> = samples
            .iter()
            .filter(|candidate| {
                (i128::from(candidate.offset_nanos) - i128::from(anchor.offset_nanos)).abs()
                    <= CONSENSUS_SPREAD_NANOS
            })
            .collect();
        let better = match cluster.len().cmp(&best_cluster.len()) {
            std::cmp::Ordering::Greater => true,
            std::cmp::Ordering::Less => false,
            std::cmp::Ordering::Equal => {
                let cluster_min_rtt = cluster
                    .iter()
                    .map(|m| m.round_trip_nanos)
                    .min()
                    .unwrap_or(u64::MAX);
                let best_min_rtt = best_cluster
                    .iter()
                    .map(|m| m.round_trip_nanos)
                    .min()
                    .unwrap_or(u64::MAX);
                cluster_min_rtt < best_min_rtt
            }
        };
        if better {
            best_cluster = cluster;
        }
    }
    best_cluster
        .into_iter()
        .min_by_key(|m| (m.round_trip_nanos, m.uncertainty_nanos))
        .cloned()
}

fn build_request(tx_unix_nanos: i64) -> ([u8; NTP_PACKET_BYTES], [u8; 8]) {
    let mut packet = [0_u8; NTP_PACKET_BYTES];
    // LI = 0 (no warning), VN = 4 (NTPv4), Mode = 3 (client) => 0x23.
    packet[0] = 0x23;
    let tx_bytes = encode_ntp_timestamp(tx_unix_nanos);
    packet[40..48].copy_from_slice(&tx_bytes);
    (packet, tx_bytes)
}

fn parse_response(
    server: &str,
    packet: &[u8],
    expected_originate: &[u8; 8],
    t1_unix_nanos: i64,
    t4_unix_nanos: i64,
) -> Result<NtpMeasurement, String> {
    if packet.len() < NTP_PACKET_BYTES {
        return Err(format!("short NTP reply ({} bytes)", packet.len()));
    }
    let li = packet[0] >> 6;
    let version = (packet[0] >> 3) & 0x07;
    let mode = packet[0] & 0x07;
    let stratum = packet[1];
    if li == 3 {
        return Err("NTP server reports unsynchronized clock (LI=3)".to_owned());
    }
    if version != 3 && version != 4 {
        return Err(format!("unsupported NTP version {version}"));
    }
    if mode != 4 {
        return Err(format!("unexpected NTP mode {mode}"));
    }
    if !(1..=15).contains(&stratum) {
        return Err(format!("rejected NTP stratum {stratum}"));
    }
    if &packet[24..32] != expected_originate {
        return Err("NTP originate timestamp mismatch".to_owned());
    }
    let rx_raw = read_u64_be(packet, 32)?;
    let tx_raw = read_u64_be(packet, 40)?;
    if rx_raw == 0 || tx_raw == 0 {
        return Err("NTP server returned zero timestamp".to_owned());
    }
    let t2 = decode_ntp_timestamp(rx_raw);
    let t3 = decode_ntp_timestamp(tx_raw);
    let t1 = i128::from(t1_unix_nanos);
    let t4 = i128::from(t4_unix_nanos);
    if t3 < t2 {
        return Err("NTP server transmit timestamp precedes receive timestamp".to_owned());
    }
    let round_trip = (t4 - t1) - (t3 - t2);
    if !(0..=MAX_ROUND_TRIP_NANOS).contains(&round_trip) {
        return Err(format!(
            "NTP round-trip out of bounds ({} ms)",
            round_trip / 1_000_000
        ));
    }
    let offset = ((t2 - t1) + (t3 - t4)) / 2;
    if offset.abs() > MAX_ABS_OFFSET_NANOS {
        return Err("NTP offset exceeds sanity bound".to_owned());
    }
    let offset_nanos = i64::try_from(offset).map_err(|_| "NTP offset overflow".to_owned())?;
    let round_trip_nanos =
        u64::try_from(round_trip).map_err(|_| "NTP round-trip overflow".to_owned())?;
    let root_delay_nanos = decode_ntp_short(read_u32_be(packet, 4)?);
    let root_dispersion_nanos = decode_ntp_short(read_u32_be(packet, 8)?);
    let uncertainty_nanos = (round_trip_nanos / 2)
        .saturating_add(root_delay_nanos / 2)
        .saturating_add(root_dispersion_nanos);
    let resulting_utc = t4
        .checked_add(offset)
        .and_then(|v| i64::try_from(v).ok())
        .ok_or_else(|| "NTP UTC range overflow".to_owned())?;
    UtcTimestamp::from_unix_nanos(resulting_utc)
        .map_err(|error| format!("NTP UTC invalid: {error}"))?;
    Ok(NtpMeasurement {
        server: server.to_owned(),
        stratum,
        offset_nanos,
        round_trip_nanos,
        root_delay_nanos,
        root_dispersion_nanos,
        uncertainty_nanos,
    })
}

fn encode_ntp_timestamp(unix_nanos: i64) -> [u8; 8] {
    let unix_i128 = i128::from(unix_nanos);
    let secs = unix_i128.div_euclid(NANOS_PER_SEC);
    let subsec_nanos = unix_i128.rem_euclid(NANOS_PER_SEC);
    let ntp_secs_mod = (secs + NTP_UNIX_EPOCH_DELTA_SECS).rem_euclid(NTP_ERA_SECS);
    let ntp_secs = u32::try_from(ntp_secs_mod).unwrap_or(0);
    let frac = u32::try_from((subsec_nanos << 32) / NANOS_PER_SEC).unwrap_or(0);
    let mut out = [0_u8; 8];
    out[0..4].copy_from_slice(&ntp_secs.to_be_bytes());
    out[4..8].copy_from_slice(&frac.to_be_bytes());
    out
}

fn decode_ntp_timestamp(raw: u64) -> i128 {
    let ntp_secs = u32::try_from(raw >> 32).unwrap_or(0);
    let frac = u32::try_from(raw & 0xFFFF_FFFF).unwrap_or(0);
    // NTP era convention (RFC 4330): MSB=1 => Era 0 (1968..2036); MSB=0 => Era 1 (2036..2104).
    let unix_secs = if ntp_secs >= 0x8000_0000 {
        i128::from(ntp_secs) - NTP_UNIX_EPOCH_DELTA_SECS
    } else {
        i128::from(ntp_secs) + NTP_ERA_SECS - NTP_UNIX_EPOCH_DELTA_SECS
    };
    let nanos = (i128::from(frac) * NANOS_PER_SEC) >> 32;
    unix_secs * NANOS_PER_SEC + nanos
}

fn decode_ntp_short(raw: u32) -> u64 {
    let nanos = (u128::from(raw) * 1_000_000_000_u128) >> 16;
    u64::try_from(nanos).unwrap_or(u64::MAX)
}

fn read_u32_be(packet: &[u8], offset: usize) -> Result<u32, String> {
    let slice = packet
        .get(offset..offset + 4)
        .ok_or_else(|| "truncated NTP header".to_owned())?;
    let bytes: [u8; 4] = slice
        .try_into()
        .map_err(|_| "truncated NTP header".to_owned())?;
    Ok(u32::from_be_bytes(bytes))
}

fn read_u64_be(packet: &[u8], offset: usize) -> Result<u64, String> {
    let slice = packet
        .get(offset..offset + 8)
        .ok_or_else(|| "truncated NTP timestamp".to_owned())?;
    let bytes: [u8; 8] = slice
        .try_into()
        .map_err(|_| "truncated NTP timestamp".to_owned())?;
    Ok(u64::from_be_bytes(bytes))
}

fn query_server_blocking(server: &str, timeout: Duration) -> Result<NtpMeasurement, String> {
    let addr = server
        .to_socket_addrs()
        .map_err(|error| format!("resolve {server}: {error}"))?
        .next()
        .ok_or_else(|| format!("no address for {server}"))?;
    let bind_addr: SocketAddr = if addr.is_ipv6() {
        "[::]:0"
            .parse()
            .map_err(|error| format!("IPv6 bind address: {error}"))?
    } else {
        "0.0.0.0:0"
            .parse()
            .map_err(|error| format!("IPv4 bind address: {error}"))?
    };
    let socket = UdpSocket::bind(bind_addr).map_err(|error| format!("bind UDP socket: {error}"))?;
    socket
        .set_read_timeout(Some(timeout))
        .map_err(|error| format!("set UDP read timeout: {error}"))?;
    socket
        .set_write_timeout(Some(timeout))
        .map_err(|error| format!("set UDP write timeout: {error}"))?;
    socket
        .connect(addr)
        .map_err(|error| format!("connect {server}: {error}"))?;

    let t1 = raw_host_utc_nanos().map_err(|error| error.to_string())?;
    let started = Instant::now();
    let (request, tx_bytes) = build_request(t1);
    socket
        .send(&request)
        .map_err(|error| format!("send NTP request to {server}: {error}"))?;

    let mut reply = [0_u8; 64];
    let len = socket
        .recv(&mut reply)
        .map_err(|error| format!("receive NTP reply from {server}: {error}"))?;
    let elapsed = i64::try_from(started.elapsed().as_nanos())
        .map_err(|_| "NTP elapsed overflow".to_owned())?;
    let t4 = t1
        .checked_add(elapsed)
        .ok_or_else(|| "NTP receive timestamp overflow".to_owned())?;
    parse_response(server, &reply[..len], &tx_bytes, t1, t4)
}

async fn query_server_async(server: &str, timeout: Duration) -> Result<NtpMeasurement, String> {
    let deadline = tokio::time::Instant::now() + timeout;
    let addr = tokio::time::timeout_at(deadline, tokio::net::lookup_host(server))
        .await
        .map_err(|_| format!("DNS lookup timed out for {server}"))?
        .map_err(|error| format!("resolve {server}: {error}"))?
        .next()
        .ok_or_else(|| format!("no address for {server}"))?;
    let bind_addr: SocketAddr = if addr.is_ipv6() {
        "[::]:0"
            .parse()
            .map_err(|error| format!("IPv6 bind address: {error}"))?
    } else {
        "0.0.0.0:0"
            .parse()
            .map_err(|error| format!("IPv4 bind address: {error}"))?
    };
    let socket = tokio::net::UdpSocket::bind(bind_addr)
        .await
        .map_err(|error| format!("bind UDP socket: {error}"))?;
    socket
        .connect(addr)
        .await
        .map_err(|error| format!("connect {server}: {error}"))?;

    let t1 = raw_host_utc_nanos().map_err(|error| error.to_string())?;
    let started = Instant::now();
    let (request, tx_bytes) = build_request(t1);
    tokio::time::timeout_at(deadline, socket.send(&request))
        .await
        .map_err(|_| format!("NTP send timed out for {server}"))?
        .map_err(|error| format!("send NTP request to {server}: {error}"))?;

    let mut reply = [0_u8; 64];
    let len = tokio::time::timeout_at(deadline, socket.recv(&mut reply))
        .await
        .map_err(|_| format!("NTP reply timed out for {server}"))?
        .map_err(|error| format!("receive NTP reply from {server}: {error}"))?;
    let elapsed = i64::try_from(started.elapsed().as_nanos())
        .map_err(|_| "NTP elapsed overflow".to_owned())?;
    let t4 = t1
        .checked_add(elapsed)
        .ok_or_else(|| "NTP receive timestamp overflow".to_owned())?;
    parse_response(server, &reply[..len], &tx_bytes, t1, t4)
}

fn raw_host_utc_nanos() -> Result<i64, ClockError> {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| ClockError::BeforeUnixEpoch)?;
    let nanos = duration_to_u64_nanos(duration)?;
    i64::try_from(nanos).map_err(|_| ClockError::Overflow)
}

fn duration_to_u64_nanos(duration: Duration) -> Result<u64, ClockError> {
    u64::try_from(duration.as_nanos()).map_err(|_| ClockError::Overflow)
}

#[cfg(test)]
mod tests {
    use std::{net::UdpSocket, thread, time::Duration};

    use super::{
        NtpClock, NtpMeasurement, build_request, decode_ntp_timestamp, encode_ntp_timestamp,
        parse_response, select_consensus,
    };
    use crate::Clock;

    fn spawn_mock_ntp_server(
        offset_nanos: i64,
        stratum: u8,
        li: u8,
        corrupt_originate: bool,
    ) -> Result<(String, thread::JoinHandle<()>), Box<dyn std::error::Error>> {
        let socket = UdpSocket::bind("127.0.0.1:0")?;
        socket.set_read_timeout(Some(Duration::from_secs(3)))?;
        let addr = socket.local_addr()?.to_string();
        let handle = thread::spawn(move || {
            let mut request = [0_u8; 64];
            let Ok((len, peer)) = socket.recv_from(&mut request) else {
                return;
            };
            if len < 48 {
                return;
            }
            let now_unix = super::raw_host_utc_nanos().unwrap_or(0);
            let server_time = now_unix.saturating_add(offset_nanos);
            let mut reply = [0_u8; 48];
            // LI (2 bits) | VN=4 (3 bits) | Mode=4 server (3 bits)
            reply[0] = (li << 6) | (4 << 3) | 4;
            reply[1] = stratum;
            // Root delay = 0.004 s (~262 in 16.16 fixed point)
            reply[4..8].copy_from_slice(&262_u32.to_be_bytes());
            // Root dispersion = 0.008 s (~524 in 16.16 fixed point)
            reply[8..12].copy_from_slice(&524_u32.to_be_bytes());
            // Originate timestamp echoes client's transmit timestamp.
            reply[24..32].copy_from_slice(&request[40..48]);
            if corrupt_originate {
                reply[31] ^= 0xFF;
            }
            let ts = encode_ntp_timestamp(server_time);
            reply[32..40].copy_from_slice(&ts);
            reply[40..48].copy_from_slice(&ts);
            let _sent = socket.send_to(&reply, peer);
        });
        Ok((addr, handle))
    }

    #[test]
    fn ntp_timestamp_round_trips_for_current_and_post_2036_dates() {
        // 2026-12-08T17:00:00.123456789Z (Era 0)
        let era0 = 1_796_749_200_123_456_789_i64;
        let encoded = encode_ntp_timestamp(era0);
        let decoded = decode_ntp_timestamp(u64::from_be_bytes(encoded));
        assert!((decoded - i128::from(era0)).abs() <= 2);

        // 2040-06-15T12:00:00.500000000Z (Era 1, past 2036 wrap)
        let era1 = 2_223_374_400_500_000_000_i64;
        let encoded1 = encode_ntp_timestamp(era1);
        let decoded1 = decode_ntp_timestamp(u64::from_be_bytes(encoded1));
        assert!((decoded1 - i128::from(era1)).abs() <= 2);
    }

    #[test]
    fn mock_ntp_server_corrects_eight_second_lagging_pc_clock()
    -> Result<(), Box<dyn std::error::Error>> {
        // Simulate a PC clock 8 seconds behind true UTC (server is +8 s ahead).
        let eight_secs = 8_000_000_000_i64;
        let (addr, server) = spawn_mock_ntp_server(eight_secs, 2, 0, false)?;
        let clock = NtpClock::new();
        let raw_before = super::raw_host_utc_nanos()?;
        let snap = clock.sync_blocking(&[addr.as_str()], Duration::from_secs(2));
        let _joined = server.join();

        assert!(snap.synced, "expected synced snapshot: {snap:?}");
        assert!(snap.is_valid());
        assert_eq!(snap.stratum, Some(2));
        let measured = snap.offset_nanos.ok_or("missing offset")?;
        assert!(
            (measured - eight_secs).abs() < 250_000_000,
            "offset {measured} differed too far from +8s"
        );
        let reading = clock.now()?;
        let delta = reading.utc.utc().unix_nanos() - raw_before;
        assert!(
            (delta - eight_secs).abs() < 500_000_000,
            "NTP clock UTC delta {delta} did not apply +8s correction"
        );
        Ok(())
    }

    #[test]
    fn ntp_parser_rejects_kod_unsync_and_originate_mismatch() {
        let t1 = 1_796_749_200_000_000_000_i64;
        let t4 = t1 + 20_000_000;
        let (_, tx_bytes) = build_request(t1);
        let mut reply = [0_u8; 48];
        reply[0] = (4 << 3) | 4;
        reply[1] = 2;
        reply[24..32].copy_from_slice(&tx_bytes);
        let ts = encode_ntp_timestamp(t1 + 10_000_000);
        reply[32..40].copy_from_slice(&ts);
        reply[40..48].copy_from_slice(&ts);

        // Valid baseline passes.
        assert!(parse_response("mock", &reply, &tx_bytes, t1, t4).is_ok());

        // Stratum 0 (Kiss-o'-Death) rejected.
        let mut kod = reply;
        kod[1] = 0;
        assert!(parse_response("mock", &kod, &tx_bytes, t1, t4).is_err());

        // Leap indicator 3 (unsynchronized) rejected.
        let mut unsync = reply;
        unsync[0] |= 0b1100_0000;
        assert!(parse_response("mock", &unsync, &tx_bytes, t1, t4).is_err());

        // Originate timestamp mismatch rejected.
        let mut spoofed = reply;
        spoofed[25] ^= 0x01;
        assert!(parse_response("mock", &spoofed, &tx_bytes, t1, t4).is_err());

        // Excessive RTT (> 1 s) rejected.
        assert!(parse_response("mock", &reply, &tx_bytes, t1, t1 + 2_000_000_000).is_err());
    }

    #[test]
    fn consensus_drops_rogue_outlier_and_picks_lowest_rtt_in_cluster()
    -> Result<(), Box<dyn std::error::Error>> {
        let sample = |server: &str, offset_ms: i64, rtt_ms: u64| NtpMeasurement {
            server: server.to_owned(),
            stratum: 2,
            offset_nanos: offset_ms * 1_000_000,
            round_trip_nanos: rtt_ms * 1_000_000,
            root_delay_nanos: 4_000_000,
            root_dispersion_nanos: 8_000_000,
            uncertainty_nanos: (rtt_ms / 2 + 10) * 1_000_000,
        };
        let picked = select_consensus(&[
            sample("rogue", -90_000, 5), // fast RTT, wrong offset
            sample("good-a", 8_010, 40),
            sample("good-b", 8_025, 18),
        ])
        .ok_or("expected consensus")?;
        assert_eq!(picked.server, "good-b");
        Ok(())
    }

    #[test]
    fn backward_ntp_resync_never_regresses_emitted_utc() -> Result<(), Box<dyn std::error::Error>> {
        let clock = NtpClock::new();
        clock.apply_measurement(NtpMeasurement {
            server: "s1".to_owned(),
            stratum: 2,
            offset_nanos: 5_000_000_000,
            round_trip_nanos: 20_000_000,
            root_delay_nanos: 2_000_000,
            root_dispersion_nanos: 4_000_000,
            uncertainty_nanos: 15_000_000,
        })?;
        let first = clock.now()?;
        // Re-sync steps offset backward by 2 seconds; emitted UTC must never move backwards.
        clock.apply_measurement(NtpMeasurement {
            server: "s2".to_owned(),
            stratum: 2,
            offset_nanos: 3_000_000_000,
            round_trip_nanos: 15_000_000,
            root_delay_nanos: 2_000_000,
            root_dispersion_nanos: 4_000_000,
            uncertainty_nanos: 12_500_000,
        })?;
        let second = clock.now()?;
        assert!(second.monotonic >= first.monotonic);
        assert!(second.utc >= first.utc);
        Ok(())
    }

    #[tokio::test]
    async fn async_sync_rejects_spoofed_reply_and_accepts_valid_peer()
    -> Result<(), Box<dyn std::error::Error>> {
        let (bad_addr, bad_server) = spawn_mock_ntp_server(50_000_000_000, 2, 0, true)?;
        let (good_addr, good_server) = spawn_mock_ntp_server(-4_000_000_000, 1, 0, false)?;
        let clock = NtpClock::new();
        let snap = clock
            .sync_once(
                &[bad_addr.as_str(), good_addr.as_str()],
                Duration::from_secs(2),
            )
            .await;
        let _bad = bad_server.join();
        let _good = good_server.join();
        assert!(snap.synced, "expected synced snapshot: {snap:?}");
        assert_eq!(snap.server.as_deref(), Some(good_addr.as_str()));
        assert_eq!(snap.stratum, Some(1));
        Ok(())
    }
}
